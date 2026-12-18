<#
.SYNOPSIS
    VirtualThere doctor: checks this PC, usbip-win2, the network path and the box, and prints
    PASS/FAIL for each with the fix. Ends with a summary block you can paste back.

.DESCRIPTION
    Order: Windows edition/build/arch, Secure Boot, usbip-win2 installed + version, its drivers
    (present, signed), reachability of the box (ping + TCP 3240), `usbip list -r`, the Xbox
    adapter in that list, and (when attached) its Device Manager status.
    It only reads things; it changes nothing. Run it in an elevated PowerShell for the complete
    picture (Secure Boot and test-signing checks need Administrator).

.PARAMETER Box
    IP address of the box.

.PARAMETER Port
    USB/IP TCP port of the server (default 3240).

.PARAMETER Copy
    Also copy the summary to the clipboard.

.EXAMPLE
    .\Test-VirtualThere.ps1 -Box 192.168.1.50
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Box,
    [int]$Port = 3240,
    [string]$UsbipPath = '',
    [switch]$Copy,
    [string]$OutFile = ''
)

$ErrorActionPreference = 'Stop'
$commonPath = Join-Path $PSScriptRoot 'VirtualThere.Common.ps1'
if (-not (Test-Path -LiteralPath $commonPath)) {
    throw "VirtualThere.Common.ps1 is missing next to this script. Download the whole setup\windows folder, not just one file."
}
. $commonPath

$results = New-Object System.Collections.Generic.List[object]
$evidence = New-Object System.Collections.Generic.List[string]

function Add-Check {
    # Status: PASS | FAIL | WARN | SKIP | INFO
    param([string]$Name, [string]$Status, [string]$Detail, [string]$Fix = '')
    $results.Add([pscustomobject]@{ Name = $Name; Status = $Status; Detail = $Detail; Fix = $Fix })
    $tag = '[{0}]' -f $Status
    $color = switch ($Status) { 'PASS' { 'Green' } 'FAIL' { 'Red' } 'WARN' { 'Yellow' } default { '' } }
    Write-VtLine ('{0,-7} {1}: {2}' -f $tag, $Name, $Detail) $color
    if ($Fix -and $Status -ne 'PASS') { Write-VtLine "        FIX: $Fix" 'Yellow' }
}

function ConvertTo-Status {
    param([string]$Level)
    switch ($Level) { 'ok' { 'PASS' } 'warn' { 'WARN' } default { 'FAIL' } }
}

$isAdmin = Test-VtAdmin
$arch = Get-VtOsArchitecture
Write-VtStep "VirtualThere doctor - box $Box, port $Port"
if (-not $isAdmin) { Write-VtWarn 'Not elevated: the Secure Boot and test-signing checks will be skipped. Run as Administrator for the full report.' }
Write-VtLine ''

# 1. Windows ------------------------------------------------------------------------------------
$os = $null
try { $os = Get-CimInstance Win32_OperatingSystem } catch { Write-Verbose $_.Exception.Message }
$build = 0
if ($os) { $build = [int]$os.BuildNumber }
$osText = if ($os) { "$($os.Caption) build $build ($arch)" } else { "unknown ($arch)" }
if (-not $os) {
    Add-Check 'Windows' 'WARN' 'Could not read the OS version.'
}
elseif ($arch -eq 'x86' -or $arch -eq 'unknown') {
    Add-Check 'Windows' 'FAIL' "$osText. usbip-win2 supports only x64 and arm64." 'Use a 64-bit Windows 10 1903+ / Windows 11 PC.'
}
elseif ($build -lt 18362) {
    Add-Check 'Windows' 'FAIL' "$osText. usbip-win2 needs Windows 10 1903 (build 18362) or newer." 'Update Windows.'
}
elseif ($arch -eq 'arm64') {
    Add-Check 'Windows' 'WARN' "$osText. ARM64 builds of usbip-win2 exist but this combination is untested." ''
}
else {
    $name = if ($build -ge 22000) { 'Windows 11' } else { 'Windows 10' }
    Add-Check 'Windows' 'PASS' "$osText ($name, supported)."
}

