$ErrorActionPreference = 'Stop'
$dest = "models/$env:YUNET_MODEL"
$actual = (Get-FileHash -Algorithm SHA256 -Path $dest).Hash.ToLowerInvariant()
$expected = $env:YUNET_SHA256
if ($actual -ne $expected) {
  throw "YuNet SHA-256 mismatch: expected $expected, got $actual"
}
