//! High-resolution AirPods microphone over AACP (opcode `0x58`).
//!
//! AirPods stream mono AAC-ELD audio over the existing L2CAP PSM `0x1001`
//! channel while A2DP stays stereo, bypassing HFP/eSCO completely. The stream
//! is only started while an app is actively recording from `airpods_mic`, so
//! idle battery cost is zero.

use crate::bluetooth::aacp::{AACPManager, ControlCommandIdentifiers};
use crate::media_controller::MediaController;
use log::{debug, info, warn};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc};

/// AAP opcode carrying both mic control packets and uplink audio SDUs.
pub const CMD_MIC_AUDIO: u8 = 0x58;

/// Largest `0x58` SDU exceeds 1 KB; SEQPACKET silently truncates undersized reads.
pub const MAX_SDU_LEN: usize = 4096;

/// PipeWire/PulseAudio node name. Audio servers persist user selection by name.
pub const SOURCE_NAME: &str = "airpods_mic";
const SOURCE_DESCRIPTION: &str = "AirPods Microphone";

/// Playout rate: the ASC declares 48 kHz, while AirPods pace 480-sample ELD
/// frames at 64 kHz (~133 frames/s). Verified on AirPods 4 and Pro 3.
const SAMPLE_RATE: u32 = 64_000;

const HEADER: [u8; 4] = [0x04, 0x00, 0x04, 0x00];
const SUBTYPE_AUDIO: u16 = 0x0001;
const AUDIO_HEADER_LEN: usize = 22;
const AU_PREFIX_LEN: usize = 5;

/// Wire bytes from Apple captures (LibrePods PR #655): start `0x58` AAC-ELD uplink.
const START_PACKET: [u8; 19] = [
    0x04,
    0x00,
    0x04,
    0x00,
    CMD_MIC_AUDIO,
    0x00,
    0x00,
    0x00,
    0x09,
    0x00,
    0x00,
    0x01,
    0x82,
    0x00,
    0x00,
    0x00,
    0x04,
    0x96,
    0x00,
];

/// Wire bytes to stop the `0x58` AAC-ELD uplink.
const STOP_PACKET: [u8; 12] = [
    0x04,
    0x00,
    0x04,
    0x00,
    CMD_MIC_AUDIO,
    0x00,
    0x00,
    0x00,
    0x02,
    0x00,
    0x03,
    0x01,
];

/// AudioSpecificConfig: ER AAC-ELD (AOT 39), 48 kHz index, mono, 480 samples, no SBR.
const ELD_ASC: [u8; 4] = [0xF8, 0xE6, 0x30, 0x00];

const TICK: Duration = Duration::from_millis(300);
const START_TIMEOUT: Duration = Duration::from_secs(3);
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
const IDLE_GRACE: Duration = Duration::from_secs(3);
const A2DP_RESET_DELAY: Duration = Duration::from_millis(800);
const PACTL_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESTARTS: u32 = 2;
/// Peak-detect meters (pavucontrol, desktop mixers) sample at ~25 Hz; real recorders are >= 8 kHz.
const PEAK_METER_MAX_RATE: u32 = 1000;

const RTLD_NOW: c_int = 2;
const O_NONBLOCK: c_int = 0o4000;
const TT_MP4_RAW: c_int = 0;
const AAC_DEC_OK: c_int = 0;
const DECODE_BUF_SAMPLES: usize = 4096;
const FDK_SONAMES: &[&CStr] = &[c"libfdk-aac.so.2", c"libfdk-aac.so"];

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
    fn mkfifo(path: *const c_char, mode: c_uint) -> c_int;
}

/// Fast check on the L2CAP recv path: incoming `0x58` audio SDU (subtype `0x0001`).
pub fn is_audio_sdu(sdu: &[u8]) -> bool {
    sdu.len() >= 8
        && sdu[0..4] == HEADER
        && u16::from_le_bytes([sdu[4], sdu[5]]) == CMD_MIC_AUDIO as u16
        && u16::from_le_bytes([sdu[6], sdu[7]]) == SUBTYPE_AUDIO
}

/// Walk framed AAC-ELD access units (`[ts: u32 LE][len: u8][AU]`) after the 22-byte header.
pub fn access_units(sdu: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut offset = AUDIO_HEADER_LEN;
    std::iter::from_fn(move || {
        if offset + AU_PREFIX_LEN > sdu.len() {
            return None;
        }
        let len = sdu[offset + 4] as usize;
        let start = offset + AU_PREFIX_LEN;
        let end = start + len;
        if end > sdu.len() {
            return None;
        }
        offset = end;
        Some(&sdu[start..end])
    })
}

// ── Runtime libfdk-aac FFI (loaded via dlopen, zero build-time link dependency) ──

#[repr(C)]
struct StreamInfoHead {
    sample_rate: c_int,
    frame_size: c_int,
    num_channels: c_int,
}

