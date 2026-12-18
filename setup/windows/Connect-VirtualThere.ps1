<#
.SYNOPSIS
    Imports the box's USB device (the Xbox Wireless Adapter) into this PC with usbip-win2.

.DESCRIPTION
    Checks that the box is reachable on TCP 3240, lists what it exports, picks the Xbox Wireless
    Adapter (045e:02fe or 045e:02e6) unless you give -BusId, attaches it, shows `usbip port`
    and checks Device Manager for the adapter's driver status.

    -Persist      stash the attached port so Windows re-attaches it at boot (driver load).
    -FastReattach shorten the usbip-win2 driver's own retry delays (needs Administrator + reboot).
    -ResetReattach put those retry settings back to the upstream defaults.
    -Watch        keep running: if the device vanishes (adapter re-enumerated, box rebooted,
                  network blip) attach again with backoff, until you press Ctrl+C.

    Run it in an elevated PowerShell (Run as administrator). usbip-win2 normally needs that to talk
    to its virtual host controller driver.

.PARAMETER Box
    IP address (or name) of the box, as shown at the top of the VirtualThere app.

.PARAMETER BusId
    Bus id to attach, as shown in the app / `usbip list -r`. Android boxes use ids like 1-1.
    Default: auto-select the Xbox Wireless Adapter.

.PARAMETER Port
    USB/IP TCP port of the server (default 3240).

.EXAMPLE
    .\Connect-VirtualThere.ps1 -Box 192.168.1.50 -Watch

.EXAMPLE
    .\Connect-VirtualThere.ps1 -Box 192.168.1.50 -Persist
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Box,
    [string]$BusId = '',
    [int]$Port = 3240,
    [switch]$Watch,
    [switch]$Persist,
    [switch]$FastReattach,
    [switch]$ResetReattach,
    [string]$UsbipPath = '',
    [int]$IntervalSeconds = 5,
    [string]$LogFile = ''
)

$ErrorActionPreference = 'Stop'
$commonPath = Join-Path $PSScriptRoot 'VirtualThere.Common.ps1'
if (-not (Test-Path -LiteralPath $commonPath)) {
    throw "VirtualThere.Common.ps1 is missing next to this script. Download the whole setup\windows folder, not just one file."
}
. $commonPath

function Exit-Script {
    param([int]$Code = 1)
    exit $Code
}

function Write-VtLog {
    # Timestamped line for -Watch (also appended to -LogFile).
    param([string]$Text, [string]$Color = '')
    $line = '{0} {1}' -f (Get-Date -Format 'HH:mm:ss'), $Text
    Write-VtLine $line $Color
    if ($LogFile) { Add-Content -LiteralPath $LogFile -Value ((Get-Date -Format 'yyyy-MM-dd ') + $line) }
}

function Invoke-Usbip {
    param([string[]]$Arguments)
    $all = New-Object System.Collections.Generic.List[string]
    if ($Port -ne 3240) { $all.Add('-t'); $all.Add([string]$Port) }   # global -t = TCP port of the server
    $all.AddRange([string[]]$Arguments)
    return Invoke-VtNative -FilePath $script:Usbip -Arguments $all.ToArray()
}

function Get-ImportedPort {
    $r = Invoke-VtNative -FilePath $script:Usbip -Arguments @('port')
    return [pscustomobject]@{
        Result = $r
        Ports  = @(ConvertFrom-VtUsbipPort $r.Lines)
    }
}