# 2. Secure Boot / test signing ----------------------------------------------------------------
$sb = Get-VtSecureBootState
switch ($sb) {
    'On' { Add-Check 'Secure Boot' 'INFO' 'ON. Fine: the usbip-win2 release drivers are Microsoft-signed.' }
    'Off' { Add-Check 'Secure Boot' 'INFO' 'OFF. Fine for usbip-win2.' }
    'Unsupported' { Add-Check 'Secure Boot' 'INFO' 'Not supported (legacy BIOS boot). Fine.' }
    default { Add-Check 'Secure Boot' 'INFO' $(if ($isAdmin) { 'Could not be read.' } else { 'Not readable without Administrator.' }) }
}
if ($isAdmin) {
    $bcd = Invoke-VtNative -FilePath 'bcdedit.exe' -Arguments @('/enum', '{current}')
    if ($bcd.ExitCode -eq 0 -and $bcd.Text -match '(?im)^\s*testsigning\s+Yes') {
        Add-Check 'Test signing' 'WARN' 'Windows is in TEST SIGNING mode (bcdedit). The release drivers do not need that.' 'Undo with: bcdedit /set testsigning off  (then reboot).'
    }
    else {
        Add-Check 'Test signing' 'PASS' 'Not enabled (normal).'
    }
}
else {
    Add-Check 'Test signing' 'SKIP' 'Needs Administrator (bcdedit).'
}

# 3. usbip-win2 ----------------------------------------------------------------------------------
$usbip = Find-VtUsbip -Hint $UsbipPath
$installed = $null
if ($usbip) { $installed = Get-VtInstalledUsbip -UsbipPath $usbip }
if (-not $usbip) {
    Add-Check 'usbip-win2' 'FAIL' "usbip.exe not found ($script:UsbipDefaultPath)." 'Run .\Install-UsbipWin2.ps1 (as Administrator), then reboot.'
}
elseif ($installed -and $installed.Version -lt [version]'0.9.8.1') {
    Add-Check 'usbip-win2' 'WARN' "Version $($installed.Version) at $usbip. 0.9.8.1 or newer is recommended (automatic reattach, fixes)." 'Run .\Install-UsbipWin2.ps1 to update.'
}
else {
    $v = if ($installed) { $installed.Version } else { 'unknown version' }
    Add-Check 'usbip-win2' 'PASS' "Version $v at $usbip."
}

# 4. Drivers --------------------------------------------------------------------------------------
$pnpSigned = @()
try {
    $pnpSigned = @(Get-CimInstance Win32_PnPSignedDriver -ErrorAction Stop |
            Where-Object { $_.InfName -match '^(oem\d+\.inf|usbip2_.*\.inf)$' -and ($_.DeviceName -match 'USBip' -or $_.DriverProviderName -match 'USBIP') })
}
catch { Write-Verbose $_.Exception.Message }

$driverFiles = @('usbip2_ude.sys', 'usbip2_filter.sys')
$sysRoot = if ($env:SystemRoot) { $env:SystemRoot } else { 'C:\Windows' }
$driversDir = Join-Path $sysRoot 'System32\drivers'
foreach ($f in $driverFiles) {
    $path = Join-Path $driversDir $f
    if (-not (Test-Path -LiteralPath $path)) {
        $verdict = Get-VtDriverSignatureVerdict -FileName $f -SigStatus 'FILE_MISSING'
        $fix = 'Install (or reinstall) usbip-win2 with .\Install-UsbipWin2.ps1 -Force and reboot.'
        Add-Check "Driver file $f" (ConvertTo-Status $verdict.Level) $verdict.Message $fix
        continue
    }
    $sig = Get-AuthenticodeSignature -LiteralPath $path
    $isSigned = $null
    if ($pnpSigned.Count -gt 0) { $isSigned = [bool](@($pnpSigned | Where-Object { $_.IsSigned }).Count -gt 0) }
    $verdict = Get-VtDriverSignatureVerdict -FileName $f -SigStatus "$($sig.Status)" -SigType "$($sig.SignatureType)" -PnpIsSigned $isSigned
    $signer = if ($sig.SignerCertificate) { " signer: $($sig.SignerCertificate.Subject)" } else { '' }
    $fix = if ($verdict.Level -eq 'ok') { '' } else { 'Reinstall usbip-win2 (.\Install-UsbipWin2.ps1 -Force), reboot. If it persists, send this summary.' }
    Add-Check "Driver file $f" (ConvertTo-Status $verdict.Level) ($verdict.Message + $signer) $fix
}

