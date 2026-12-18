# VirtualThere setup kit - shared helpers. Dot-sourced by the other scripts in this folder:
#     . (Join-Path $PSScriptRoot 'VirtualThere.Common.ps1')
# Works on Windows PowerShell 5.1 and PowerShell 7. ASCII only on purpose (no BOM needed).
# Nothing in here runs at load time except defining functions, so the pure parsing functions can
# be unit-tested anywhere (see tests/Common.Tests.ps1).

# usbip-win2 locations and driver registry settings. Facts: docs/research-setup.md.
$script:UsbipDefaultPath = 'C:\Program Files\USBip\usbip.exe'
$script:UsbipParametersKey = 'HKLM:\SYSTEM\CurrentControlSet\Services\usbip2_ude\Parameters'
$script:XboxAdapterProductIds = @('02fe', '02e6')   # 045e:02fe and 045e:02e6
$script:XboxVendorId = '045e'

# --------------------------------------------------------------------------------------------
# Console output. All user-visible text goes through these so the scripts stay readable.
# --------------------------------------------------------------------------------------------

function Write-VtLine {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingWriteHost', '',
        Justification = 'Interactive console tool: coloured status lines are the product.')]
    param(
        [AllowEmptyString()][string]$Text = '',
        [string]$Color = ''
    )
    if ($Color) { Write-Host $Text -ForegroundColor $Color } else { Write-Host $Text }
}

function Write-VtStep { param([string]$Text) Write-VtLine '' ; Write-VtLine "== $Text" 'Cyan' }
function Write-VtOk { param([string]$Text) Write-VtLine "  [ OK ] $Text" 'Green' }
function Write-VtWarn { param([string]$Text) Write-VtLine "  [WARN] $Text" 'Yellow' }
function Write-VtFail { param([string]$Text) Write-VtLine "  [FAIL] $Text" 'Red' }
function Write-VtInfo { param([string]$Text) Write-VtLine "         $Text" }
function Write-VtFix { param([string]$Text) Write-VtLine "  -> NEXT: $Text" 'Yellow' }

function Read-VtYesNo {
    <# Asks a yes/no question. -Yes (script-wide) answers with the default without asking. #>
    param(
        [Parameter(Mandatory)][string]$Question,
        [bool]$Default = $true,
        [switch]$AssumeDefault
    )
    $suffix = if ($Default) { '[Y/n]' } else { '[y/N]' }
    if ($AssumeDefault) {
        Write-VtLine "  $Question $suffix -> $(if ($Default) { 'yes' } else { 'no' }) (-Yes)"
        return $Default
    }
    while ($true) {
        $answer = Read-Host "  $Question $suffix"
        if ([string]::IsNullOrWhiteSpace($answer)) { return $Default }
        switch -Regex ($answer.Trim()) {
            '^(y|yes)$' { return $true }
            '^(n|no)$' { return $false }
        }
        Write-VtLine '  Please answer y or n.'
    }
}

# --------------------------------------------------------------------------------------------
# Environment
# --------------------------------------------------------------------------------------------

