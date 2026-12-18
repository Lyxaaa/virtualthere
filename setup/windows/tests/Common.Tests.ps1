# Pester 5 tests for the pure functions in VirtualThere.Common.ps1.
# Sample outputs follow the print formats of usbip-win2 v.0.9.8.1:
#   userspace/usbip/list.cpp  ("{:^11}: {}" / "{:11}: {}" / "{:11}: {:2} - {}")
#   userspace/usbip/port.cpp  ("Port {:02}: device in use at {}" + "-> usbip://host:port/busid" ...)
# Run:  Invoke-Pester -Path setup/windows/tests

BeforeAll {
    . (Join-Path (Split-Path $PSScriptRoot -Parent) 'VirtualThere.Common.ps1')

    $script:ListXbox = @'
Exportable USB devices
======================
    1-1    : Microsoft Corp. : Xbox Wireless Adapter for Windows (045e:02fe)
           : /dev/bus/usb/001/002
           : Vendor Specific Class/Vendor Specific Subclass/Vendor Specific Protocol (ff/ff/ff)

           :  0 - Vendor Specific Class/Vendor Specific Subclass/Vendor Specific Protocol (ff/5d/01)
           :  1 - Vendor Specific Class/Vendor Specific Subclass/Vendor Specific Protocol (ff/5d/03)

'@

    $script:ListTwo = @'
Exportable USB devices
======================
    1-1    : unknown vendor : unknown product (045e:02e6)
           : /dev/bus/usb/001/002
           : (Defined at Interface level) (00/00/00)

           :  0 - Vendor Specific Class/Vendor Specific Subclass/Vendor Specific Protocol (ff/ff/ff)

   1-12    : Logitech, Inc. : Unifying Receiver (046d:c52b)
           : /dev/bus/usb/001/013
           : (Defined at Interface level) (00/00/00)

           :  0 - Human Interface Device/Boot Interface Subclass/Keyboard (03/01/01)
           :  1 - Human Interface Device/Boot Interface Subclass/Mouse (03/01/02)
           :  2 - Human Interface Device/No Subclass/None (03/00/00)

'@

    $script:PortOne = @'
Imported USB devices
====================
Port 01: device in use at High Speed(480Mbps)
         Microsoft Corp. : Xbox Wireless Adapter for Windows (045e:02fe)
           -> usbip://192.168.1.50:3240/1-1
           -> remote bus/dev: 001/002
           -> serial:
           -> mode: zero-copy
'@

    $script:PortTwo = @'
Imported USB devices
====================
Port 02: device in use at Full Speed(12Mbps)
         unknown vendor : unknown product (045e:02e6)
           -> usbip://box.lan:3240/1-1
           -> remote bus/dev: 001/002
           -> serial: ABC123
           -> mode: low-latency
Port 05: device in use at Super Speed(5000Mbps)
         Kingston : DataTraveler (0951:1666)
           -> usbip://10.0.0.7:3241/2-1.4
           -> remote bus/dev: 002/009
           -> serial:
           -> mode: zero-copy
'@
}

Describe 'ConvertFrom-VtUsbipList' {
    It 'parses the Xbox adapter exported by an Android server (busid 1-N)' {
        $d = @(ConvertFrom-VtUsbipList ($ListXbox -split "`n"))
        $d.Count | Should -Be 1
        $d[0].BusId | Should -Be '1-1'
        $d[0].Vid | Should -Be '045e'
        $d[0].Pid | Should -Be '02fe'
        $d[0].Description | Should -Be 'Microsoft Corp. : Xbox Wireless Adapter for Windows (045e:02fe)'
        $d[0].Path | Should -Be '/dev/bus/usb/001/002'
        $d[0].Class | Should -Match '\(ff/ff/ff\)$'
        $d[0].Interfaces.Count | Should -Be 2
    }

    It 'parses several devices, unknown vendor names and wider busids' {
        $d = @(ConvertFrom-VtUsbipList ($ListTwo -split "`n"))
        $d.Count | Should -Be 2
        $d[0].BusId | Should -Be '1-1'
        $d[0].Pid | Should -Be '02e6'
        $d[0].Description | Should -Be 'unknown vendor : unknown product (045e:02e6)'
        $d[1].BusId | Should -Be '1-12'
        $d[1].Vid | Should -Be '046d'
        $d[1].Interfaces.Count | Should -Be 3
    }

    It 'handles Windows line endings' {
        $d = @(ConvertFrom-VtUsbipList ($ListXbox -replace "`n", "`r`n" -split "`r`n"))
        $d.Count | Should -Be 1
        $d[0].BusId | Should -Be '1-1'
    }

    It 'returns nothing for an empty server answer and for error text' {
        @(ConvertFrom-VtUsbipList @()).Count | Should -Be 0
        @(ConvertFrom-VtUsbipList @('usbip: error: connect: No connection could be made because the target machine actively refused it.')).Count | Should -Be 0
        @(ConvertFrom-VtUsbipList @('')).Count | Should -Be 0
    }

    It 'does not treat path or class lines as devices' {
        $d = @(ConvertFrom-VtUsbipList ($ListXbox -split "`n"))
        ($d | ForEach-Object { $_.BusId }) -contains '/dev/bus/usb/001/002' | Should -BeFalse
    }
}