type FdkHandle = *mut c_void;
type OpenFn = unsafe extern "C" fn(c_int, c_uint) -> FdkHandle;
type ConfigRawFn = unsafe extern "C" fn(FdkHandle, *mut *mut u8, *const c_uint) -> c_int;
type FillFn = unsafe extern "C" fn(FdkHandle, *mut *mut u8, *const c_uint, *mut c_uint) -> c_int;
type DecodeFrameFn = unsafe extern "C" fn(FdkHandle, *mut i16, c_int, c_uint) -> c_int;
type GetStreamInfoFn = unsafe extern "C" fn(FdkHandle) -> *const StreamInfoHead;
type CloseFn = unsafe extern "C" fn(FdkHandle);

#[derive(Clone, Copy)]
struct FdkLib {
    open: OpenFn,
    config_raw: ConfigRawFn,
    fill: FillFn,
    decode_frame: DecodeFrameFn,
    get_stream_info: GetStreamInfoFn,
    close: CloseFn,
}

fn last_dlerror() -> String {
    // SAFETY: dlerror returns a thread-local NUL-terminated string or null.
    let ptr = unsafe { dlerror() };
    if ptr.is_null() {
        "unknown error".into()
    } else {
        // SAFETY: non-null pointer from dlerror is valid until the next dl* call.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

fn open_fdk_so() -> Result<*mut c_void, String> {
    for name in FDK_SONAMES {
        // SAFETY: loading a system shared library by static CStr soname.
        let lib = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !lib.is_null() {
            return Ok(lib);
        }
    }
    Err(format!(
        "libfdk-aac not found ({}); install libfdk-aac to enable the HD AirPods microphone",
        last_dlerror()
    ))
}

unsafe fn load_sym<F: Copy>(lib: *mut c_void, name: &CStr) -> Result<F, String> {
    // SAFETY: caller ensures `lib` is valid and `F` matches the C symbol signature.
    let ptr = unsafe { dlsym(lib, name.as_ptr()) };
    if ptr.is_null() {
        return Err(format!(
            "libfdk-aac missing {}: {}",
            name.to_string_lossy(),
            last_dlerror()
        ));
    }
    // SAFETY: function pointers have the same representation as `*mut c_void` on POSIX.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&ptr) })
}

impl FdkLib {
    fn load() -> Result<Self, String> {
        let lib = open_fdk_so()?;
        // SAFETY: signatures match `/usr/include/fdk-aac/aacdecoder_lib.h`.
        unsafe {
            Ok(Self {
                open: load_sym(lib, c"aacDecoder_Open")?,
                config_raw: load_sym(lib, c"aacDecoder_ConfigRaw")?,
                fill: load_sym(lib, c"aacDecoder_Fill")?,
                decode_frame: load_sym(lib, c"aacDecoder_DecodeFrame")?,
                get_stream_info: load_sym(lib, c"aacDecoder_GetStreamInfo")?,
                close: load_sym(lib, c"aacDecoder_Close")?,
            })
        }
    }

    fn decoder(&self, asc: &[u8]) -> Result<EldDecoder, String> {
        // SAFETY: opens an isolated raw-AU decoder instance.
        let handle = unsafe { (self.open)(TT_MP4_RAW, 1) };
        if handle.is_null() {
            return Err("aacDecoder_Open failed".into());
        }
        let decoder = EldDecoder {
            lib: *self,
            handle,
            pcm: vec![0; DECODE_BUF_SAMPLES],
        };
        let mut conf = asc.to_vec();
        let mut conf_ptr = conf.as_mut_ptr();
        let conf_len = conf.len() as c_uint;
        // SAFETY: `conf` stays alive for the duration of the call.
        let err = unsafe { (self.config_raw)(handle, &mut conf_ptr, &conf_len) };
        if err != AAC_DEC_OK {
            return Err(format!("aacDecoder_ConfigRaw failed (0x{err:04X})"));
        }
        Ok(decoder)
    }
}

struct EldDecoder {
    lib: FdkLib,
    handle: FdkHandle,
    pcm: Vec<i16>,
}

// SAFETY: an fdk-aac decoder handle has no thread affinity and is owned by one task.
unsafe impl Send for EldDecoder {}

impl EldDecoder {
    fn decode(&mut self, au: &[u8]) -> Result<&[i16], String> {
        let mut input = au.to_vec();
        let mut input_ptr = input.as_mut_ptr();
        let input_len = input.len() as c_uint;
        let mut bytes_valid = input_len;
        // SAFETY: input and output buffers outlive the calls and match their stated lengths.
        unsafe {
            let err = (self.lib.fill)(self.handle, &mut input_ptr, &input_len, &mut bytes_valid);
            if err != AAC_DEC_OK {
                return Err(format!("aacDecoder_Fill failed (0x{err:04X})"));
            }
            let err = (self.lib.decode_frame)(
                self.handle,
                self.pcm.as_mut_ptr(),
                self.pcm.len() as c_int,
                0,
            );
            if err != AAC_DEC_OK {
                return Err(format!("aacDecoder_DecodeFrame failed (0x{err:04X})"));
            }
            let info = (self.lib.get_stream_info)(self.handle);
            if info.is_null() {
                return Err("aacDecoder_GetStreamInfo returned null".into());
            }
            let frame = (*info).frame_size.max(0) as usize;
            let channels = (*info).num_channels.max(1) as usize;
            let total = (frame * channels).min(self.pcm.len());
            if channels > 1 {
                for i in 0..frame.min(total / channels) {
                    self.pcm[i] = self.pcm[i * channels];
                }
            }
            Ok(&self.pcm[..frame.min(total)])
        }
    }
}

impl Drop for EldDecoder {
    fn drop(&mut self) {
        // SAFETY: handle came from `aacDecoder_Open` and is closed once.
        unsafe { (self.lib.close)(self.handle) };
    }
}

// ── PipeWire / PulseAudio FIFO source (`module-pipe-source`) ──

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("airpods-tui")
}

async fn run_pactl(args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("pactl");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PACTL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("pactl {:?} timed out", args.first().unwrap_or(&"")))?
        .map_err(|e| format!("pactl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("pactl failed ({}): {}", out.status, stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Unload any orphaned `module-pipe-source` left by an earlier daemon run.
pub async fn cleanup_stale() {
    cleanup_stale_named(SOURCE_NAME).await;
}

async fn cleanup_stale_named(name: &str) {
    let Ok(modules) = run_pactl(&["list", "short", "modules"]).await else {
        return;
    };
    let marker = format!("source_name={name} ");
    for line in modules.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() >= 3
            && cols[1] == "module-pipe-source"
            && format!("{} ", cols[2]).contains(&marker)
        {
            debug!("Unloading stale hi-res mic module {}", cols[0]);
            let _ = run_pactl(&["unload-module", cols[0]]).await;
        }
    }
}

struct PipeSource {
    name: String,
    module_id: String,
    fifo: PathBuf,
    writer: File,
    bytes: Vec<u8>,
    dropped_writes: u64,
}

impl PipeSource {
    async fn create(name: &str, description: &str, rate: u32) -> Result<Self, String> {
        cleanup_stale_named(name).await;
        let dir = runtime_dir();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let fifo = dir.join(format!("{name}.fifo"));
        let _ = std::fs::remove_file(&fifo);

        let c_path = CString::new(fifo.as_os_str().as_encoded_bytes())
            .map_err(|_| "FIFO path contains NUL".to_string())?;
        // SAFETY: `c_path` is a valid NUL-terminated path; mode 0o600 keeps mic audio private.
        if unsafe { mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(format!(
                "mkfifo {}: {}",
                fifo.display(),
                io::Error::last_os_error()
            ));
        }

        let safe_desc: String = description
            .chars()
            .filter(|c| !matches!(c, '"' | '\'' | '\\'))
            .collect();
        // `node.virtual=false` sets the HARDWARE flag so desktop mixers list it as a regular mic.
        let args = [
            "load-module".to_string(),
            "module-pipe-source".to_string(),
            format!("source_name={name}"),
            format!("file={}", fifo.display()),
            "format=s16le".to_string(),
            format!("rate={rate}"),
            "channels=1".to_string(),
            "channel_map=mono".to_string(),
            format!(
                "source_properties='device.description=\"{safe_desc}\" device.icon_name=audio-headset node.driver=false priority.driver=0 node.virtual=false'"
            ),
        ];
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let module_id = match run_pactl(&arg_refs).await {
            Ok(out) => out.trim().to_string(),
            Err(e) => {
                let _ = std::fs::remove_file(&fifo);
                return Err(e);
            }
        };

        let writer = match OpenOptions::new()
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open(&fifo)
        {
            Ok(f) => f,
            Err(e) => {
                let _ = run_pactl(&["unload-module", &module_id]).await;
                let _ = std::fs::remove_file(&fifo);
                return Err(format!("open FIFO {}: {e}", fifo.display()));
            }
        };

        Ok(Self {
            name: name.to_string(),
            module_id,
            fifo,
            writer,
            bytes: Vec::with_capacity(1024),
            dropped_writes: 0,
        })
    }

    fn write(&mut self, pcm: &[i16]) {
        self.bytes.clear();
        self.bytes.reserve(pcm.len() * 2);
        for &sample in pcm {
            self.bytes.extend_from_slice(&sample.to_le_bytes());
        }
        match self.writer.write(&self.bytes) {
            Ok(n) if n == self.bytes.len() => {}
            Ok(_) => self.dropped_writes += 1,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.dropped_writes += 1,
            Err(e) => {
                self.dropped_writes += 1;
                debug!("Hi-res mic FIFO write failed: {e}");
            }
        }
    }

    async fn has_recorders(&self) -> Result<bool, String> {
        let sources = run_pactl(&["list", "short", "sources"]).await?;
        let Some(index) = sources
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .find(|c| c.len() >= 2 && c[1] == self.name)
            .and_then(|c| c[0].parse::<u64>().ok())
        else {
            return Err("hi-res mic source disappeared".into());
        };

        if let Ok(json) = run_pactl(&["-f", "json", "list", "source-outputs"]).await
            && let Ok(outputs) = serde_json::from_str::<Vec<SourceOutput>>(&json)
        {
            return Ok(outputs.iter().any(|o| o.source == index && o.is_recorder()));
        }

        let outputs = run_pactl(&["list", "short", "source-outputs"]).await?;
        let index_s = index.to_string();
        Ok(outputs
            .lines()
            .any(|l| l.split('\t').nth(1) == Some(index_s.as_str())))
    }

    async fn remove(self) {
        if let Err(e) = run_pactl(&["unload-module", &self.module_id]).await {
            warn!("Failed to unload hi-res mic module: {e}");
        }
        let _ = std::fs::remove_file(&self.fifo);
    }
}

#[derive(serde::Deserialize)]
struct SourceOutput {
    source: u64,
    #[serde(default)]
    corked: bool,
    #[serde(default)]
    sample_specification: String,
    #[serde(default)]
    properties: HashMap<String, serde_json::Value>,
}

impl SourceOutput {
    fn is_recorder(&self) -> bool {
        if self.corked {
            return false;
        }
        if self
            .properties
            .get("stream.monitor")
            .and_then(|v| v.as_str())
            == Some("true")
        {
            return false;
        }
        let rate = self
            .sample_specification
            .split_whitespace()
            .find_map(|part| part.strip_suffix("Hz")?.parse::<u32>().ok());
        !matches!(rate, Some(r) if r < PEAK_METER_MAX_RATE)
    }
}

fn watch_recording_changes() -> io::Result<(Child, mpsc::Receiver<()>)> {
    let mut child = Command::new("pactl")
        .arg("subscribe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("pactl subscribe stdout missing"))?;
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.contains(" on source-output ") || line.contains(" on source ") {
                let _ = tx.try_send(());
            }
        }
    });
    Ok((child, rx))
}