function Test-VtAdmin {
    try {
        $id = [Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = New-Object Security.Principal.WindowsPrincipal($id)
        return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    }
    catch {
        return $false
    }
}

function Get-VtOsArchitecture {
    <# Returns 'x64', 'arm64', 'x86' or 'unknown' for the OS (not the current process). #>
    $raw = $env:PROCESSOR_ARCHITEW6432
    if ([string]::IsNullOrEmpty($raw)) { $raw = $env:PROCESSOR_ARCHITECTURE }
    switch -Regex ($raw) {
        '^(AMD64|x64)$' { return 'x64' }
        '^ARM64$' { return 'arm64' }
        '^(x86|X86)$' { return 'x86' }
        default { return 'unknown' }
    }
}

function Get-VtSecureBootState {
    <# 'On', 'Off' or 'Unsupported' (legacy BIOS) or 'Unknown' (needs admin / not readable). #>
    try {
        if (Confirm-SecureBootUEFI -ErrorAction Stop) { return 'On' } else { return 'Off' }
    }
    catch {
        $msg = $_.Exception.Message
        if ($msg -match 'not supported|Cmdlet not supported|platform') { return 'Unsupported' }
        return 'Unknown'
    }
}

function Enable-VtTls12 {
    # Windows PowerShell 5.1 defaults to old TLS versions that GitHub rejects.
    try {
        [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    }
    catch {
        Write-Verbose "Could not enable TLS 1.2 explicitly: $($_.Exception.Message)"
    }
}

# --------------------------------------------------------------------------------------------
# Native command wrapper (safe under $ErrorActionPreference = 'Stop' on 5.1 and 7)
# --------------------------------------------------------------------------------------------

function Invoke-VtNative {
    <# Runs an executable, returns @{ ExitCode; Lines (stdout+stderr as strings); Text }. #>
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $FilePath @Arguments 2>&1
        $code = $LASTEXITCODE
    }
    catch {
        $out = @($_.Exception.Message)
        $code = -1
    }
    finally {
        $ErrorActionPreference = $old
    }
    $lines = @($out | ForEach-Object { "$_" })
    if ($null -eq $code) { $code = 0 }
    return [pscustomobject]@{
        ExitCode = [int]$code
        Lines    = $lines
        Text     = ($lines -join [Environment]::NewLine)
    }
}

# --------------------------------------------------------------------------------------------
# usbip-win2: locating and version
# --------------------------------------------------------------------------------------------

function Find-VtUsbip {
    <# Returns the full path of usbip.exe, or $null. #>
    param([string]$Hint = '')
    $candidates = New-Object System.Collections.Generic.List[string]
    if ($Hint) { $candidates.Add($Hint) }
    $candidates.Add($script:UsbipDefaultPath)
    foreach ($c in $candidates) {
        if ($c -and (Test-Path -LiteralPath $c -PathType Leaf)) { return (Resolve-Path -LiteralPath $c).Path }
    }
    $cmd = Get-Command usbip.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { return $cmd.Source }
    return $null
}

function ConvertTo-VtVersion {
    <# '0.9.8.1', 'v.0.9.8.1', 'USBip-0.9.8.1-x64.exe' -> [version]; $null when none. #>
    param([string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) { return $null }
    $m = [regex]::Match($Text, '\d+(\.\d+){1,3}')
    if (-not $m.Success) { return $null }
    try { return [version]$m.Value } catch { return $null }
}

function Get-VtInstalledUsbip {
    <# Installed usbip-win2: @{ Path; Version; Source } or $null. Tries the exe's file version,
       then the Inno Setup uninstall registry entries. #>
    param([string]$UsbipPath = '')
    $exe = Find-VtUsbip -Hint $UsbipPath
    if ($exe) {
        try {
            $v = (Get-Item -LiteralPath $exe).VersionInfo
            $ver = ConvertTo-VtVersion $v.FileVersion
            if (-not $ver) { $ver = ConvertTo-VtVersion $v.ProductVersion }
            if ($ver) { return [pscustomobject]@{ Path = $exe; Version = $ver; Source = 'usbip.exe file version' } }
        }
        catch { Write-Verbose "Could not read usbip.exe version: $($_.Exception.Message)" }
    }
    $roots = @(
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
    )
    foreach ($root in $roots) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        foreach ($key in Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue) {
            $p = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
            if ($p -and $p.PSObject.Properties['DisplayName'] -and $p.DisplayName -like 'USBip*') {
                $ver = $null
                if ($p.PSObject.Properties['DisplayVersion']) { $ver = ConvertTo-VtVersion $p.DisplayVersion }
                if ($ver) { return [pscustomobject]@{ Path = $exe; Version = $ver; Source = 'uninstall registry entry' } }
            }
        }
    }
    return $null
}

function Select-VtUsbipAsset {
    <# Picks exactly one installer from a GitHub release 'assets' array.
       -Arch x64 -> USBip-<ver>-x64.exe, arm64 -> USBip-<ver>-arm64.exe. Throws unless exactly one. #>
    param(
        [Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Assets,
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Arch
    )
    $pattern = '^USBip-[0-9.]+-' + $Arch + '\.exe$'
    $hits = @($Assets | Where-Object { $_.name -match $pattern })
    if ($hits.Count -ne 1) {
        $names = (@($Assets | ForEach-Object { $_.name }) -join ', ')
        throw "Expected exactly one asset matching $pattern but found $($hits.Count). Assets: $names. Open the release page and install manually."
    }
    return $hits[0]
}

function Compare-VtDigest {
    <# GitHub gives 'sha256:<hex>' (or nothing). Returns 'Match', 'Mismatch' or 'Unavailable'. #>
    param([string]$Digest, [Parameter(Mandatory)][string]$ActualSha256)
    if ([string]::IsNullOrWhiteSpace($Digest)) { return 'Unavailable' }
    if ($Digest -notmatch '^sha256:([0-9a-fA-F]{64})$') { return 'Unavailable' }
    if ($Matches[1].ToLowerInvariant() -eq $ActualSha256.ToLowerInvariant()) { return 'Match' }
    return 'Mismatch'
}

function Get-VtInnoExitMeaning {
    <# Inno Setup setup.exe exit codes: https://jrsoftware.org/ishelp/topic_setupcmdline.htm #>
    param([int]$Code)
    switch ($Code) {
        0 { 'Setup finished successfully.' }
        1 { 'Setup failed to initialize.' }
        2 { 'The user clicked Cancel in the wizard before the installation started.' }
        3 { 'A fatal error occurred while preparing to move to the next installation phase (for example, from displaying the pre-installation wizard pages to the actual installation process).' }
        4 { 'A fatal error occurred during the actual installation process.' }
        5 { 'The user clicked Cancel during the actual installation process, or chose Abort at an Abort-Retry-Ignore box.' }
        6 { 'Setup was terminated by the debugger or the setup process was forcibly closed.' }
        7 { 'The Preparing to Install stage determined that Setup cannot proceed with installation.' }
        8 { 'The Preparing to Install stage determined that Setup cannot proceed with installation, and that the system needs to be restarted in order to correct the problem.' }
        default { "Unknown exit code $Code." }
    }
}

# --------------------------------------------------------------------------------------------
# usbip-win2 output parsing (formats from userspace/usbip/list.cpp, port.cpp at v.0.9.8.1)
# --------------------------------------------------------------------------------------------

function ConvertFrom-VtUsbipList {
    <# Parses `usbip list -r <host>` output. One object per exported device:
       BusId, Vid, Pid (lowercase hex), Description, Path, Class, Interfaces[].
       Device line:    '{busid centered in 11}: {vendor} : {product} (vvvv:pppp)'
       Following:      '           : {path}' and '           : {class/subclass/protocol (cc/ss/pp)}'
       Interface line: '           :  N - {class...}'                                           #>
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines = @())
    $devices = New-Object System.Collections.Generic.List[object]
    $current = $null
    $detail = 0
    foreach ($raw in $Lines) {
        if ($null -eq $raw) { continue }
        $line = $raw.TrimEnd("`r", "`n")
        if ($line -match '^\s*(?<busid>[^\s:]+)\s*:\s+(?<desc>.*\((?<vid>[0-9a-fA-F]{4}):(?<pid>[0-9a-fA-F]{4})\))\s*$') {
            $current = [pscustomobject]@{
                BusId       = $Matches['busid']
                Vid         = $Matches['vid'].ToLowerInvariant()
                Pid         = $Matches['pid'].ToLowerInvariant()
                Description = $Matches['desc']
                Path        = ''
                Class       = ''
                Interfaces  = New-Object System.Collections.Generic.List[string]
            }
            $devices.Add($current)
            $detail = 0
            continue
        }
        if ($null -ne $current -and $line -match '^\s*:\s+(?<rest>.*?)\s*$') {
            $rest = $Matches['rest']
            if ($rest -match '^(?<n>\d+)\s+-\s+(?<cls>.*)$') {
                $current.Interfaces.Add($Matches['cls'])
            }
            elseif ($detail -eq 0) { $current.Path = $rest; $detail = 1 }
            elseif ($detail -eq 1) { $current.Class = $rest; $detail = 2 }
            continue
        }
    }
    return $devices.ToArray()
}

function ConvertFrom-VtUsbipPort {
    <# Parses `usbip port` output. One object per imported device:
       Port (int), Speed, Description, Vid, Pid, ServerHost, ServerPort, BusId, RemoteBusDev, Serial, Mode. #>
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines = @())
    $ports = New-Object System.Collections.Generic.List[object]
    $current = $null
    foreach ($raw in $Lines) {
        if ($null -eq $raw) { continue }
        $line = $raw.TrimEnd("`r", "`n")
        if ($line -match '^Port\s+(?<port>\d+):\s+device in use at\s+(?<speed>.*?)\s*$') {
            $current = [pscustomobject]@{
                Port         = [int]$Matches['port']
                Speed        = $Matches['speed']
                Description  = ''
                Vid          = ''
                Pid          = ''
                ServerHost   = ''
                ServerPort   = 0
                BusId        = ''
                RemoteBusDev = ''
                Serial       = ''
                Mode         = ''
            }
            $ports.Add($current)
            continue
        }
        if ($null -eq $current) { continue }
        if ($line -match '^\s*->\s*usbip://(?<host>.+):(?<tcp>\d+)/(?<busid>\S+)\s*$') {
            $current.ServerHost = $Matches['host'].Trim('[', ']')
            $current.ServerPort = [int]$Matches['tcp']
            $current.BusId = $Matches['busid']
        }
        elseif ($line -match '^\s*->\s*remote bus/dev:\s*(?<bd>\S+)\s*$') { $current.RemoteBusDev = $Matches['bd'] }
        elseif ($line -match '^\s*->\s*serial:\s*(?<s>.*?)\s*$') { $current.Serial = $Matches['s'] }
        elseif ($line -match '^\s*->\s*mode:\s*(?<m>.*?)\s*$') { $current.Mode = $Matches['m'] }
        elseif ($line -match '^\s+(?<desc>.*\((?<vid>[0-9a-fA-F]{4}):(?<pid>[0-9a-fA-F]{4})\))\s*$') {
            $current.Description = $Matches['desc']
            $current.Vid = $Matches['vid'].ToLowerInvariant()
            $current.Pid = $Matches['pid'].ToLowerInvariant()
        }
    }
    return $ports.ToArray()
}