Describe 'ConvertFrom-VtUsbipPort' {
    It 'parses one imported device' {
        $p = @(ConvertFrom-VtUsbipPort ($PortOne -split "`n"))
        $p.Count | Should -Be 1
        $p[0].Port | Should -Be 1
        $p[0].Speed | Should -Be 'High Speed(480Mbps)'
        $p[0].Vid | Should -Be '045e'
        $p[0].Pid | Should -Be '02fe'
        $p[0].ServerHost | Should -Be '192.168.1.50'
        $p[0].ServerPort | Should -Be 3240
        $p[0].BusId | Should -Be '1-1'
        $p[0].RemoteBusDev | Should -Be '001/002'
        $p[0].Serial | Should -Be ''
        $p[0].Mode | Should -Be 'zero-copy'
    }

    It 'parses several devices, host names, custom ports and dotted busids' {
        $p = @(ConvertFrom-VtUsbipPort ($PortTwo -split "`n"))
        $p.Count | Should -Be 2
        $p[0].Port | Should -Be 2
        $p[0].ServerHost | Should -Be 'box.lan'
        $p[0].Serial | Should -Be 'ABC123'
        $p[0].Mode | Should -Be 'low-latency'
        $p[1].Port | Should -Be 5
        $p[1].ServerPort | Should -Be 3241
        $p[1].BusId | Should -Be '2-1.4'
        $p[1].Speed | Should -Be 'Super Speed(5000Mbps)'
    }

    It 'returns nothing when no device is imported' {
        @(ConvertFrom-VtUsbipPort @()).Count | Should -Be 0
        @(ConvertFrom-VtUsbipPort @('Imported USB devices', '====================')).Count | Should -Be 0
    }
}

Describe 'Test-VtXboxAdapter / Find-VtImportedPort' {
    It 'accepts exactly 045e:02fe and 045e:02e6' {
        Test-VtXboxAdapter ([pscustomobject]@{ Vid = '045e'; Pid = '02fe' }) | Should -BeTrue
        Test-VtXboxAdapter ([pscustomobject]@{ Vid = '045e'; Pid = '02e6' }) | Should -BeTrue
        Test-VtXboxAdapter ([pscustomobject]@{ Vid = '045e'; Pid = '028e' }) | Should -BeFalse
        Test-VtXboxAdapter ([pscustomobject]@{ Vid = '046d'; Pid = '02fe' }) | Should -BeFalse
    }

    It 'finds the imported port by host and busid, case-insensitively' {
        $ports = @(ConvertFrom-VtUsbipPort ($PortTwo -split "`n"))
        (Find-VtImportedPort -Ports $ports -Box 'BOX.LAN' -BusId '1-1').Port | Should -Be 2
        (Find-VtImportedPort -Ports $ports -Box '10.0.0.7' -BusId '2-1.4').Port | Should -Be 5
        Find-VtImportedPort -Ports $ports -Box 'box.lan' -BusId '9-9' | Should -BeNullOrEmpty
        Find-VtImportedPort -Ports @() -Box 'x' -BusId '1-1' | Should -BeNullOrEmpty
    }
}

