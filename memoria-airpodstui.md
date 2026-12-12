# Memoria del progetto airpods-tui

> Documento di memoria delle sessioni di lavoro su `airpods-tui` (Rust, ratatui + daemon AACP).
> Ultimo aggiornamento: 2026-12-12.
> Include la trascrizione della sessione interrotta (implementazione delle feature, 14:07–14:42)
> e il lavoro della sessione successiva (diagnosi connect/mic, deploy, test).
> Tutte le modifiche descritte sono **non committate** nel repo `/home/elfix/airpods-tui`.

---

## 1. Obiettivo

Sistemare `airpods-tui` su Linux perché:

1. Le AirPods risultano collegate in Bluetooth ma la connessione fatta dal TUI (`c` / Invio) era lenta o non partiva.
2. Il **microfono delle AirPods** doveva funzionare su Linux (uso in chiamata/registrazione).
3. In generale: "fixa tutto" senza rompere nulla del resto.

Richiesta originale (utente):

> "giuro che sono collegate bluototoh. In più c e invio sono lenti a connetersi con le airpods. e fixa tutto cinuluso microfono"

---

## 2. Vincoli di lavoro

- Nessuna nuova crate, nessuna modifica a `Cargo.toml` / `Cargo.lock`, PKGBUILD, service file o `.github`.
- Diff minimo, stile del repo: commenti "why" in inglese, edition 2024 (let-chains), mai tenere un lock `tokio` attraverso un `await`.
- Stringhe UI in inglese (il resto del TUI è in inglese).
- File da **non** toccare: `src/bluetooth/aacp.rs`, `handoff.rs`, `ble*.rs`, `devices/enums.rs`, `apple_models.rs`, `utils.rs`; integrazione waybar.
- Script di test del microfono `scripts/mic-test.sh` (aggiunto su richiesta esplicita);
  nessun altro file nuovo oltre a questo documento.
- Nessun commit/push senza richiesta esplicita.

---

## 3. Ambiente

| Voce | Valore |
|---|---|
| Repo | `/home/elfix/airpods-tui` |
| AirPods | `FC:A5:C8:B4:50:0D` ("AirPods di Elia") |
| Adattatore | Intel 3168, `8087:0aa7` |
| Kernel | `7.3.7-arch1-1` |
| PipeWire | `1.6.12` |
| WirePlumber | `0.5.19` |
| BlueZ | `5.88` |
| Card audio | `bluez_card.FC_A5_C8_B4_50_0D` |
| Source mic | `bluez_input.FC:A5:C8:B4:50:0D` |
| Sink | `bluez_output.FC_A5_C8_B4_50_0D.1` |
| Peer Apple collegato alle AirPods | `08:C7:29:00:C5:BE` (iPhone/Mac) |

Versioni binarie:

- `/usr/bin/airpods-tui` → **0.3.2** (pacchetto di sistema, non aggiornato)
- `/home/elfix/.local/bin/airpods-tui` → **0.3.3** (build locale, usata dal daemon)
- `target/release/airpods-tui` → **0.3.3**

---

## 4. Modifiche al codice (non committate)

`git diff --stat`: **11 file, +1580 / −115**.
(Al termine della sessione di implementazione era +1250 / −97; i fix di connect e daemon della
sessione successiva hanno portato il totale a +1527 / −115, e lo smute della source del
follow-up a +1580 / −115.)

```
 README.md                 |  72 ++++++-
 src/bluetooth/managers.rs |  19 +-
 src/config.rs             |  17 ++
 src/devices/airpods.rs    |  11 +-
 src/ipc.rs                |  89 +++++++++
 src/main.rs               | 149 ++++++++++++--
 src/media_controller.rs   | 496 +++++++++++++++++++++++++++++++++++++++++++++-
 src/pulse_sinks.rs        | 286 +++++++++++++++++++++++---
 src/tui/app.rs            | 152 +++++++++++++-
 src/tui/events.rs         | 262 ++++++++++++++++++++++--
 src/tui/ui.rs             |  89 ++++++---
```

`scripts/mic-test.sh` è untracked e quindi non compare nel diff.

### 4.1 `src/media_controller.rs` — cuore della feature microfono

- Aggiunto `set_microphone_mode(on: bool)`: accende/spegne la modalità HFP.
- Aggiunto `activate_hfp_profile()`: sceglie e attiva il profilo headset migliore.
- Aggiunto `emit_microphone_mode(active: bool)`: notifica lo stato al TUI/IPC.
- Nuova funzione `choose_hfp_profile(...)` con priorità: `headset-head-unit` (mSBC, prio 6) prima di `headset-head-unit-cvsd` (prio 5); rispetta l'eventuale `hfp_profile` configurato.
- Nuove query/azioni libpulse: `pa_get_source_name_by_mac`, `pa_set_default_source`, `pa_move_all_source_outputs`, `pa_get_default_source`, `pa_choose_hfp_profile` e le rispettive varianti asincrone `audio_cmd_*`.
- Quando il mic è attivo, il daemon **riasserisce HFP** invece di A2DP se:
  - le buds tornano nelle orecchie,
  - parte una riproduzione,
  - viene riconquistata la ownership audio.