function Test-VtXboxAdapter {
    <# True for Microsoft Xbox Wireless Adapter for Windows: 045e:02fe or 045e:02e6. #>
    param([Parameter(Mandatory)]$Device)
    return ($Device.Vid -eq $script:XboxVendorId) -and ($script:XboxAdapterProductIds -contains $Device.Pid)
}

function Find-VtImportedPort {
    <# Finds the imported port for a server host + bus id (hostname compared case-insensitively). #>
    param(
        [AllowEmptyCollection()][object[]]$Ports = @(),
        [Parameter(Mandatory)][string]$Box,
        [Parameter(Mandatory)][string]$BusId
    )
    foreach ($p in $Ports) {
        if ($p.BusId -eq $BusId -and $p.ServerHost -ieq $Box) { return $p }
    }
    # The driver may store a resolved address instead of the name that was typed.
    foreach ($p in $Ports) {
        if ($p.BusId -eq $BusId) { return $p }
    }
    return $null
}

function Get-VtBackoffDelay {
    <# Delay before attach attempt number $Attempt (1-based): 2, 4, 8, 16, then capped. #>
    param([int]$Attempt, [int]$Min = 2, [int]$Max = 30)
    if ($Attempt -lt 1) { $Attempt = 1 }
    $exp = [Math]::Min($Attempt - 1, 10)
    $delay = $Min * [Math]::Pow(2, $exp)
    return [int][Math]::Min($delay, $Max)
}