# pnputil evidence (text is localised on non-English Windows, so it is evidence, not a verdict)
$pnp = Invoke-VtNative -FilePath 'pnputil.exe' -Arguments @('/enum-drivers')
if ($pnp.ExitCode -eq 0) {
    $blocks = ($pnp.Text -split '(\r?\n){2,}') | Where-Object { $_ -match '(?i)usbip2_' }
    $count = @($blocks).Count
    if ($count -gt 0) {
        Add-Check 'Driver store (pnputil)' 'PASS' "$count usbip-win2 driver package(s) in the driver store."
        foreach ($b in $blocks) { $evidence.Add("pnputil package:`n$($b.Trim())") }
    }
    else {
        Add-Check 'Driver store (pnputil)' 'FAIL' 'No usbip2_* driver package in the driver store.' 'Install usbip-win2 (.\Install-UsbipWin2.ps1), reboot.'
    }
}
else {
    Add-Check 'Driver store (pnputil)' 'WARN' "pnputil failed (exit $($pnp.ExitCode))." 'Run as Administrator.'
}

# Is the virtual host controller loaded? `usbip port` talks to it.
$portCmd = $null
if ($usbip) {
    $portCmd = Invoke-VtNative -FilePath $usbip -Arguments @('port')
    if ($portCmd.ExitCode -eq 0) {
        Add-Check 'USB/IP host controller' 'PASS' '`usbip port` works: the driver is loaded.'
    }
    else {
        Add-Check 'USB/IP host controller' 'FAIL' "usbip port failed: $($portCmd.Text.Trim())" 'Reboot after installing usbip-win2; run PowerShell as Administrator. If it still fails, Device Manager > "USBip 3.X Emulated Host Controller" > Properties shows the error.'
    }
}
else {
    Add-Check 'USB/IP host controller' 'SKIP' 'usbip.exe is not installed.'
}

# 5. Network --------------------------------------------------------------------------------------
$pingOk = $null
try { $pingOk = [bool](Test-Connection -ComputerName $Box -Count 2 -Quiet -ErrorAction Stop) } catch { $pingOk = $false }
if ($pingOk) { Add-Check 'Ping' 'PASS' "$Box answers ping." }
else { Add-Check 'Ping' 'WARN' "$Box does not answer ping (ICMP is often blocked; the TCP check below is what matters)." 'Check the IP address; make sure the box is awake and on the same network.' }

$tcp = Test-VtTcpPort -HostName $Box -Port $Port
$diag = Get-VtBoxDiagnosis -Tcp $tcp -PingOk $pingOk -Box $Box -Port $Port
Add-Check "TCP $Port" $(if ($diag.Level -eq 'ok') { 'PASS' } else { 'FAIL' }) $diag.Message $diag.Fix

# 6. usbip list -r -------------------------------------------------------------------------------
$devices = @()
if (-not $usbip) {
    Add-Check 'usbip list -r' 'SKIP' 'usbip.exe is not installed.'
}
elseif (-not $tcp.Connected) {
    Add-Check 'usbip list -r' 'SKIP' 'The box is not reachable on TCP.'
}
else {
    $args2 = @()
    if ($Port -ne 3240) { $args2 += @('-t', [string]$Port) }
    $args2 += @('list', '-r', $Box)
    $list = Invoke-VtNative -FilePath $usbip -Arguments $args2
    $evidence.Add("usbip list -r ${Box}:`n$($list.Text.Trim())")
    if ($list.ExitCode -ne 0) {
        Add-Check 'usbip list -r' 'FAIL' "failed (exit $($list.ExitCode)): $($list.Text.Trim())" 'The USB/IP server did not answer correctly: restart the server in the app (Stop server / Start server) and check the app Log.'
    }
    else {
        $devices = @(ConvertFrom-VtUsbipList $list.Lines)
        if ($devices.Count -eq 0) {
            Add-Check 'usbip list -r' 'WARN' 'The server answers but exports no device.' 'In the app: select the adapter and press Share (answer the USB permission dialog).'
        }
        else {
            Add-Check 'usbip list -r' 'PASS' "$($devices.Count) device(s): $((@($devices | ForEach-Object { "$($_.BusId)=$($_.Vid):$($_.Pid)" })) -join ', ')"
        }
    }
    $xbox = @($devices | Where-Object { Test-VtXboxAdapter $_ })
    if ($xbox.Count -gt 0) {
        Add-Check 'Xbox adapter exported' 'PASS' "bus id $($xbox[0].BusId): $($xbox[0].Description)"
    }
    elseif ($list.ExitCode -eq 0) {
        Add-Check 'Xbox adapter exported' 'FAIL' 'No 045e:02fe / 045e:02e6 among the exported devices.' 'Plug the adapter into the box, wait 5 seconds, select it in the app and press Share. If the adapter is a different model, send the list above.'
    }
}

