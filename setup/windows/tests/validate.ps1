$ErrorActionPreference = 'Stop'
# 1.22.0 is the newest release that loads on PowerShell 7.4.2 (the image's version); newer needs 7.4.6+.
Install-Module PSScriptAnalyzer -RequiredVersion 1.22.0 -Force -Scope CurrentUser -SkipPublisherCheck | Out-Null
Install-Module Pester -MinimumVersion 5.5.0 -Force -Scope CurrentUser -SkipPublisherCheck | Out-Null
"PSVersion $($PSVersionTable.PSVersion)"
Write-Output '--- parse'
$bad = 0
foreach ($f in Get-ChildItem setup/windows -Recurse -Filter *.ps1) {
  $t=$null;$e=$null
  [void][System.Management.Automation.Language.Parser]::ParseFile($f.FullName,[ref]$t,[ref]$e)
  if ($e.Count) { $bad++; $e | ForEach-Object { "$($f.Name): $($_.Message) line $($_.Extent.StartLineNumber)" } } else { "OK parse $($f.Name)" }
}
Write-Output '--- analyzer Error,Warning'
$r = Invoke-ScriptAnalyzer -Path setup/windows -Recurse -Severity Error,Warning
$r | Format-Table RuleName,Severity,ScriptName,Line,Message -AutoSize -Wrap | Out-String -Width 250
"analyzer findings: $(@($r).Count)"
Write-Output '--- analyzer compat 5.1/7 syntax'
$settings = @{ Rules = @{ PSUseCompatibleSyntax = @{ Enable = $true; TargetVersions = @('5.1','7.0') } } ; IncludeRules=@('PSUseCompatibleSyntax') }
$r2 = Invoke-ScriptAnalyzer -Path setup/windows -Recurse -Settings $settings
$r2 | Format-Table RuleName,ScriptName,Line,Message -AutoSize -Wrap | Out-String -Width 250
"compat findings: $(@($r2).Count)"
Write-Output '--- pester'
$cfg = New-PesterConfiguration
$cfg.Run.Path = 'setup/windows/tests'
$cfg.Output.Verbosity = 'Normal'
$cfg.Run.PassThru = $true
$res = Invoke-Pester -Configuration $cfg
"pester: passed=$($res.PassedCount) failed=$($res.FailedCount) skipped=$($res.SkippedCount)"
if ($bad -or @($r).Count -or @($r2).Count -or $res.FailedCount) { exit 1 }