# --------------------------------------------------------------------------------------------
# Network
# --------------------------------------------------------------------------------------------

function Test-VtTcpPort {
    <# TCP connect with a timeout (works on 5.1 and 7, unlike a slow Test-NetConnection).
       Returns @{ Connected; Error; Millis }. #>
    param(
        [Parameter(Mandatory)][string]$HostName,
        [Parameter(Mandatory)][int]$Port,
        [int]$TimeoutMs = 3000
    )
    $client = New-Object System.Net.Sockets.TcpClient
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try {
        $iar = $client.BeginConnect($HostName, $Port, $null, $null)
        if (-not $iar.AsyncWaitHandle.WaitOne($TimeoutMs, $false)) {
            return [pscustomobject]@{ Connected = $false; Error = 'timeout'; Millis = $sw.ElapsedMilliseconds }
        }
        $client.EndConnect($iar)
        return [pscustomobject]@{ Connected = $true; Error = ''; Millis = $sw.ElapsedMilliseconds }
    }
    catch {
        $inner = $_.Exception
        while ($inner.InnerException) { $inner = $inner.InnerException }
        $kind = 'error'
        if ($inner -is [System.Net.Sockets.SocketException]) {
            switch ($inner.SocketErrorCode) {
                'ConnectionRefused' { $kind = 'refused' }
                'TimedOut' { $kind = 'timeout' }
                'HostUnreachable' { $kind = 'unreachable' }
                'NetworkUnreachable' { $kind = 'unreachable' }
                'HostNotFound' { $kind = 'dns' }
                'TryAgain' { $kind = 'dns' }
                default { $kind = 'error' }
            }
        }
        return [pscustomobject]@{ Connected = $false; Error = "$kind ($($inner.Message))"; Millis = $sw.ElapsedMilliseconds }
    }
    finally {
        $client.Close()
    }
}

