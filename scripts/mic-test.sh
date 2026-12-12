#!/usr/bin/env bash
# mic-test.sh -- AirPods microphone check for airpods-tui.
#
# Phase 1  Isolate the other Apple host (iPhone/Mac): list every Bluetooth device
#          connected to this PC, ask you to switch their Bluetooth off, re-check,
#          then switch the card to HFP and record from the AirPods source for a
#          few seconds. A silent take means the link came up but no audio arrived.
# Phase 2  Report the pieces that decide whether the eSCO fix can be present:
#          running/installed kernels, BlueZ, PipeWire, WirePlumber, pending
#          upgrades and the CVSD-only WirePlumber drop-in. It runs even when the
#          AirPods are not connected.
#
# The script never installs or upgrades anything; phase 2 only reports.
#
# Usage:
#   ./scripts/mic-test.sh           # 8 s take, prompts for the iPhone/Mac step
#   ./scripts/mic-test.sh -s 5      # shorter take
#   ./scripts/mic-test.sh -y        # no prompts (other host already off)
#   ./scripts/mic-test.sh -k        # leave the card on HFP afterwards
#   ./scripts/mic-test.sh -w        # keep the recording
#   ./scripts/mic-test.sh -o FILE   # write the report to FILE
#   MAC=AA:BB:... ./scripts/mic-test.sh
#
# Exit codes: 0 microphone captured audio, 2 only silence / no data,
# 3 prerequisites missing or capture untested, 4 aborted by the user.

set -uo pipefail

usage() {
    sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'
    exit "${1:-0}"
}

DEFAULT_MAC="FC:A5:C8:B4:50:0D"
MAC="${MAC:-$DEFAULT_MAC}"
REC_SECS=8
ASSUME_YES=0
KEEP_HFP=0
KEEP_WAV=0
REPORT="${TMPDIR:-/tmp}/airpods-mic-report-$(date +%Y%m%d-%H%M%S).txt"

while (($#)); do
    case "$1" in
        -s|--seconds)  REC_SECS="${2:?missing value for $1}"; shift 2 ;;
        -y|--yes)      ASSUME_YES=1; shift ;;
        -k|--keep-hfp) KEEP_HFP=1; shift ;;
        -w|--keep-wav) KEEP_WAV=1; shift ;;
        -o|--report)   REPORT="${2:?missing value for $1}"; shift 2 ;;
        -h|--help)     usage 0 ;;
        *)             printf 'mic-test: unknown option %s\n\n' "$1" >&2; usage 3 ;;
    esac
done

if ! [[ "$REC_SECS" =~ ^[0-9]+$ ]] || ((REC_SECS < 2)); then
    printf 'mic-test: -s needs an integer >= 2\n' >&2
    exit 3
fi

CARD="bluez_card.${MAC//:/_}"
SRC="bluez_input.$MAC"
WAV="$(mktemp -t airpods-mic-XXXXXX.wav)"
ERR="$(mktemp -t airpods-mic-XXXXXX.err)"

if [[ -t 1 ]]; then
    C_OK=$'\033[32m'; C_WARN=$'\033[33m'; C_ERR=$'\033[31m'; C_B=$'\033[1m'; C_0=$'\033[0m'
else
    C_OK=; C_WARN=; C_ERR=; C_B=; C_0=
fi

# Everything below lands on screen and in the report.
exec > >(tee -a "$REPORT") 2>&1

section() { printf '\n%s== %s ==%s\n' "$C_B" "$1" "$C_0"; }
ok()      { printf '%s  ok %s  %s\n' "$C_OK" "$C_0" "$1"; }
warn()    { printf '%s  !! %s  %s\n' "$C_WARN" "$C_0" "$1"; }
bad()     { printf '%s  xx %s  %s\n' "$C_ERR" "$C_0" "$1"; }
info()    { printf '     %s\n' "$1"; }
have()    { command -v "$1" >/dev/null 2>&1; }

PREV_PROFILE=""
PREV_SOURCE=""
PREV_MUTE=""
CHANGED_CARD=0

cleanup() {
    local rc=$?
    if ((CHANGED_CARD)); then
        if ((KEEP_HFP)); then
            info "card left on HFP (--keep-hfp)"
        elif [[ -n "$PREV_PROFILE" ]] && have pactl; then
            pactl set-card-profile "$CARD" "$PREV_PROFILE" >/dev/null 2>&1 &&
                info "card restored to $PREV_PROFILE"
        fi
    fi
    if have pactl; then
        if [[ -n "$PREV_SOURCE" ]] && pactl list sources short 2>/dev/null | grep -qF "$PREV_SOURCE"; then
            pactl set-default-source "$PREV_SOURCE" >/dev/null 2>&1
        fi
        if [[ -n "$PREV_MUTE" ]] && pactl list sources short 2>/dev/null | grep -qF "$SRC"; then
            pactl set-source-mute "$SRC" "$PREV_MUTE" >/dev/null 2>&1
        fi
    fi
    if ((KEEP_WAV)); then
        info "recording kept at $WAV"
    else
        rm -f "$WAV"
    fi
    rm -f "$ERR"
    printf '\nreport: %s\n' "$REPORT"
    exit "$rc"
}
trap cleanup EXIT