Describe 'Select-VtUsbipAsset' {
    BeforeAll {
        $script:Assets = @(
            [pscustomobject]@{ name = 'USBip-0.9.8.1-x64.exe' },
            [pscustomobject]@{ name = 'USBip-0.9.8.1-arm64.exe' }
        )
    }
    It 'picks x64 and arm64 by architecture' {
        (Select-VtUsbipAsset -Assets $Assets -Arch x64).name | Should -Be 'USBip-0.9.8.1-x64.exe'
        (Select-VtUsbipAsset -Assets $Assets -Arch arm64).name | Should -Be 'USBip-0.9.8.1-arm64.exe'
    }
    It 'refuses when there is not exactly one match' {
        { Select-VtUsbipAsset -Assets @() -Arch x64 } | Should -Throw
        { Select-VtUsbipAsset -Assets @([pscustomobject]@{ name = 'readme.txt' }) -Arch x64 } | Should -Throw
        $dup = @($Assets[0], [pscustomobject]@{ name = 'USBip-0.9.9-x64.exe' })
        { Select-VtUsbipAsset -Assets $dup -Arch x64 } | Should -Throw
    }
    It 'does not match lookalike names' {
        $odd = @([pscustomobject]@{ name = 'USBip-0.9.8.1-x64.exe.sig' }, [pscustomobject]@{ name = 'xUSBip-0.9.8.1-x64.exe' })
        { Select-VtUsbipAsset -Assets $odd -Arch x64 } | Should -Throw
    }
}

Describe 'ConvertTo-VtVersion / Compare-VtDigest' {
    It 'extracts versions from tags and file names' {
        ConvertTo-VtVersion 'v.0.9.8.1' | Should -Be ([version]'0.9.8.1')
        ConvertTo-VtVersion 'USBip-0.9.8.1-x64.exe' | Should -Be ([version]'0.9.8.1')
        ConvertTo-VtVersion '0.9.8.1' | Should -BeGreaterThan ([version]'0.9.8')
        ConvertTo-VtVersion 'nothing' | Should -BeNullOrEmpty
        ConvertTo-VtVersion '' | Should -BeNullOrEmpty
    }
    It 'compares the GitHub digest with the real hash' {
        $h = ('ab' * 32)
        Compare-VtDigest -Digest "sha256:$h" -ActualSha256 $h.ToUpperInvariant() | Should -Be 'Match'
        Compare-VtDigest -Digest "sha256:$h" -ActualSha256 ('cd' * 32) | Should -Be 'Mismatch'
        Compare-VtDigest -Digest '' -ActualSha256 $h | Should -Be 'Unavailable'
        Compare-VtDigest -Digest $null -ActualSha256 $h | Should -Be 'Unavailable'
        Compare-VtDigest -Digest 'md5:abc' -ActualSha256 $h | Should -Be 'Unavailable'
    }
}

Describe 'Get-VtBackoffDelay' {
    It 'doubles from 2 and caps at 30' {
        1..8 | ForEach-Object { Get-VtBackoffDelay -Attempt $_ } | Should -Be @(2, 4, 8, 16, 30, 30, 30, 30)
        Get-VtBackoffDelay -Attempt 0 | Should -Be 2
        Get-VtBackoffDelay -Attempt 1000 | Should -Be 30
    }
}

Describe 'Get-VtBoxDiagnosis' {
    It 'is ok when TCP connects' {
        $d = Get-VtBoxDiagnosis -Tcp ([pscustomobject]@{ Connected = $true; Error = ''; Millis = 4 }) -PingOk $true -Box 'b'
        $d.Level | Should -Be 'ok'
    }
    It 'explains refused, filtered and unreachable differently' {
        $refused = Get-VtBoxDiagnosis -Tcp ([pscustomobject]@{ Connected = $false; Error = 'refused (x)'; Millis = 1 }) -PingOk $true -Box 'b'
        $refused.Message | Should -Match 'nothing listens'
        $filtered = Get-VtBoxDiagnosis -Tcp ([pscustomobject]@{ Connected = $false; Error = 'timeout'; Millis = 3000 }) -PingOk $true -Box 'b'
        $filtered.Message | Should -Match 'answers ping'
        $down = Get-VtBoxDiagnosis -Tcp ([pscustomobject]@{ Connected = $false; Error = 'timeout'; Millis = 3000 }) -PingOk $false -Box 'b'
        $down.Message | Should -Match 'Cannot reach'
        $down.Fix | Should -Match 'DHCP reservation'
    }
}