function Get-VtBoxDiagnosis {
    <# Turns a ping result + TCP test into plain advice. Returns @{ Level = 'ok'|'fail'; Message; Fix }. #>
    param(
        [Parameter(Mandatory)]$Tcp,
        [Nullable[bool]]$PingOk = $null,
        [Parameter(Mandatory)][string]$Box,
        [int]$Port = 3240
    )
    if ($Tcp.Connected) {
        return [pscustomobject]@{ Level = 'ok'; Message = "TCP ${Box}:$Port is reachable ($($Tcp.Millis) ms)."; Fix = '' }
    }
    $err = "$($Tcp.Error)"
    if ($err -like 'refused*') {
        return [pscustomobject]@{
            Level   = 'fail'
            Message = "The box answered but nothing listens on port $Port (connection refused)."
            Fix     = 'On the TV open VirtualThere Server and make sure the server is running ("Stop server" is shown on its button, not "Start server"). Check that the port shown in the app is the one you use (-Port).'
        }
    }
    if ($err -like 'dns*') {
        return [pscustomobject]@{
            Level   = 'fail'
            Message = "Could not resolve '$Box'."
            Fix     = 'Use the box IP address as shown at the top of the VirtualThere app, for example 192.168.1.50.'
        }
    }
    if ($PingOk -eq $true) {
        return [pscustomobject]@{
            Level   = 'fail'
            Message = "The box answers ping but TCP $Port does not connect ($err)."
            Fix     = 'Something filters the port: check "Allowed client networks" in the app (empty = whole LAN) includes this PC, third-party firewalls/VPN on the PC, and that the app is running in the foreground or as a service.'
        }
    }
    return [pscustomobject]@{
        Level   = 'fail'
        Message = "Cannot reach $Box on TCP $Port ($err) and ping is $(if ($PingOk -eq $false) { 'also failing' } else { 'unknown' })."
        Fix     = 'Check the IP address (it may have changed: give the box a DHCP reservation), that the box is powered on and not asleep (screen saver / HDMI-CEC standby), that both devices are on the same subnet/VLAN, and that the router has no "AP/client isolation" on Wi-Fi.'
    }
}

# --------------------------------------------------------------------------------------------
# Device Manager (PnP) checks for the Xbox adapter
# --------------------------------------------------------------------------------------------

function Get-VtXboxPnp {
    <# Present PnP devices whose instance id carries VID_045E and PID_02FE / PID_02E6. #>
    try {
        $devs = @(Get-PnpDevice -PresentOnly -ErrorAction Stop |
                Where-Object { $_.InstanceId -match 'VID_045E&PID_(02FE|02E6)' })
        return $devs
    }
    catch {
        Write-Verbose "Get-PnpDevice failed: $($_.Exception.Message)"
        return @()
    }
}