card_field() { # card_field <field>
    pactl list cards 2>/dev/null | awk -v want="Name: $CARD" -v field="$1" '
        index($0, want) { found = 1; next }
        found && /^[[:space:]]*[A-Za-z].*:/ && index($0, field) {
            sub("^[[:space:]]*" field ":[[:space:]]*", ""); print; exit
        }
        found && /^Card #/ { exit }
    '
}

CAN_CAPTURE=1

# ---------------------------------------------------------------- preflight --
section "preflight"

for tool in pactl pw-record timeout bluetoothctl; do
    have "$tool" || { bad "$tool not found"; CAN_CAPTURE=0; }
done
if ! have sox; then
    bad "sox not found: needed to measure the take (install sox)"
    CAN_CAPTURE=0
fi
if ((CAN_CAPTURE == 0)); then
    info "capture will be skipped; the environment report below still runs"
fi

printf 'device   %s\n' "$MAC"
printf 'card     %s\n' "$CARD"
printf 'source   %s\n' "$SRC"
printf 'take     %s s\n' "$REC_SECS"

if ((CAN_CAPTURE)); then
    if ! bluetoothctl info "$MAC" 2>/dev/null | grep -q 'Connected: yes'; then
        bad "AirPods are not connected"
        info "put them in your ears or open the case, then: bluetoothctl connect $MAC"
        CAN_CAPTURE=0
    else
        ok "AirPods connected"
    fi
fi

if ((CAN_CAPTURE)); then
    if ! pactl list cards short 2>/dev/null | grep -qF "$CARD"; then
        bad "card $CARD missing"
        info "the daemon creates it on connect; check: journalctl --user -u airpods-tui -n 50"
        CAN_CAPTURE=0
    else
        ok "card present"
    fi
fi

PREV_PROFILE="$(card_field 'Active Profile')"
PREV_SOURCE="$(pactl get-default-source 2>/dev/null || pactl info 2>/dev/null | sed -n 's/^Default Source: //p')"
PREV_MUTE="$(pactl get-source-mute "$SRC" 2>/dev/null | sed -n 's/^Mute: //p')"
printf 'state    profile=%s default-source=%s source-mute=%s\n' \
    "${PREV_PROFILE:--}" "${PREV_SOURCE:--}" "${PREV_MUTE:--}"

# ------------------------------------------------- phase 1: other Apple host --
section "phase 1 - other Apple host"

other_count=0
apple_count=0
while read -r _ dev_mac dev_name; do
    [[ -z "${dev_mac:-}" ]] && continue
    [[ "${dev_mac^^}" == "${MAC^^}" ]] && continue
    other_count=$((other_count + 1))
    if bluetoothctl info "$dev_mac" 2>/dev/null | grep -qi 'Modalias: bluetooth:v004Cp' ||
       [[ "$dev_name" =~ iPhone|iPad|MacBook|iMac|Apple[[:space:]]Watch|AirPods|Beats ]]; then
        apple_count=$((apple_count + 1))
        warn "Apple device connected to this PC: $dev_mac $dev_name"
    else
        info "other connected device: $dev_mac $dev_name"
    fi
done < <(bluetoothctl devices Connected 2>/dev/null)

if ((other_count == 0)); then
    ok "no other Bluetooth device is connected to this PC"
elif ((apple_count == 0)); then
    ok "no Apple device other than the AirPods is connected here"
fi

info "What matters here is the *other* host: an iPhone or Mac holding the"
info "AirPods' control channel competes with this PC over the same link."
info "Turn Bluetooth OFF (Control Center / menu bar), not just put the buds away."