function Show-AttachHelp {
    param([string]$Text)
    if ($Text -match '(?i)access is denied|administrator|elevat') {
        Write-VtFix 'Open PowerShell as Administrator (right-click > Run as administrator) and run this again.'
    }
    elseif ($Text -match '(?i)(vhci|device .*not found|can.t open|cannot open|file not found|driver)') {
        Write-VtFix 'The usbip-win2 driver is not loaded. Reboot after installing it; if you did, run .\Test-VirtualThere.ps1 -Box <ip> to check the driver.'
    }
    elseif ($Text -match '(?i)(busy|already|in use|exported)') {
        Write-VtFix 'The device is already imported by another client (or by this PC under another port). Check `usbip port` here, and "Attached client" in the app on the TV; `usbip detach -p <port>` frees it.'
    }
    elseif ($Text -match '(?i)(refused|timed? ?out|unreachable|10061|10060)') {
        Write-VtFix 'The TCP connection to the box failed. Make sure the server is running in the app and the IP address is right.'
    }
    else {
        Write-VtFix 'Read the usbip message above. In the app (Log) look for lines when you pressed attach. Send both back if unclear.'
    }
    Write-VtInfo "usbip-win2 retries failed attaches in the background by itself. To cancel that: usbip attach -r $Box -b <busid> --stop   (or: usbip attach --stop-all)"
}

# ---------------------------------------------------------------------------------------------
# Reattach settings (registry, driver-owned)
# ---------------------------------------------------------------------------------------------
if ($FastReattach -or $ResetReattach) {
    Write-VtStep 'usbip-win2 reattach settings'
    if (-not (Test-VtAdmin)) {
        Write-VtFail 'Changing the driver parameters needs Administrator (they live in HKLM).'
        Write-VtFix "Open PowerShell as Administrator and run:  .\Connect-VirtualThere.ps1 -Box $Box $(if ($ResetReattach) { '-ResetReattach' } else { '-FastReattach' })"
        Exit-Script 1
    }
    $key = $script:UsbipParametersKey
    if (-not (Test-Path -LiteralPath $key)) {
        Write-VtFail "Registry key not found: $key"
        Write-VtFix 'usbip-win2 (client driver) is not installed. Run .\Install-UsbipWin2.ps1 and reboot.'
        Exit-Script 1
    }
    $names = @('ReattachFirstDelay', 'ReattachMaxDelay', 'ReattachMaxAttempts')
    $before = Get-ItemProperty -LiteralPath $key
    foreach ($n in $names) {
        $val = if ($before.PSObject.Properties[$n]) { $before.$n } else { '(not set)' }
        Write-VtInfo "current $n = $val"
    }
    # All three are REG_DWORD; the delays are in SECONDS (usbip2_ude.inf, vhci.cpp).
    # Upstream defaults: 30 s, 480 s, 20 attempts. Driver limits: delay 1..3600 s, total <= 72 h.
    if ($ResetReattach) {
        $new = @{ ReattachFirstDelay = 30; ReattachMaxDelay = 480; ReattachMaxAttempts = 20 }
    }
    else {
        $new = @{ ReattachFirstDelay = 3; ReattachMaxDelay = 30; ReattachMaxAttempts = 1000 }
    }
    foreach ($n in $names) {
        Set-ItemProperty -LiteralPath $key -Name $n -Value ([int]$new[$n]) -Type DWord
    }
    Write-VtOk "Set ReattachFirstDelay=$($new.ReattachFirstDelay)s ReattachMaxDelay=$($new.ReattachMaxDelay)s ReattachMaxAttempts=$($new.ReattachMaxAttempts) in $key"
    Write-VtInfo 'The driver reads these when it loads: REBOOT (or disable/enable "USBip 3.X Emulated Host Controller" in Device Manager, which detaches every imported device) to apply them.'
    Write-VtInfo 'Note from upstream: the first retry after an established connection drops is always 30 s regardless of ReattachFirstDelay, so -Watch is what gives you fast recovery; these settings speed up later attempts and failed initial attaches.'
    Write-VtInfo 'Revert with -ResetReattach.'
}

