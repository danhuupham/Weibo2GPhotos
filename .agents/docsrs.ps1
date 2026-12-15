# Antigravity probes stdio servers before initialize. docsrs-mcp 0.1.0 exits
# on that probe. Reply once so the client can negotiate on the same stream.
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
$first = [Console]::ReadLine()
if ($null -eq $first) { exit 0 }
$request = $first | ConvertFrom-Json -AsHashtable
if ($request.method -eq 'server/discover') {
    $reply = @{
        jsonrpc = '2.0'
        id = $request.id
        error = @{ code = -32601; message = 'Method not found' }
    }
    [Console]::Out.WriteLine(($reply | ConvertTo-Json -Compress))
    $first = $null
}
& {
    if ($null -ne $first) { $first }
    while ($null -ne ($line = [Console]::ReadLine())) { $line }
} | docsrs-mcp
exit $LASTEXITCODE
