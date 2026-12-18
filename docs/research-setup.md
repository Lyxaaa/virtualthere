# VirtualThere owner setup research

Checked 2026-12-18. Sources are linked beside claims. This is desktop research: the Homatics firmware, the APK, the Xbox adapter and Windows client were not tested together. See [research-xbox-android.md](research-xbox-android.md) for device and protocol background.

## Answers first

- The [latest stable usbip-win2 release](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1) is **0.9.8.1**, published 2026-09-27. Its only binary assets are `USBip-0.9.8.1-x64.exe` and `USBip-0.9.8.1-arm64.exe`; use x64 for the gaming PC. It is an elevated Inno Setup installer; the client driver is a fixed component. The signed release targets normal Windows configurations without enabling test signing, but verify the actual installed package and Secure Boot on the PC.
- The default CLI and GUI are `C:\Program Files\USBip\usbip.exe` and `C:\Program Files\USBip\wusbip.exe`. `list -r`, `attach -r -b`, `port`, and `detach -p` work as below. Current usbip-win2 **does retry after a disconnection** and can stash devices for driver startup; old release notes saying otherwise are obsolete. Retries are finite by default, and depend on the server exporting the same bus ID and closing the imported socket on device loss.
- A common Android TV path is **Settings > Device Preferences > About > Build**, press OK seven times, then **Device Preferences > Developer options**. Newer menus may say **System > About > Android TV OS build**. Do not assume `adb connect IP:5555` works merely because USB debugging is enabled: use the TV's actual network debugging option or Android 11+ Wireless debugging pairing where provided. Homatics-specific behavior is unverified.
- Official ADB is in [Google Platform Tools](https://developer.android.com/tools/releases/platform-tools); `winget install --id Google.PlatformTools --exact` is an alternative. Find `adb.exe` with `Get-Command adb` or `where.exe adb`, rather than assuming its winget path.
- After Windows imports the adapter and loads its driver, pair by pressing the **physical button on the adapter at the TV box**, then the controller's pair button. Microsoft's stated maximum is eight controllers, not a guarantee that this particular USB/IP setup supports eight.
- Windows normally allows outbound TCP 3240 without a new firewall rule. Prefer Ethernet, reserve the box's address in the router, and test screen saver, standby and HDMI-CEC separately: no source establishes that this server will survive all Homatics sleep states.

## 1. Windows client installation and signatures

[GitHub API latest release](https://api.github.com/repos/vadimgrn/usbip-win2/releases/latest) returned the stable tag and exactly these release assets:

- [USBip-0.9.8.1-x64.exe](https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/USBip-0.9.8.1-x64.exe)
- [USBip-0.9.8.1-arm64.exe](https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/USBip-0.9.8.1-arm64.exe)

The release links a [Microsoft Hardware Certification Report](https://partner.microsoft.com/en-us/dashboard/hardware/Driver/DownloadCertificationReport/82862560/14450697345440267/1152921505701981546). Upstream says its release drivers are WHLK-certified or Microsoft-attestation-signed and supports Windows 10 x64 1903 onward and Windows 11. This supports Secure Boot on/test signing off for a genuine compatible release package; it is not a measurement on this PC and does not extend to unofficial or test builds. [Project README](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/README.md); [Microsoft driver signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/kernel-mode-code-signing-requirements--windows-vista-and-later-).

The [tagged Inno Setup script](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/userspace/innosetup/setup.iss) sets `PrivilegesRequired=admin`, `DefaultDirName={autopf}\USBip` and `AlwaysRestart=yes`. Components `main` and `client` are **fixed**; `gui`, `sdk`, and `pdb` are optional. `client` installs the UDE and upper-filter drivers, so do not treat it as an omitted optional driver. For example, from an elevated PowerShell, after verifying the downloaded file:

```powershell
$installer = 'C:\Users\Public\Downloads\USBip-0.9.8.1-x64.exe'
$p = Start-Process -FilePath $installer -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/COMPONENTS=main,client,gui','/LOG=C:\Users\Public\usbip-install.log') -Wait -PassThru
$p.ExitCode
```

`/NORESTART` defers the restart, it does not remove the need to restart; follow the installer's result and restart before use. GUI selection is optional. See [Inno command-line options and exit codes](https://jrsoftware.org/ishelp/topic_setupcmdline.htm). Upstream warns installation restarts USB 3 hubs and connected devices, and recommends creating a restore point. A silent install is still elevated and may interrupt USB peripherals.

Example PowerShell for querying, selecting the exact x64 executable, and inspecting metadata rather than trusting an arbitrary first asset:

```powershell
$release = Invoke-RestMethod 'https://api.github.com/repos/vadimgrn/usbip-win2/releases/latest'
$asset = @($release.assets | Where-Object { $_.name -match '^USBip-[0-9.]+-x64\.exe$' })
if ($asset.Count -ne 1) { throw 'Expected exactly one x64 installer; inspect the release manually.' }
$release | Select-Object tag_name, published_at, html_url
$asset | Select-Object name, browser_download_url, digest
$installer = Join-Path $env:TEMP $asset[0].name
Invoke-WebRequest -Uri $asset[0].browser_download_url -OutFile $installer
Get-FileHash $installer -Algorithm SHA256
Get-AuthenticodeSignature $installer | Format-List Status, StatusMessage, SignatureType, SignerCertificate, TimeStamperCertificate
```

If GitHub supplies a `sha256:` asset digest, compare it to the local hash; the digest and binary come from the same service and do not independently authenticate the publisher. `Valid` is a useful Windows trust check, not proof the downloaded binary is the intended release: inspect publisher/certificate and release identity. The source of an installer signature and Microsoft signature on its drivers may differ; do not assume the installer itself has a Microsoft signer or that its Authenticode status must equal the driver's. Historical [0.9.7.2 release notes](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.7.2) explicitly distinguished test-certificate executables from Microsoft-signed drivers; that historical statement alone does not establish the 0.9.8.1 executable signature.

For the installed driver files, use Device Manager > View > Devices by driver / driver properties and `pnputil /enum-drivers /files` to identify the actual installed package and driver store path; then run:

```powershell
Get-AuthenticodeSignature 'C:\Windows\System32\drivers\usbip2_ude.sys' | Format-List Status, StatusMessage, SignatureType, SignerCertificate
Get-AuthenticodeSignature 'C:\Windows\System32\drivers\usbip2_filter.sys' | Format-List Status, StatusMessage, SignatureType, SignerCertificate
Confirm-SecureBootUEFI
bcdedit /enum '{current}'
```

Names are from the [tagged driver packages](https://github.com/vadimgrn/usbip-win2/tree/v.0.9.8.1/drivers); confirm paths on the actual machine. `Confirm-SecureBootUEFI` needs an appropriate UEFI system and elevation; `bcdedit` shows boot configuration, and an absent `testsigning` entry generally means the default is off. `Get-AuthenticodeSignature` can report a catalog signature where Windows finds one. A missing embedded signature or `NotSigned` on a standalone `.sys` is **not by itself** proof its PnP package is untrusted: driver packages may be signed through a `.cat` catalog. Inspect the installed package and its catalog, Device Manager's driver signer and, where available, Windows SDK SignTool `signtool verify /kp /v /c <package.cat> <file.sys>`; check the matching catalog rather than a random `.cat`. See [Microsoft catalog-signature guidance](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/catalog-files) and [Get-AuthenticodeSignature](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/get-authenticodesignature).

## 2. Current CLI, persistence and recovery

The authoritative [0.9.8.1 command parser](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/userspace/usbip/usbip.cpp) defines these commands (replace examples with the real server address and bus ID):

```powershell
$usbip = 'C:\Program Files\USBip\usbip.exe'
& $usbip list -r 192.168.1.50
& $usbip attach -r 192.168.1.50 -b 1-1
& $usbip port
& $usbip detach -p 1       # use the actual local virtual port
& $usbip detach --all       # affects every imported device
```

Bus ID comes from `list`, not the Windows virtual port. Global `-t`/`--tcp-port` changes the server port; attach also has `-t`/`--terse`, scoped to the subcommand, to print the assigned port. `attach --once` prevents starting automatic attach attempts when initial connection fails. `--receive-mode zero-copy` is default; `low-latency` is available but should be benchmarked before recommending. `--serial` sets a device serial override; the [release notes](https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1) say setting serial had been broken since 0.9.8.0, fixed by a later commit, so do not depend on it in 0.9.8.1 without testing.

Persistent settings are a snapshot, not an additive operation:

```powershell
& $usbip port --stash       # replaces saved list with ALL currently imported devices
& $usbip port --stash 1     # replaces it with only the listed currently imported port(s)
& $usbip list --stashed
& $usbip attach --stashed
& $usbip attach -r 192.168.1.50 -b 1-1 --stop
& $usbip attach --stop-all
```

`--persistent` is an alias for `--stash` on `port` and `--stashed` on `list`/`attach`. Stashing an empty selection saves an empty list, clearing previous entries. The data are under `HKLM\SYSTEM\CurrentControlSet\Services\usbip2_ude\Parameters`, value `PersistentDevices`; devices are attached when the driver loads. [Upstream automatic reattachment guide](https://github.com/vadimgrn/usbip-win2/wiki/How-automatic-reattachment-works), [tagged port implementation](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/userspace/usbip/port.cpp).

When an established imported connection closes or a network error is detected, the tagged driver initiates removal of the virtual USB device and queues reattachment; Windows sees a device disconnect and later a fresh arrival if reattach succeeds. It is not an uninterrupted USB session, and the local port may change. Initial attach failure also normally schedules retries; `--once` changes the initial-failure behavior. The [current wiki](https://github.com/vadimgrn/usbip-win2/wiki/How-automatic-reattachment-works) says the first retry after disconnect is 30 seconds, subsequent delays grow 1.5x to an 8-minute default ceiling, with 20 attempts by default. `ReattachFirstDelay`, `ReattachMaxDelay`, `ReattachMaxAttempts` are driver parameters; zero attempts disables retry. Stop pending attempts with the attach stop commands; `detach` is not a substitute. Older 0.9.5-era descriptions that say no reconnect after an established session are superseded. Server/device loss must actually result in socket closure or an error recognized by the client; a hung connection may take longer to detect. VirtualThere must re-export the same bus ID, regain USB access and allow import; a changed bus ID or missing permission prevents recovery. Test the actual path.

The tagged CLI maps an unsuccessful command to `EXIT_FAILURE` (normally 1) and successful completion to 0, while argument parser/help paths have their own CLI11 results. `$LASTEXITCODE` is useful, but no complete stable, device-specific numeric exit-code contract was found; inspect output and `port`, and do not treat a scheduled retry as proof of attachment. [Implementation](https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/userspace/usbip/usbip.cpp).

Windows 11 25H2: [issue #180](https://github.com/vadimgrn/usbip-win2/issues/180) reports BSOD on 0.9.7.8 with one WinUSB vendor device; [issue #181](https://github.com/vadimgrn/usbip-win2/issues/181) reports crashes involving a USB audio path. These are reports for particular devices/versions, not proof that 0.9.8.1 or this adapter fails; the current release itself cautions about regressions after many changes. No general 24H2/25H2 incompatibility or exact-combination success was established. Restore point and staged testing are warranted.

## 3. Homatics Android TV setup and APK installation

For Android TV-style menus, select **Settings > Device Preferences > About > Build**, press remote OK seven times, then return to **Device Preferences > Developer options > Debugging > USB debugging**. Some Android TV/Google TV builds use **Settings > System > About > Android TV OS build**, then **System > Developer options**. Labels and availability vary with firmware; the 11/12/14 version numbers do not prove a particular Homatics menu. Google's [Android TV debugging guide](https://developer.android.com/training/tv/get-started/using-adb) and [developer options documentation](https://developer.android.com/studio/debug/dev-options) describe TV development and the seven-tap mechanism; [Google TV help discussion](https://support.google.com/googletv/thread/232460454/whatever-i-m-watching-times-out-too-soon-if-i-pause-the-program-reverts-to-the-google-tv-home?hl=en) shows the newer menu. The manufacturer describes [different firmware generations](https://www.homatics.com/fr/blogs/smart-home-guides/atv12-vs-atv14-choosing-the-right-homatics-device-for-your-smart-home); no authoritative model-specific proof was found for a particular ADB toggle or default TCP listener.

- If Developer options exposes **Network debugging** with an endpoint, enable it and follow the TV's displayed address/port. `adb connect <ip>:5555` is appropriate only when the device actually has an ADB TCP listener on 5555; USB debugging alone does not prove this.
- If it exposes Android 11+ **Wireless debugging**, enable it on a trusted network, select **Pair device with pairing code**, then run `adb pair <TV-ip>:<pairing-port> <code>` and `adb connect <TV-ip>:<connection-port>` if discovery does not connect automatically. Pairing and connection ports are usually different and can change; read both from the TV. Some TV builds may omit this UI. Android's general [ADB guide](https://developer.android.com/tools/adb) describes pairing; its TV guide documents network debugging. A legacy `adb tcpip 5555` workflow requires an already authorized USB ADB connection, which may not be physically available on the box's USB host ports. Pairing is not universally required if a vendor's legacy network listener exists.
- Accept any **Allow USB debugging?** RSA fingerprint prompt on the TV, using its remote. Check `adb devices`; `unauthorized` means the host has not been authorized. Do not expose ADB on an untrusted network. Once connected, `adb install -r .\VirtualThere.apk` installs or updates a compatible signed APK; the actual filename is a placeholder.

Alternatives without ADB: install AFTVnews [Downloader](https://www.aftvnews.com/downloader/) on the TV and enter a trusted direct APK URL; use [Send Files to TV](https://sendfilestotv.app/) to transfer the APK then open it using an appropriate file manager; or copy the APK to a USB stick, open it in a TV file manager and launch the package installer. On many builds enable the installing app in **Settings > Apps > Security & restrictions > Unknown sources / Install unknown apps**, or **Apps > Special app access > Install unknown apps**. Permission is per installer app, not a global entitlement for every app. Menu availability and file manager support must be checked on the actual box; Android documents [alternative distribution](https://developer.android.com/distribute/marketing-tools/alternative-distribution). A transfer app alone does not necessarily install an APK.

## 4. ADB on Windows

Google's [Platform Tools page](https://developer.android.com/tools/releases/platform-tools) offers the official [latest Windows ZIP](https://dl.google.com/android/repository/platform-tools-latest-windows.zip). Extract it and invoke `platform-tools\adb.exe` or add that folder to PATH. The [winget package manifest](https://github.com/microsoft/winget-pkgs/tree/master/manifests/g/Google/PlatformTools) identifies `Google.PlatformTools` and packages `platform-tools\adb.exe` as a portable executable:

```powershell
winget install --id Google.PlatformTools --exact
Get-Command adb -All | Select-Object Source
where.exe adb
adb version
```

Winget portable packages commonly have a PATH alias in `%LOCALAPPDATA%\Microsoft\WinGet\Links` with payload under a WinGet packages directory for user scope; machine scope and configuration differ. Existing shells may need a PATH refresh or restart. `Get-Command`/`where.exe` report the actual resolution; do not hardcode the alias or versioned payload location. See [winget portable package documentation](https://learn.microsoft.com/en-us/windows/package-manager/package/manifest#portable-applications).

## 5. Xbox Wireless Adapter and pairing

Windows usually detects newly attached hardware and installs a suitable driver via its driver store or Windows Update; Internet/update policy and driver availability can affect this. [Microsoft driver update guidance](https://support.microsoft.com/en-us/windows/update-drivers-through-device-manager-in-windows-ec62f46c-ff14-c91d-eead-d7126dc1f7b6). In Device Manager an installed adapter can appear as **Xbox Wireless Adapter for Windows** under **Network adapters**; a device awaiting a driver may appear as **XBOX ACC** or Unknown device under Other devices. Names/categories vary by driver and hardware. Check Hardware Ids for `USB\VID_045E&PID_02FE` or `...PID_02E6` and troubleshoot Windows Update/optional driver updates. Microsoft Update Catalog is a possible manual source, matched by hardware ID and OS; do not install random third-party driver bundles. The exact automatic/inbox behavior for both IDs on this PC is unverified.

After VirtualThere exports the dongle and Windows successfully imports and initializes it, power on the controller, press the small physical pairing button on the **adapter plugged into the TV box**, and press/hold the controller's pairing button until its Xbox light flashes, then wait for a steady connection. The pairing button is not on the Windows PC. [Microsoft Xbox accessory guide](https://support.xbox.com/en-US/help/hardware-network/accessories/connect-xbox-wireless-controller-to-pc) covers pairing; [Xbox Wire](https://news.xbox.com/en-us/2017/08/01/score-style-points-with-new-xbox-wireless-controllers-featuring-sleek-new-designs-and-colors/) specifies up to eight controllers for the smaller adapter. Windows/game limits, audio support, radio conditions and this USB/IP implementation may reduce practical capability.

A physical reset, disconnect or re-enumeration may terminate the imported session and Windows device instance; whether the controller pairing survives, the device changes ID/bus ID, or driver initialization succeeds over this server is unverified. Do not assert that firmware loading necessarily causes USB re-enumeration. Test cold plug, repeated attach, network loss and reboot; if recovery fails, inspect TV USB permission, server list, local port and Device Manager before re-pairing. The separate [background research](research-xbox-android.md) records why this exact combination remains unproven.

## 6. Network, power and standby

Microsoft documents that Windows Firewall normally **allows outbound** and allows solicited responses; the Windows client connecting to the Android server's TCP 3240 therefore needs no inbound TCP 3240 rule on the PC under default policy. Corporate policy, third-party security, AP client isolation, routing and server-side restrictions can change this. `Test-NetConnection 192.168.1.50 -Port 3240` tests TCP reachability, not USB/IP protocol correctness or authentication. [Windows Firewall defaults](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/). USB/IP offers no inherent authentication/encryption in this setup; keep it on a trusted LAN.

Use wired Ethernet for both box and PC where practical to reduce wireless contention and jitter; compare actual performance if Wi-Fi is necessary. In the router's DHCP/LAN settings, reserve an IP for the box's Ethernet MAC address (different from its Wi-Fi MAC), then renew/reconnect and verify the address on the TV. Router UI names differ. Ensure the client and server can route to each other; a reservation is not a static assignment on the TV and is not a firewall change.

Screen saver, display-off and whole-box standby are different states. Android may restrict background work, network access or process lifetime; foreground services improve visibility but do not guarantee continuous operation through sleep, force-stop, reboot or vendor power management. [Android Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby), [foreground services](https://developer.android.com/develop/background-work/services/fgs). No primary Homatics source was found guaranteeing TCP server survival during screensaver, standby, or HDMI-CEC power-off on these firmware versions.

Look under **Settings > Device Preferences > Power / Energy saver** or, on some newer layouts, **Settings > System > Power & Energy > Energy saver / Turn off display**; set a long timeout or Never *if offered*. Screen saver timeout and energy saver need separate inspection. Labels and whether Never exists are firmware-specific; HDMI-CEC may still put the box to sleep when the TV is turned off. Developer option **Stay awake** generally keeps the screen awake while charging, not a guaranteed box/network/CEC sleep override. Test the exact device with the display off, TV CEC off/on, and overnight: monitor `Test-NetConnection`, `usbip list`, an attached controller, and app logs; verify after full reboot whether the app starts and USB permission remains available. Do not promise an always-on server until the soak test passes.