function Get-VtPnpVerdict {
    <# Judges Get-PnpDevice results for the adapter. Returns @{ Level = 'ok'|'warn'|'fail'; Message; Fix }.
       Each device needs: Status, Class, FriendlyName, Problem (optional), InstanceId. #>
    param([AllowEmptyCollection()][object[]]$Devices = @())
    if (@($Devices).Count -eq 0) {
        return [pscustomobject]@{
            Level   = 'fail'
            Message = 'Windows does not list the adapter in Device Manager (VID_045E PID_02FE / PID_02E6 not present).'
            Fix     = 'Run `usbip port`: if no port is listed the attach did not complete, so run Connect-VirtualThere.ps1 again. If a port is listed, wait 10-20 seconds (Windows enumerates it like a freshly plugged-in USB device) and run this check again.'
        }
    }
    $bad = @($Devices | Where-Object { $_.Status -ne 'OK' })
    if ($bad.Count -eq 0) {
        $names = (@($Devices | ForEach-Object { if ($_.FriendlyName) { $_.FriendlyName } else { $_.InstanceId } }) -join '; ')
        return [pscustomobject]@{
            Level   = 'ok'
            Message = "Device Manager shows the adapter with a working driver: $names."
            Fix     = ''
        }
    }
    $needsDriver = @($bad | Where-Object {
            $_.Status -eq 'Unknown' -or
            ($_.PSObject.Properties['Problem'] -and "$($_.Problem)" -match 'FAILED_INSTALL|CM_PROB_NOT_CONFIGURED|NEED_RESTART|28') -or
            ("$($_.FriendlyName)" -match 'XBOX ACC|Unknown')
        })
    if ($needsDriver.Count -gt 0) {
        return [pscustomobject]@{
            Level   = 'warn'
            Message = 'The adapter is visible but has no working driver yet (Device Manager shows "XBOX ACC" or an unknown device).'
            Fix     = 'Let Windows fetch it: Settings > Windows Update > Advanced options > Optional updates > Driver updates, tick the Microsoft Xbox / "Xbox Wireless Adapter" driver and install. Or run `pnputil /scan-devices`. As a last resort search the Microsoft Update Catalog for the hardware ID USB\VID_045E&PID_02FE (or PID_02E6). Do not install random driver packs.'
        }
    }
    $detail = (@($bad | ForEach-Object { "$($_.FriendlyName) [$($_.Status)]" }) -join '; ')
    return [pscustomobject]@{
        Level   = 'fail'
        Message = "Device Manager reports a problem: $detail."
        Fix     = 'Open Device Manager, right-click the device > Properties and read the error code. Send it back together with the Test-VirtualThere.ps1 summary.'
    }
}

function Get-VtDriverSignatureVerdict {
    <# usbip2_*.sys may be signed through a catalog, so 'NotSigned' on the file alone is not proof.
       SigStatus / SigType come from Get-AuthenticodeSignature; PnpIsSigned from Win32_PnPSignedDriver
       (Nullable). Returns @{ Level = 'ok'|'warn'|'fail'; Message }. #>
    param(
        [string]$FileName,
        [string]$SigStatus,
        [string]$SigType = '',
        [Nullable[bool]]$PnpIsSigned = $null
    )
    if ($SigStatus -eq 'Valid') {
        return [pscustomobject]@{ Level = 'ok'; Message = "$FileName signature is Valid ($SigType)." }
    }
    if ($SigStatus -eq 'FILE_MISSING') {
        return [pscustomobject]@{ Level = 'fail'; Message = "$FileName is missing from C:\Windows\System32\drivers." }
    }
    if ($PnpIsSigned -eq $true) {
        return [pscustomobject]@{ Level = 'ok'; Message = "$FileName reports '$SigStatus' as a bare file, but Windows marks its installed driver package as signed (catalog signing). That is fine." }
    }
    if ($SigStatus -eq 'NotSigned' -or $SigStatus -eq 'UnknownError') {
        return [pscustomobject]@{ Level = 'warn'; Message = "$FileName shows '$SigStatus' and Windows has no signed driver record for it. Catalog-signed drivers can look like this; check Device Manager > driver properties > Driver details > Digital signer." }
    }
    return [pscustomobject]@{ Level = 'fail'; Message = "$FileName signature status is '$SigStatus'. The driver may not load with Secure Boot on." }
}

# --------------------------------------------------------------------------------------------
# Android / adb output parsing
# --------------------------------------------------------------------------------------------

