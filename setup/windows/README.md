# VirtualThere Windows setup kit

PowerShell scripts that set up the **PC side** (and push the app to the **TV box**) for the
Homatics Box R 4K Plus + Xbox Wireless Adapter + Windows 11 gaming PC combination. The full
step-by-step guide, with the TV-side menus and a troubleshooting table, is
[docs/SETUP-homatics-windows11.md](../../docs/SETUP-homatics-windows11.md).

Works in Windows PowerShell 5.1 (the one that ships with Windows) and PowerShell 7. Replace
`192.168.1.50` with the IP address shown at the top of the VirtualThere app on the TV.

## Get the files

The repository is private, so download it while logged in to GitHub: **Code > Download ZIP** and
extract it, or with the GitHub CLI `gh repo clone Lyxaaa/virtualthere`. Then open PowerShell in the
`setup\windows` folder. **Keep the whole folder together** (`VirtualThere.Common.ps1` is shared by
the scripts).

Windows blocks downloaded scripts. Do this once in the PowerShell window you use:

```powershell
Set-ExecutionPolicy -Scope Process -ExecutionPolicy Bypass      # only for this window
Get-ChildItem -Recurse . | Unblock-File                          # removes the "downloaded from the internet" mark
```

(If the ZIP was extracted with `git`/`gh clone` there is no download mark and only the first line
matters.)

## The four commands, in order

| # | Command | Where | What it does |
|---|---|---|---|
| 1 | `.\Install-UsbipWin2.ps1` | PC, as Administrator (it asks) | Downloads and verifies usbip-win2 0.9.8.1+, offers a restore point, installs the signed driver and `usbip.exe`. **Reboot afterwards.** |
| 2 | `.\Install-VirtualThereApk.ps1 -Box 192.168.1.50` | PC | Finds/installs `adb`, installs the VirtualThere APK on the box over the network and starts it. |
| 3 | `.\Test-VirtualThere.ps1 -Box 192.168.1.50` | PC | The doctor: PASS/FAIL for each link of the chain, each with its fix. Ends with a summary you can paste back. |
| 4 | `.\Connect-VirtualThere.ps1 -Box 192.168.1.50 -Watch` | PC, as Administrator | Attaches the adapter and keeps it attached (re-attaches by itself if it disappears). Ctrl+C stops watching; the device stays attached. |

Between 2 and 3 you do the TV-side steps (plug the adapter in, grant USB permission with "use by
default", press **Diagnose**, then **Share**; see section B of the guide). Run 3 any time something
does not work, and run it **before** you ask for help.

### Useful options

```powershell
.\Install-UsbipWin2.ps1 -Force                  # reinstall / accept a failed signature check (read the warning first)
.\Install-VirtualThereApk.ps1 -Box 192.168.1.50 -Apk C:\Users\me\Downloads\virtualthere-server.apk
.\Install-VirtualThereApk.ps1 -Box 192.168.1.50 -PairPort 37123 -PairCode 123456 -Port 40567   # Android 11+ "Wireless debugging"
.\Connect-VirtualThere.ps1 -Box 192.168.1.50 -BusId 1-1              # skip auto-detection of the Xbox adapter
.\Connect-VirtualThere.ps1 -Box 192.168.1.50 -Persist                # re-attach at every Windows boot (replaces the previous stash)
.\Connect-VirtualThere.ps1 -Box 192.168.1.50 -FastReattach           # faster driver retries (Administrator, then reboot)
.\Connect-VirtualThere.ps1 -Box 192.168.1.50 -ResetReattach          # back to upstream defaults
.\Test-VirtualThere.ps1 -Box 192.168.1.50 -Copy                      # also copy the summary to the clipboard
```

## Tests

The parsing and decision functions are covered by Pester tests (`tests\Common.Tests.ps1`):

```powershell
Invoke-Pester -Path .\tests          # Pester 5
```

To run the same checks the project uses (parse, PSScriptAnalyzer including 5.1/7 syntax compatibility,
Pester) without installing anything on your PC, use Docker on any machine:

```sh
setup/windows/tests/validate.sh
```
