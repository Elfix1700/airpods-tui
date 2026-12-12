#!/usr/bin/env bash
# Remove the patched btusb.ko (and the old bluetooth.ko override, if present)
# from /lib/modules/$KVER/updates/ and go back to the stock modules.
#
# Usage:
#   sudo ./rollback.sh            remove; reboot to return to stock
#   sudo ./rollback.sh --reload   remove, then try to reload Bluetooth now
set -euo pipefail

KVER="$(uname -r)"
DEST="/lib/modules/$KVER/updates/btusb.ko.zst"
OLD_BT="/lib/modules/$KVER/updates/bluetooth.ko.zst"
RELOAD=0

if [[ "${1:-}" == "--reload" ]]; then
    RELOAD=1
elif [[ -n "${1:-}" ]]; then
    echo "Usage: sudo $0 [--reload]" >&2
    exit 64
fi

if [[ $EUID -ne 0 ]]; then
    echo "Root required: sudo $0 ${1:-}" >&2
    exit 1
fi

if [[ ! -e "$DEST" && ! -e "$OLD_BT" ]]; then
    echo "No patched module to remove in /lib/modules/$KVER/updates/."
    exit 0
fi

rm -f "$DEST" "$OLD_BT"
# Remove the now-empty updates dir only if it is empty.
rmdir "/lib/modules/$KVER/updates" 2>/dev/null || true
depmod -a "$KVER"
echo "Patched modules removed. The stock ones return on the next load."

if [[ $RELOAD -eq 0 ]]; then
    echo "Reboot to go back to the stock modules."
    exit 0
fi

target_user="${SUDO_USER:-}"
if [[ -z "$target_user" || "$target_user" == "root" ]]; then
    target_user="$(logname 2>/dev/null || true)"
fi
if [[ -z "$target_user" || "$target_user" == "root" ]]; then
    echo "Could not determine the desktop user; reboot instead." >&2
    exit 1
fi
target_uid="$(id -u "$target_user")"
runtime_dir="/run/user/$target_uid"

systemctl stop bluetooth 2>/dev/null || true
runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
    systemctl --user stop airpods-tui 2>/dev/null || true

modprobe -r btusb btintel btrtl btmtk btbcm bnep rfcomm hidp \
    bluetooth_6lowpan bluetooth 2>/dev/null || true

if lsmod | grep -q '^bluetooth '; then
    echo "Could not unload bluetooth (still in use): reboot."
    modprobe btusb 2>/dev/null || true
    systemctl start bluetooth 2>/dev/null || true
    runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
        systemctl --user start airpods-tui 2>/dev/null || true
    exit 2
fi

modprobe btusb
systemctl start bluetooth 2>/dev/null || true
runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
    systemctl --user start airpods-tui 2>/dev/null || true

echo "Restored: $(modinfo -n btusb)"
