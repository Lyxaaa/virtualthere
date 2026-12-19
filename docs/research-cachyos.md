# CachyOS support research

Checked 2026-12-19. This is source research, not a hardware or fresh-desktop installation test. The supplied Docker observations are caller-provided and not independently reproduced here. Sources describe their cited versions; rolling releases and installer selections can change.

## Recommendations for VirtualThere

- Ship a documented CachyOS client using `vhci-hcd`, `usbip` or VirtualThere's attach command, the matching kernel headers, and CachyOS `xone-dkms` plus firmware. Detect the actual running kernel, driver binding, firmware errors, and Secure Boot/module-enforcement state. The packaged xone is the **dlundqvist fork**, not the older medusalix implementation; do not base reset assumptions on the latter. [CachyOS package](https://packages.cachyos.org/package/cachyos/any/xone-dkms), [fork v0.5.8 dongle source](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/dongle.c).
- For a headless server, use an explicitly created service account/group and narrowly matched USB-device udev rules; do not depend on `plugdev` or a desktop-session `uaccess` ACL. The server must still handle interface ownership, removal and reconnect. [Arch udev](https://wiki.archlinux.org/title/udev), [systemd sysusers](https://www.freedesktop.org/software/systemd/man/latest/sysusers.d.html), [USB/IP architecture](https://www.kernel.org/doc/html/latest/usb/usbip_protocol.html).
- Offer an opt-in source-restricted firewall rule; check existing rules and the active zone first. TCP 3240 has no built-in USB/IP authentication or encryption; a source CIDR is not a substitute for a trusted network. [CachyOS installer](https://github.com/CachyOS/cachyos-calamares/blob/cachyos/src/scripts/enable-ufw), [USB/IP security discussion](https://wiki.archlinux.org/title/USB/IP).
- Treat a real Android-server → Linux-vhci → xone test as a release gate. Cold firmware startup can briefly disconnect the physical device, and the fork uses vendor control and bulk transfers with timeouts; preserve correct URB completion/cancellation and allow reconnect without assuming that the same bus number survives. A virtual root-hub reset is not automatically proof of a physical reset. [xone dongle](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/dongle.c), [xone MT76](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/mt76.c), [kernel vhci](https://github.com/torvalds/linux/blob/master/drivers/usb/usbip/vhci_hcd.c).
- Keep kernels updated, serialize retries and wait for old detach to settle; do not assert that proposed vhci fixes are present in 7.3.9 or 6.18.68 without checking their source/changelog. [October stale-device patch](https://lkml.iu.edu/hypermail/linux/kernel/2610.2/14082.html), [December vhci patch series](https://lore-kernel.gnuweeb.org/linux-usb/20261212021421.35-1-shxzhaosr%40163.com/T/).

## 1. Firewall

CachyOS documentation says UFW is enabled after installation; Calamares' `enable-ufw` script conditionally checks whether UFW is installed, enables its systemd service, sets default deny incoming/allow outgoing, enables UFW, and allows KDE Connect if installed. This is stronger evidence than a container package list, but **UNCONFIRMED**: a package/enablement matrix for every current installer edition and selection. The 2024 release announcement says firewalld was replaced by UFW; it does not prove firewalld is absent on every current edition or user-selected install. Check `pacman -Q ufw firewalld`, `sudo ufw status verbose`, `systemctl is-enabled ufw firewalld` and `systemctl is-active ufw firewalld`; KDE Connect is an example of an allowed exception. [Official wiki](https://wiki.cachyos.org/configuration/post_install_setup/), [installer script](https://github.com/CachyOS/cachyos-calamares/blob/cachyos/src/scripts/enable-ufw), [release announcement](https://www.reddit.com/r/cachyos/comments/1dbvusp/).

For example, with server-side LAN `192.168.1.0/24`, substitute the real trusted client subnet and check existing broad allows and rule order first. Add a separate IPv6 rule for the actual trusted IPv6 prefix if needed; this IPv4 rule does not cover IPv6. [UFW syntax](https://man.archlinux.org/man/ufw.8), [firewalld rich language](https://firewalld.org/documentation/man-pages/firewalld.richlanguage.html).

```sh
sudo ufw allow in from 192.168.1.0/24 to any port 3240 proto tcp
sudo ufw status numbered

# firewalld alternative: choose the zone that actually receives the LAN traffic
sudo firewall-cmd --get-active-zones
sudo firewall-cmd --zone=public --add-rich-rule='rule family="ipv4" source address="192.168.1.0/24" port port="3240" protocol="tcp" accept'
sudo firewall-cmd --permanent --zone=public --add-rich-rule='rule family="ipv4" source address="192.168.1.0/24" port port="3240" protocol="tcp" accept'
sudo firewall-cmd --zone=public --list-all
```

The rich rule alone does not forbid another broader rule, other zones, or IPv6; inspect the complete effective configuration. firewalld's default zone target and services can permit specific inbound services, so **UNCONFIRMED** as a single universal fresh-CachyOS incoming policy for firewalld. UFW application profiles are in `/etc/ufw/applications.d/`; firewalld packaged service XML is in `/usr/lib/firewalld/services/`, local overrides in `/etc/firewalld/services/`. A firewall profile that simply opens port 3240 globally is not LAN-only by itself. [Arch UFW](https://wiki.archlinux.org/title/Uncomplicated_Firewall), [Arch firewalld](https://wiki.archlinux.org/title/Firewalld), [firewalld zones](https://firewalld.org/documentation/zone/).

## 2. Security modules and Secure Boot

CachyOS documents AppArmor setup as optional, including enabling the service and changing the LSM configuration; this supports treating it as an opt-in setup, not assuming enforcing profiles. **UNCONFIRMED** for every desktop edition and SELinux: package presence, kernel command line, active policy, and service state on a fresh current installation. Kernel configuration support alone does not prove a policy is active. Check `cat /proc/cmdline`, `cat /sys/kernel/security/lsm`, `systemctl is-active apparmor`, `aa-status` if installed, and `getenforce`/`sestatus` if installed. [CachyOS AppArmor instructions](https://wiki.cachyos.org/configuration/post_install_setup/), [kernel LSM documentation](https://docs.kernel.org/admin-guide/LSM/index.html), [Arch SELinux](https://wiki.archlinux.org/title/SELinux).

Unix node permissions and systemd restrictions such as `PrivateDevices=`, `DevicePolicy=`, `DeviceAllow=`, mount namespaces, capability bounding and `ProtectKernelTunables=` can independently prevent usbfs or sysfs access. AppArmor or SELinux policy can deny operations even with DAC permission; inspect `journalctl -k` and the effective unit with `systemctl cat`/`systemctl show`. Root normally needs write access to the vhci `attach` attribute; being root does not override an enforcing LSM or unit sandbox. **UNCONFIRMED**: a stock CachyOS profile that specifically blocks VirtualThere or vhci attach. [systemd.exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html), [systemd.resource-control](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html), [kernel vhci sysfs](https://github.com/torvalds/linux/blob/master/drivers/usb/usbip/vhci_sysfs.c).

Secure Boot and lockdown are distinct: upstream and Arch kernels do **not** automatically activate lockdown solely because EFI Secure Boot is on; a distribution can patch or configure different behavior. Check `sbctl status`, `cat /sys/kernel/security/lockdown`, `cat /proc/cmdline`, `cat /proc/sys/kernel/tainted` and `journalctl -k -b | rg -i 'lockdown|verification|signature|xone'`. Lockdown/signature enforcement can reject untrusted third-party modules; sbctl's EFI binary signing does not by itself establish a DKMS module-signing workflow or trusted key. Follow the actual kernel's trusted-key and DKMS signing setup when enforcement is enabled; **UNCONFIRMED** that ordinary CachyOS plus sbctl always activates lockdown or requires signing xone. No source located establishes that lockdown categorically blocks vhci attach itself. [Arch Secure Boot](https://wiki.archlinux.org/title/Unified_Extensible_Firmware_Interface/Secure_Boot), [kernel module signing](https://docs.kernel.org/admin-guide/module-signing.html), [kernel lockdown](https://man.archlinux.org/man/kernel_lockdown.7).

`linux-cachyos-eac` is a distinct case: CachyOS documents its restricted signed-module model, and a 7.3.5 user report says DKMS xone cannot load with the EAC kernel. **UNCONFIRMED** that ordinary user-signed DKMS modules are accepted by that EAC kernel; do not promise this. [CachyOS EAC documentation](https://wiki.cachyos.org/configuration/easy_anti_cheat/), [EAC xone report](https://github.com/CachyOS/linux-cachyos/issues/1162).

## 3. USB device permissions and power

Arch udev guidance rejects shipping rules that rely on Ubuntu-style `plugdev`; the more precise claim is **UNCONFIRMED** that no current CachyOS installation can contain such a group: packages and administrator choices vary. Check `getent group plugdev`. For a logged-in local desktop user, a device-specific `TAG+="uaccess"` grants an ACL through logind to the active local seat; this is unsuitable as the sole permission for a system service or remote/headless user. [Arch udev](https://wiki.archlinux.org/title/udev), [systemd logind](https://www.freedesktop.org/software/systemd/man/latest/systemd-logind.service.html).

For a system service, one approach is a package-supplied sysusers account and dedicated group and an explicit USB-device rule. The following is illustrative; add a serial or stable physical path when the USB device supplies one, and create rules for any *observed* additional product ID. Group access applies to every matching device, and permission to open usbfs is powerful device access. [sysusers.d](https://www.freedesktop.org/software/systemd/man/latest/sysusers.d.html), [udev](https://www.freedesktop.org/software/systemd/man/latest/udev.html).

```text
# /usr/lib/sysusers.d/virtualthere.conf
u virtualthere - "VirtualThere server" / -

# /usr/lib/udev/rules.d/70-virtualthere.rules
SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", ATTR{idVendor}=="045e", ATTR{idProduct}=="02fe", GROUP="virtualthere", MODE="0660"
```

Set `User=virtualthere` and `Group=virtualthere` in the system service, run `systemd-sysusers`, reload udev rules and replug (or carefully trigger the matching device), then verify `id virtualthere`, `udevadm info`, `stat /dev/bus/usb/BBB/DDD`, and the service journal. A process already running before group changes needs a restart. usbfs open permissions do not ensure a busy kernel interface can be claimed, or that service sandboxing and ioctls are permitted. [sysusers.d](https://www.freedesktop.org/software/systemd/man/latest/sysusers.d.html), [Linux usbfs](https://docs.kernel.org/driver-api/usb/usb.html#the-usbdevfs-ioctl), [udev](https://www.freedesktop.org/software/systemd/man/latest/udev.html).

The current CachyOS-Settings repository tree contains several named udev rules, but no USB-named autosuspend rule; this filename/tree inspection is not a full semantic audit of every setting or installed package. **UNCONFIRMED** that no CachyOS component or TLP policy changes USB power settings. Inspect both machines' actual `/sys/bus/usb/devices/<busid>/power/{control,autosuspend_delay_ms}` and udev/TLP settings. For diagnosis, temporarily set that device's `power/control` to `on` on the physical exporter and, separately, the vhci-imported device; verify after re-enumeration. Upstream medusalix xone advertises autosuspend, but CachyOS's v0.5.8 fork explicitly has `.supports_autosuspend = false`; don't extrapolate the old driver behavior to the fork. [CachyOS settings tree](https://github.com/CachyOS/CachyOS-Settings/tree/master/usr/lib/udev/rules.d), [fork source](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/dongle.c), [kernel USB power](https://docs.kernel.org/driver-api/usb/power-management.html).

## 4. Xbox adapter and xone

The fork's USB ID table explicitly includes Microsoft `045e:02e6` and `045e:02fe`. Its README describes support for wireless adapters, while `xpad` covers Xbox controller protocols and older 360 receivers; **UNCONFIRMED** by a complete modalias and running-kernel binding test that no alternate mainline driver supports `02fe` in every Linux 7.x build. xone is the practical packaged choice, not proof that every other driver is impossible. **UNCONFIRMED**: a merged mainline GIP/xone driver supporting this dongle in the exact target Linux 7.3.9; verify with that kernel's source and `modprobe -c`/`modinfo` rather than asserting a negative from a search. [fork ID table](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/dongle.c), [fork README](https://github.com/dlundqvist/xone), [Linux xpad](https://github.com/torvalds/linux/blob/master/drivers/input/joystick/xpad.c), [CachyOS EAC report](https://github.com/CachyOS/linux-cachyos/issues/1162).

```sh
uname -r
sudo pacman -Syu linux-cachyos-headers xone-dkms xone-dongle-firmware
# For linux-cachyos-lts use linux-cachyos-lts-headers instead;
# install matching headers for every kernel you actually boot.
dkms status
modinfo xone-dongle
sudo modprobe xone-dongle
journalctl -k -b | rg -i 'xone|firmware|module verification|lockdown'
```

Package names should be verified against the installed kernels and configured repositories. `xone-dkms` depends on DKMS and firmware; headers corresponding to the kernel being built are required. DKMS status, actual module load and device binding are the test; **UNCONFIRMED** that this specific fork and CachyOS 7.3.9/6.18.68 build successfully with each clang/LTO configuration. Do not substitute generic Arch headers. [CachyOS xone package](https://packages.cachyos.org/package/cachyos/any/xone-dkms), [CachyOS headers guidance](https://wiki.cachyos.org/configuration/kernel/), [DKMS](https://wiki.archlinux.org/title/Dynamic_Kernel_Module_Support).

xpad can compete with xone for supported *wired* Xbox controllers; the fork's installation material discusses conflicts. xpadneo is for Bluetooth HID, not the proprietary USB wireless adapter; xow is an older userspace dongle driver and should not simultaneously own the device. Do not blindly blacklist xpad or xpadneo for every machine: inspect `lsusb -t`, `readlink /sys/bus/usb/devices/<busid>:1.0/driver`, `lsmod`, and stop/remove the conflicting owner only if observed. If xpad conflicts on a wired controller, an admin can add `blacklist xpad` to a local modprobe config and regenerate initramfs if it is included there; this affects other xpad-supported devices. [xone README](https://github.com/dlundqvist/xone), [xpadneo README](https://github.com/atar-axis/xpadneo), [xow README](https://github.com/medusalix/xow), [Arch module blacklisting](https://wiki.archlinux.org/title/Kernel_module#Blacklisting).

In the **packaged fork v0.5.8**, probe explicitly avoids `usb_reset_device()` because its source comments say cold firmware startup disconnects the chip; warm boot may retain firmware in RAM. Firmware is requested and the load routine has a warm-firmware reset path; therefore do not claim a complete firmware upload on *every* plug. Older medusalix code does call `usb_reset_device()` on probe. Fork MT76 uses vendor control requests and bulk commands, with a 1000 ms USB operation timeout, and describes a cold-start disconnect after starting the MCU. **UNCONFIRMED** exact firmware image size, whether PID changes on this exact adapter, and whether a given physical reset gets forwarded over vhci/USB/IP/Android. `02e6` and `02fe` are identified in the source as older and newer dongle IDs, not evidence that one transforms into the other. [fork dongle v0.5.8](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/dongle.c), [fork MT76 v0.5.8](https://github.com/dlundqvist/xone/blob/v0.5.8/transport/mt76.c), [older medusalix source](https://github.com/medusalix/xone/blob/master/transport/dongle.c).

Firmware filenames changed across driver versions; one distribution issue documents missing `xone_dongle_02fe.bin` and `02e6` firmware. Use matching CachyOS packages and inspect journal and `/usr/lib/firmware`; do not rename files indiscriminately. **UNCONFIRMED**: a credible reproducible xone + Xbox adapter success or failure specifically through VirtualHere or stock USB/IP, measured latency budget, firmware startup behavior through this project's Android backend, or requirement to forward `SET_CONFIGURATION` in this exact path. Test using usbmon on both ends, capture VID/PID, busid and device events before/after firmware startup, and exercise pairing, reconnect and unplug. [Firmware issue](https://github.com/NixOS/nixpkgs/issues/471331), [usbmon documentation](https://docs.kernel.org/usb/usbmon.html), [Linux USB/IP protocol](https://www.kernel.org/doc/html/latest/usb/usbip_protocol.html).

## 5. Arch usbip and vhci

The Arch usbip file list includes `/usr/bin/usbip`, `/usr/bin/usbipd`, `/usr/lib/systemd/system/usbipd.service`, and `/usr/lib/modules-load.d/usbip.conf`. `usbipd.service` is the kernel `usbip-host` exporter daemon, not VirtualThere's userspace usbfs server; usbipd exports devices explicitly bound with `usbip bind`. The cited index lists 7.2.2, while the caller independently observed 7.3.9; **UNCONFIRMED** this exact 7.3.9 file list without inspecting its archive. [Arch file list](https://archlinux.org/packages/extra/x86_64/usbip/files/), [usbipd manual](https://man.archlinux.org/man/extra/usbip/usbipd.8.en), [Arch USB/IP](https://wiki.archlinux.org/title/USB/IP).

Known recent examples: a vhci status NULL dereference was fixed upstream in 7.2 and 6.18.53, both earlier than the supplied version numbers, subject to downstream patch provenance. A proposed October stale-URB/reattach fix and December early-completion/unlink lifetime fixes report other issues, but **UNCONFIRMED** merge status and applicability to either exact installed kernel. A proposed unlink timeout covers stopped/unresponsive peers. Do not infer that a reported bug is fixed or exploitable in a specific CachyOS binary from a patch submission alone. [CVE notice](https://lists.openwall.net/linux-cve-announce/2026/09/24/171), [reattach patch](https://lkml.iu.edu/hypermail/linux/kernel/2610.2/14082.html), [December patch](https://lore-kernel.gnuweeb.org/linux-usb/20261212021421.35-1-shxzhaosr%40163.com/T/), [unlink timeout patch](https://lists.openwall.net/linux-kernel/2026/11/27/1983).

Arch's documented stock workflow loads vhci and manually attaches; **UNCONFIRMED** a standard Arch-provided auto-reattach client unit in the package (the cited file list contains no such unit). A project-specific systemd service with network availability ordering, bounded retry/backoff, explicit detach/settling, stable device selection and status visibility is reasonable engineering; `network-online.target` alone does not guarantee the remote server is reachable. Avoid duplicate imports and account for changing bus IDs and already-in-use devices. [Arch USB/IP](https://wiki.archlinux.org/title/USB/IP), [systemd network-online guidance](https://systemd.io/NETWORK_ONLINE/).

## 6. Packaging

Arch's Rust packaging guide uses `makedepends=(cargo)`, `cargo fetch --locked --target host-tuple` in `prepare()`, and `cargo build/test --frozen` later. It recommends `RUSTUP_TOOLCHAIN=stable` and `CARGO_TARGET_DIR=target` to neutralize user-local overrides outside clean chroots; a checked-in toolchain file may make the former unnecessary. Select workspace packages/features explicitly based on actual build requirements, not blindly `--all-features`, and respect native library dependencies and licensing. [Arch Rust packaging](https://wiki.archlinux.org/title/Rust_package_guidelines).

```bash
prepare() {
  cd "$srcdir/$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable
  cargo fetch --locked --target host-tuple
}
build() {
  cd "$srcdir/$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable CARGO_TARGET_DIR=target
  cargo build --frozen --release -p vt-cli
}
check() {
  cd "$srcdir/$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable CARGO_TARGET_DIR=target
  cargo test --frozen -p vt-cli
}
package() {
  cd "$srcdir/$pkgname-$pkgver"
  install -Dm755 target/release/virtualthere "$pkgdir/usr/bin/virtualthere"
  install -Dm755 target/release/virtualthere-server "$pkgdir/usr/bin/virtualthere-server"
}
```

This is a fragment, not a tested PKGBUILD: add metadata, pinned release source/checksum, correct build dependencies, license and any runtime assets, and verify which workspace tests and binary targets apply. The guide recommends disabling makepkg LTO for mixed Rust/C/C++ packages when incompatible; do not make `options=(!lto)` an unconditional rule for all Rust. Use a clean Arch chroot and `namcap` on both PKGBUILD and built package, then test install, upgrade, removal, user creation, permissions and service startup. [Rust guide LTO](https://wiki.archlinux.org/title/Rust_package_guidelines), [clean chroot](https://wiki.archlinux.org/title/DeveloperWiki:Building_in_a_clean_chroot), [namcap](https://wiki.archlinux.org/title/Namcap).

Install package-owned system units to `/usr/lib/systemd/system/`, sysusers definitions to `/usr/lib/sysusers.d/`, udev rules to `/usr/lib/udev/rules.d/`, and optional modules-load entries to `/usr/lib/modules-load.d/`; administrator overrides belong in `/etc` as defined by the respective mechanisms. A package-supplied modules-load file is a policy decision, not a prerequisite if the module is loaded another reliable way. Avoid enabling services, opening firewalls, or granting access to all USB devices silently on install. [systemd unit paths](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html), [sysusers](https://www.freedesktop.org/software/systemd/man/latest/sysusers.d.html), [udev](https://www.freedesktop.org/software/systemd/man/latest/udev.html), [modules-load.d](https://www.freedesktop.org/software/systemd/man/latest/modules-load.d.html).
