# Fixed, hosted-only ServerCore mode query/set; invoked by the bounded README probe.
param(
    [ValidateSet('Query', 'Set')][string]$Mode = 'Query',
    [int]$Width,
    [int]$Height
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows' -or $env:GITHUB_REPOSITORY -ne 'danhuupham/Weibo2GPhotos' -or
    $env:GITHUB_EVENT_NAME -ne 'workflow_dispatch' -or $env:GITHUB_REF -ne 'refs/heads/main' -or
    [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
    throw 'Refusing display adjustment outside trusted interactive hosted main.'
}
Import-Module (Join-Path $PSHOME 'Modules/ServerCore/ServerCore.psd1') -ErrorAction Stop
if ($Mode -eq 'Set') {
    if ($Width -lt 320 -or $Width -gt 8192 -or $Height -lt 320 -or $Height -gt 8192) {
        throw 'Invalid display dimensions.'
    }
    ServerCore\Set-DisplayResolution -Width $Width -Height $Height -Force | Out-Null
    [Console]::WriteLine('W2G_DISPLAY_SET_OK')
} else {
    $resolution = (ServerCore\Get-DisplayResolution | Out-String).Trim()
    if ($resolution -notmatch '^[0-9]{1,4}x[0-9]{1,4}$') { throw 'Unexpected display resolution output.' }
    [Console]::WriteLine("W2G_DISPLAY=$resolution")
}