if ((ASSUME_YES == 0)); then
    printf '\n%sSwitch Bluetooth off on the iPhone/Mac now, then press Enter (Ctrl-C aborts)...%s' \
        "$C_B" "$C_0"
    if ! read -r _; then
        bad "aborted"
        exit 4
    fi
    still=0
    while read -r _ dev_mac dev_name; do
        [[ -z "${dev_mac:-}" ]] && continue
        [[ "${dev_mac^^}" == "${MAC^^}" ]] && continue
        if bluetoothctl info "$dev_mac" 2>/dev/null | grep -qi 'Modalias: bluetooth:v004Cp' ||
           [[ "$dev_name" =~ iPhone|iPad|MacBook|iMac|Apple[[:space:]]Watch ]]; then
            still=$((still + 1))
            warn "$dev_mac $dev_name is still connected to this PC"
        fi
    done < <(bluetoothctl devices Connected 2>/dev/null)
    if ((still == 0)); then
        ok "re-check: no other Apple host connected to this PC"
    else
        warn "re-check: $still Apple device(s) still on this PC (may be unrelated, e.g. a Watch)"
    fi
else
    info "-y given: prompt skipped"
fi

# --------------------------------------------------------- phase 1: capture --
verdict=3
started=""

if ((CAN_CAPTURE)); then
    section "phase 1 - HFP capture"

    if pactl set-card-profile "$CARD" headset-head-unit; then
        CHANGED_CARD=1
    else
        bad "could not switch $CARD to headset-head-unit"
        CAN_CAPTURE=0
    fi
    if ((CAN_CAPTURE)); then
        sleep 1
        for _ in 1 2 3 4 5; do
            pactl list sources short 2>/dev/null | grep -qF "$SRC" && break
            sleep 1
        done
        if pactl list sources short 2>/dev/null | grep -qF "$SRC"; then
            ok "source $SRC present"
        else
            bad "source $SRC did not appear: the profile is HFP but PipeWire has no capture node"
        fi

        pactl set-default-source "$SRC" >/dev/null 2>&1 || warn "could not set the default source"
        pactl set-source-mute "$SRC" 0 >/dev/null 2>&1 || warn "could not unmute the source"
        mute_state="$(pactl get-source-mute "$SRC" 2>/dev/null | sed -n 's/^Mute: //p')"
        if [[ "$mute_state" == "no" ]]; then
            ok "source unmuted"
        else
            warn "source mute state is '${mute_state:-unknown}'"
        fi

        printf '\n     recording %s s -- speak now\n' "$REC_SECS"
        started="$(date '+%Y-%m-%d %H:%M:%S')"
        timeout -s INT -k 3 "$REC_SECS" \
            pw-record --target "$SRC" --rate 16000 --channels 1 "$WAV" 2>"$ERR"
        rec_rc=$?
        case "$rec_rc" in
            0)   warn "pw-record finished before ${REC_SECS}s: the transport dropped" ;;
            124) ok "pw-record ran for the full ${REC_SECS}s" ;;
            *)   warn "pw-record exited with status $rec_rc" ;;
        esac
        if [[ -s "$ERR" ]]; then
            while IFS= read -r line; do info "pw-record: $line"; done < "$ERR"
        fi

        max_amp=""; rms_amp=""; length=""
        if [[ -s "$WAV" ]] && stat_out="$(sox "$WAV" -n stat 2>&1)"; then
            max_amp="$(awk '/Maximum amplitude/{print $3}' <<<"$stat_out")"
            rms_amp="$(awk '/RMS +amplitude/{print $3}' <<<"$stat_out")"
            length="$(awk '/Length \(seconds\)/{print $3}' <<<"$stat_out")"
            printf '     length=%ss max=%s rms=%s\n' "${length:-?}" "${max_amp:-?}" "${rms_amp:-?}"
        fi

        verdict=2
        if [[ -z "$max_amp" || -z "$rms_amp" ]]; then
            bad "no usable recording: no audio frames reached the capture node"
            info "the link closed before a single buffer was delivered"
        elif ! awk -v r="$rms_amp" 'BEGIN{exit !(r >= 0.0005)}'; then
            bad "captured only silence (max=$max_amp rms=$rms_amp): the link is up, no audio arrives"
            info "this is the eSCO failure, not a level or mute problem"
        elif ! awk -v r="$rms_amp" 'BEGIN{exit !(r >= 0.003)}'; then
            warn "very low level (rms=$rms_amp): mic works, gain or distance is poor"
            verdict=0
        else
            ok "microphone captured audio (rms=$rms_amp)"
            verdict=0
        fi

        section "journal since the take started"
        excerpt="$(journalctl --user -b --since "$started" 2>/dev/null |
            grep -iE 'sco|bluez5|Bluetooth audio transport|airpods-tui' | tail -n 25)"
        if [[ -n "$excerpt" ]]; then
            while IFS= read -r line; do info "$line"; done <<<"$excerpt"
        else
            info "no matching journal lines"
        fi
    fi
else
    section "phase 1 - HFP capture"
    info "skipped: AirPods not connected / missing tools (see preflight)"
fi

