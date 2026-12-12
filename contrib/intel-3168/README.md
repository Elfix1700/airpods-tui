# Intel 3168 (8087:0aa7): legacy SCO HFP fix

On this controller the AirPods microphone stays silent even though the TUI
switches the card to `headset-head-unit`, unmutes `bluez_input` and starts the
keep-alive. PipeWire reports:

```
spa.bluez5: Failure in Bluetooth audio transport
acquire failed: Invalid argument (-22)
```

and `pw-record` writes a few milliseconds of zeros.

## Root cause

The firmware advertises `Enhanced Setup Synchronous Connection` (opcode
`0x043d`) but rejects it **always**, with `0x12 Invalid HCI Command
Parameters`, for every packet type tried (`0x0380`, `0x0040`, `0x0008`,
`0x03c0`, `0x0004`, `0x0001`). `Add SCO Connection` (`0x0405`) is rejected with
the same status.

The legacy `Setup Synchronous Connection` (`0x0428`) with the same CVSD
parameters the kernel would use works:

| Command | Parameters | Result |
|---|---|---|
| `0x043d` enhanced | any packet type | `0x12` rejected |
| `0x0405` add SCO | HV3 / HV1 / all | `0x12` rejected |
| `0x0428` legacy | `pkt 0x0380`, latency 10, retrans `0x01`, voice `0x0060` | `0x00`, link up (handle 257) |

This is not the bluez#2562 double-setup bug: the HCI trace contains a single
enhanced setup attempt.

## Fix

`btusb-3168-legacy-sco.patch` sets
`HCI_QUIRK_BROKEN_ENHANCED_SETUP_SYNC_CONN` for `8087:0aa7` only, so the kernel
uses the legacy command. The patch applies to vanilla `7.3.7` (the driver file
is `drivers/bluetooth/btusb_main.c` there; older kernels call it `btusb.c`).

Prebuilt module for **7.3.7-arch1-1** is attached to the
[v0.4.0 release](https://github.com/Elfix1700/airpods-tui/releases). For any
other kernel version, rebuild it: see [BUILDING.md](BUILDING.md).

## Install

```bash
cd contrib/intel-3168
# put btusb.ko.zst next to the scripts (download it from the release page)
sudo ./install.sh --reload
modinfo -n btusb      # must point to .../updates/btusb.ko.zst
```

If the live reload cannot unload `bluetooth`, reboot instead. Reconnect the
AirPods afterwards.

## Verify

```bash
sudo ./trace-sco.sh          # btmon capture + mic-test
```

Expected:

```
Setup Synchronous Co.. (0x01|0x0028)  Handle: 256  Packet type: 0x0380
  -> Status: Success (0x00)
Synchronous Connect Complete (0x2c)   Status: Success (0x00)  Handle: 257
mic-test: length=4.990312s max=0.448181 rms=0.046018
```

## Rollback

```bash
sudo ./rollback.sh           # remove the module; reboot
sudo ./rollback.sh --reload  # or reload immediately
```

The stock module is never overwritten: the patched one lives in
`/lib/modules/$KVER/updates/`, and a backup of the stock module is kept in
`/var/backups/airpods-3168-fix/`.

## Notes

- The module is unsigned, so the kernel will be tainted; that is expected.
- The quirk applies only to `8087:0aa7` (Intel 3168). Other controllers are
  untouched.
- The legacy path does not support mSBC/transparent. Keep the card on CVSD: the
  microphone works at 8 kHz narrowband.
- After a kernel upgrade the module in `updates/` is ignored: rebuild it with
  [BUILDING.md](BUILDING.md).
- `config-7.3.7-arch1-1` is the exact configuration used for the prebuilt
  module (the same as Arch's kernel config, with `CONFIG_LOCALVERSION` set and
  BTF/module debug enabled).