// ── Soft AGC (AirPods 0x58 raw uplink peaks around -25 dBFS) ──

struct Agc {
    envelope: f32,
    gain: f32,
}

impl Agc {
    const TARGET: f32 = 0.25;
    const MAX_GAIN: f32 = 8.0;
    const ATTACK: f32 = 0.02;
    const RELEASE: f32 = 0.001;

    fn new() -> Self {
        Self {
            envelope: 0.0,
            gain: 1.0,
        }
    }

    fn process(&mut self, samples: &mut [i16]) {
        for s in samples {
            let x = *s as f32 / 32768.0;
            let level = x.abs();
            let coeff = if level > self.envelope {
                Self::ATTACK
            } else {
                Self::RELEASE
            };
            self.envelope += (level - self.envelope) * coeff;
            let desired = (Self::TARGET / self.envelope.max(1e-4)).min(Self::MAX_GAIN);
            self.gain += (desired - self.gain) * 0.01;
            *s = ((x * self.gain).tanh() * 32767.0) as i16;
        }
    }
}

// ── Session supervisor ──

struct ActiveStream {
    decoder: EldDecoder,
    agc: Agc,
    started: Instant,
    last_audio: Option<Instant>,
    restarts: u32,
    restore_ca: bool,
    frames: u64,
    decode_errors: u64,
}

