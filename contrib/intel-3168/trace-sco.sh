#!/usr/bin/env bash
# Capture the HCI traffic of one mic-test run.
#
# btmon needs CAP_NET_ADMIN, so this must run through sudo. The mic test
# itself must run as the logged-in user (it talks to the user's PipeWire
# and WirePlumber), so the script drops privileges for that step.
#
# Usage: sudo ./trace-sco.sh [seconds]
# Output: /tmp/airpods-sco-<timestamp>.btsnoop (+ .btmon.log)
set -euo pipefail

if [[ ${EUID} -ne 0 ]]; then
    echo "run with: sudo $0" >&2
    exit 1
fi

HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
USER_NAME=${SUDO_USER:-$(logname 2>/dev/null || true)}
if [[ -z "$USER_NAME" || "$USER_NAME" == "root" ]]; then
    echo "Could not determine the desktop user." >&2
    exit 1
fi
USER_ID=$(id -u "$USER_NAME")
USER_HOME=$(getent passwd "$USER_NAME" | cut -d: -f6)
SECS=${1:-5}
OUT=${OUT:-/tmp/airpods-sco-$(date +%Y%m%d-%H%M%S).btsnoop}
LOG=${OUT%.btsnoop}.btmon.log

MIC_TEST="$HERE/../../scripts/mic-test.sh"
if [[ ! -x "$MIC_TEST" ]]; then
    MIC_TEST="$USER_HOME/airpods-tui/scripts/mic-test.sh"
fi
if [[ ! -x "$MIC_TEST" ]]; then
    echo "mic-test.sh not found (looked in $HERE/../../scripts and $USER_HOME/airpods-tui/scripts)" >&2
    exit 1
fi

command -v btmon >/dev/null || { echo "btmon not found" >&2; exit 1; }

cleanup() {
    if [[ -n ${MON:-} ]] && kill -0 "$MON" 2>/dev/null; then
        kill "$MON" 2>/dev/null || true
        wait "$MON" 2>/dev/null || true
    fi
}
trap cleanup EXIT

DBG=/sys/kernel/debug/bluetooth/hci0
if [[ -r $DBG/features ]]; then
    echo "==> local LMP features: $(cat "$DBG/features")"
fi
if [[ -r $DBG/voice_setting ]]; then
    echo "==> voice setting: $(cat "$DBG/voice_setting")"
fi

echo "==> recording HCI to $OUT"
btmon -S -w "$OUT" >"$LOG" 2>&1 &
MON=$!
sleep 3

if ! kill -0 "$MON" 2>/dev/null; then
    echo "btmon died:" >&2
    cat "$LOG" >&2
    exit 1
fi

echo "==> running mic-test as $USER_NAME (${SECS}s take)"
runuser -u "$USER_NAME" -- env -u SUDO_USER \
    HOME="$USER_HOME" \
    XDG_RUNTIME_DIR="/run/user/$USER_ID" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$USER_ID/bus" \
    "$MIC_TEST" -y -s "$SECS" || true

sleep 1
cleanup
trap - EXIT

echo "==> trace: $OUT ($(stat -c%s "$OUT") bytes)"
echo "==> log:   $LOG"