- Allo spegnimento del mic: ripristina il profilo A2DP (AAC) e il default source precedente.
- Test aggiunti: priorità mSBC su CVSD, nessun re-switch se HFP già attivo, rispetto di `hfp_profile`, assenza di profili headset.

### 4.2 `src/pulse_sinks.rs` — supporto source

- Nuovo tipo `Source` (`index`, `name`, `device_string`, `bluez_path`) con `is_for_mac()`.
- Estratta la logica comune `is_for_mac(device_string, bluez_path, mac)` usata da sink e source.
- Nuovo `SourceQuery` (libpulse C API raw, come `SinkQuery`) e wrapper `Sources` con reconnect automatico (2 tentativi) e `by_mac()`.
- `KeepAlive` esteso:
  - `start()` → handoff, cap 90 s, stream `handoff-keepalive`.
  - `start_unbounded()` → modalità mic, nessun cap, stream `mic-keepalive`.
  - Serve perché le AirPods mandano dati microfono solo se ricevono audio; senza stream lo SCO cade.
- Regola mantenuta: `state` non viene mai letto (transmute enum non affidabile su PipeWire).

### 4.3 `src/config.rs`

- Nuovo campo opzionale `hfp_profile: Option<String>` (default `None` = miglior profilo headset disponibile, mSBC su AirPods).
- Test: default `None`, parsing di `hfp_profile = "headset-head-unit-cvsd"`.

### 4.4 `src/bluetooth/managers.rs` + `src/devices/airpods.rs`

- `DeviceManagers` ora conserva anche `media: Option<Arc<Mutex<MediaController>>>` (`set_media` / `get_media`).
- `AirPodsDevice` espone `media_controller` (prima veniva droppato): il dispatcher comandi del daemon deve poter cambiare routing audio.
- Nessun lock tenuto attraverso `await`.

### 4.5 `src/ipc.rs`

- Guardia contro **daemon duplicati**: se il socket è già di un daemon vivo, il nuovo processo esce con:
  `another airpods-tui daemon is already running` (exit code 1).
- Snapshot IPC con `mic_active` per device:
  - mantiene l'ultimo stato mic per device,
  - lo azzera su disconnect e su reconnect.
- Test aggiunti per entrambi i comportamenti.

### 4.6 `src/main.rs`

- Dopo `ConnectDevice`:
  - avvia subito `spawn_airpods_init` **anche se BlueZ considera già connesso** il device (prima si aspettava un evento di connessione che non arrivava);
  - primo retry dopo **0,5 s** (prima 1 s), backoff `250 ms << attempt` con cap 30 s;
  - timeout di 20 s sulla `device.connect()`.
- Il daemon tiene un handle sul task IPC e termina se l'IPC muore (niente processo zombie senza socket).
- `c`/Invio non sono più "lenti": link Bluetooth in ~1,7 s, card in ~3 s, handshake AACP ok, nessun `sent nothing` nei log.

### 4.7 `src/tui/app.rs` + `src/tui/ui.rs`