Describe 'Get-VtPnpVerdict' {
    It 'fails with no device, warns for XBOX ACC, passes for OK' {
        (Get-VtPnpVerdict @()).Level | Should -Be 'fail'
        $acc = [pscustomobject]@{ Status = 'Error'; Class = 'Unknown'; FriendlyName = 'XBOX ACC'; Problem = 'CM_PROB_FAILED_INSTALL'; InstanceId = 'USB\VID_045E&PID_02FE\1' }
        (Get-VtPnpVerdict @($acc)).Level | Should -Be 'warn'
        (Get-VtPnpVerdict @($acc)).Fix | Should -Match 'Windows Update'
        $ok = [pscustomobject]@{ Status = 'OK'; Class = 'Net'; FriendlyName = 'Xbox Wireless Adapter for Windows'; Problem = 'CM_PROB_NONE'; InstanceId = 'USB\VID_045E&PID_02FE\1' }
        (Get-VtPnpVerdict @($ok)).Level | Should -Be 'ok'
    }
}

Describe 'Get-VtDriverSignatureVerdict' {
    It 'treats catalog-signed drivers correctly' {
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'Valid' -SigType 'Catalog').Level | Should -Be 'ok'
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'NotSigned' -PnpIsSigned $true).Level | Should -Be 'ok'
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'NotSigned' -PnpIsSigned $false).Level | Should -Be 'warn'
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'NotSigned').Level | Should -Be 'warn'
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'HashMismatch').Level | Should -Be 'fail'
        (Get-VtDriverSignatureVerdict -FileName 'usbip2_ude.sys' -SigStatus 'FILE_MISSING').Level | Should -Be 'fail'
    }
}

Describe 'adb output parsing' {
    It 'parses adb devices' {
        $lines = @('List of devices attached', '192.168.1.50:5555	unauthorized', '192.168.1.51:40567	device', '')
        $d = @(ConvertFrom-VtAdbDeviceList $lines)
        $d.Count | Should -Be 2
        $d[0].State | Should -Be 'unauthorized'
        $d[1].Serial | Should -Be '192.168.1.51:40567'
        $d[1].State | Should -Be 'device'
    }
    It 'classifies adb connect results' {
        Get-VtAdbConnectVerdict -Text 'connected to 192.168.1.50:5555' | Should -Be 'connected'
        Get-VtAdbConnectVerdict -Text 'already connected to 192.168.1.50:5555' | Should -Be 'connected'
        Get-VtAdbConnectVerdict -Text 'connected to 192.168.1.50:5555' -State 'unauthorized' | Should -Be 'unauthorized'
        Get-VtAdbConnectVerdict -Text 'failed to connect to ''192.168.1.50:5555'': Connection refused' | Should -Be 'refused'
        Get-VtAdbConnectVerdict -Text 'cannot connect to 192.168.1.50:5555: No connection could be made because the target machine actively refused it. (10061)' | Should -Be 'refused'
        Get-VtAdbConnectVerdict -Text 'cannot connect to 192.168.1.50:5555: A connection attempt failed ... (10060)' | Should -Be 'timeout'
        Get-VtAdbConnectVerdict -Text 'something else' | Should -Be 'other'
    }
    It 'maps adb install failures to advice' {
        (Get-VtAdbInstallVerdict "Performing Streamed Install`nSuccess").Ok | Should -BeTrue
        $v = Get-VtAdbInstallVerdict 'adb: failed to install x.apk: Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: signatures do not match]'
        $v.Ok | Should -BeFalse
        $v.Fix | Should -Match 'uninstall'
        (Get-VtAdbInstallVerdict 'Failure [INSTALL_FAILED_NO_MATCHING_ABIS]').Message | Should -Match 'native library'
        (Get-VtAdbInstallVerdict 'weird').Ok | Should -BeFalse
    }
}

Describe 'Get-VtInnoExitMeaning' {
    It 'explains known and unknown codes' {
        Get-VtInnoExitMeaning 0 | Should -Match 'success'
        Get-VtInnoExitMeaning 5 | Should -Match 'Cancel'
        Get-VtInnoExitMeaning 99 | Should -Match 'Unknown'
    }
}