/// Spawn the hi-res AAC-ELD microphone supervisor for one AACP session.
///
/// The task exits automatically when `audio_rx` closes (on AACP disconnect),
/// unloading the PipeWire source so the system falls back to the built-in mic.
pub fn spawn(
    aacp: AACPManager,
    media: Arc<Mutex<MediaController>>,
    audio_rx: mpsc::Receiver<Vec<u8>>,
) {
    tokio::spawn(async move {
        let lib = match FdkLib::load() {
            Ok(lib) => lib,
            Err(e) => {
                warn!("Hi-res microphone disabled: {e}");
                return;
            }
        };
        let mut pipe = match PipeSource::create(SOURCE_NAME, SOURCE_DESCRIPTION, SAMPLE_RATE).await
        {
            Ok(p) => p,
            Err(e) => {
                warn!("Could not create hi-res microphone source: {e}");
                return;
            }
        };
        info!(
            "Hi-res microphone '{}' ({}) ready at {} Hz",
            SOURCE_DESCRIPTION, SOURCE_NAME, SAMPLE_RATE
        );
        {
            let mc = media.lock().await;
            mc.set_hires_mic_source(Some(SOURCE_NAME.to_string())).await;
        }

        let streaming_flag = Arc::new(AtomicBool::new(false));
        run_loop(lib, &mut pipe, &aacp, &media, audio_rx, &streaming_flag).await;

        {
            let mc = media.lock().await;
            mc.set_hires_mic_source(None).await;
        }
        if pipe.dropped_writes > 0 {
            debug!("Hi-res mic dropped {} FIFO writes", pipe.dropped_writes);
        }
        pipe.remove().await;
        info!("Hi-res microphone '{}' removed", SOURCE_NAME);
    });
}