# 7. Attached? -----------------------------------------------------------------------------------
if (-not $usbip -or -not $portCmd -or $portCmd.ExitCode -ne 0) {
    Add-Check 'Attached device' 'SKIP' 'The usbip driver is not available.'
}
else {
    $ports = @(ConvertFrom-VtUsbipPort $portCmd.Lines)
    $evidence.Add("usbip port:`n$($portCmd.Text.Trim())")
    $mine = @($ports | Where-Object { Test-VtXboxAdapter $_ })
    if ($mine.Count -eq 0) {
        Add-Check 'Attached device' 'SKIP' 'No Xbox adapter is imported yet.' 'Run .\Connect-VirtualThere.ps1 -Box <ip> -Watch.'
    }
    else {
        Add-Check 'Attached device' 'PASS' "Port $($mine[0].Port): $($mine[0].Description) from $($mine[0].ServerHost):$($mine[0].ServerPort)/$($mine[0].BusId)"
        $devs = @(Get-VtXboxPnp)
        $v = Get-VtPnpVerdict $devs
        Add-Check 'Device Manager (adapter)' (ConvertTo-Status $v.Level) $v.Message $v.Fix
        foreach ($d in $devs) { $evidence.Add("PnP: $($d.FriendlyName) | Class=$($d.Class) | Status=$($d.Status) | Problem=$($d.Problem) | $($d.InstanceId)") }
    }
}

# Summary -----------------------------------------------------------------------------------------
$fails = @($results | Where-Object { $_.Status -eq 'FAIL' }).Count
$warns = @($results | Where-Object { $_.Status -eq 'WARN' }).Count
$summary = New-Object System.Collections.Generic.List[string]
$summary.Add('----- BEGIN VIRTUALTHERE DOCTOR SUMMARY -----')
$summary.Add("date:      $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss zzz')")
$summary.Add("windows:   $osText; PowerShell $($PSVersionTable.PSVersion); admin=$isAdmin")
$summary.Add("usbip:     $(if ($installed) { "$($installed.Version) at $usbip" } else { 'not installed' })")
$summary.Add("box:       ${Box}:$Port")
$summary.Add("result:    $fails FAIL, $warns WARN")
$summary.Add('')
foreach ($r in $results) { $summary.Add(('{0,-5} {1}: {2}' -f $r.Status, $r.Name, $r.Detail)) }
foreach ($e in $evidence) { $summary.Add(''); $summary.Add($e) }
$summary.Add('----- END VIRTUALTHERE DOCTOR SUMMARY -----')
$text = $summary -join [Environment]::NewLine

Write-VtLine ''
if ($fails -eq 0 -and $warns -eq 0) { Write-VtLine 'All checks passed.' 'Green' }
elseif ($fails -eq 0) { Write-VtLine "No failures, $warns warning(s)." 'Yellow' }
else { Write-VtLine "$fails check(s) FAILED. Fix the first FAIL above and run this again; later ones are often a consequence." 'Red' }
Write-VtLine ''
Write-VtLine 'Paste everything between the BEGIN/END lines back to us (it contains your box IP; remove it if you prefer):'
Write-VtLine $text
if ($OutFile) {
    Set-Content -LiteralPath $OutFile -Value $text -Encoding UTF8
    Write-VtInfo "Summary saved to $OutFile"
}
if ($Copy) {
    try { Set-Clipboard -Value $text; Write-VtInfo 'Summary copied to the clipboard.' } catch { Write-VtWarn "Could not copy: $($_.Exception.Message)" }
}
if ($fails -gt 0) { exit 1 } else { exit 0 }