# ---------------------------------------------------------------------------------------------
# 1. usbip.exe
# ---------------------------------------------------------------------------------------------
Write-VtStep '1/6 usbip-win2'
$script:Usbip = Find-VtUsbip -Hint $UsbipPath
if (-not $script:Usbip) {
    Write-VtFail "usbip.exe not found (looked in $script:UsbipDefaultPath and PATH)."
    Write-VtFix 'Run .\Install-UsbipWin2.ps1, reboot, then run this again. If it is installed elsewhere use -UsbipPath <full path to usbip.exe>.'
    Exit-Script 1
}
$inst = Get-VtInstalledUsbip -UsbipPath $script:Usbip
Write-VtOk "$script:Usbip$(if ($inst) { " (version $($inst.Version))" })"
if (-not (Test-VtAdmin)) {
    Write-VtWarn 'This PowerShell is not elevated. If attach says "access denied", reopen PowerShell as Administrator.'
}
$portProbe = Invoke-VtNative -FilePath $script:Usbip -Arguments @('port')
if ($portProbe.ExitCode -ne 0 -and $portProbe.Text -match '(?i)(vhci|driver|can.t open|cannot open|not found|access)') {
    Write-VtWarn "usbip port failed: $($portProbe.Text.Trim())"
    Write-VtInfo 'The usbip-win2 driver may not be loaded yet (reboot after installing) or you need an elevated PowerShell.'
}

# ---------------------------------------------------------------------------------------------
# 2. Network
# ---------------------------------------------------------------------------------------------
Write-VtStep "2/6 Reaching the box (${Box}:$Port)"
$tcp = Test-VtTcpPort -HostName $Box -Port $Port
$pingOk = $null
if (-not $tcp.Connected) {
    try { $pingOk = [bool](Test-Connection -ComputerName $Box -Count 1 -Quiet -ErrorAction Stop) } catch { $pingOk = $false }
}
$diag = Get-VtBoxDiagnosis -Tcp $tcp -PingOk $pingOk -Box $Box -Port $Port
if ($diag.Level -eq 'ok') { Write-VtOk $diag.Message }
else {
    Write-VtFail $diag.Message
    Write-VtFix $diag.Fix
    if (-not $Watch) { Exit-Script 1 }
    Write-VtInfo '-Watch is on: waiting for the box to come up ...'
}

# ---------------------------------------------------------------------------------------------
# 3. What does the box export?
# ---------------------------------------------------------------------------------------------
function Get-RemoteDevice {
    $r = Invoke-Usbip @('list', '-r', $Box)
    return [pscustomobject]@{ Result = $r; Devices = @(ConvertFrom-VtUsbipList $r.Lines) }
}

function Select-Target {
    # Returns the device to attach, or $null. Prints the reason when null.
    param($Devices)
    if ($BusId) {
        $hit = @($Devices | Where-Object { $_.BusId -eq $BusId })
        if ($hit.Count -gt 0) { return $hit[0] }
        Write-VtWarn "Bus id '$BusId' is not in the list the box exports."
        return $null
    }
    $x = @($Devices | Where-Object { Test-VtXboxAdapter $_ })
    if ($x.Count -ge 1) {
        if ($x.Count -gt 1) { Write-VtWarn "More than one Xbox adapter is exported; using the first ($($x[0].BusId)). Use -BusId to choose." }
        return $x[0]
    }
    return $null
}

Write-VtStep "3/6 Devices exported by $Box"
$target = $null
if ($tcp.Connected) {
    $remote = Get-RemoteDevice
    if ($remote.Result.ExitCode -ne 0) {
        Write-VtFail "usbip list -r $Box failed (exit $($remote.Result.ExitCode)): $($remote.Result.Text.Trim())"
        Show-AttachHelp $remote.Result.Text
        if (-not $Watch) { Exit-Script 1 }
    }
    elseif ($remote.Devices.Count -eq 0) {
        Write-VtFail 'The server answers but exports no device.'
        Write-VtFix 'On the TV: plug in the adapter, open VirtualThere, select it and press Share (answer the Android USB permission dialog with OK, tick "use by default"). Then run this again.'
        if (-not $Watch) { Exit-Script 1 }
    }
    else {
        foreach ($d in $remote.Devices) { Write-VtInfo ("{0,-8} {1}" -f $d.BusId, $d.Description) }
        $target = Select-Target $remote.Devices
        if (-not $target) {
            if ($BusId) {
                Write-VtFix "Run again with one of the bus ids above (-BusId <id>), or share the device in the app first."
            }
            else {
                Write-VtFail 'No Xbox Wireless Adapter (045e:02fe / 045e:02e6) among the exported devices.'
                Write-VtFix 'Check the adapter is plugged into the box and shared in the app. To attach something else: .\Connect-VirtualThere.ps1 -Box <ip> -BusId <busid from the list above>.'
            }
            if (-not $Watch) { Exit-Script 1 }
        }
        else {
            Write-VtOk "Target: bus id $($target.BusId) - $($target.Description)"
        }
    }
}
$effectiveBusId = if ($target) { $target.BusId } else { $BusId }