async fn run_loop(
    lib: FdkLib,
    pipe: &mut PipeSource,
    aacp: &AACPManager,
    media: &Arc<Mutex<MediaController>>,
    mut audio_rx: mpsc::Receiver<Vec<u8>>,
    streaming_flag: &Arc<AtomicBool>,
) {
    let mut watcher = watch_recording_changes().ok();
    let mut recorders = pipe.has_recorders().await.unwrap_or(false);
    let mut stream: Option<ActiveStream> = None;
    let mut gave_up = false;
    let mut idle_since: Option<Instant> = None;
    let mut missing_polls: u32 = 0;

    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            sdu = audio_rx.recv() => {
                let Some(sdu) = sdu else { break };
                if let Some(s) = stream.as_mut() {
                    s.last_audio = Some(Instant::now());
                    s.restarts = 0;
                    for au in access_units(&sdu) {
                        match s.decoder.decode(au) {
                            Ok(pcm) => {
                                s.frames += 1;
                                let samples = pcm.len();
                                if recorders {
                                    let mut boosted = pcm.to_vec();
                                    s.agc.process(&mut boosted);
                                    pipe.write(&boosted);
                                }
                                if s.frames == 1 {
                                    info!(
                                        "Hi-res microphone streaming ({} samples/frame @ {} Hz)",
                                        samples,
                                        SAMPLE_RATE
                                    );
                                }
                            }
                            Err(e) => {
                                s.decode_errors += 1;
                                if s.decode_errors.is_power_of_two() {
                                    debug!("Hi-res mic decode error #{}: {e}", s.decode_errors);
                                }
                            }
                        }
                    }
                }
            }
            ev = async {
                match watcher.as_mut() {
                    Some((_, rx)) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if ev.is_none() {
                    watcher = None;
                }
                match pipe.has_recorders().await {
                    Ok(active) => {
                        missing_polls = 0;
                        recorders = active;
                    }
                    Err(_) => missing_polls += 1,
                }
            }
            _ = tick.tick() => {
                if watcher.is_none() || missing_polls > 0 {
                    match pipe.has_recorders().await {
                        Ok(active) => {
                            missing_polls = 0;
                            recorders = active;
                        }
                        Err(e) => {
                            missing_polls += 1;
                            if missing_polls >= 4 {
                                warn!("Hi-res mic source lost ({e}); stopping supervisor");
                                break;
                            }
                        }
                    }
                }

                if !recorders && gave_up {
                    gave_up = false;
                }
                let worn = aacp.can_stream_mic().await;
                let wanted = recorders && worn && !gave_up;

                match (&mut stream, wanted) {
                    (None, true) => {
                        idle_since = None;
                        match lib.decoder(&ELD_ASC) {
                            Ok(decoder) => {
                                stream = Some(start_stream(aacp, decoder, streaming_flag).await);
                            }
                            Err(e) => {
                                warn!("Hi-res mic decoder init failed: {e}");
                                gave_up = true;
                            }
                        }
                    }
                    (Some(_), false) => {
                        let since = *idle_since.get_or_insert_with(Instant::now);
                        if gave_up || !worn || since.elapsed() >= IDLE_GRACE {
                            stop_stream(aacp, media, &mut stream, streaming_flag, worn).await;
                            idle_since = None;
                        }
                    }
                    (Some(s), true) => {
                        idle_since = None;
                        let (waited, limit) = match s.last_audio {
                            Some(t) => (t.elapsed(), STALL_TIMEOUT),
                            None => (s.started.elapsed(), START_TIMEOUT),
                        };
                        if waited >= limit {
                            if s.restarts < MAX_RESTARTS {
                                s.restarts += 1;
                                warn!(
                                    "No hi-res mic audio for {:.1}s; restarting ({}/{})",
                                    waited.as_secs_f32(),
                                    s.restarts,
                                    MAX_RESTARTS
                                );
                                let _ = aacp.send_raw_packet(&STOP_PACKET).await;
                                let _ = aacp.send_raw_packet(&START_PACKET).await;
                                s.started = Instant::now();
                                s.last_audio = None;
                            } else {
                                warn!(
                                    "AirPods sent no 0x58 mic audio after {} attempts; pausing until recorder closes",
                                    MAX_RESTARTS + 1
                                );
                                gave_up = true;
                                stop_stream(aacp, media, &mut stream, streaming_flag, worn).await;
                            }
                        }
                    }
                    (None, false) => {
                        idle_since = None;
                    }
                }
            }
        }
    }

    if stream.is_some() {
        stop_stream(aacp, media, &mut stream, streaming_flag, false).await;
    }
}