function ConvertFrom-VtAdbDeviceList {
    <# `adb devices` -> objects with Serial and State (device | unauthorized | offline | ...). #>
    param([AllowEmptyCollection()][AllowEmptyString()][string[]]$Lines = @())
    $result = New-Object System.Collections.Generic.List[object]
    foreach ($line in $Lines) {
        if ($line -match '^(?<serial>\S+)\s+(?<state>device|unauthorized|offline|authorizing|no permissions\S*|bootloader|recovery|sideload|host)\b') {
            $result.Add([pscustomobject]@{ Serial = $Matches['serial']; State = $Matches['state'] })
        }
    }
    return $result.ToArray()
}

function Get-VtAdbConnectVerdict {
    <# Classifies the text printed by `adb connect host:port` (+ optionally the state of that serial).
       Kind: connected | unauthorized | refused | timeout | other. #>
    param([AllowEmptyString()][string]$Text, [string]$State = '')
    if ($State -eq 'unauthorized') { return 'unauthorized' }
    if ($Text -match '(?i)unauthorized') { return 'unauthorized' }
    if ($Text -match '(?i)(actively refused|10061|connection refused)') { return 'refused' }
    if ($Text -match '(?i)(timed out|10060|no route|unreachable|10065|10051)') { return 'timeout' }
    if ($Text -match '(?i)(connected to|already connected)') { return 'connected' }
    return 'other'
}

function Get-VtAdbInstallVerdict {
    <# Maps `adb install` output to an actionable message. Returns @{ Ok; Message; Fix }. #>
    param([AllowEmptyString()][string]$Text)
    if ($Text -match '(?m)^\s*Success\s*$') {
        return [pscustomobject]@{ Ok = $true; Message = 'Installed.'; Fix = '' }
    }
    $rules = @(
        @{ Pattern = 'INSTALL_FAILED_UPDATE_INCOMPATIBLE|INSTALL_FAILED_SIGNATURE|signatures do not match'
            Message = 'An older VirtualThere with a different signing key is installed.'
            Fix = 'Uninstall it first (this deletes its settings): adb -s <box>:<port> uninstall dev.virtualthere.server   then run this script again.'
        },
        @{ Pattern = 'INSTALL_FAILED_OLDER_SDK'
            Message = 'The box runs an Android version older than the app supports (needs Android 7.0 / API 24).'
            Fix = 'This box cannot run the app.'
        },
        @{ Pattern = 'INSTALL_FAILED_NO_MATCHING_ABIS'
            Message = 'The APK has no native library for this CPU.'
            Fix = 'Send the output of: adb shell getprop ro.product.cpu.abilist'
        },
        @{ Pattern = 'INSTALL_FAILED_INSUFFICIENT_STORAGE'
            Message = 'Not enough free storage on the box.'
            Fix = 'Free some space (Settings > Apps, remove unused apps) and retry.'
        },
        @{ Pattern = 'INSTALL_FAILED_USER_RESTRICTED|INSTALL_FAILED_VERIFICATION_FAILURE|Install canceled by user'
            Message = 'The box refused the install (restriction or a prompt on the TV was declined).'
            Fix = 'Look at the TV: accept any "Install via USB / Allow installation" prompt with the remote, check Developer options for "Install via USB", then retry.'
        },
        @{ Pattern = 'INSTALL_FAILED_VERSION_DOWNGRADE'
            Message = 'A newer version is already installed.'
            Fix = 'Uninstall it first: adb -s <box>:<port> uninstall dev.virtualthere.server'
        },
        @{ Pattern = 'INSTALL_PARSE_FAILED|INSTALL_FAILED_INVALID_APK|Failure \[INSTALL_FAILED_INVALID'
            Message = 'The APK file is damaged or incomplete.'
            Fix = 'Download it again from the release page.'
        }
    )
    foreach ($r in $rules) {
        if ($Text -match $r.Pattern) {
            return [pscustomobject]@{ Ok = $false; Message = $r.Message; Fix = $r.Fix }
        }
    }
    return [pscustomobject]@{ Ok = $false; Message = 'adb install did not report Success.'; Fix = 'Read the adb output above and send it back if unclear.' }
}
