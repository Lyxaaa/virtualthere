<#
.SYNOPSIS
    Installs the VirtualThere server APK on an Android TV box over the network with adb.

.DESCRIPTION
    - Finds adb (PATH, then %LOCALAPPDATA%\VirtualThere\platform-tools, then offers winget
      "Google.PlatformTools", then downloads Google's official platform-tools zip).
    - Gets the APK: -Apk <path>, the repo's dist\virtualthere-server.apk, or
      `gh release download v0.1.0 -R Lyxaaa/virtualthere` when the GitHub CLI is installed and
      logged in. Otherwise it tells you where to download it by hand.
    - adb connect <Box>:<Port>. Handles "unauthorized" (accept the prompt on the TV) and
      "connection refused" (explains Network debugging vs Wireless debugging pairing; optional
      -PairPort / -PairCode do `adb pair` for you).
    - adb install -r, then launches the app, prints the Android version and checks that the box
      declares android.hardware.usb.host.

.PARAMETER Box
    IP address of the TV box (shown in Developer options > Network/Wireless debugging).

.PARAMETER Port
    adb TCP port. 5555 for "Network debugging"; for "Wireless debugging" use the port shown on the
    Wireless debugging screen (NOT the pairing port).

.PARAMETER Apk
    Path to virtualthere-server.apk. Optional.

.PARAMETER PairPort
    Wireless debugging > "Pair device with pairing code": the IP:PORT it shows (port only here).

.PARAMETER PairCode
    The 6 digit pairing code shown with it.

.PARAMETER Release
    Release tag to download with gh. Default v0.1.0.

.EXAMPLE
    .\Install-VirtualThereApk.ps1 -Box 192.168.1.50

.EXAMPLE
    # Android 11+ "Wireless debugging": pair once, then connect on the port from the main screen
    .\Install-VirtualThereApk.ps1 -Box 192.168.1.50 -PairPort 37123 -PairCode 123456 -Port 40567
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Box,
    [int]$Port = 5555,
    [string]$Apk = '',
    [int]$PairPort = 0,
    [string]$PairCode = '',
    [string]$Release = 'v0.1.0',
    [string]$Repo = 'Lyxaaa/virtualthere',
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
$commonPath = Join-Path $PSScriptRoot 'VirtualThere.Common.ps1'
if (-not (Test-Path -LiteralPath $commonPath)) {
    throw "VirtualThere.Common.ps1 is missing next to this script. Download the whole setup\windows folder, not just one file."
}
. $commonPath

$PackageName = 'dev.virtualthere.server'
$PlatformToolsZip = 'https://dl.google.com/android/repository/platform-tools-latest-windows.zip'
$localTools = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'VirtualThere'

function Exit-Script {
    param([int]$Code = 1)
    exit $Code
}

function Sync-VtPathFromRegistry {
    # winget just changed PATH for new shells; pick it up in this one.
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $user = [Environment]::GetEnvironmentVariable('Path', 'User')
    $env:Path = (@($machine, $user) | Where-Object { $_ }) -join ';'
}

function Find-Adb {
    $cmd = Get-Command adb.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { return $cmd.Source }
    $own = Join-Path (Join-Path $localTools 'platform-tools') 'adb.exe'
    if (Test-Path -LiteralPath $own) { return $own }
    $links = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Microsoft\WinGet\Links\adb.exe'
    if (Test-Path -LiteralPath $links) { return $links }
    return $null
}

function Install-AdbFromZip {
    Enable-VtTls12
    $ProgressPreference = 'SilentlyContinue'
    New-Item -ItemType Directory -Path $localTools -Force | Out-Null
    $zip = Join-Path ([IO.Path]::GetTempPath()) 'platform-tools-latest-windows.zip'
    Write-VtInfo "Downloading $PlatformToolsZip"
    Invoke-WebRequest -Uri $PlatformToolsZip -OutFile $zip -UseBasicParsing
    Write-VtInfo ("SHA-256 of the zip: " + (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant())
    Expand-Archive -LiteralPath $zip -DestinationPath $localTools -Force
    Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue
}

function Invoke-Adb {
    param([string[]]$Arguments)
    return Invoke-VtNative -FilePath $script:Adb -Arguments $Arguments
}

function Get-AdbState {
    param([string]$Serial)
    $r = Invoke-Adb @('devices')
    $match = @(ConvertFrom-VtAdbDeviceList $r.Lines | Where-Object { $_.Serial -eq $Serial })
    if ($match.Count -gt 0) { return $match[0].State }
    return ''
}

# ---------------------------------------------------------------------------------------------
Write-VtStep '1/6 Finding adb'
$script:Adb = Find-Adb
if (-not $script:Adb) {
    Write-VtWarn 'adb (Android Debug Bridge) was not found.'
    $winget = Get-Command winget.exe -ErrorAction SilentlyContinue
    if ($winget) {
        if (Read-VtYesNo -Question 'Install Google platform-tools with winget (winget install --id Google.PlatformTools --exact)?' -Default $true -AssumeDefault:$Yes) {
            $r = Invoke-VtNative -FilePath $winget.Source -Arguments @('install', '--id', 'Google.PlatformTools', '--exact', '--accept-package-agreements', '--accept-source-agreements')
            Write-VtInfo ($r.Lines | Select-Object -Last 6 | Out-String).TrimEnd()
            Sync-VtPathFromRegistry
            $script:Adb = Find-Adb
            if (-not $script:Adb) { Write-VtWarn 'winget did not produce a usable adb in this session.' }
        }
    }
    if (-not $script:Adb) {
        if (Read-VtYesNo -Question 'Download the official platform-tools zip from dl.google.com to %LOCALAPPDATA%\VirtualThere\platform-tools?' -Default $true -AssumeDefault:$Yes) {
            try { Install-AdbFromZip } catch {
                Write-VtFail "Download failed: $($_.Exception.Message)"
                Write-VtFix 'Download https://dl.google.com/android/repository/platform-tools-latest-windows.zip in your browser, unzip it, and run this script again from a terminal where `adb version` works.'
                Exit-Script 1
            }
            $script:Adb = Find-Adb
        }
    }
    if (-not $script:Adb) {
        Write-VtFail 'Cannot continue without adb.'
        Write-VtFix 'Install it (https://developer.android.com/tools/releases/platform-tools), make sure `adb version` works in this terminal, then run this script again.'
        Exit-Script 1
    }
}
$ver = Invoke-Adb @('version')
Write-VtOk "adb: $script:Adb"
Write-VtInfo (($ver.Lines | Select-Object -First 2) -join ' | ')

# ---------------------------------------------------------------------------------------------
Write-VtStep '2/6 Getting the APK'
$repoApk = Join-Path (Join-Path (Join-Path $PSScriptRoot '..') '..') 'dist\virtualthere-server.apk'
if ($Apk) {
    if (-not (Test-Path -LiteralPath $Apk -PathType Leaf)) {
        Write-VtFail "No such file: $Apk"
        Exit-Script 1
    }
}
elseif (Test-Path -LiteralPath $repoApk -PathType Leaf) {
    $Apk = (Resolve-Path -LiteralPath $repoApk).Path
    Write-VtInfo "Using the APK from this checkout: $Apk"
}
else {
    $gh = Get-Command gh.exe -ErrorAction SilentlyContinue
    $got = $false
    if ($gh) {
        $auth = Invoke-VtNative -FilePath $gh.Source -Arguments @('auth', 'status')
        if ($auth.ExitCode -eq 0) {
            $dl = Join-Path ([IO.Path]::GetTempPath()) ('virtualthere-apk-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
            New-Item -ItemType Directory -Path $dl -Force | Out-Null
            Write-VtInfo "gh release download $Release -R $Repo -p virtualthere-server.apk"
            $r = Invoke-VtNative -FilePath $gh.Source -Arguments @('release', 'download', $Release, '-R', $Repo, '-p', 'virtualthere-server.apk', '-D', $dl, '--clobber')
            $candidate = Join-Path $dl 'virtualthere-server.apk'
            if ($r.ExitCode -eq 0 -and (Test-Path -LiteralPath $candidate)) {
                $Apk = $candidate
                $got = $true
            }
            else {
                Write-VtWarn "gh could not download the release asset: $($r.Text)"
            }
        }
        else {
            Write-VtWarn 'The GitHub CLI (gh) is installed but not logged in. The repository is private, so run:  gh auth login'
        }
    }
    if (-not $got) {
        Write-VtFail 'No APK available.'
        Write-VtFix "Log in to GitHub in your browser and download virtualthere-server.apk from https://github.com/$Repo/releases/tag/$Release (private repository). Then run: .\Install-VirtualThereApk.ps1 -Box $Box -Apk <path to the file>   (or install the GitHub CLI and run 'gh auth login')."
        Exit-Script 1
    }
}
$apkItem = Get-Item -LiteralPath $Apk
Write-VtOk "APK: $($apkItem.FullName) ($([math]::Round($apkItem.Length / 1MB, 2)) MB)"
Write-VtInfo ("SHA-256: " + (Get-FileHash -LiteralPath $apkItem.FullName -Algorithm SHA256).Hash.ToLowerInvariant())

# ---------------------------------------------------------------------------------------------
Write-VtStep "3/6 Connecting to the box ($Box)"
[void](Invoke-Adb @('start-server'))

function Show-PairingHelp {
    Write-VtInfo ''
    Write-VtInfo 'Why this fails: the box is not accepting ADB connections on that port. Pick the one your TV offers:'
    Write-VtInfo '  A) Developer options > "Network debugging" / "ADB debugging (network)" / "USB debugging"'
    Write-VtInfo '     Turn it ON. The TV shows an address like 192.168.1.50:5555. Use -Port with that number.'
    Write-VtInfo '  B) Developer options > "Wireless debugging" (Android 11+). Turn it ON, then:'
    Write-VtInfo '       1. Choose "Pair device with pairing code". The TV shows IP:PAIRPORT and a 6 digit code.'
    Write-VtInfo "       2. Run: adb pair ${Box}:<PAIRPORT> <code>    (or this script with -PairPort and -PairCode)"
    Write-VtInfo '       3. Go back one screen: the main Wireless debugging screen shows a DIFFERENT IP:PORT.'
    Write-VtInfo "          Run this script with -Port <that port>   (it changes whenever Wireless debugging is toggled)."
    Write-VtInfo 'If your box has neither option, use the no-ADB way: see docs/SETUP-homatics-windows11.md (Downloader app, or USB stick + file manager).'
}

if ($PairPort -gt 0 -and $PairCode) {
    Write-VtInfo "adb pair ${Box}:$PairPort <code>"
    $pr = Invoke-Adb @('pair', "${Box}:$PairPort", $PairCode)
    Write-VtInfo $pr.Text
    if ($pr.Text -match '(?i)successfully paired') {
        Write-VtOk 'Paired. Now connecting on the Wireless debugging port (-Port).'
    }
    else {
        Write-VtFail 'Pairing did not succeed.'
        Write-VtFix 'The pairing code and port expire when you leave the pairing dialog on the TV. Open "Pair device with pairing code" again and use the NEW port and code.'
        Exit-Script 1
    }
}

$serial = "${Box}:$Port"
$state = ''
$kind = 'other'
for ($try = 1; $try -le 2; $try++) {
    $c = Invoke-Adb @('connect', $serial)
    Write-VtInfo $c.Text
    $state = Get-AdbState -Serial $serial
    $kind = Get-VtAdbConnectVerdict -Text $c.Text -State $state
    if ($kind -eq 'connected' -and $state -eq 'device') { break }
    if ($kind -eq 'unauthorized' -or $state -eq 'unauthorized') {
        Write-VtWarn 'The box is asking you to authorise this PC.'
        Write-VtFix 'On the TV, with the remote, accept "Allow USB debugging?" (tick "Always allow from this computer", then OK). Waiting up to 60 seconds ...'
        $deadline = (Get-Date).AddSeconds(60)
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Seconds 2
            $state = Get-AdbState -Serial $serial
            if ($state -eq 'device') { break }
            if ($state -eq '') { [void](Invoke-Adb @('connect', $serial)); $state = Get-AdbState -Serial $serial }
        }
        if ($state -eq 'device') { $kind = 'connected'; break }
        Write-VtFail 'Still unauthorized after 60 seconds.'
        Write-VtFix 'Run this script again and answer the prompt on the TV quickly. If no prompt ever appears: Developer options > Revoke USB debugging authorizations, then retry.'
        Exit-Script 1
    }
    if ($kind -eq 'refused' -or $kind -eq 'timeout' -or $kind -eq 'other') { break }
}
if ($state -ne 'device') {
    if ($kind -eq 'refused') {
        Write-VtFail "Connection refused by ${serial}: the box is reachable but has no ADB listener on port $Port."
        Show-PairingHelp
    }
    elseif ($kind -eq 'timeout') {
        Write-VtFail "Timed out connecting to ${serial}: the box did not answer."
        Write-VtFix 'Check the IP address, that the box is awake (not in standby) and on the same network as this PC. Then check that network/wireless debugging is ON; some boxes only listen after you re-toggle it.'
    }
    else {
        Write-VtFail "Could not connect to ${serial} (adb state: '$state')."
        Show-PairingHelp
    }
    Exit-Script 1
}
Write-VtOk "Connected to $serial."

# ---------------------------------------------------------------------------------------------
Write-VtStep '4/6 The box'
function Get-Prop {
    param([string]$Name)
    return ((Invoke-Adb @('-s', $serial, 'shell', 'getprop', $Name)).Text).Trim()
}
$androidRelease = Get-Prop 'ro.build.version.release'
$sdk = Get-Prop 'ro.build.version.sdk'
$model = Get-Prop 'ro.product.model'
$maker = Get-Prop 'ro.product.manufacturer'
$abis = Get-Prop 'ro.product.cpu.abilist'
Write-VtInfo "Device: $maker $model"
Write-VtInfo "Android $androidRelease (API $sdk), CPU ABIs: $abis"
$sdkNum = 0
if ([int]::TryParse($sdk, [ref]$sdkNum) -and $sdkNum -lt 24) {
    Write-VtFail 'This Android version is older than 7.0 (API 24); the app cannot run here.'
    Exit-Script 1
}
$feat = Invoke-Adb @('-s', $serial, 'shell', 'pm', 'list', 'features')
if ($feat.Text -match 'android\.hardware\.usb\.host') {
    Write-VtOk 'The box declares android.hardware.usb.host (USB host mode is supported).'
}
else {
    Write-VtWarn 'The box does NOT declare android.hardware.usb.host in its feature list.'
    Write-VtInfo 'Many TV boxes omit it although the USB ports work. Continue: press "Diagnose" in the app with the adapter plugged in; that is the real test.'
}

# ---------------------------------------------------------------------------------------------
Write-VtStep '5/6 Installing'
$inst = Invoke-Adb @('-s', $serial, 'install', '-r', $apkItem.FullName)
Write-VtInfo $inst.Text
$verdict = Get-VtAdbInstallVerdict -Text $inst.Text
if (-not $verdict.Ok) {
    Write-VtFail $verdict.Message
    Write-VtFix ($verdict.Fix -replace '<box>:<port>', $serial)
    Exit-Script 1
}
Write-VtOk 'VirtualThere Server is installed.'

# ---------------------------------------------------------------------------------------------
Write-VtStep '6/6 Starting the app'
$launch = Invoke-Adb @('-s', $serial, 'shell', 'monkey', '-p', $PackageName, '-c', 'android.intent.category.LEANBACK_LAUNCHER', '1')
if ($launch.Text -match 'No activities found|Error') {
    $launch = Invoke-Adb @('-s', $serial, 'shell', 'am', 'start', '-n', "$PackageName/.MainActivity")
}
if ($launch.Text -match '(?i)(Events injected: 1|Starting: Intent)') {
    Write-VtOk 'The app was started on the TV.'
}
else {
    Write-VtWarn "Could not start the app from here ($($launch.Text.Trim())). Open it from the TV launcher: VirtualThere Server."
}

Write-VtLine ''
Write-VtLine 'Next steps (on the TV, with the remote):' 'Cyan'
Write-VtInfo '1. Plug the Xbox Wireless Adapter into the box.'
Write-VtInfo '2. Android asks which app should handle it: choose VirtualThere and tick "Use by default for this USB device"'
Write-VtInfo '   (also tick "Always open VirtualThere when this device is connected" if shown).'
Write-VtInfo '3. In the app press Diagnose on the device, then Share. Keep "Auto" on.'
Write-VtInfo "4. The app shows the box IP ($Box) and the busid. Then on this PC:"
Write-VtInfo "     .\Connect-VirtualThere.ps1 -Box $Box -Watch"
exit 0
