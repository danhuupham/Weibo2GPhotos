param([string]$Shim, [switch]$Codex)

$ErrorActionPreference = 'Stop'
# Give each script invocation its own stdin without starting another PowerShell process.
$reader = [Console]::In
while ($null -ne ($line = $reader.ReadLine())) {
    [Console]::SetIn([IO.StringReader]::new($line))
    & $Shim -Codex:$Codex
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