# ---------------------------------------------------- phase 2: environment ----
section "phase 2 - kernel, BlueZ, PipeWire"

distro="$(awk -F= '/^PRETTY_NAME=/{gsub(/"/, "", $2); print $2; exit}' /etc/os-release 2>/dev/null)"
printf 'distro   %s\n' "${distro:-unknown}"
printf 'running  %s\n' "$(uname -r)"
uptime_s="$(cut -d. -f1 /proc/uptime 2>/dev/null)"
if [[ -n "$uptime_s" ]]; then
    printf 'booted   %s\n' "$(date -d "@$(( $(date +%s) - uptime_s ))" '+%Y-%m-%d %H:%M' 2>/dev/null || echo '?')"
fi

installed_kernels="$(find /usr/lib/modules -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null | sort -V)"
if [[ -n "$installed_kernels" ]]; then
    info "installed kernels:"
    while IFS= read -r k; do
        if [[ "$k" == "$(uname -r)" ]]; then info "  $k  (running)"; else info "  $k"; fi
    done <<<"$installed_kernels"
    newest="$(tail -1 <<<"$installed_kernels")"
    if [[ "$newest" != "$(uname -r)" ]]; then
        warn "a different kernel ($newest) is installed but not booted: reboot to test it"
    fi
else
    warn "/usr/lib/modules is empty or unreadable"
fi

for tool in bluetoothctl pipewire wireplumber; do
    ver=""
    if have "$tool"; then
        case "$tool" in
            pipewire)     ver="$("$tool" --version 2>/dev/null | sed -n 's/^Compiled with libpipewire //p' | head -1)" ;;
            wireplumber)  ver="$("$tool" --version 2>/dev/null | sed -n 's/^Compiled with libwireplumber //p' | head -1)" ;;
            bluetoothctl) ver="$("$tool" --version 2>/dev/null | sed 's/^bluetoothctl: //' | head -1)" ;;
        esac
        printf '%-12s %s\n' "$tool" "${ver:-unknown}"
    else
        warn "$tool not found"
    fi
done

esco="$(cat /sys/module/bluetooth/parameters/disable_esco 2>/dev/null)"
if [[ -n "$esco" ]]; then
    case "$esco" in
        1|Y|y) info "bluetooth.disable_esco=1: legacy SCO forced (no help on this controller)" ;;
        *)     info "bluetooth.disable_esco=$esco (eSCO allowed; 1 forces legacy SCO, root-only)" ;;
    esac
fi

if have pacman; then
    pkgs="$(pacman -Q bluez bluez-libs bluez-utils pipewire pipewire-pulse wireplumber 2>/dev/null)"
    if [[ -n "$pkgs" ]]; then
        info "packages:"
        while IFS= read -r p; do info "  $p"; done <<<"$pkgs"
    fi
    pending="$(pacman -Qu bluez pipewire wireplumber 2>/dev/null)"
    if [[ -n "$pending" ]]; then
        warn "upgrades available:"
        while IFS= read -r p; do info "  $p"; done <<<"$pending"
        info "after upgrading: systemctl --user restart wireplumber && re-run this script"
    else
        ok "no pending BlueZ/PipeWire/WirePlumber upgrades in the configured repos"
    fi
fi

dropin="$HOME/.config/wireplumber/wireplumber.conf.d/52-bluez-hfp-no-msbc.conf"
if [[ -f "$dropin" ]]; then
    ok "CVSD-only WirePlumber drop-in present (mSBC disabled on purpose)"
    info "  $dropin"
else
    info "no CVSD-only drop-in: mSBC may be attempted first"
fi

plugin=/usr/lib/spa-0.2/bluez5/libspa-bluez5.so
if [[ -e "$plugin" ]] && have pacman; then
    owner="$(pacman -Qo "$plugin" 2>/dev/null | awk '{print $NF}')"
    if [[ -n "$owner" ]]; then
        ok "bluez5 SPA plugin is the packaged one ($owner)"
    else
        warn "bluez5 SPA plugin is not owned by any package (patched build?)"
        info "  $plugin"
    fi
fi

section "summary"
if ((verdict == 0)); then
    ok "microphone works in this configuration"
elif ((verdict == 3)); then
    warn "capture untested: connect the AirPods and re-run the script"
else
    bad "microphone captured no audio"
    info "with the other Apple host off and a clean HFP link, this is the eSCO"
    info "failure in the kernel/BlueZ stack (bluez#2562), not airpods-tui."
    info "forcing legacy SCO (disable_esco=1) changes nothing: the refusal sits below it."
    info "next: boot a kernel carrying the upstream eSCO fix series, or use a USB"
    info "Bluetooth dongle; then re-run this script."
fi

exit "$verdict"
