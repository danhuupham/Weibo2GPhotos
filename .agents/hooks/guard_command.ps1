# Thin PreToolUse guard shim for Weibo2GPhotos.
#
# Delegates stdin/stdout to the built w2g-guard-hook.exe. If no binary
# is built yet (or it cannot run), a minimal fail-safe policy still denies
# state.sqlite3 / live credential access and asks before destructive-verb payloads.
# Always prints one decision JSON and exits 0.

param([switch]$Codex)

$ErrorActionPreference = 'Stop'

function Write-GuardDecision {
    param([string]$Decision, [string]$Reason)
    if ($Decision -notin 'allow', 'deny', 'force_ask') {
        $Decision = 'deny'
        $Reason = 'Guard returned an invalid decision.'
    }
    if (-not $Codex) {
        $output = @{ decision = $Decision; reason = $Reason }
    } elseif ($Decision -eq 'allow') {
        $output = @{}
    } else {
        # Codex PreToolUse cannot prompt on force_ask. Block the operation.
        $output = @{ hookSpecificOutput = @{
            hookEventName = 'PreToolUse'
            permissionDecision = 'deny'
            permissionDecisionReason = $Reason
        } }
    }
    [Console]::Out.WriteLine(($output | ConvertTo-Json -Compress -Depth 3))
}

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$binaryName = if ($IsWindows -or $PSVersionTable.PSEdition -eq 'Desktop') { 'w2g-guard-hook.exe' } else { 'w2g-guard-hook' }
$exe = $null
$newest = [datetime]::MinValue
foreach ($candidate in @(
        (Join-Path $repoRoot "target/release/$binaryName"),
        (Join-Path $repoRoot "target/debug/$binaryName"))) {
    if (Test-Path -LiteralPath $candidate -PathType Leaf) {
        $item = Get-Item -LiteralPath $candidate
        if ($null -eq $exe -or $item.LastWriteTimeUtc -gt $newest) {
            $exe = $candidate
            $newest = $item.LastWriteTimeUtc
        }
    }
}

$raw = [Console]::In.ReadToEnd()

if ($null -ne $exe) {
    try {
        $delegated = $raw | & $exe
        if ($LASTEXITCODE -eq 0 -and $delegated) {
            $verdict = $delegated | ConvertFrom-Json
            Write-GuardDecision $verdict.decision $verdict.reason
            exit 0
        }
    } catch {
        # Fall through to the minimal fail-safe policy below.
    }
}

$decision = 'allow'
$reason = ''
$lower = $raw.ToLowerInvariant()

# Decode ordinary file operands once, preserving uncertainty on mixed envelopes,
# repeated keys and unexpected argument types. File names in prose do not name
# write targets; credential and command screening still sees the raw payload.
function Get-ObjectFields($Element) {
    $fields = @{}
    foreach ($property in $Element.EnumerateObject()) {
        if ($fields.ContainsKey($property.Name)) { throw 'Repeated hook property.' }
        $fields[$property.Name] = $property.Value
    }
    return $fields
}

# Project only object properties outside one structurally identified field.
function Get-OtherFields($Element, [string]$Excluded) {
    foreach ($property in $Element.EnumerateObject()) {
        if ($property.Name -ine $Excluded) { $property.ToString() }
    }
}

$dataTargets = $lower
$document = $null
try {
    $document = [System.Text.Json.JsonDocument]::Parse($raw)
    $envelope = Get-ObjectFields $document.RootElement
    if ($envelope.ContainsKey('toolCall')) {
        if ($envelope.ContainsKey('tool_name') -or $envelope.ContainsKey('tool_input')) { throw 'Mixed hook envelope.' }
        $call = Get-ObjectFields $envelope.toolCall
        $name = $call.name.GetString()
        $argumentObject = $call.args
        $other = @(Get-OtherFields $document.RootElement 'toolCall'
            Get-OtherFields $envelope.toolCall 'args')
    } else {
        $name = $envelope.tool_name.GetString()
        $argumentObject = $envelope.tool_input
        $other = @(Get-OtherFields $document.RootElement 'tool_input')
    }
    $arguments = Get-ObjectFields $argumentObject
    $pathKeys = @($arguments.Keys | Where-Object { $_ -in 'path', 'file_path', 'filePath', 'TargetFile', 'AbsolutePath' })
    $paths = @($pathKeys | ForEach-Object {
        if ($arguments[$_].ValueKind -eq 'String') { $arguments[$_].GetString() }
    })
    $onePath = $pathKeys.Count -eq 1 -and $paths.Count -eq 1 -and -not [string]::IsNullOrWhiteSpace($paths[0])
    if ($name -in 'write', 'write_file', 'write_to_file', 'edit', 'edit_file', 'multiedit', 'multi_edit',
        'replace_file_content', 'multi_replace_file_content' -and -not $onePath) {
        $decision = 'force_ask'
        $reason = 'Cannot identify one write target while no guard binary is available.'
    }
    if ($name -in 'write', 'write_file', 'write_to_file' -and $onePath -and
        $arguments.Count -eq 2 -and $arguments.content.ValueKind -eq 'String') {
        $dataTargets = ($other + @(Get-OtherFields $argumentObject 'content')) -join "`n"
    }
    $operands = $paths -join "`n"
    $dataTargets += "`n$operands"
    $lower += "`n$operands"
} catch {
    $decision = 'force_ask'
    $reason = 'Cannot validate hook input while no guard binary is available.'
} finally {
    if ($null -ne $document) { $document.Dispose() }
}
if ($dataTargets -match 'state\.sqlite3|\bconfig\.toml\b') {
    $decision = 'deny'
    $reason = 'Guard fallback: payload targets library data while no guard binary is available.'
}

foreach ($pattern in @(
        '\.weibo_visitor_cache\.json|\.weibo2gphotos\.app\.lock',
        'gp_auth_data',
        'weibo_cookie',
        'git\s+push[^\r\n]*(?:--force|\s-f(?=\s|["''}\]]|$)|\+)')) {
    if ($lower -match $pattern) {
        $decision = 'deny'
        $reason = 'Guard fallback: protected credential or Git operation while no guard binary is available.'
        break
    }
}

if ($decision -eq 'allow' -and $lower -match '"(?:tool_name|name)"\s*:\s*"apply_patch"') {
    # Only the Rust guard checks every target in a multi-file patch.
    $decision = 'force_ask'
    $reason = 'Cannot verify patch targets. Run cargo build --release -p w2g-guard-hook.'
}

if ($decision -eq 'allow') {
    # Fallback only: flag destructive shell verbs. A write/edit tool name on
    # its own is not a reason to force_ask when the guard binary is missing.
    $mutatingVerb = '(?:^|[^A-Za-z0-9_-])(?:rm|del|erase|rmdir|rd|remove-item|ri|mv|move|mi|move-item|cp|copy|copy-item|cpi|xcopy|robocopy|ren|rename|rename-item|rni|set-content|sc|add-content|ac|clear-content|clc|clear-item|ci|set-item|si|out-file|tee|new-item|ni|dd|tar|shred|unlink|git\s+(?:push|reset|clean|checkout|restore))\b'
    if ($lower -match $mutatingVerb) {
        $decision = 'force_ask'
        $reason = 'Guard fallback: mutating payload with no guard binary available; confirm before proceeding.'
    }
}

Write-GuardDecision $decision $reason
exit 0