async fn start_stream(
    aacp: &AACPManager,
    decoder: EldDecoder,
    streaming_flag: &Arc<AtomicBool>,
) -> ActiveStream {
    let restore_ca = aacp.is_conversation_detect_on().await;
    if restore_ca {
        debug!("Pausing Conversational Awareness while hi-res mic streams");
        let _ = aacp
            .send_control_command(ControlCommandIdentifiers::ConversationDetectConfig, &[0x02])
            .await;
    }
    info!("Recorder active; starting AACP 0x58 microphone stream");
    if let Err(e) = aacp.send_raw_packet(&START_PACKET).await {
        warn!("Failed to send 0x58 START: {e}");
    }
    streaming_flag.store(true, Ordering::Release);
    ActiveStream {
        decoder,
        agc: Agc::new(),
        started: Instant::now(),
        last_audio: None,
        restarts: 0,
        restore_ca,
        frames: 0,
        decode_errors: 0,
    }
}

async fn stop_stream(
    aacp: &AACPManager,
    media: &Arc<Mutex<MediaController>>,
    stream: &mut Option<ActiveStream>,
    streaming_flag: &Arc<AtomicBool>,
    schedule_a2dp_reset: bool,
) {
    let Some(s) = stream.take() else { return };
    streaming_flag.store(false, Ordering::Release);
    let _ = aacp.send_raw_packet(&STOP_PACKET).await;
    if s.restore_ca {
        let _ = aacp
            .send_control_command(ControlCommandIdentifiers::ConversationDetectConfig, &[0x01])
            .await;
    }
    info!(
        "Stopped AACP 0x58 microphone stream ({} frames, {} decode errors)",
        s.frames, s.decode_errors
    );
    // AirPods can play A2DP from a single bud after 0x58 STOP until the A2DP
    // transport is briefly suspended and resumed (LibrePods PR #888).
    if schedule_a2dp_reset {
        let media = media.clone();
        let flag = streaming_flag.clone();
        let aacp = aacp.clone();
        tokio::spawn(async move {
            tokio::time::sleep(A2DP_RESET_DELAY).await;
            if flag.load(Ordering::Acquire) || aacp.state.lock().await.sender.is_none() {
                return;
            }
            let mc = media.lock().await.clone();
            mc.reset_a2dp_transport().await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sdu(units: &[(u32, &[u8])]) -> Vec<u8> {
        let mut sdu = vec![0u8; AUDIO_HEADER_LEN];
        sdu[0..4].copy_from_slice(&HEADER);
        sdu[4..6].copy_from_slice(&(CMD_MIC_AUDIO as u16).to_le_bytes());
        sdu[6..8].copy_from_slice(&SUBTYPE_AUDIO.to_le_bytes());
        for &(ts, au) in units {
            sdu.extend_from_slice(&ts.to_le_bytes());
            sdu.push(u8::try_from(au.len()).unwrap());
            sdu.extend_from_slice(au);
        }
        sdu
    }

    #[test]
    fn recognizes_only_0x58_audio_sdus() {
        let audio = build_sdu(&[(1, &[0xAA, 0xBB])]);
        assert!(is_audio_sdu(&audio));
        assert!(!is_audio_sdu(&START_PACKET));
        assert!(!is_audio_sdu(&STOP_PACKET));
        assert!(!is_audio_sdu(&[0x04, 0x00, 0x04, 0x00, 0x58]));
    }

    #[test]
    fn demuxes_access_units_and_ignores_truncated_tail() {
        let mut sdu = build_sdu(&[(10, &[1, 2, 3]), (20, &[4, 5])]);
        // Append a truncated trailing AU header claiming 9 bytes with only 2 present.
        sdu.extend_from_slice(&30u32.to_le_bytes());
        sdu.push(9);
        sdu.extend_from_slice(&[7, 8]);
        let aus: Vec<&[u8]> = access_units(&sdu).collect();
        assert_eq!(aus, vec![&[1, 2, 3][..], &[4, 5][..]]);
    }

    #[test]
    fn source_output_filter_skips_meters_and_corked_streams() {
        let raw = r#"[
            {"source": 42, "corked": true, "sample_specification": "s16le 1ch 48000Hz", "properties": {}},
            {"source": 42, "corked": false, "sample_specification": "float32le 1ch 25Hz", "properties": {}},
            {"source": 42, "corked": false, "sample_specification": "float32le 1ch 48000Hz", "properties": {"stream.monitor": "true"}},
            {"source": 42, "corked": false, "sample_specification": "s16le 1ch 48000Hz", "properties": {"application.name": "Chromium"}}
        ]"#;
        let outputs: Vec<SourceOutput> = serde_json::from_str(raw).unwrap();
        let flags: Vec<bool> = outputs.iter().map(SourceOutput::is_recorder).collect();
        assert_eq!(flags, vec![false, false, false, true]);
    }

    #[test]
    fn agc_boosts_quiet_speech_without_clipping() {
        let mut agc = Agc::new();
        // ~-25 dBFS (raw AirPods 0x58 level) should be boosted cleanly.
        let mut quiet = vec![1600i16; 2048];
        agc.process(&mut quiet);
        assert!(*quiet.last().unwrap() > 6000);
        // Full-scale input must stay bounded by the soft limiter.
        let mut loud = vec![i16::MAX; 256];
        agc.process(&mut loud);
        assert!(loud.iter().all(|&s| s > 0));
    }

    /// Test-only fdk-aac ELD encoder for synthetic round-trip verification.
    mod test_encoder {
        use super::*;

        const AACENC_OK: c_int = 0;
        const AACENC_AOT: c_uint = 0x0100;
        const AACENC_BITRATE: c_uint = 0x0101;
        const AACENC_SAMPLERATE: c_uint = 0x0103;
        const AACENC_SBR_MODE: c_uint = 0x0104;
        const AACENC_GRANULE_LENGTH: c_uint = 0x0105;
        const AACENC_CHANNELMODE: c_uint = 0x0106;
        const AACENC_TRANSMUX: c_uint = 0x0300;
        const AOT_ER_AAC_ELD: c_uint = 39;

        #[repr(C)]
        struct BufDesc {
            num_bufs: c_int,
            bufs: *mut *mut c_void,
            buffer_identifiers: *mut c_int,
            buf_sizes: *mut c_int,
            buf_el_sizes: *mut c_int,
        }
        #[repr(C)]
        struct InArgs {
            num_in_samples: c_int,
            num_anc_bytes: c_int,
        }
        #[repr(C)]
        #[derive(Default)]
        struct OutArgs {
            num_out_bytes: c_int,
            num_in_samples: c_int,
            num_anc_bytes: c_int,
            bit_res_state: c_int,
        }

        type EncOpenFn = unsafe extern "C" fn(*mut FdkHandle, c_uint, c_uint) -> c_int;
        type SetParamFn = unsafe extern "C" fn(FdkHandle, c_uint, c_uint) -> c_int;
        type EncodeFn = unsafe extern "C" fn(
            FdkHandle,
            *const BufDesc,
            *const BufDesc,
            *const InArgs,
            *mut OutArgs,
        ) -> c_int;
        type EncCloseFn = unsafe extern "C" fn(*mut FdkHandle) -> c_int;

        pub struct EldEncoder {
            handle: FdkHandle,
            encode: EncodeFn,
            close: EncCloseFn,
        }

        impl EldEncoder {
            pub fn new() -> Result<Self, String> {
                let lib = open_fdk_so()?;
                unsafe {
                    let open: EncOpenFn = load_sym(lib, c"aacEncOpen")?;
                    let set: SetParamFn = load_sym(lib, c"aacEncoder_SetParam")?;
                    let encode: EncodeFn = load_sym(lib, c"aacEncEncode")?;
                    let close: EncCloseFn = load_sym(lib, c"aacEncClose")?;
                    let mut handle: FdkHandle = std::ptr::null_mut();
                    if open(&mut handle, 0, 1) != AACENC_OK {
                        return Err("aacEncOpen failed".into());
                    }
                    for (param, val) in [
                        (AACENC_AOT, AOT_ER_AAC_ELD),
                        (AACENC_SAMPLERATE, 48_000),
                        (AACENC_CHANNELMODE, 1),
                        (AACENC_GRANULE_LENGTH, 480),
                        (AACENC_SBR_MODE, 0),
                        (AACENC_BITRATE, 80_000),
                        (AACENC_TRANSMUX, TT_MP4_RAW as c_uint),
                    ] {
                        if set(handle, param, val) != AACENC_OK {
                            return Err(format!("aacEncoder_SetParam(0x{param:04X}) failed"));
                        }
                    }
                    if encode(
                        handle,
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null(),
                        std::ptr::null_mut(),
                    ) != AACENC_OK
                    {
                        return Err("encoder init failed".into());
                    }
                    Ok(Self {
                        handle,
                        encode,
                        close,
                    })
                }
            }

            pub fn encode(&mut self, pcm: &[i16]) -> Vec<u8> {
                let mut out = vec![0u8; 2048];
                let mut in_ptr = pcm.as_ptr() as *mut c_void;
                let mut in_id: c_int = 0;
                let mut in_size = (pcm.len() * 2) as c_int;
                let mut in_el: c_int = 2;
                let in_desc = BufDesc {
                    num_bufs: 1,
                    bufs: &mut in_ptr,
                    buffer_identifiers: &mut in_id,
                    buf_sizes: &mut in_size,
                    buf_el_sizes: &mut in_el,
                };
                let mut out_ptr = out.as_mut_ptr() as *mut c_void;
                let mut out_id: c_int = 3;
                let mut out_size = out.len() as c_int;
                let mut out_el: c_int = 1;
                let out_desc = BufDesc {
                    num_bufs: 1,
                    bufs: &mut out_ptr,
                    buffer_identifiers: &mut out_id,
                    buf_sizes: &mut out_size,
                    buf_el_sizes: &mut out_el,
                };
                let in_args = InArgs {
                    num_in_samples: pcm.len() as c_int,
                    num_anc_bytes: 0,
                };
                let mut out_args = OutArgs::default();
                let err = unsafe {
                    (self.encode)(self.handle, &in_desc, &out_desc, &in_args, &mut out_args)
                };
                assert_eq!(err, AACENC_OK);
                out.truncate(out_args.num_out_bytes.max(0) as usize);
                out
            }
        }

        impl Drop for EldEncoder {
            fn drop(&mut self) {
                unsafe { (self.close)(&mut self.handle) };
            }
        }
    }

    #[test]
    fn fdk_aac_eld_roundtrip_via_0x58_sdu() {
        let Ok(lib) = FdkLib::load() else {
            return;
        };
        let mut enc = test_encoder::EldEncoder::new().expect("ELD encoder");
        let mut dec = lib.decoder(&ELD_ASC).expect("ELD decoder");

        let mut aus = Vec::new();
        let mut n = 0usize;
        while aus.len() < 12 {
            let pcm: Vec<i16> = (0..480)
                .map(|_| {
                    let t = n as f64 / SAMPLE_RATE as f64;
                    n += 1;
                    (8000.0 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as i16
                })
                .collect();
            let au = enc.encode(&pcm);
            if !au.is_empty() {
                aus.push(au);
            }
        }
        let sdu = build_sdu(
            &aus.iter()
                .enumerate()
                .map(|(i, a)| (i as u32, a.as_slice()))
                .collect::<Vec<_>>(),
        );
        assert!(is_audio_sdu(&sdu));
        let mut decoded = Vec::new();
        for au in access_units(&sdu) {
            let pcm = dec.decode(au).expect("decode AU");
            assert_eq!(pcm.len(), 480);
            decoded.extend_from_slice(pcm);
        }
        let peak = decoded.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 3000, "decoded tone too quiet: peak={peak}");
    }

    #[tokio::test]
    #[ignore = "requires live PipeWire and libfdk-aac"]
    async fn live_pipewire_end_to_end_tone() {
        let lib = FdkLib::load().expect("libfdk-aac");
        let mut enc = test_encoder::EldEncoder::new().expect("ELD encoder");
        let mut dec = lib.decoder(&ELD_ASC).expect("ELD decoder");

        let mut pipe = PipeSource::create(
            "airpods_mic_selftest",
            "AirPods Microphone Self-Test",
            SAMPLE_RATE,
        )
        .await
        .expect("create pipe source");
        assert!(!pipe.has_recorders().await.unwrap());

        let wav = runtime_dir().join("selftest.wav");
        let _ = std::fs::remove_file(&wav);
        let mut rec = Command::new("pw-record")
            .args([
                "--target",
                "airpods_mic_selftest",
                "--rate",
                "48000",
                "--channels",
                "1",
            ])
            .arg(&wav)
            .kill_on_drop(true)
            .spawn()
            .expect("pw-record");

        // Wait for pw-record to attach as a real recorder.
        let mut saw_recorder = false;
        for _ in 0..30 {
            if pipe.has_recorders().await.unwrap_or(false) {
                saw_recorder = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(saw_recorder, "pw-record never detected as recorder");

        // Stream ~2 seconds of 1 kHz AAC-ELD tone paced like AirPods (4 AUs / 30 ms).
        let mut n = 0usize;
        let mut tick = tokio::time::interval(Duration::from_millis(30));
        for _ in 0..70 {
            tick.tick().await;
            let mut aus = Vec::new();
            while aus.len() < 4 {
                let pcm: Vec<i16> = (0..480)
                    .map(|_| {
                        let t = n as f64 / SAMPLE_RATE as f64;
                        n += 1;
                        (8000.0 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as i16
                    })
                    .collect();
                let au = enc.encode(&pcm);
                if !au.is_empty() {
                    aus.push(au);
                }
            }
            let sdu = build_sdu(
                &aus.iter()
                    .enumerate()
                    .map(|(i, a)| (i as u32, a.as_slice()))
                    .collect::<Vec<_>>(),
            );
            for au in access_units(&sdu) {
                let pcm = dec.decode(au).expect("decode");
                pipe.write(pcm);
            }
        }

        // Stop pw-record cleanly so WAV header is flushed.
        let pid = rec.id().unwrap().to_string();
        let _ = Command::new("kill").args(["-INT", &pid]).status().await;
        let _ = rec.wait().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!pipe.has_recorders().await.unwrap());
        pipe.remove().await;

        let bytes = std::fs::read(&wav).expect("read wav");
        let _ = std::fs::remove_file(&wav);
        let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        let mut at = 12;
        let mut samples = Vec::new();
        while at + 8 <= bytes.len() {
            let id = &bytes[at..at + 4];
            let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            if id == b"data" {
                let end = (at + 8 + len).min(bytes.len());
                samples = bytes[at + 8..end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| i16::from_le_bytes(c))
                    .collect();
                break;
            }
            at += 8 + len;
        }
        let body = &samples[(rate as usize / 2).min(samples.len())..];
        let crossings = body.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        let secs = body.len() as f64 / rate.max(1) as f64;
        let hz = crossings as f64 / secs;
        let peak = body.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 2000, "recorded WAV silent: peak={peak}");
        assert!(
            (hz - 1000.0).abs() < 60.0,
            "unexpected tone frequency: {hz:.1} Hz (expected ~1000 Hz)"
        );
    }
}