- Nuovo stato `connecting: Option<(String, Instant)>` con `is_connecting()` e timeout 20 s.
- Pannello "nearby": mostra `Connecting…` mentre la richiesta è in volo.
- `mic_active` per device nello stato app; nessun aggiornamento ottimistico (si aspetta l'evento reale).
- Test app aggiornati per connecting e mic.

### 4.8 `src/tui/events.rs`

- `c`:
  - su device **nearby** → `app.connect_selected()`;
  - su device **connesso** → toggle Conversation Awareness (comportamento storico).
- `Invio`: connette un device nearby; con sessione attiva attiva la riga selezionata.
- `m`: toggle microfono HFP via `app.send_microphone_mode(mac, on)`.
- Riga **Off** in Noise Control sempre disegnata sui modelli ANC (tasto `4`):
  - se `allow_off_mode` è falso, prima invia `AllowOffOption = 0x01`, poi imposta Off.
- Riga Settings `Microphone { value }`: Spazio/Destra fanno toggle come `m`.
- Test aggiunti: `c` connette invece di togglare Awareness, tasto `4` abilita Off e poi seleziona Off, `m` on/off, riga Microphone con Spazio e Freccia destra.

### 4.9 `README.md`

Documentati:

- toggle microfono HFP (`m`), qualità HFP durante l'uso, keep-alive, riasserzione HFP;
- connessione dal TUI (`c`/Invio, `Connecting…`, avvio sessione anche se BlueZ già connesso);
- `hfp_profile` nella configurazione;
- tabella tasti aggiornata (`1`–`4`, `m`, nuovo significato di `c`);
- sezione **Microphone (HFP)** con troubleshooting:
  - profilo atteso in `pactl list cards`;
  - errore `spa.bluez5: Failure in Bluetooth audio transport` + `acquire failed: Invalid argument (-22)` = trasporto eSCO rifiutato sotto il TUI (bluez#2562 su molti controller; sull'Intel 3168 comando enhanced rifiutato, fix in §5.6);
  - workaround mSBC/CVSD, limite Intel 3168, suggerimento kernel/PipeWire aggiornato o dongle USB;
  - spegnere il Bluetooth su iPhone/Mac durante i test;
  - restart del daemon dopo upgrade.

---

## 5. Cronologia delle sessioni

### 5.1 Sessione interrotta — implementazione (trascrizione 14:07–14:42)

Questa è la sessione in cui sono state scritte le feature; il transcript si interrompe
mentre si stava provando il tutto sul sistema reale.

#### Punto di partenza

- Il workspace iniziale (`/home`) conteneva solo la home dell'utente, **nessun sorgente** di
  `airpods-tui`: c'erano solo gli artefatti installati (`elfix/.config/systemd/user/default.target.wants/airpods-tui.service`
  e `elfix/.local/share/airpods-tui/devices.json`).
- Primo tentativo di clone in `/home/airpods-tui` fallito con `Permission denied` (directory di root).
- Clone upstream riuscito in `/home/elfix/airpods-tui`:
  `git clone https://github.com/annoyedmilk/airpods-tui.git`.
- HEAD del clone: `8af4eb2 Update airpods-tui-bin packaging for 0.3.3`; il tag `v0.3.3` punta a
  `25b73ab Release 0.3.3: proximity fallback, case lid, one AirPod, autoconnect`.
- Letti `Cargo.toml`, `app.rs`, `events.rs`, `ui.rs`, `ipc.rs`, `main.rs`, `media_controller.rs`,
  `pulse_sinks.rs`, `config.rs`, README e i moduli bluetooth/devices.

#### Piano di lavoro (todos seguiti nell'ordine)

1. Stato mic, comandi e riga Settings in `src/tui/app.rs`.
2. Tasto `m`, gestione riga HFP, Off sempre presente in `src/tui/events.rs`.
3. Lista Noise Control sempre con Off, riga mic, footer in `src/tui/ui.rs`.
4. Snapshot IPC per `MicrophoneMode` in `src/ipc.rs`.
5. Esporre il media controller da `managers.rs`, `airpods.rs`, `main.rs`.
6. Implementare attivazione HFP, gate, keepalive e comandi PA source in `media_controller.rs`.
7. Query `Source` e keepalive illimitato in `pulse_sinks.rs`.
8. `hfp_profile` in `src/config.rs`.
9. Aggiornare il README.
10. `cargo test` + `cargo clippy`, correggere i fallimenti.

#### Implementazione, file per file

- **`src/tui/app.rs`**
  - `DeviceCommand::SetMicrophoneMode(bool)`.
  - `AppEvent::MicrophoneMode { mac, active }`.
  - `AirPodsDeviceState.mic_active` (distinto da `mic_mode`, che è l'impostazione Apple 0x01).
  - `SettingsItem::Microphone { label, value }`, riga "Microphone (HFP)" subito dopo `MicMode`.
  - `send_microphone_mode()`.
  - `noise_control_rows()` ora usa `noise_mode_list(has_adaptive)`; test aggiornato a 4 righe sempre.
- **`src/tui/events.rs`**
  - `m` → `toggle_microphone()` (solo device con sessione, nessun update ottimistico).
  - Spazio/Freccia destra/sinistra sulla riga "Microphone (HFP)".
  - Off: se `allow_off_mode` è falso invia prima `AllowOffOption = [0x01]`, poi
    `ListeningMode = [0x01]`; un solo canale sequenziale, quindi l'ordine è garantito.
  - Test: `m` on/off, `m` senza sessione, toggle riga con Spazio e Freccia, `4` abilita Off,
    cursore Noise Control sempre valido.
- **`src/tui/ui.rs`**
  - `noise_mode_list(has_adaptive)` termina sempre con Off.
  - Riga mic renderizzata con `toggle_row`.
  - Footer: `m mic`, range dinamico `1-N noise`, marcatore ACCENT `MIC (HFP)` quando attivo.
  - `name_line` non toccato.
- **`src/ipc.rs`**
  - Lo snapshot tiene l'ultimo `MicrophoneMode` per MAC e lo elimina su disconnect e reconnect
    (una nuova sessione parte con mic off).
  - Test dedicati.
- **`src/bluetooth/managers.rs`** — `DeviceManagers` con `media` e `set_media`/`get_media`.
- **`src/devices/airpods.rs`** — `media_controller` non viene più droppato ma esposto.
- **`src/main.rs`** — il dispatcher clona `aacp` e `media` sotto una sola read lock breve;
  `SetMicrophoneMode` va al media controller, non ad AACP.
- **`src/media_controller.rs`**
  - `choose_hfp_profile`: profili `headset-head-unit*`/`handsfree-head-unit*` disponibili, vince
    la priorità più alta (mSBC 6 > CVSD 5); `hfp_profile` configurato ha la precedenza.
  - `active_or_switch` condiviso con la scelta A2DP.
  - Nuovi `AudioCommand`: `GetSourceNameByMac`, `SetDefaultSource`, `MoveAllSourceOutputs`,
    `GetDefaultSource`, `ChooseHfpProfile`, più gli helper `audio_cmd_*`.
  - `pa_set_card_profile` ora riporta l'esito reale via callback (prima tornava sempre `true`).
  - `activate_hfp_profile`: card → source (`bluez_input`) → sink → keepalive illimitato;
    polling con attese di 750 ms per far comparire card/source/sink.
  - `set_microphone_mode`: salva e ripristina il default source; idempotente; niente lock
    attraverso `await`.
  - `activate_a2dp_profile` ha un gate: se `mic_active`, riasserisce HFP invece di A2DP
    (ear detection, play, reclaim audio non spengono il mic).
  - `deactivate_a2dp_profile` ferma il keepalive quando la card esce dal profilo HFP.
- **`src/pulse_sinks.rs`**
  - `Source`, `SourceQuery`, `Sources` (reconnect come `Sinks`), lettura raw dei campi e mai di
    `state`.
  - `KeepAlive::start_with(cap, thread_name)`; `start()` = handoff 90 s, `start_unbounded()` =
    `mic-keepalive` senza cap.
  - `Sources::by_name` rimosso perché nessuno lo chiamava (warning dead code); `Source.index`
    tenuto e usato nel log di debug.
- **`src/config.rs`** — `hfp_profile: Option<String>` + due test.
- **`README.md`** — bullet microfono, Off sempre in lista, tasti `m` e `1/2/3/4`, esempio
  `hfp_profile`, sezione "Microphone (HFP)" con tradeoff e troubleshooting.

#### Verifiche al termine della scrittura

- `cargo check --all-targets` ok (tolto il warning su `Source::index`).
- `cargo fmt` applicato; solo gli 11 file previsti modificati.
- `cargo test` → **229 passed / 0 failed** (il conteggio è salito a 231 nella sessione successiva).
- `cargo clippy --all-targets` → **0 warning**.
- `cargo build --release` → ok (1m 44s).
- `git diff --stat` a quel punto: **11 file, +1250 / −97**.

#### Test sul sistema reale e interruzione

- `pactl` mostrava già la card `bluez_card.FC_A5_C8_B4_50_0D` con profili A2DP (`a2dp-sink`
  AAC prio 133, `a2dp-sink-sbc_xq` prio 131, `a2dp-sink-sbc` prio 132).
- Binario di sistema ancora **0.3.2**; build locale in `target/release` **0.3.3**. Il toggle mic
  vive nel daemon: TUI nuova + daemon vecchio = comando ignorato.
- Il service `airpods-tui` era stato fermato dall'utente; nello stesso terminale era poi partita
  la TUI **in-process** (PID `161985`, `/dev/pts/4`, alt-screen + raw mode, `-icanon -echo`),
  **senza socket IPC** (`/run/user/1000/airpods-tui.sock` assente). In questa modalità il toggle
  `m` funziona lo stesso (il dispatcher `bluetooth_main` gestisce `SetMicrophoneMode`), ma non
  ci sono i log del daemon.
- Chiarito il modello dei due processi: `airpods-tui --daemon` = servizio/log; `airpods-tui`
  senza flag = TUI, che se trova il socket diventa client IPC, altrimenti parte in-process.
- Istruzioni lasciate per il test pulito: `q` sulla TUI in-process; terminale 1
  `target/release/airpods-tui --daemon -d`; terminale 2 `target/release/airpods-tui`; poi
  `4` → Off, `m` → HFP, verifica `pactl list cards`, registrazione con `pw-record`.
- La sessione si interrompe qui, alle 14:42, prima che il test col daemon nuovo venisse completato.

### 5.2 Sessione successiva — diagnosi, connect e deploy (sera del 2026-12-10)

- Riprodotto il problema sul sistema reale: comandi `pactl` fallivano con `No such entity`
  perché la card audio BlueZ non era presente, pur risultando `Connected: yes` in `bluetoothctl`.
- Scoperto un secondo host Apple collegato alle AirPods (`Peer device connected to AirPods`,
  `Audio ownership moved to peer device`), che può tenere il link HFP.
- Aggiunta la guardia anti-daemon-duplicato in `ipc.rs` (verificata dal vivo).
- Corretto l'avvio sessione dopo `ConnectDevice` in `main.rs` (init immediata + retry 0,5 s).
- Aggiunto stato `Connecting…` con timeout 20 s in `app.rs`/`ui.rs`.
- Test live connect riuscito: link 1,7 s, card ~3 s, handshake AACP ok.
- Deploy della 0.3.3 e riavvio daemon.
- Test microfono estesi e falliti (vedi §7).
- Pulizia sistema: card riportata su `a2dp-sink`, AirPods connesse, rimossi `WIREPLUMBER_DEBUG`,
  patch/plugin temporanei e file in `/tmp`; `git diff --check` pulito.
- README aggiornato con troubleshooting.

### 5.3 Follow-up — rilettura memoria, smute source, verifica (notte del 2026-12-10)

- Riletto questo documento e verificato il working tree: 11 file, 231 test, clippy pulito.
- Trovata e chiusa la vecchia TUI in-process (PID 1861, avviata alle 15:37) che conviveva
  col daemon: due processi con AACP verso le stesse AirPods. Il daemon resta l'unico owner.
- Riprodotto l'errore del mic **fuori dal TUI**: `pactl set-card-profile ... headset-head-unit`
  + `pw-record` → stesso `spa.bluez5: Failure in Bluetooth audio transport` e
  `acquire failed: Invalid argument (-22)`.
- Verificato con lo snapshot IPC che le AirPods erano **in ear** (`EarDetection 0/0`) e con
  `ConnectedDevices` che nessun altro host Apple era collegato: il test era valido.
- Ricompilato il plugin PipeWire 1.6.12 con la patch `AT+BCS` (`pipewire-hfp-atbcc-fix`,
  per-utente, `SPA_PLUGIN_DIR`): il plugin risultava caricato da
  `~/.local/lib/spa-0.2-patched`. Il log debug mostra **un solo** `sco_do_connect` e nessun
  `AT+BCC`, quindi la patch non copre questo percorso: `sco_ready` riceve subito `EINVAL`.
  Anche reset dell'adattatore (`bluetoothctl power off/on`) e CVSD non cambiano l'esito.
  Plugin e drop-in rimossi, tornati al plugin stock.
- Aggiunto lo **smute della source** in `activate_hfp_profile`
  (`pa_set_source_mute_by_name` + `AudioCommand::SetSourceMute`): WirePlumber lasciava
  `bluez_input` in `Mute: yes`, e una source muta registra zeri anche quando il trasporto
  funziona. Verificato via IPC: `SetMicrophoneMode true` → card `headset-head-unit`,
  source `Mute: no`; `false` → card `a2dp-sink`.
- Conclusione invariata: l'audio del microfono resta bloccato dal controller/kernel
  (bluez#2562 e serie kernel collegata); servono kernel con la serie upstream o un dongle
  USB. Il TUI non può aggirarlo. Superato in §5.6: sul 3168 la causa era il comando enhanced
  rifiutato, risolto con il quirk nel `btusb`.

### 5.4 Script di test del microfono (2026-12-11)

Aggiunto `scripts/mic-test.sh` (untracked, 406 righe) per automatizzare le due strade rimaste:

- **Fase 1 — altro host Apple.** Elenca i dispositivi Bluetooth collegati al PC e segnala quelli
  Apple (vendor `004C` o nome iPhone/iPad/MacBook/Watch), chiede di spegnere il Bluetooth
  sull'iPhone/Mac e ricontrolla dopo l'invito. Poi passa la card a `headset-head-unit`,
  imposta e smuta la source, registra da `bluez_input` con `pw-record` e riporta
  length/max/RMS con `sox`. Verdetto: `0` audio catturato, `2` solo silenzio, `3` non testato,
  `4` annullato.
- **Fase 2 — ambiente.** Gira **sempre**, anche senza AirPods: distro, kernel in esecuzione e
  installati (avvisa se uno è installato ma non avviato), BlueZ, PipeWire, WirePlumber,
  `bluetooth.disable_esco`, pacchetti e upgrade pendenti, drop-in CVSD e proprietà del plugin
  SPA. Non installa e non aggiorna nulla.
- Ripristina profilo card, default source e mute in uscita; `-k` lascia HFP, `-w` tiene il WAV,
  `-o` sposta il report (default `/tmp/airpods-mic-report-<ts>.txt`), `-s N` cambia la durata.

Verifiche fatte:

- **Run completo il 2026-12-11 alle 18:09** con AirPods connesse (`-y -s 6`): preflight ok,
  source smutata, `pw-record` è rimasto attivo 6 s ma ha scritto solo **0,0196 s** di audio,
  `max=0 rms=0`; journal `Failure in Bluetooth audio transport .../fd55`; exit `2`; card
  ripristinata su `a2dp-sink` e source rimessa come prima. Firma identica a bluez#2562.
  Con `-y` il prompt è saltato, quindi lo stato del Bluetooth dell'iPhone non è stato
  verificato: per la prova definitiva rilanciare lo script senza `-y`.
- **Run completo il 2026-12-11 alle 18:20** con `disable_esco=1` (SCO legacy forzato) e
  `-y -s 5`: preflight ok, source smutata, `pw-record` resta attivo 5 s ma scrive solo
  **0,0196 s**, `max=0 rms=0`, journal `Failure in Bluetooth audio transport .../fd55`,
  exit `2`. Neanche lo SCO legacy aggira il rifiuto: il problema è nel controller/kernel,
  non nella policy SCO. `disable_esco` riportato a `0` subito dopo.
- `bash -n` ok; esecuzione senza AirPods → fase 1 saltata, fase 2 completa, exit `3`, report
  scritto. La cattura non è stata eseguita perché le AirPods erano nella custodia
  (`br-connection-page-timeout`).
- Parsing `sox stat` validato su WAV sintetici: tono → `rms=0.353553` (ok), silenzio →
  `rms=0.000000` (fallimento).
- Corretti in corsa: `PRETTY_NAME` con virgoletta finale, versioni `pipewire`/`wireplumber`
  lette dalla riga `Compiled with lib*`, `usage` che si ferma alla prima riga vuota,
  variabile morta rimossa, lettura di `disable_esco`.

### 5.5 Ricerca online: causa reale e fix upstream (2026-12-11)

La causa non è il firmware Intel. Quando PipeWire libera e ricrea il transport durante il setup
SCO, parte una **seconda** `Enhanced Setup Synchronous Connection`; il controller rifiuta la
seconda (`0x12` / `0x0a`) e il kernel, in `hci_setup_sync_conn_status()`, elimina il **primo**
link eSCO già funzionante. La socket legge `EINVAL` (-22), `sco_ready()` rinuncia e restano
0,0196 s di zeri. Vale per CVSD e mSBC e su adattatori diversi dal 3168 (bluez#2562).

Fix upstream:

- **Kernel** — serie `[PATCH v3 0/6] Bluetooth: Fix SCO setup failures after an abandoned setup`
  (ottobre 2026): non fallire un link già connesso, non mandare un secondo setup, disconnettere
  i link orfani. **Non è nel 7.3.7-arch1-1**; anche `linux-lts` 6.18.67 non risulta averla.
- **PipeWire** — commit `710136cc` "bluez5: backend-native: reject AT+BCC while SCO setup is in
  progress" (merge 19/11/2026): **non è nel tag 1.6.12**, verificato sia sul sorgente sia sul
  plugin installato. Arriverà nella prossima release.

Test fatti l'11/12:

- Plugin `libspa-bluez5.so` 1.6.12 + `710136cc`, compilato in `/tmp/pwfix` e caricato
  user-local con drop-in `SPA_PLUGIN_DIR` (confermato in `/proc/<wireplumber>/maps`): CVSD e
  mSBC danno lo stesso `0,0196 s`, `max=0 rms=0`, `EINVAL`. Non basta perché qui il doppio
  setup non nasce da `AT+BCC` (non compare nel log debug).
- Autoswitch off + ingresso HFP manuale con 4 s di attesa: stesso esito.
- mSBC attivo (drop-in CVSD rimosso) con profilo HFP già stabile prima della cattura: stesso esito.

Plugin patchato, drop-in e `~/.local/lib/spa-0.2-patched` rimossi: è tornato il plugin stock,
il drop-in CVSD è al suo posto, card su `a2dp-sink`, daemon utente attivo.

**Alternativa che bypassa SCO.** Le AirPods possono mandare il microfono in AAC-ELD sul canale
Apple AACP mentre l'A2DP resta stereo. Implementazioni: LibrePods (PR #655 merged, GPL),
`airpods-helper` (MIT, sorgente "AirPods Microphone", richiede `libfdk-aac`), EarPort (GPL,
GNOME, "HD Microphone" con FFmpeg). Usano la sessione AACP in esclusiva, quindi confliggono con
airpods-tui; AirPods 4 non sono state validate (test su Pro 2/3). Da valutare come integrazione
futura, non come fix immediato.

### 5.6 Fix reale del microfono: comando eSCO legacy per Intel 3168 (2026-12-12)

Primo tentativo: la serie kernel v3 ("Fix SCO setup failures after an abandoned setup",
bluez#2562), che su Intel BE200 dava 14/14 catture OK. Compilato `bluetooth.ko` da
`linux-7.3.7` vanilla con `.config` del kernel in esecuzione, installato in
`/lib/modules/7.3.7-arch1-1/updates/` (srcversion `2C296636F60DD65CB3F809B`) e caricato.
**Il microfono restava muto**, e la traccia HCI mostrava un solo `Enhanced Setup Synchronous
Connection` (0x043d), senza il doppio setup della #2562: su questo controller il patchset non
c'entra.

Diagnosi con una sonda HCI raw (`/home/elfix/airpods-mic-kernel-fix/esco-probe.c`):

- `Enhanced Setup Synchronous Connection` (0x043d) → **sempre `0x12` Invalid HCI Command
  Parameters**, con ogni packet type (`0x0380`, `0x0040`, `0x0008`, `0x03c0`, `0x0004`,
  `0x0001`).
- `Add SCO Connection` (0x0405) → `0x12` per HV3/HV1/tutti.
- `Setup Synchronous Connection` legacy (0x0428) con i parametri CVSD che usa già il kernel
  (`pkt 0x0380`, max latency 10, retransmission 0x01, voice 0x0060) → comando `0x00` e
  `Synchronous Connection Complete status 0x00` con handle 257.

Quindi il firmware del 3168 pubblicizza il comando enhanced ma non lo implementa; il legacy con
gli stessi parametri funziona. Fix: `HCI_QUIRK_BROKEN_ENHANCED_SETUP_SYNC_CONN` applicato
**solo** a `8087:0aa7` nel driver `btusb`, così il kernel usa 0x0428.

- Patch: `patches/btusb-3168-legacy-sco.patch`, compilata per `7.3.7-arch1-1`.
- Primo `modprobe` fallito con `Exec format error`: il `.config` di build aveva
  `CONFIG_DEBUG_INFO_BTF_MODULES` disattivato, quindi `struct module` era 24 byte più corto del
  kernel in esecuzione e la relocazione di `cleanup_module` finiva a `0x4e0` invece di `0x4f8`.
  Riallineata la configurazione e ricompilato.
- Installato in `/lib/modules/7.3.7-arch1-1/updates/btusb.ko.zst`; il vecchio override
  `bluetooth.ko` (v3) è stato rimosso perché inutile.
- Verifica: `scripts/mic-test.sh -y -s 5` → **`max=0.448181 rms=0.046018`**, e nella traccia
  `Setup Synchronous Connection (0x01|0x0028)` con `Status: Success (0x00)` e
  `Synchronous Connect Complete Status: Success (0x00)`, handle 257.
- Rollback: `sudo /home/elfix/airpods-mic-kernel-fix/rollback.sh` + riavvio.

---

## 6. Deploy (fuori repo)

Il pacchetto di sistema è fermo alla 0.3.2, quindi si usa un override systemd **utente**:

`~/.config/systemd/user/airpods-tui.service.d/override.conf`

```ini
# Run the locally built 0.3.3 daemon until the packaged binary is updated.
[Service]
ExecStart=
ExecStart=/home/elfix/.local/bin/airpods-tui --daemon
```

Stato verificato:

- `systemctl --user is-active airpods-tui.service` → `active`
- PID `92296`, avviato `2026-12-10 20:03:00 CET`
- `~/.local/bin` è nel `PATH` e risolve la 0.3.3
- AirPods connesse (`Connected: yes`, `BREDR.Connected: yes`)
- card `bluez_card.FC_A5_C8_B4_50_0D` presente

Workaround utente WirePlumber ripristinato:
`~/.config/wireplumber/wireplumber.conf.d/52-bluez-hfp-no-msbc.conf`.
Con mSBC disabilitato esiste solo `headset-head-unit` (CVSD); con mSBC attivo esistono
`headset-head-unit` (MSBC, prio 6) e `headset-head-unit-cvsd` (prio 5).

---

## 7. Microfono: diagnosi e blocco

### Sintomo

- Il TUI passa correttamente la card al profilo headset e imposta il source.
- All'avvio della cattura:

```
spa.bluez5: Failure in Bluetooth audio transport
acquire failed: Invalid argument (-22)
```

- Il nodo `bluez_input` passa `running -> error` ~20 ms dopo l'inizio della cattura.
- `pw-record` / `sox` producono RMS 0.

### Cosa è stato provato (tutto fallito)

- mSBC attivo e disabilitato (CVSD).
- Solo HSP (`headset-head-unit` senza mSBC).
- ACL Bluetooth fresco (reconnect prima del test).
- Patch PipeWire `AT+BCC` compilata per-utente e caricata.
- Plugin PipeWire 1.6.12 con la patch `AT+BCS` ricompilato e caricato: nel log debug un solo
  `sco_do_connect` e nessun `AT+BCC`, poi `acquire failed: EINVAL`; plugin e drop-in rimossi.
- Plugin 1.6.12 + commit upstream `710136cc` (rifiuta `AT+BCC` durante il setup), sia CVSD
  sia mSBC: stesso silenzio.
- WirePlumber autoswitch off, ingresso HFP manuale e 4 s di attesa prima della cattura.
- mSBC attivo con profilo HFP già stabile prima della cattura.
- Riconnessione delle AirPods (a volte regge una sola cattura).
- Verifica che non ci fosse un secondo daemon o lock sul socket.

### Conclusione

Il rifiuto avviene **sotto** il TUI. Su questo Intel 3168 non è però la #2562: il firmware
pubblicizza `Enhanced Setup Synchronous Connection` (0x043d) ma lo rifiuta sempre con `0x12`,
mentre il comando legacy 0x0428 con gli stessi parametri CVSD viene accettato e alza il link.
Il TUI non può aggirarlo via software; il fix è nel driver `btusb` (§5.6) e ora il microfono
funziona (`rms=0.046`, traccia HCI con 0x0428 e `Status: Success`).

### Stato del fix

Risolto con il `btusb.ko` patchato in `/home/elfix/airpods-mic-kernel-fix/` (quirk solo per
`8087:0aa7`, comando legacy 0x0428). Note operative:

1. Dopo un aggiornamento del kernel i moduli in `updates/` non vengono più usati: va ricompilato
   `btusb.ko` per la nuova versione (con `.config` del kernel, `CONFIG_DEBUG_INFO_BTF_MODULES`
   compreso).
2. Resta attivo il drop-in CVSD-only: il percorso legacy non supporta mSBC/transparent, quindi
   il microfono va in banda stretta 8 kHz.
3. Restano possibili in futuro la serie eSCO v3 upstream o un **dongle USB** con controller che
   gestisce eSCO, ma non servono più su questa macchina.
4. Alternativa AACP (AAC-ELD) di §5.5: non necessaria, resta sperimentale.

---

## 8. Verifiche eseguite

| Verifica | Esito |
|---|---|
| `cargo test` | **231 passed**, 0 failed (229 al termine della sessione di implementazione) |
| `cargo clippy --all-targets` | **0 warning** |
| `cargo build --release` | ok |
| `git diff --check` | pulito |
| Daemon duplicato | rifiutato con messaggio ed exit 1 (test dal vivo) |
| Connect dal TUI | link 1,7 s, card ~3 s, handshake AACP ok |
| Toggle mic via IPC (0.3.3) | ON/OFF ok, card HFP ↔ A2DP, source smutata |
| Microfono (audio) | **ok** con `btusb.ko` patchato: `max=0.448181 rms=0.046018`, traccia HCI `0x0428` + `Status: Success` |
| `bluetooth.ko` v3 (bluez#2562) | **fallito**: modulo caricato, mic ancora muto; traccia con un solo `0x043d` (la #2562 non è la causa qui) |
| Sonda `esco-probe.c` | enhanced `0x043d` → `0x12` con ogni packet type; legacy `0x0428` → `0x00` e link up; `0x0405` → `0x12` |
| `btusb.ko` 3168, primo build | **fallito** al `modprobe`: `Exec format error` per `CONFIG_DEBUG_INFO_BTF_MODULES` mancante (`struct module` −24 byte) |
| Ispezione visiva del TUI | **non eseguita** (nessun terminale interattivo) |
| Script `scripts/mic-test.sh` | run completo ok; prima del fix solo silenzio (`max=0 rms=0`, 0,0196 s), exit `2` |
| `disable_esco=1` + script | **fallito**: SCO legacy, stesso silenzio (`max=0 rms=0`), exit `2` |
| Autoswitch off + HFP manuale | **fallito**: stesso silenzio anche con 4 s di attesa |
| PipeWire 1.6.12 + `710136cc` | **fallito**: plugin patchato caricato, CVSD e mSBC, stesso `EINVAL` |

Nota: all'inizio della sessione una vecchia TUI (PID 1861) era rimasta aperta con IPC morto;
va chiusa e riaperta per vedere la 0.3.3.

---

## 9. Stato attuale

- Codice: 0.4.0 funzionante per connect, noise control Off e toggle mic; **mic HFP funzionante**
  con il `btusb.ko` patchato per Intel 3168 (`Setup Synchronous Connection` legacy 0x0428).
- Repo: 13 file modificati nel commit HFP, fork pubblico
  `Elfix1700/airpods-tui`, release `v0.4.0` con binario x86_64 e `btusb.ko` per
  `7.3.7-arch1-1`.
- Sistema: daemon utente attivo sulla 0.3.3, AirPods connesse, card su `a2dp-sink`;
  `btusb` caricato da `/lib/modules/7.3.7-arch1-1/updates/btusb.ko.zst`
  (srcversion `E647DB455C1DE8F91C3418E`).
- Plugin PipeWire patchati (AT+BCS e `710136cc`) provati e rimossi: è attivo il plugin stock.
- Documento presente: `memoria-airpodstui.md` (questo file).
- Nuovo `scripts/mic-test.sh`: run completo eseguito, esito exit `0`
  (`rms=0.046018`).

### Prossimi passi

1. Dopo ogni aggiornamento del kernel ricompilare `btusb.ko` per la nuova versione, altrimenti
   il fix non è attivo (i moduli in `updates/` sono legati al vermagic).
2. Valutare il commit delle modifiche nello stile del repo (prima `git diff` e `git log`).
3. Se in futuro il firmware/BlueZ gestirà correttamente l'enhanced setup, il quirk si potrà
   togliere e riabilitare mSBC.

---

## 10. Comandi utili

```bash
# build e test
cd /home/elfix/airpods-tui
cargo test
cargo clippy --all-targets
cargo build --release

# deploy locale
install -m755 target/release/airpods-tui ~/.local/bin/airpods-tui
systemctl --user restart airpods-tui

# stato
systemctl --user status airpods-tui
bluetoothctl info FC:A5:C8:B4:50:0D
pactl list cards short | grep bluez
pactl list sources short | grep bluez

# microfono su Intel 3168: fix kernel (se non gia' installato)
sudo /home/elfix/airpods-mic-kernel-fix/install.sh --reload
modinfo -n btusb      # deve puntare a .../updates/btusb.ko.zst

# test completo: altro host + cattura + ambiente
./scripts/mic-test.sh           # interattivo, chiede di spegnere il Bluetooth dell'iPhone
./scripts/mic-test.sh -y -s 5   # senza prompt, take da 5 s

# test microfono a mano
pactl set-card-profile bluez_card.FC_A5_C8_B4_50_0D headset-head-unit
pactl set-default-source bluez_input.FC:A5:C8:B4:50:0D
pactl set-source-mute bluez_input.FC:A5:C8:B4:50:0D 0
pw-record --target bluez_input.FC:A5:C8:B4:50:0D /tmp/mic.wav   # poi analizzare RMS

# log
journalctl --user -u wireplumber -f
journalctl --user -u airpods-tui -f
```