# ---------------------------------------------------------------------------------------------
# 4. Attach
# ---------------------------------------------------------------------------------------------
function Invoke-Attach {
    # Returns $true when the device is (now) imported.
    param([string]$Id)
    $state = Get-ImportedPort
    $already = Find-VtImportedPort -Ports $state.Ports -Box $Box -BusId $Id
    if ($already) {
        Write-VtInfo "Already attached on port $($already.Port)."
        return $true
    }
    $r = Invoke-Usbip @('attach', '-r', $Box, '-b', $Id)
    if ($r.ExitCode -eq 0) {
        Write-VtOk ($r.Text.Trim())
        return $true
    }
    Write-VtFail "attach failed (exit $($r.ExitCode)): $($r.Text.Trim())"
    Show-AttachHelp $r.Text
    return $false
}

if (-not $Watch -or $effectiveBusId) {
    Write-VtStep '4/6 Attaching'
    if (-not $effectiveBusId) {
        Write-VtFail 'No bus id to attach.'
        Exit-Script 1
    }
    $ok = Invoke-Attach $effectiveBusId
    if (-not $ok -and -not $Watch) { Exit-Script 1 }
}

# ---------------------------------------------------------------------------------------------
# 5. Verify
# ---------------------------------------------------------------------------------------------
$myPort = $null
if ($effectiveBusId) {
    Write-VtStep '5/6 Imported ports on this PC (usbip port)'
    $state = Get-ImportedPort
    Write-VtLine ($state.Result.Text.TrimEnd())
    $myPort = Find-VtImportedPort -Ports $state.Ports -Box $Box -BusId $effectiveBusId

    if ($myPort) {
        Write-VtOk "Port $($myPort.Port): $($myPort.Description) at $($myPort.Speed)"
        Write-VtInfo 'Checking Device Manager (Windows needs a few seconds to enumerate it) ...'
        $verdict = $null
        for ($i = 0; $i -lt 8; $i++) {
            Start-Sleep -Seconds 2
            $devs = @(Get-VtXboxPnp)
            $verdict = Get-VtPnpVerdict $devs
            if ($verdict.Level -eq 'ok') { break }
        }
        switch ($verdict.Level) {
            'ok' { Write-VtOk $verdict.Message }
            'warn' { Write-VtWarn $verdict.Message; Write-VtFix $verdict.Fix }
            default { Write-VtFail $verdict.Message; Write-VtFix $verdict.Fix }
        }
    }
    else {
        Write-VtWarn 'The device is not in `usbip port` yet (the driver may still be retrying in the background).'
    }
}

if ($Persist) {
    Write-VtStep 'Persisting (stash)'
    if (-not $myPort) {
        Write-VtFail 'Nothing is attached, so there is nothing to stash.'
    }
    else {
        Write-VtWarn 'The stash REPLACES the previous list: after this only the device(s) imported right now (port listed below) come back at boot.'
        Write-VtInfo "usbip port --stash $($myPort.Port)"
        $s = Invoke-VtNative -FilePath $script:Usbip -Arguments @('port', '--stash', [string]$myPort.Port)
        if ($s.ExitCode -eq 0) {
            Write-VtOk 'Stashed. Windows will attach it whenever the driver loads (boot).'
            $l = Invoke-VtNative -FilePath $script:Usbip -Arguments @('list', '--stashed')
            Write-VtInfo "usbip list --stashed:"
            Write-VtLine ($l.Text.TrimEnd())
            Write-VtInfo 'To forget it: `usbip port --stash` with nothing imported saves an empty list.'
        }
        else {
            Write-VtFail "stash failed: $($s.Text.Trim())"
            Write-VtFix 'Run this in an elevated PowerShell.'
        }
    }
}

