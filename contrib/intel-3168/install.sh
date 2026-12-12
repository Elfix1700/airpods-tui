#!/usr/bin/env bash
# Install the patched btusb.ko for the Intel 3168 (8087:0aa7).
#
# The firmware on this controller advertises Enhanced Setup Synchronous
# Connection but rejects it with 0x12; the driver is patched to use the legacy
# Setup Synchronous Connection command instead.
#
# Usage:
#   sudo ./install.sh            install only; reboot to load it
#   sudo ./install.sh --reload   install, then try to reload Bluetooth now
#
# The stock module is left untouched. The patched one goes to
# /lib/modules/$KVER/updates/, which takes precedence over kernel/.
#
# Expects btusb.ko.zst next to this script (download it from the release page
# or build it following BUILDING.md).
set -euo pipefail

KVER="$(uname -r)"
HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
SRC="${BTUSB_KO:-$HERE/btusb.ko.zst}"
DEST_DIR="/lib/modules/$KVER/updates"
DEST="$DEST_DIR/btusb.ko.zst"
OLD_BT="$DEST_DIR/bluetooth.ko.zst"
STOCK="/lib/modules/$KVER/kernel/drivers/bluetooth/btusb.ko.zst"
BACKUP_DIR="/var/backups/airpods-3168-fix"
BUILT_FOR="7.3.7-arch1-1"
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

if [[ ! -f "$SRC" ]]; then
    echo "Module not found: $SRC" >&2
    echo "Download btusb.ko.zst from the release page or build it (BUILDING.md)." >&2
    exit 1
fi

if [[ "$KVER" != "$BUILT_FOR" ]]; then
    echo "WARNING: the module was built for $BUILT_FOR,"
    echo "but the running kernel is $KVER."
    read -r -p "Continue anyway? [y/N] " answer
    [[ "$answer" == "y" || "$answer" == "Y" ]] || exit 1
fi

if [[ ! -f "$STOCK" ]]; then
    echo "Stock module not found: $STOCK" >&2
    echo "Unexpected kernel package layout." >&2
    exit 1
fi

install -d -m 0755 "$DEST_DIR" "$BACKUP_DIR"

# Keep a copy of the stock module next to a timestamp, for peace of mind.
stamp="$(date +%Y%m%d-%H%M%S)"
cp -a "$STOCK" "$BACKUP_DIR/btusb.ko.zst.$KVER.$stamp"
echo "Backup of the stock module: $BACKUP_DIR/btusb.ko.zst.$KVER.$stamp"

# Older experiments shipped patched bluetooth.ko (bluez#2562); it is not
# needed for this fix, so drop the override and go back to stock.
if [[ -e "$OLD_BT" ]]; then
    rm -f "$OLD_BT"
    echo "Removed the old bluetooth.ko override (bluez#2562 does not apply here)."
fi

install -m 0644 "$SRC" "$DEST"
depmod -a "$KVER"

resolved="$(modinfo -n btusb 2>/dev/null || true)"
echo
echo "Module installed: $DEST"
if [[ "$resolved" != "$DEST" ]]; then
    echo "WARNING: modinfo -n btusb resolves to '$resolved', not the patched module." >&2
    echo "Not reloading; check depmod and the /lib/modules layout." >&2
    exit 3
fi
echo "modinfo -n btusb -> $resolved"
echo "The kernel will use the module in updates/ on the next load."
echo

if [[ $RELOAD -eq 0 ]]; then
    echo "To activate it: reboot."
    echo "Or, without rebooting: sudo $0 --reload"
    exit 0
fi

# ---- live reload ---------------------------------------------------------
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
target_home="$(getent passwd "$target_user" | cut -d: -f6)"

echo "Stopping Bluetooth and airpods-tui..."
systemctl stop bluetooth 2>/dev/null || true
runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
    systemctl --user stop airpods-tui 2>/dev/null || true

echo "Unloading the modules..."
# Best effort: whatever is loaded and no longer referenced goes away.
modprobe -r btusb btintel btrtl btmtk btbcm bnep rfcomm hidp \
    bluetooth_6lowpan bluetooth 2>/dev/null || true

if lsmod | grep -q '^bluetooth '; then
    echo
    echo "Could not unload bluetooth (still in use)."
    echo "The patched module will be loaded on the next reboot."
    modprobe btusb 2>/dev/null || true
    systemctl start bluetooth 2>/dev/null || true
    runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
        systemctl --user start airpods-tui 2>/dev/null || true
    exit 2
fi

echo "Loading the patched module..."
modprobe btusb
systemctl start bluetooth 2>/dev/null || true
runuser -u "$target_user" -- env XDG_RUNTIME_DIR="$runtime_dir" \
    systemctl --user start airpods-tui 2>/dev/null || true

echo
echo "Done. Verify:"
echo "  modinfo -n btusb        # must point to updates/btusb.ko.zst"
echo "  lsmod | grep btusb      # the module must be loaded"
echo "  dmesg | tail            # 'tainting kernel' is expected (unsigned module)"
echo
echo "Reconnect the AirPods and test the microphone:"
echo "  ${target_home:-/home/$target_user}/airpods-tui/scripts/mic-test.sh -y -s 5"
