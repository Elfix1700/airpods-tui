# Rebuilding `btusb.ko`

The module in `updates/` is tied to the kernel's vermagic: rebuild it after
every kernel upgrade.

You need the **vanilla** source of the same kernel version and the patch
`btusb-3168-legacy-sco.patch` from this directory. Example for
`7.3.7-arch1-1`; adapt versions and paths for a newer kernel.

## 1. Source and configuration

```bash
KVER=7.3.7-arch1-1
VER=7.3.7
mkdir -p ~/bt-build && cd ~/bt-build
curl -LO "https://cdn.kernel.org/pub/linux/kernel/v${VER%%.*}.x/linux-$VER.tar.xz"
tar xf "linux-$VER.tar.xz"
cd "linux-$VER"

# Known-good configuration for this kernel (includes the module ABI options).
cp /path/to/contrib/intel-3168/config-$KVER .config
```

For a newer kernel do not reuse that file: start from
`/usr/lib/modules/$(uname -r)/build/.config`, then:

```bash
scripts/config --set-str LOCALVERSION "-arch1-1"
scripts/config --disable LOCALVERSION_AUTO
scripts/config --enable DEBUG_INFO
scripts/config --disable DEBUG_INFO_NONE
scripts/config --enable DEBUG_INFO_DWARF5
scripts/config --enable DEBUG_INFO_BTF
scripts/config --enable DEBUG_INFO_BTF_MODULES
make olddefconfig
grep -E 'CONFIG_DEBUG_INFO_BTF_MODULES|CONFIG_LOCALVERSION' .config
```

`CONFIG_DEBUG_INFO_BTF_MODULES=y` is mandatory: without it `struct module` is
24 bytes shorter than the running kernel's, and loading fails with
`Exec format error` (the `cleanup_module` relocation lands at `0x4e0` instead
of `0x4f8`).

`bc` is needed by the build: `sudo pacman -S bc` (or build it and add it to
`PATH`).

## 2. Patch and build

```bash
patch -p1 < /path/to/contrib/intel-3168/btusb-3168-legacy-sco.patch
make -j"$(nproc)" syncconfig
make -j"$(nproc)" modules_prepare
make -j"$(nproc)" M=$PWD/drivers/bluetooth modules
strip --strip-debug drivers/bluetooth/btusb.ko
```

`Skipping BTF generation for btusb.ko due to unavailability of vmlinux` is
expected and harmless: only the field layout matters, not the `.BTF` section.

## 3. Checks before installing

```bash
modinfo drivers/bluetooth/btusb.ko | grep -E '^(name|vermagic|srcversion):'
readelf -rW drivers/bluetooth/btusb.ko | grep cleanup_module
```

- `vermagic` must be `<version>-arch1-1 SMP preempt mod_unload`.
- `cleanup_module` must be at offset `0x4f8`, like the stock module; `0x4e0`
  means `CONFIG_DEBUG_INFO_BTF_MODULES` was missing.

## 4. Package and install

```bash
zstd -19 -T0 -f -o btusb.ko.zst drivers/bluetooth/btusb.ko
sudo ./install.sh --reload
```

Reconnect the AirPods and verify with `scripts/mic-test.sh -y -s 5`
(`rms` must be > 0) and `sudo contrib/intel-3168/trace-sco.sh` (the trace must
show `Setup Synchronous Co.. (0x01|0x0028)` with `Status: Success`).