# ---------------------------------------------------------------------------------------------
# 6. Pairing instructions
# ---------------------------------------------------------------------------------------------
Write-VtStep '6/6 Pairing the controller'
Write-VtInfo 'The adapter is now "plugged into this PC" in Windows terms, but the radio is physically at the TV box.'
Write-VtInfo '  1. Press the small pairing button ON THE ADAPTER (next to the TV box), it starts blinking.'
Write-VtInfo '  2. Within about 20 seconds, hold the pairing button on the controller until its Xbox light flashes fast.'
Write-VtInfo '  3. The light turns steady when connected. Test in Settings > Bluetooth & devices > Devices, or any game.'
Write-VtInfo 'Not working? Check Device Manager for "Xbox Wireless Adapter for Windows" (Network adapters) with no warning icon.'

if (-not $Watch) {
    Write-VtLine ''
    Write-VtInfo "Keep it connected automatically (re-attaches after a re-enumeration): .\Connect-VirtualThere.ps1 -Box $Box -Watch"
    exit 0
}

# ---------------------------------------------------------------------------------------------
# Watch loop
# ---------------------------------------------------------------------------------------------
Write-VtStep 'Watching (Ctrl+C to stop; the device stays attached)'
if ($LogFile) { Write-VtInfo "Also logging to $LogFile" }
$attempt = 0
$lastState = 'up'
try {
    while ($true) {
        $state = Get-ImportedPort
        $present = $false
        if ($effectiveBusId) {
            $present = [bool](Find-VtImportedPort -Ports $state.Ports -Box $Box -BusId $effectiveBusId)
        }
        if ($present) {
            if ($lastState -ne 'up') { Write-VtLog "device is attached again" 'Green' }
            $lastState = 'up'
            $attempt = 0
            Start-Sleep -Seconds $IntervalSeconds
            continue
        }

        if ($lastState -eq 'up') { Write-VtLog 'device is NOT imported (re-enumerated, box rebooted or network blip) - reattaching' 'Yellow' }
        $lastState = 'down'
        $attempt++
        $wait = Get-VtBackoffDelay -Attempt $attempt

        $t = Test-VtTcpPort -HostName $Box -Port $Port -TimeoutMs 2000
        if (-not $t.Connected) {
            Write-VtLog "attempt ${attempt}: box not reachable on TCP $Port ($($t.Error)); next try in ${wait}s" 'Yellow'
            Start-Sleep -Seconds $wait
            continue
        }

        $remote = Get-RemoteDevice
        $tgt = if ($remote.Result.ExitCode -eq 0) { Select-Target $remote.Devices } else { $null }
        if ($remote.Result.ExitCode -ne 0) {
            Write-VtLog "attempt ${attempt}: usbip list failed: $($remote.Result.Text.Trim()); next try in ${wait}s" 'Yellow'
            Start-Sleep -Seconds $wait
            continue
        }
        if (-not $tgt) {
            Write-VtLog "attempt ${attempt}: the box does not export the device yet (adapter re-enumerating? press Share in the app if it stays this way); next try in ${wait}s" 'Yellow'
            Start-Sleep -Seconds $wait
            continue
        }
        $effectiveBusId = $tgt.BusId
        $r = Invoke-Usbip @('attach', '-r', $Box, '-b', $effectiveBusId)
        if ($r.ExitCode -eq 0) {
            Write-VtLog "attempt ${attempt}: $($r.Text.Trim())" 'Green'
            $attempt = 0
            $lastState = 'up'
            Start-Sleep -Seconds $IntervalSeconds
        }
        else {
            Write-VtLog "attempt ${attempt}: attach failed: $($r.Text.Trim()); next try in ${wait}s" 'Yellow'
            Start-Sleep -Seconds $wait
        }
    }
}
finally {
    Write-VtLine ''
    Write-VtInfo 'Stopped watching. The device stays attached; `usbip port` shows it.'
}
