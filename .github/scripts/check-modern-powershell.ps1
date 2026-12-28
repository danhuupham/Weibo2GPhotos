# Parse only. Never execute the repository's shims or embedded UI Automation probes.
param([Parameter(Mandatory)][string]$EmbeddedDir)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [version]'7.4.6') {
    throw 'Script syntax checks require PowerShell 7.4.6 or newer.'
}
if ($env:W2G_PSSA_MODULE) {
    Import-Module $env:W2G_PSSA_MODULE
} else {
    Import-Module PSScriptAnalyzer -RequiredVersion 1.25.0
}
if ((Get-Module PSScriptAnalyzer).Version.ToString() -ne '1.25.0') {
    throw 'Expected PSScriptAnalyzer 1.25.0.'
}

function Get-PowerShellSourceIssues([string]$File, [string]$TargetVersion) {
    $path = (Resolve-Path -LiteralPath $File).Path
    $tokens = $null
    $parseErrors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseFile(
        $path, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors) {
        $parseErrors | Format-Table -AutoSize | Out-Host
        throw "PowerShell parse failed: $File"
    }
    $settings = @{
        IncludeRules = @('PSAvoidUsingWMICmdlet', 'PSUseCompatibleSyntax')
        Rules = @{ PSUseCompatibleSyntax = @{ Enable = $true; TargetVersions = @($TargetVersion) } }
    }
    Invoke-ScriptAnalyzer -Path $path -Settings $settings
}

function Test-PowerShellSource([string]$File, [string]$TargetVersion) {
    $issues = @(Get-PowerShellSourceIssues $File $TargetVersion)
    if ($issues.Count -gt 0) {
        $issues | Format-Table RuleName, Line, Message -AutoSize | Out-Host
        throw "PowerShell syntax policy failed: $File"
    }
}
$files = @(git ls-files -- '*.ps1')
if ($LASTEXITCODE -ne 0 -or $files.Count -eq 0) { throw 'No tracked PowerShell scripts found.' }
foreach ($file in $files) { Test-PowerShellSource $file '7.2' }
foreach ($name in @('uia-preflight.ps1', 'uia-minimized.ps1', 'uia-presets.ps1', 'uia-profile.ps1')) {
    Test-PowerShellSource (Join-Path $EmbeddedDir $name) '5.1'
}
Test-PowerShellSource '.github/scripts/read-windows-first-sync-uia.ps1' '5.1'
Write-Output "PowerShell syntax passed: $($files.Count) pwsh scripts and 5 Windows PowerShell 5.1 probes."
