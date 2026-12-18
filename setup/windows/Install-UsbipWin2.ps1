<#
.SYNOPSIS
    Installs the usbip-win2 USB/IP client (driver + usbip.exe + GUI) on this Windows PC.

.DESCRIPTION
    1. Needs Administrator (re-launches itself elevated when it is not).
    2. Asks the GitHub API for the latest vadimgrn/usbip-win2 release and picks the single
       USBip-<version>-x64.exe (arm64 on an ARM64 PC) asset.
    3. Skips everything if the same or a newer version is already installed (unless -Force).
    4. Downloads it to a temp folder, prints its SHA-256, compares it with the digest GitHub
       publishes, checks the Authenticode signature (aborts unless -Force).
    5. Offers a System Restore point (usbip-win2 recommends one), warns that installing restarts
       USB hubs, then runs the Inno Setup installer silently:
         /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /COMPONENTS=main,client,gui /LOG=...
    6. Reports the exit code and tells you to reboot (the installer always wants a restart).

.PARAMETER Force
    Install even if the same/newer version is present, and continue when the digest or the
    Authenticode check does not pass. Use only if you understand why it failed.

.PARAMETER SkipRestorePoint
    Do not offer to create a restore point.

.PARAMETER Yes
    Answer every question with its default (restore point: yes, install: yes, reboot: no).

.PARAMETER InstallerPath
    Use this already-downloaded USBip-*.exe instead of downloading (offline use). The digest check
    is skipped; the signature check still runs.

.EXAMPLE
    .\Install-UsbipWin2.ps1
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$SkipRestorePoint,
    [switch]$Yes,
    [string]$InstallerPath = '',
    # Internal: set when this script re-launched itself elevated, so the window waits before closing.
    [switch]$Elevated
)

$ErrorActionPreference = 'Stop'
$commonPath = Join-Path $PSScriptRoot 'VirtualThere.Common.ps1'
if (-not (Test-Path -LiteralPath $commonPath)) {
    throw "VirtualThere.Common.ps1 is missing next to this script. Download the whole setup\windows folder, not just one file."
}
. $commonPath

$script:ExitCodeToReturn = 0

function Exit-VtScript {
    param([int]$Code = 1)
    $script:ExitCodeToReturn = $Code
    throw [System.OperationCanceledException]::new('stop')
}

function Wait-VtClose {
    if ($Elevated) {
        Write-VtLine ''
        [void](Read-Host 'Press Enter to close this window')
    }
}

# ---------------------------------------------------------------------------------------------
# 0. Elevation
# ---------------------------------------------------------------------------------------------
if (-not (Test-VtAdmin)) {
    Write-VtStep 'Administrator rights needed'
    if ($Elevated) {
        Write-VtFail 'Still not elevated after trying to re-launch. Right-click Start > Terminal (Admin) and run this script again.'
        exit 1
    }
    Write-VtInfo 'The driver install needs Administrator. Windows will now ask for permission (UAC) and open a new window.'
    $exe = (Get-Process -Id $PID).Path
    $argList = New-Object System.Collections.Generic.List[string]
    $argList.AddRange([string[]]@('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"{0}"' -f $PSCommandPath), '-Elevated'))
    if ($Force) { $argList.Add('-Force') }
    if ($SkipRestorePoint) { $argList.Add('-SkipRestorePoint') }
    if ($Yes) { $argList.Add('-Yes') }
    if ($InstallerPath) { $argList.Add('-InstallerPath'); $argList.Add(('"{0}"' -f $InstallerPath)) }
    try {
        $p = Start-Process -FilePath $exe -ArgumentList ($argList.ToArray() -join ' ') -Verb RunAs -Wait -PassThru
        exit $p.ExitCode
    }
    catch {
        Write-VtFail "Could not elevate: $($_.Exception.Message)"
        Write-VtFix 'Right-click Start > Terminal (Admin) (or "Windows PowerShell (Admin)"), cd to this folder and run .\Install-UsbipWin2.ps1 again.'
        exit 1
    }
}

