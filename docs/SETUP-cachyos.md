# VirtualThere on CachyOS

Two roles, both supported on CachyOS (and on Arch):

- **Client**: your gaming PC runs CachyOS and uses a USB device that is plugged into another
  machine, typically an Xbox Wireless Adapter on an Android TV box running the VirtualThere app.
- **Server**: a CachyOS machine shares one of its own USB devices with other computers.

Everything below was checked against the CachyOS kernels `linux-cachyos` 7.3.9 and
`linux-cachyos-lts` 6.18.68: both ship `vhci-hcd`, `usbip-core`, `usbip-host`, `xpad` and
`cdc-acm` as modules. (What was not checked: a real Xbox Wireless Adapter with `xone`, see
[the end](#what-has-not-been-tested).)

## Install

From a checkout of this repository:

```sh
cd packaging/arch
makepkg -si          # builds with pacman's rust, runs the tests, installs with pacman
```

The package `virtualthere-git` installs:

| What | Where |
|---|---|
| `virtualthere` (client), `virtualthere-server` | `/usr/bin` |
| `virtualthere-server.service`, `virtualthere-attach@.service` | `/usr/lib/systemd/system` |
| user and group `virtualthere` | `sysusers.d`, created by pacman |
| load `vhci-hcd` at boot | `/usr/lib/modules-load.d/virtualthere.conf` |
| udev rule: USB device access without root | `/usr/lib/udev/rules.d/70-virtualthere.rules` |
| firewall profiles for TCP 3240 | `/etc/ufw/applications.d/virtualthere`, firewalld service `virtualthere` |
| server arguments | `/etc/virtualthere/server.conf` |
| one file per attached device (example included) | `/etc/virtualthere/attach/NAME.conf` |

At any time, `virtualthere doctor` checks the machine and says what to fix. It does not need root.

## Client: use the Xbox Wireless Adapter from the Android box

### 1. Install the driver for the adapter

The in-kernel `xpad` driver does **not** drive the Xbox Wireless Adapter (`045e:02fe`); it needs
the `xone` driver and the adapter's firmware. On CachyOS:

```sh
sudo pacman -S xone-dkms xone-dongle-firmware linux-cachyos-headers
```

Use the headers of the kernel you boot: `linux-cachyos-lts-headers` for `linux-cachyos-lts`,
`linux-cachyos-bore-headers` for the BORE variant, and so on (`uname -r` shows the variant).
DKMS builds the module during the install. With Secure Boot the module must be signed or it will
not load. Reboot, or `sudo modprobe xone-dongle`.

**Not on the `linux-cachyos-eac` kernel**: it only loads modules signed by CachyOS, so the
DKMS-built `xone` cannot load there. Boot another CachyOS kernel to use the adapter.

### 2. Find the device on the box

Start the VirtualThere app on the box, plug the adapter in and press **Share**. Then, on the PC:

```sh
virtualthere list -r 192.168.1.50      # busid and VID:PID of everything the box shares
```

The adapter shows up as `045e:02fe` with a busid such as `1-17`; the busid stays the same every
time that device is shared.

### 3. Attach it

Once, by hand:

```sh
sudo virtualthere attach -r 192.168.1.50 -b 1-17
virtualthere doctor                     # does xone drive it?
sudo virtualthere detach -p 0           # when done (port number from `attach`)
```

Permanently, with systemd:

```sh
sudo cp /etc/virtualthere/attach/example.conf.example /etc/virtualthere/attach/box.conf
sudoedit /etc/virtualthere/attach/box.conf        # REMOTE=192.168.1.50   BUSID=1-17
sudo systemctl enable --now virtualthere-attach@box
journalctl -u virtualthere-attach@box -f
```

The unit runs `virtualthere watch`. It attaches the device and then watches the connection. If the
box restarts the app, the network drops or the adapter is replugged on the box, it reattaches by
itself, waiting 1 s, 2 s, 4 s ... up to 30 s between tries, forever. `systemctl stop` (SIGTERM)
detaches the device cleanly. The unit also loads `vhci-hcd` if it is not loaded yet.

Use the unit (or `watch`) rather than a one-off `attach`: when `xone` cold-starts the adapter it
loads firmware into it, and the adapter briefly disconnects and reconnects on the box. A one-off
attachment ends there; `watch` reattaches within a few seconds.

One unit per device: use another name and file (`virtualthere-attach@headset`) for a second one.

The stock `usbip` tool (`sudo pacman -S usbip`) sees our attachments too: `usbip port` lists
them, and `usbip list -r HOST` works against the server.

## Server: share a device from CachyOS

```sh
sudoedit /etc/virtualthere/server.conf     # VIRTUALTHERE_ARGS="--usb 045e:02fe --allow 192.168.1.0/24"
sudo systemctl enable --now virtualthere-server
journalctl -u virtualthere-server -f
```

- `--usb SPEC` takes a `VID:PID` (`lsusb`), a busid or a `/dev/bus/usb/BBB/DDD` path. The device
  does not have to be plugged in when the server starts: it is exported when it appears and again
  after every replug. A `VID:PID` keeps the busid it was first exported under, even if you move
  the device to another port, so clients do not need to change.
- `virtualthere-server --list-usb` lists what can be exported and whether this user may open it.
- `--allow CIDR` limits who may connect. USB/IP has no authentication, so keep this on a trusted
  LAN.

### Permissions

The service runs as the unprivileged user `virtualthere`. The udev rule gives group `virtualthere`
read/write access to the Xbox adapter's device node, and `TAG+="uaccess"` gives the desktop user
access as well, so `virtualthere-server --usb 045e:02fe` also works from a terminal without root.
For other devices add a block to `/etc/udev/rules.d/70-virtualthere.rules` (copy one of the
packaged lines, change `idVendor`/`idProduct`), then:

```sh
sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=usb
```

For ssh sessions: `sudo usermod -aG virtualthere $USER` and log in again. Arch and CachyOS have no
`plugdev` group; do not use it.

While a client has the device, the host's own driver is unbound from it (as `usbip-host` does).
It is given back when the client lets go.

### Firewall

The server listens on TCP 3240. A fresh CachyOS install enables `ufw` and denies incoming
connections, so open the port, for your LAN only (USB/IP has no authentication or encryption):

```sh
sudo ufw allow from 192.168.1.0/24 to any app VirtualThere    # profile from the package; case-sensitive name
# firewalld instead (check the zone with: firewall-cmd --get-active-zones):
sudo firewall-cmd --permanent --zone=public --add-rich-rule='rule family="ipv4" source address="192.168.1.0/24" service name="virtualthere" accept'
sudo firewall-cmd --reload
```

`virtualthere doctor --role server` shows whether a firewall is active and whether the port is open
(for ufw it needs root to read the rules and says so). The client role needs no firewall change.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `vhci_hcd kernel module is not loaded` | `sudo modprobe vhci-hcd`. Right after a kernel update, reboot: the running kernel's modules were replaced on disk. |
| `permission denied writing .../attach` | `attach`, `detach` and `watch` write to `/sys/devices/platform/vhci_hcd.0` and need root: use `sudo` or the systemd unit. |
| `doctor`: Xbox Wireless Adapter has no driver bound | Install `xone-dkms`, `xone-dongle-firmware` and the matching headers (above), then `sudo modprobe xone-dongle` and detach/attach again. |
| xone is loaded but still no controller | `dmesg \| grep -i xone`. A missing firmware file is the usual reason (`ls /usr/lib/firmware/xone_dongle_*`). Pair the controller with the adapter as on Windows. |
| `server refused to export 1-17 (status 2 ...)` | The device is busy: another client has it, or an old connection is still open. Wait a few seconds; `watch` retries on its own. |
| `status 4`: no such device | Wrong busid, or the device is not shared right now. `virtualthere list -r HOST`. |
| `cannot connect to HOST:3240` | App or server not running, wrong address, or the firewall (see above). `virtualthere doctor -r HOST`. |
| Server log: `cannot open /dev/bus/usb/...: Permission denied` | The udev rule is not installed or not applied: replug the device, check `ls -l /dev/bus/usb/BBB/DDD` shows group `virtualthere`. |
| Server log: `waiting for it to be plugged in` | Not an error: the `--usb` device is not connected. |
| Device works for a while, then drops | Check `journalctl -u virtualthere-attach@NAME`: it logs each drop and reattach. A dead peer is detected through TCP keepalive within about 25 s. |

## What has not been tested

- A real Xbox Wireless Adapter driven by `xone` on CachyOS: there was no hardware. The checks
  above for `xone` come from the package names and `doctor`'s unit tests.
- Real USB hotplug on the server: the re-export logic is unit tested against fake sysfs trees,
  the end-to-end runs use simulated devices.
- Under QEMU, the real `linux-cachyos` and `linux-cachyos-lts` kernels attach VirtualThere's
  simulated devices with CachyOS's stock `usbip` and with `virtualthere attach`/`watch`, and the
  kernel's `cdc_acm` and `xpad` drivers move data through them (`scripts/kernel-e2e.sh`, see the
  README).
