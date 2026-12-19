<img src="assets/icon.svg" width="64" height="64" alt="">

# VirtualThere

Created in [T3 Code](https://t3.codes).

> **Setting up the real thing** (Android TV box sharing an Xbox Wireless Adapter with a Windows PC)?
> Start with [docs/SETUP-homatics-windows11.md](docs/SETUP-homatics-windows11.md); the PowerShell kit
> that automates the PC side lives in [setup/windows](setup/windows/README.md).
> A CachyOS or Arch PC as the client (or as the server)? See [docs/SETUP-cachyos.md](docs/SETUP-cachyos.md).

## Quick start (containers)

VirtualThere shares USB devices over the network using the standard USB/IP protocol (v1.1.1, TCP
3240). The container demo shows a USB device being used across **two separate network hosts**
without any USB hardware, kernel modules, privileged mode or device mounts:

- a **server** container exports two *simulated* devices (an echo device and an Xbox Wireless
  Adapter lookalike, `045e:02fe`),
- a **client** container runs `virtualthere`, a userspace USB/IP client, and uses them,
- both containers sit on a user-defined bridge network, so each has its own IP address,
- a third container from a stock `debian` image installs the distro's `usbip` tool and lists the
  server's devices, as an interoperability check against the reference client.

Requirements: Docker with the compose plugin and network access (to pull `rust` and `debian` images
and crates).

```sh
scripts/e2e.sh              # build, start, run every check, tear down; exit 0 only if all pass
KEEP=1 scripts/e2e.sh       # same, but leave the containers running afterwards
```

The script prints both container IPs, then runs `virtualthere list` and `virtualthere probe` for
both devices from the client container and `usbip list -r server` from the stock container. To do
it by hand:

```sh
docker compose -f docker/compose.yml up -d --build server client
docker compose -f docker/compose.yml exec client virtualthere list -r server
docker compose -f docker/compose.yml exec client virtualthere probe -r server -b 1-1   # echo: 4 KiB round trip
docker compose -f docker/compose.yml exec client virtualthere probe -r server -b 1-2   # gamepad: reports + rumble
docker compose -f docker/compose.yml --profile interop run --rm usbip-stock            # stock `usbip list`
docker compose -f docker/compose.yml --profile interop down                            # tear down
```

`probe` imports the device in userspace, prints its descriptors like a short `lsusb -v`, then runs a
self test and exits nonzero on any mismatch: a random 4 KiB buffer written to the echo device must
come back byte-for-byte, and the gamepad's interrupt report stream must be contiguous and a
"rumble" packet sent on interrupt OUT must come back in an input report (min/avg/max round-trip
latency is printed).

### Without Docker

```sh
cargo run --release -p vt-cli --bin virtualthere-server -- --sim echo --sim gamepad   # 0.0.0.0:3240
cargo run --release -p vt-cli --bin virtualthere -- list -r 127.0.0.1
cargo run --release -p vt-cli --bin virtualthere -- probe -r 127.0.0.1 -b 1-2
```

`virtualthere-server` options: `--listen ADDR` (default `0.0.0.0:3240`), `--allow CIDR` (repeatable;
only these source networks may connect), `--sim echo|gamepad|cdc-acm|xbox360` (repeatable; simulated devices get
busids `1-1`, `1-2`, ... in order). On a Linux machine with the `vhci-hcd` kernel module,
`sudo virtualthere attach -r HOST -b BUSID` hands an imported device to the kernel (like
`usbip attach`) and `sudo virtualthere detach -p PORT` releases it; stock `usbip` and usbip-win2
clients work against the server too.

More on Linux:

* `--usb SPEC` exports a real device through usbfs (`VID:PID`, sysfs busid or `/dev/bus/usb` path;
  `virtualthere-server --list-usb` shows candidates). The device does not have to be plugged in at
  start: the server keeps running and exports it whenever it appears, again after every replug
  (`--rescan SECS`, default 2).
* `sudo virtualthere watch -r HOST -b BUSID` attaches like `attach` and then keeps the device
  attached: when the server restarts, the network drops or the device is replugged, it reattaches
  (1 s backoff doubling up to 30 s, forever); SIGTERM/SIGINT detach it and exit 0.
* `virtualthere doctor [--role client|server] [-r HOST]` checks `vhci-hcd`, permissions, whether an
  attached Xbox Wireless Adapter has a driver (it needs `xone`, not `xpad`) and the firewall, and
  says how to fix each finding. It never needs root.

### CachyOS / Arch

[packaging/arch](packaging/arch/PKGBUILD) builds the whole workspace into a package
(`cd packaging/arch && makepkg -si`) with the systemd units (`virtualthere-server.service`,
`virtualthere-attach@.service`), a `virtualthere` user and group, a udev rule, `vhci-hcd` autoload and
ufw/firewalld definitions for TCP 3240. Setup for both roles, `xone` for the Xbox Wireless Adapter and
troubleshooting: [docs/SETUP-cachyos.md](docs/SETUP-cachyos.md). The CachyOS tests:

```sh
scripts/cachyos-e2e.sh          # makepkg in a CachyOS container, install, server + client containers, stock usbip
scripts/kernel-e2e.sh KERNEL=cachyos   # real linux-cachyos / linux-cachyos-lts kernels in QEMU (see below)
```

## Android server (no root)

An unrooted Android (TV) box can export a USB device over USB/IP using only the normal Android
USB host API. The app asks Android for permission, hands the resulting usbfs file descriptor to a
Rust library (`crates/vt-android`, backend `crates/vt-backend-usbfs`) and serves the standard
USB/IP protocol on TCP 3240, so stock clients work, in particular
[usbip-win2](https://github.com/vadimgrn/usbip-win2) on Windows.

Target setup: Homatics Box R 4K Plus (Amlogic S905X4, Android TV 11/12/14) sharing a Microsoft
Xbox Wireless Adapter (`045e:02e6` / `045e:02fe`) with a Windows gaming PC. Research notes:
[docs/research-xbox-android.md](docs/research-xbox-android.md).

### Install

Build the APK (needs the Rust Android targets, `cargo-ndk`, the Android SDK/NDK and a JDK):

```sh
scripts/build-apk.sh        # writes dist/virtualthere-server.apk, signed with a local key
```

`dist/virtualthere-server.apk` is also committed. It is signed with a locally generated key
(`android/signing/`, git-ignored): fine for sideloading, and later updates must be signed with
the same key. Contains native libraries for `arm64-v8a`, `armeabi-v7a` (many Amlogic images run a
32-bit userspace) and `x86_64`.

Sideload it, either way:

```sh
adb connect <box-ip>:5555           # enable Developer options > USB/Network debugging first
adb install -r dist/virtualthere-server.apk
```

or copy the APK to the box (USB stick, a file manager app) and open it; allow "Install unknown
apps" for that file manager when Android asks.

### Share the adapter

1. Open **VirtualThere Server** from the launcher. The server starts at once (a foreground
   service with a notification keeps it running when you leave the app). The box's IP address
   and port are shown at the top.
2. Plug the Xbox Wireless Adapter into the box. Android may offer to open VirtualThere: choose it
   and tick **Use by default for this USB device**; then permission is remembered for this device.
3. In the app, select the device with the remote and press **Share**. Answer the Android USB
   permission dialog with **OK** (again tick *Use by default* if shown). The device shows
   `Shared as busid 1-NN`; the exact commands for Windows are displayed in the app.
4. **Auto** (turned on by Share) re-shares the device whenever it re-attaches, for example if the
   adapter re-enumerates after its firmware upload. The busid stays the same for the same
   VID/PID/serial, so the same `attach` command keeps working. If Android asks for permission
   again after a re-enumeration, answer it once more (or use *Use by default*).
5. **Diagnose** (only on devices that are not shared) runs every ioctl the server needs (read
   descriptors, `GET_SPEED`, claim/release each interface, `GET_STATUS`, an asynchronous
   `SUBMITURB`/`REAPURB` round trip, optionally `SETINTERFACE` to alt 0) and shows the errno of
   each step. Run it first on a new box and keep the output when something does not work.

**Start on boot** (button in the app) starts the service after a reboot or an app update. Android
12+ restricts starting foreground services from the background; if the system refuses, the app
posts a notification instead, and opening the app starts the server. If your box does not start it
on boot, open the app once after power-up. The USB permission is also needed again unless you
chose *Use by default*.

### On the Windows PC

The [setup kit](setup/windows/README.md) does all of this for you (`Install-UsbipWin2.ps1`, then
`Connect-VirtualThere.ps1 -Box <box-ip> -Watch`); the manual steps are:

1. Install the signed release from
   [github.com/vadimgrn/usbip-win2](https://github.com/vadimgrn/usbip-win2/releases) (x64 release
   installer; it ships a signed driver, no test-signing needed).
2. In an elevated terminal (`usbip.exe` is installed in `C:\Program Files\USBip\`):

   ```bat
   usbip.exe list -r <box-ip>
   usbip.exe attach -r <box-ip> -b <busid>
   ```

   `<busid>` is the one shown in the app (for example `1-37`). `usbip.exe detach -p <port>` (see
   `usbip.exe port`) releases it again. usbip-win2 also has a GUI.
3. Use the adapter as if it were plugged into the PC. Keep the box on wired Ethernet for the
   lowest latency; USB/IP has no authentication or encryption, so use a trusted LAN (or the
   "Allowed client networks" setting).

### Troubleshooting

* "This device does not declare USB host support": the box may still have working host ports, run
  **Diagnose**.
* `openDevice returned null`: permission was revoked or the device re-enumerated; press Share.
* Diagnose shows `EACCES`/`EPERM` on a step: the vendor kernel or SELinux policy blocks that
  ioctl. Send the report; which step fails decides what can be done.
* The in-app **Log** and `adb logcat -s VirtualThere` show the server log.

### What is not tested yet

Everything below needs the real hardware. The code paths exist, but none of this has been run:

* **Real usbfs on Android.** The ioctl layer (`crates/vt-backend-usbfs/src/sys.rs`) is verified
  against the kernel header numbers and a fake kernel (URB lifecycle: submit, complete,
  discard before/after completion, device gone), but never against an actual usbfs node on an
  Android kernel. Whether SELinux or the Amlogic kernel allows `SUBMITURB`, `REAPURBNDELAY`,
  `DISCONNECT_CLAIM`, `RESET`, `SETCONFIGURATION` for an app is exactly what **Diagnose** tells you.
* **The Xbox Wireless Adapter itself**, including its firmware upload, re-enumeration behaviour,
  and whether the usbip-win2 driver on Windows accepts it (usbip-win2 has a report of an Xbox
  controller attaching without working input).
* **The USB/IP server engine**, `vt-server`, is being implemented separately; this app compiles
  against its API only.
* The app UI has been compiled and the APK inspected, but not run on a TV or phone; D-pad focus
  behaviour in particular is untested.
* Isochronous transfers are not implemented (they complete with `-EOPNOTSUPP`); audio and headset
  features of the adapter will not work yet.
* Latency has not been measured.
## Real-kernel client test

The userspace probe proves the protocol; this test proves a **stock Linux kernel** can use the
devices. `tests/kernel-client/` builds a container that boots an unmodified Debian 6.12 kernel in
QEMU (software emulation, no KVM or privileges needed), imports a device with the stock
`usbip attach` over the Docker network, and lets the kernel's own class drivers drive it:

| Simulated device | Kernel driver | Guest test (`vt-guest-test`, static C binary) |
|---|---|---|
| `--sim cdc-acm` (CDC-ACM serial, loops back every byte) | `cdc_acm` -> `/dev/ttyACM0` | writes 64 KiB of pseudo-random data, reads it back, compares byte for byte, prints throughput |
| `--sim xbox360` (wired Xbox 360 pad, `045e:028e`) | `xpad` -> `/dev/input/event*` | reads 2 s of events (A button press/release, left stick sweep), then uploads and plays a rumble effect |

```sh
scripts/kernel-e2e.sh    # builds both images, runs both guests, exits 0 only if everything passes
```

`KERNEL=cachyos scripts/kernel-e2e.sh` (or `scripts/kernel-e2e-cachyos.sh`) does the same with the
real `linux-cachyos` and `linux-cachyos-lts` kernels and their own zstd-compressed modules, CachyOS
userspace and a CachyOS-built server. Each guest attaches the devices with `virtualthere attach`
(which loads `vhci-hcd` itself), checks stock `usbip port` shows them, repeats with the stock
`usbip attach`, runs the cdc_acm and xpad checks through each, then runs `virtualthere watch` while
the script restarts the server container: the guest must see the device drop, come back, pass the
loopback again and exit 0 on SIGTERM. `KERNELS=linux-cachyos` limits it to one kernel.

It also requires the server log to show each import coming from the IP of the client container,
and to contain the kernel's CDC class requests, the `xpad` LED packet and the rumble packet. To run
a single guest by hand (`acm` or `xbox360` selects the test via the `vt_test=` kernel argument):

```sh
docker build -t virtualthere:demo -f docker/Dockerfile . && docker build -t vt-kernel-client tests/kernel-client
docker network create vt-kernel-net
docker run -d --name vt-srv --network vt-kernel-net --entrypoint virtualthere-server \
  virtualthere:demo --sim cdc-acm --sim xbox360
docker run --rm --network vt-kernel-net vt-kernel-client vt-srv 1-1 acm        # cdc-acm is busid 1-1
docker run --rm --network vt-kernel-net vt-kernel-client vt-srv 1-2 xbox360    # xbox360 is busid 1-2
```
