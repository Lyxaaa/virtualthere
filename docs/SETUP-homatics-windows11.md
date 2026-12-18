# Setup guide: Homatics Box R 4K Plus + Xbox Wireless Adapter + Windows 11 PC

Goal: the Xbox Wireless Adapter plugged into the Android TV box (no root) shows up in your Windows
11 gaming PC, so controllers paired at the TV box play games on the PC.

```
 controller ~~radio~~> [Xbox Wireless Adapter] --USB--> [Homatics box: VirtualThere app] ==LAN, USB/IP, TCP 3240==> [Windows PC: usbip-win2] -> game
```

> **Read this first.** This exact combination has **not been tested** by us. The pieces have
> been tested separately (the server engine against a real Linux kernel, the Android app compiled and
> inspected), but nobody has yet run the app on a Homatics box, imported an Xbox adapter on Windows
> 11, or measured latency. Expect to try, send back what the tools print, and iterate.
> The research behind the steps, with its sources and caveats, is in
> [research-setup.md](research-setup.md).
>
> usbip-win2 installs **kernel drivers** and upstream recommends a **System Restore point** first.
> The installer script offers to create one; say yes. There are reports of blue screens with some
> devices on some Windows 11 builds (not this adapter, not necessarily this version), so do not do
> this on a PC you cannot afford to repair.
>
> USB/IP has **no password and no encryption**. Use it on a trusted home network only.

Time needed: about 30 minutes, plus one PC reboot. You need: the TV remote, the PC, both on the
same network, and the adapter.

All PowerShell commands below are run from the `setup\windows` folder of this repository; see
[setup/windows/README.md](../setup/windows/README.md) for how to get the files and for the
`Set-ExecutionPolicy -Scope Process Bypass` / `Unblock-File` step.

---

## A. Network preparation

- [ ] **Ethernet on both ends if you can.** Cable the box and the PC to the router (or the same
      switch). Wi-Fi works but adds jitter, and the controller already adds its own radio hop.
      If you must use Wi-Fi, use 5 GHz and keep the PC wired at least.
- [ ] **Give the box a fixed address** (DHCP reservation in the router). Find the box's **Ethernet**
      MAC address on the TV: *Settings > Device Preferences > About > Status* (or *Settings > Network
      & Internet > Ethernet*). It differs from the Wi-Fi MAC. In the router's DHCP/LAN page reserve
      an IP for that MAC (router menus differ), reconnect the box, and write the IP down:
      `192.168.1.___`. Everything below uses it as `<box-ip>`.