$tempDir = $null
try {
    # -----------------------------------------------------------------------------------------
    # 1. This PC
    # -----------------------------------------------------------------------------------------
    Write-VtStep 'Checking this PC'
    $arch = Get-VtOsArchitecture
    $os = Get-CimInstance Win32_OperatingSystem
    Write-VtInfo "Windows: $($os.Caption) build $($os.BuildNumber), architecture $arch"
    if ([int]$os.BuildNumber -lt 18362) {
        Write-VtFail 'usbip-win2 needs Windows 10 version 1903 (build 18362) or newer, or Windows 11.'
        Exit-VtScript 1
    }
    switch ($arch) {
        'x64' { Write-VtOk 'x64 PC: the x64 installer will be used.' }
        'arm64' {
            Write-VtWarn 'This is an ARM64 PC. The arm64 installer will be used; this has not been tried with VirtualThere.'
        }
        default {
            Write-VtFail "This PC reports architecture '$arch'; usbip-win2 only ships x64 and arm64 installers."
            Exit-VtScript 1
        }
    }

    $sb = Get-VtSecureBootState
    switch ($sb) {
        'On' { Write-VtOk 'Secure Boot: ON. That is fine: the usbip-win2 release drivers are Microsoft-signed, no test signing needed.' }
        'Off' { Write-VtInfo 'Secure Boot: OFF. Fine for usbip-win2 (the release drivers are signed either way).' }
        'Unsupported' { Write-VtInfo 'Secure Boot: not supported (legacy BIOS boot). Fine for usbip-win2.' }
        default { Write-VtInfo 'Secure Boot: could not be read.' }
    }

    # -----------------------------------------------------------------------------------------
    # 2. Already installed?
    # -----------------------------------------------------------------------------------------
    $installed = Get-VtInstalledUsbip
    if ($installed) {
        Write-VtInfo "usbip-win2 is already installed: version $($installed.Version) ($($installed.Source))."
    }
    else {
        Write-VtInfo 'usbip-win2 is not installed yet.'
    }

    # -----------------------------------------------------------------------------------------
    # 3. Find the installer
    # -----------------------------------------------------------------------------------------
    $asset = $null
    $release = $null
    $installer = $null
    $tempDir = Join-Path ([IO.Path]::GetTempPath()) ('VirtualThere-usbip-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))

    if ($InstallerPath) {
        Write-VtStep 'Using the local installer you gave'
        if (-not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) {
            Write-VtFail "No such file: $InstallerPath"
            Exit-VtScript 1
        }
        $installer = (Resolve-Path -LiteralPath $InstallerPath).Path
        $latestVersion = ConvertTo-VtVersion (Split-Path -Leaf $installer)
    }
    else {
        Write-VtStep 'Looking up the latest usbip-win2 release'
        Enable-VtTls12
        $ProgressPreference = 'SilentlyContinue'
        $headers = @{ 'User-Agent' = 'VirtualThere-setup'; 'Accept' = 'application/vnd.github+json' }
        try {
            $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/vadimgrn/usbip-win2/releases/latest' -Headers $headers
        }
        catch {
            Write-VtFail "Could not reach the GitHub API: $($_.Exception.Message)"
            Write-VtFix 'Check your internet connection (and proxy/VPN). Or download USBip-<version>-x64.exe yourself from https://github.com/vadimgrn/usbip-win2/releases/latest and run: .\Install-UsbipWin2.ps1 -InstallerPath <that file>'
            Exit-VtScript 1
        }
        Write-VtInfo "Latest release: $($release.tag_name) (published $($release.published_at)) $($release.html_url)"

        $wantArch = if ($arch -eq 'arm64') { 'arm64' } else { 'x64' }
        try {
            $asset = Select-VtUsbipAsset -Assets @($release.assets) -Arch $wantArch
        }
        catch {
            Write-VtFail $_.Exception.Message
            Exit-VtScript 1
        }
        $latestVersion = ConvertTo-VtVersion $asset.name
        if (-not $latestVersion) { $latestVersion = ConvertTo-VtVersion $release.tag_name }
        Write-VtInfo "Installer: $($asset.name) ($([math]::Round($asset.size / 1MB, 1)) MB)"
    }

    if ($installed -and $latestVersion -and ($installed.Version -ge $latestVersion)) {
        if ($Force) {
            Write-VtWarn "Installed version $($installed.Version) is already >= $latestVersion; reinstalling because of -Force."
        }
        else {
            Write-VtOk "usbip-win2 $($installed.Version) is already installed and is the latest ($latestVersion). Nothing to do."
            Write-VtInfo 'Use -Force to reinstall anyway. Next step: .\Connect-VirtualThere.ps1 -Box <box-ip> -Watch'
            Exit-VtScript 0
        }
    }

    # -----------------------------------------------------------------------------------------
    # 4. Download + verify
    # -----------------------------------------------------------------------------------------
    if (-not $InstallerPath) {
        New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
        $installer = Join-Path $tempDir $asset.name
        Write-VtStep 'Downloading'
        Write-VtInfo $asset.browser_download_url
        try {
            Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $installer -UseBasicParsing -Headers @{ 'User-Agent' = 'VirtualThere-setup' }
        }
        catch {
            Write-VtFail "Download failed: $($_.Exception.Message)"
            Write-VtFix 'Retry in a minute, or download the file in your browser and use -InstallerPath.'
            Exit-VtScript 1
        }
    }

    Write-VtStep 'Verifying the download'
    $hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-VtInfo "SHA-256: $hash"
    if ($asset) {
        $digestProp = $asset.PSObject.Properties['digest']
        $digest = if ($digestProp) { [string]$digestProp.Value } else { '' }
        switch (Compare-VtDigest -Digest $digest -ActualSha256 $hash) {
            'Match' { Write-VtOk "Matches the digest GitHub publishes for this asset ($digest)." }
            'Mismatch' {
                Write-VtFail "DIGEST MISMATCH. GitHub says $digest but the file is sha256:$hash."
                if ($Force) { Write-VtWarn 'Continuing because of -Force.' }
                else {
                    Write-VtFix 'Delete the file and run again. If it keeps happening, do not install; report it.'
                    Exit-VtScript 1
                }
            }
            default { Write-VtWarn 'GitHub did not publish a digest for this asset, so there is nothing to compare with. The hash above is for your records.' }
        }
    }

    $sig = Get-AuthenticodeSignature -LiteralPath $installer
    $signer = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '(none)' }
    Write-VtInfo "Authenticode: $($sig.Status); signer: $signer"
    if ($sig.Status -eq 'Valid') {
        Write-VtOk 'The installer has a valid digital signature.'
    }
    elseif ($Force) {
        Write-VtWarn "Signature status is '$($sig.Status)' ($($sig.StatusMessage)). Continuing because of -Force."
    }
    else {
        Write-VtFail "Signature status is '$($sig.Status)': $($sig.StatusMessage)"
        Write-VtInfo 'Upstream signs the drivers with a Microsoft signature, but the installer exe itself may carry a different (or test) certificate.'
        Write-VtFix 'If you downloaded it from the official release page above and the SHA-256 matched, re-run with -Force to accept an unsigned/untrusted installer. Otherwise stop here.'
        Exit-VtScript 1
    }

    # -----------------------------------------------------------------------------------------
    # 5. Restore point, warning, install
    # -----------------------------------------------------------------------------------------
    if (-not $SkipRestorePoint) {
        Write-VtStep 'System restore point'
        Write-VtInfo 'usbip-win2 recommends creating a restore point first: this installs kernel drivers.'
        if (Read-VtYesNo -Question 'Create a restore point now?' -Default $true -AssumeDefault:$Yes) {
            try {
                if (Get-Command Checkpoint-Computer -ErrorAction SilentlyContinue) {
                    Checkpoint-Computer -Description 'Before usbip-win2 (VirtualThere)' -RestorePointType 'MODIFY_SETTINGS'
                }
                else {
                    # PowerShell 7 does not ship Checkpoint-Computer; Windows PowerShell does.
                    $wp = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
                    $cp = Invoke-VtNative -FilePath $wp -Arguments @('-NoProfile', '-Command', "Checkpoint-Computer -Description 'Before usbip-win2 (VirtualThere)' -RestorePointType MODIFY_SETTINGS -ErrorAction Stop")
                    if ($cp.ExitCode -ne 0) { throw $cp.Text.Trim() }
                }
                Write-VtOk 'Restore point created.'
            }
            catch {
                Write-VtWarn "Could not create a restore point: $($_.Exception.Message)"
                Write-VtInfo 'Usual causes: System Protection is off for C: (Start > "Create a restore point" > Configure > Turn on), or Windows only allows one restore point per 24 hours.'
                if (-not (Read-VtYesNo -Question 'Continue WITHOUT a restore point?' -Default $false -AssumeDefault:$Yes)) {
                    Write-VtFix 'Turn on System Protection and run this script again (or use -SkipRestorePoint).'
                    Exit-VtScript 1
                }
            }
        }
    }

    Write-VtStep 'About to install'
    Write-VtWarn 'Installing restarts the USB hubs. Your USB mouse/keyboard/headset/controller may blink or disconnect for a few seconds.'
    Write-VtInfo 'The installer needs a reboot afterwards; it will not reboot by itself (/NORESTART).'
    if (-not (Read-VtYesNo -Question 'Install usbip-win2 now?' -Default $true -AssumeDefault:$Yes)) {
        Write-VtInfo 'Cancelled. Nothing was installed.'
        Exit-VtScript 0
    }

    $logPath = Join-Path ([IO.Path]::GetTempPath()) 'usbip-win2-install.log'
    $arguments = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /COMPONENTS=main,client,gui /LOG="{0}"' -f $logPath
    Write-VtInfo "Running: $installer $arguments"
    $proc = Start-Process -FilePath $installer -ArgumentList $arguments -Wait -PassThru
    $code = $proc.ExitCode
    Write-VtInfo "Installer exit code: $code - $(Get-VtInnoExitMeaning $code)"
    Write-VtInfo "Installer log: $logPath"
    if ($code -ne 0) {
        Write-VtFail 'The installer did not finish cleanly.'
        Write-VtFix "Open the log above and look for the last 'Exception' or 'Failed' line, then send it back. If a previous usbip-win2 is half-installed, uninstall it in Settings > Apps first and retry."
        Exit-VtScript 2
    }

    $after = Get-VtInstalledUsbip
    if ($after) { Write-VtOk "usbip-win2 $($after.Version) is installed ($($after.Path))." }
    else { Write-VtWarn 'Setup said success but usbip.exe was not found in the usual place; check Settings > Apps.' }

    Write-VtStep 'REBOOT NOW'
    Write-VtInfo 'The USB/IP drivers only load after a restart. Reboot before the next step.'
    Write-VtInfo 'After the reboot:  .\Test-VirtualThere.ps1 -Box <box-ip>   then   .\Connect-VirtualThere.ps1 -Box <box-ip> -Watch'
    if (Read-VtYesNo -Question 'Restart the PC now?' -Default $false -AssumeDefault:$Yes) {
        Restart-Computer -Force
    }
}
catch [System.OperationCanceledException] {
    Write-Verbose 'Stopped by Exit-VtScript (message already printed).'
}
catch {
    Write-VtFail "Unexpected error: $($_.Exception.Message)"
    Write-VtInfo $_.ScriptStackTrace
    $script:ExitCodeToReturn = 1
}
if ($tempDir -and (Test-Path -LiteralPath $tempDir)) {
    Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
}
Wait-VtClose
exit $script:ExitCodeToReturn