- [ ] **Same network.** PC and box must be on the same subnet (no guest network, no "AP/client
      isolation" on the Wi-Fi). Windows normally lets outgoing TCP 3240 through without any firewall
      change.
- [ ] **Stop the box from sleeping while you play.** On the TV:
      *Settings > Device Preferences > Power* or *Energy saver* (newer layouts: *System > Power &
      Energy*): set screen-off/sleep timers to the longest value or *Never* where offered, and check
      *Screen saver* separately. Menu names differ per firmware, and no source guarantees that the
      server survives the box's standby modes, so test this later (see D).
- [ ] **HDMI-CEC.** If the box turns off when the TV does (*Settings > Device Preferences > HDMI
      CEC / Device auto power off*), the server stops with it. Disable the "TV off turns the box
      off" option if you want the adapter to stay reachable.

## B. On the TV box

### B1. Turn on Developer options

- [ ] *Settings > Device Preferences > About > Build* (or *System > About > Android TV OS build*):
      press **OK seven times** until "You are now a developer" appears.
- [ ] Go back and open **Developer options** (*Device Preferences > Developer options* on Android
      TV 11/12 style menus; *System > Developer options* on newer Google TV style menus).
- [ ] Turn on **USB debugging**, and then whichever network option the box offers:
  - **Network debugging** (or "ADB over network"): turn it on. It shows an address such as
    `192.168.1.50:5555`. Use that port with `-Port`.
  - **Wireless debugging** (Android 11+): turn it on, and see the pairing steps in B2.
  - Neither exists: use the no-ADB install in B2 option 2 or 3.

  Homatics' exact menu is unverified; names above come from stock Android TV. If your menu differs,
  look for anything with "debugging" and tell us what you found.

### B2. Install the VirtualThere app

Pick one.

**Option 1: with the script (recommended).** On the PC:

```powershell
.\Install-VirtualThereApk.ps1 -Box <box-ip>
```

It finds or installs `adb`, fetches the APK (from this checkout's `dist\` folder, or with the GitHub
CLI from release `v0.1.0`; the repository is private, so run `gh auth login` first or pass `-Apk`
with a file you downloaded from the release page while logged in), connects, installs, starts the
app, and checks that the box declares `android.hardware.usb.host`.

- If the TV shows **"Allow USB debugging?"**, accept it with the remote (tick *Always allow from
  this computer*). The script waits for you.
- If the connection is **refused** and the box only has *Wireless debugging*: on the TV choose
  *Pair device with pairing code*; it shows `IP:PAIRPORT` and a 6-digit code. Then:

  ```powershell
  adb pair <box-ip>:<PAIRPORT> <code>
  ```

  Go back one screen: the main *Wireless debugging* screen shows a *different* port. Run the script
  with `-Port <that port>` (add `-PairPort <PAIRPORT> -PairCode <code>` to let the script do the
  pairing). That port changes whenever Wireless debugging is switched off and on.

**Option 2: Downloader app / network transfer, no PC tools.** Install **Downloader** (by AFTVnews)
from the TV's app store, allow it under *Settings > Apps > Security & restrictions > Install
unknown apps*, and enter a direct URL to the APK. The GitHub release is private, so a plain release
URL will not work without a login: host `virtualthere-server.apk` yourself (for example a file on a
PC you serve with `python -m http.server` on your LAN) and enter `http://<pc-ip>:8000/virtualthere-server.apk`.

**Option 3: USB stick.** Copy `virtualthere-server.apk` to a USB stick, plug it into the box, open
it with a TV file manager app, and allow *Install unknown apps* for that file manager when Android
asks. (The adapter needs a port too: use a hub, or unplug the stick afterwards.)

### B3. Grant USB access and share the adapter

- [ ] Open **VirtualThere Server** from the launcher. The server starts at once; the box's IP and
      port appear at the top. Check that the IP is the reserved one.
- [ ] Plug the **Xbox Wireless Adapter** into a USB port of the box (a port on the box itself, not
      through a cheap hub).
- [ ] Android asks which app should open for the device. Choose **VirtualThere** and tick
      **"Always open VirtualThere when this device is connected"** / **"Use by default for this USB
      device"**. That is what lets Android grant access again by itself after the adapter
      re-enumerates (the adapter's firmware upload may cause one).
- [ ] In the app select the adapter and press **Diagnose** (it only works while the device is not
      shared). It tests every operation the server needs and prints the result of each. A pass with
      all steps `ok` is the good outcome. **Save the output** for the report (D): the app has no export button,
      so either read it off the screen into a photo, or on the PC run
      `adb -s <box-ip>:<port> logcat -d -s VirtualThere > vt-diag.txt` right after pressing Diagnose (the report
      is also written to logcat), or take a screenshot with
      `adb -s <box-ip>:<port> shell screencap -p /sdcard/diag.png` and `adb -s <box-ip>:<port> pull /sdcard/diag.png`.
- [ ] Press **Share**. Answer the Android USB permission dialog with **OK**, again ticking **Use by
      default for this USB device** if shown. The device now says `Shared as busid 1-N`.
- [ ] Make sure **Auto** is on (Share turns it on): it re-shares the device whenever it comes back.
- [ ] Optional: **Start on boot**. Android 12+ may refuse to start the service from the background
      after a reboot; then the app posts a notification and opening it once starts the server.

The main screen now shows the exact commands for the PC, including the one-liner of the setup kit.

## C. On the Windows 11 PC

### C1. Run the doctor first

```powershell
.\Test-VirtualThere.ps1 -Box <box-ip>
```

At this point it should say usbip-win2 is not installed (FAIL) and reach the box (PASS on TCP 3240
and the device list shows the Xbox adapter). If the box part fails, fix that first with the advice
printed under it.

- [ ] Box reachable on TCP 3240, adapter in `usbip list -r`.

### C2. Install usbip-win2

```powershell
.\Install-UsbipWin2.ps1
```

It asks for administrator rights, downloads the latest release (0.9.8.1 at the time of writing),
prints and checks its SHA-256 against GitHub's digest and its Authenticode signature, offers a
restore point, warns that installing **restarts the USB hubs** (your USB keyboard and mouse may
blink for a few seconds, so be ready for that), then installs `usbip.exe`, the driver and the
GUI.

- [ ] Restore point created (or you chose to go without).
- [ ] Installer exit code 0.
- [ ] **Reboot Windows** (the drivers load at boot).

If Secure Boot is on, that is fine: the usbip-win2 release drivers are Microsoft-signed. Do not turn
on test signing.

### C3. Connect

After the reboot, open **PowerShell as Administrator** in `setup\windows`:

```powershell
.\Connect-VirtualThere.ps1 -Box <box-ip> -Watch
```

It checks TCP 3240, lists the box's devices, picks the Xbox adapter (`045e:02fe` or `045e:02e6`)
by itself, attaches it, shows `usbip port` and checks Device Manager. With `-Watch` it keeps
running: when the device vanishes (adapter re-enumerated, box rebooted, network blip) it attaches
again with a growing delay until you press Ctrl+C. Without `-Watch` it attaches once and exits.

Optional switches:

| Switch | Does |
|---|---|
| `-Persist` | Stashes the attached port so Windows re-attaches it at every boot (`usbip port --stash <port>`). This **replaces** whatever was stashed before. |
| `-FastReattach` | Shortens the usbip-win2 driver's own retry timers (3 s first delay, 30 s maximum, up to 1000 attempts) in `HKLM\SYSTEM\CurrentControlSet\Services\usbip2_ude\Parameters`. Needs Administrator and a **reboot** to take effect. `-ResetReattach` restores upstream defaults (30 s / 480 s / 20). Note that upstream says the first retry after an *established* session drops is always 30 s; `-Watch` is what reacts faster. |
| `-BusId 1-1` | Attach that bus id instead of auto-detecting the adapter. |

- [ ] `usbip port` lists the adapter with `-> usbip://<box-ip>:3240/1-N`.

### C4. Check Device Manager

- [ ] Open Device Manager (Win+X > Device Manager). The adapter should appear as **Xbox Wireless
      Adapter for Windows** (under *Network adapters*) with no warning icon.
- [ ] If it shows **XBOX ACC** or an unknown device under *Other devices*, Windows has no driver for
      it yet: *Settings > Windows Update > Advanced options > Optional updates > Driver updates*,
      install the Xbox / Microsoft adapter driver, or run `pnputil /scan-devices`. As a last resort
      search the Microsoft Update Catalog for the hardware ID `USB\VID_045E&PID_02FE` (or `PID_02E6`).
      Do not install random third-party driver packs.

### C5. Pair the controller (at the box!)

The adapter's radio and its pairing button are **at the TV box**, not at the PC.

- [ ] Press the small **button on the adapter** (the one plugged into the box). Its light blinks.
- [ ] Within about 20 seconds hold the **pairing button on the controller** (top edge, next to the
      USB-C/charging port) until its Xbox light flashes quickly.
- [ ] The light turns steady when paired. Check *Settings > Bluetooth & devices > Devices* on the PC
      or any game with controller support.

After that, from the PC's point of view the adapter is just another USB device; the controller
reconnects to the adapter by itself when you switch it on (as long as the import stays up).

### C6. Soak test (do not skip)

- [ ] Play 15 minutes. Is input smooth? Note the felt latency (D lists what to send).
- [ ] Turn the TV off and on with the box idle. Does the PC still see the adapter? (`-Watch` shows
      whether it had to re-attach.)
- [ ] Unplug and replug the adapter at the box. Does `-Watch` bring it back by itself?
- [ ] Reboot the box. Does the app start (open it once if not) and does `-Watch` re-attach?
- [ ] Leave it overnight with the screen off and look at the Watch log in the morning.

---

## D. If it does not work

Run the doctor and send back what it prints:

```powershell
.\Test-VirtualThere.ps1 -Box <box-ip> -Copy       # copies the summary to the clipboard
```

**Send us, in this order:**

1. The doctor summary (the block between `BEGIN`/`END`; it contains your box IP).
2. The app's **Diagnose** output (photo/screenshot, or the logcat command in B3).
3. The app **Log** at the bottom of the main screen, or `adb -s <box-ip>:<port> logcat -d -s VirtualThere > vt-log.txt`.
4. `& 'C:\Program Files\USBip\usbip.exe' port` and `... list -r <box-ip>` output.
5. Device Manager: the adapter's entry, *Properties > General* (device status text / error code)
   and *Details > Hardware Ids*.
6. What you did right before it failed, and whether the controller's light did anything.

### Troubleshooting table

| Symptom | Likely cause | What to do |
|---|---|---|
| `Cannot reach <box>` / TCP 3240 times out | Wrong IP, box asleep, different subnet, Wi-Fi client isolation | Check the IP in the app, wake the box, put both on the same LAN, give the box a DHCP reservation. |
| TCP 3240 "connection refused" | App/server not running | Open VirtualThere on the TV; the button should say "Stop server". Check the port in the app. |
| `usbip list -r` shows **no devices** | Adapter not shared | In the app select the adapter and press **Share**; answer the permission dialog. Plug the adapter into a port directly on the box. |
| App says **USB permission denied** / `openDevice returned null` | Dialog declined, or permission lost after re-enumeration | Press Share again, answer OK, tick **Use by default for this USB device**. If it keeps asking, unplug and replug the adapter and choose "Always open VirtualThere". |
| Diagnose shows `EACCES` / `EPERM` on a step | The box's kernel or SELinux policy blocks that operation for apps | Send the Diagnose output: which step fails decides what can be done. This is the main unknown of the whole project. |
| Android says nothing about USB host / "does not declare USB host support" | The box omits the feature flag though the ports work | Ignore the flag and run **Diagnose**; that is the real test. |
| `attach` fails: access denied / driver | PowerShell not elevated, or the PC was not rebooted after installing | Run as Administrator; reboot; run the doctor. |
| `attach` fails: device busy / already attached | The adapter is imported elsewhere (another PC, or a stale port here) | `usbip port` and `usbip detach -p <n>`; check "Attached client" in the app. |
| Attach "fails" but later works by itself | usbip-win2 retries in the background | Normal; `usbip attach -r <box-ip> -b <id> --stop` cancels retries. |
| Adapter appears as **XBOX ACC** / unknown device | Windows has not installed a driver for it yet | C4: optional driver updates, `pnputil /scan-devices`, Update Catalog by hardware ID. |
| Device Manager shows an error code on the adapter | Driver started but the adapter did not initialise over USB/IP | Send the error code + Diagnose + app log. Replug the adapter at the box and run `-Watch` again. |
| Controller will **not pair** | Pairing button pressed on the wrong thing, or the adapter is not initialised | The button on the adapter at the box, then the controller button, within ~20 s. Check Device Manager is clean first. Hold the controller button, not a tap. |
| Controller pairs but input is dead | Driver initialised but data not flowing | Send the doctor summary and app log; note whether the adapter light reacted. |
| Works, then **drops after a while** | Box standby / screen saver / HDMI-CEC / Wi-Fi power save / network blip | Section A (power, CEC, Ethernet). `-Watch` re-attaches; send the Watch log with timestamps. |
| Drops, and re-attach takes minutes | Driver retry timers (30 s first retry, growing to 8 min) | Keep `-Watch` running; optionally `-FastReattach` and reboot. |
| Dropped adapter does not come back | The server lost USB permission after re-enumeration, or the bus id changed | In the app press Share again; tick "use by default". The log shows the new bus id. |
| **Latency**: input feels late | Wi-Fi, a busy network, zero-copy vs low-latency mode, the controller radio | Use Ethernet on both ends. Try `usbip.exe attach ... --receive-mode low-latency` by hand (benchmark; the default is zero-copy). Tell us how it feels and whether other things (Wi-Fi, downloads) change it. |
| App not running after the box reboots | Android 12+ blocks background starts | Open it once after power-up, or use **Start on boot** and accept the notification. |
| `Install-VirtualThereApk` says unauthorized | The "Allow USB debugging?" prompt was missed | Accept it on the TV with the remote and run the script again. In Developer options, *Revoke USB debugging authorizations* gives you a fresh prompt. |
| `INSTALL_FAILED_UPDATE_INCOMPATIBLE` | A copy signed with another key is installed | `adb uninstall dev.virtualthere.server` and install again (loses the app's settings). |

### Known limits to keep in mind

- Isochronous transfers are not implemented, so headset audio through the adapter will not work yet.
- Windows reports 8 controllers as Microsoft's maximum for the adapter; nothing says this
  USB/IP setup reaches that.
- usbip-win2 has a report of an Xbox controller attaching without working input; whether the
  *adapter* initialises over USB/IP is exactly what this first test is for.
- Whether pairings survive a re-enumeration of the adapter is unknown.

## E. Checking the kit itself

The scripts are parsed, linted with PSScriptAnalyzer (including compatibility with Windows
PowerShell 5.1 and 7) and the parsing logic is unit-tested with Pester, all in a container:

```sh
setup/windows/tests/validate.sh
```

The Windows-only parts (installer, driver checks, registry, Authenticode) could not be run on the
Linux host and are exercised for the first time on your PC; tell us if a script misbehaves.
