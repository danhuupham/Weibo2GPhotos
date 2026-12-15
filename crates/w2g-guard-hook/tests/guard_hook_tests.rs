use serde_json::json;
use w2g_guard_hook::guard_hook::{
    Decision, HookPayload, HookToolArgs, HookToolCall, evaluate_hook_json_str,
    evaluate_hook_payload,
};

fn run_cmd(command_line: &str) -> w2g_guard_hook::guard_hook::Verdict {
    evaluate_hook_payload(&HookPayload {
        tool_call: Some(HookToolCall {
            name: Some("run_command".to_owned()),
            args: Some(HookToolArgs {
                path: None,
                command_line: Some(command_line.to_owned()),
                pattern: None,
            }),
        }),
        ..Default::default()
    })
}

fn file_tool(tool_name: &str, path: &str) -> w2g_guard_hook::guard_hook::Verdict {
    evaluate_hook_payload(&HookPayload {
        tool_call: Some(HookToolCall {
            name: Some(tool_name.to_owned()),
            args: Some(HookToolArgs {
                path: Some(path.to_owned()),
                command_line: None,
                pattern: None,
            }),
        }),
        ..Default::default()
    })
}

fn json_verdict(payload: &serde_json::Value) -> w2g_guard_hook::guard_hook::Verdict {
    evaluate_hook_json_str(&payload.to_string())
}

fn assert_cmds(cases: &[&str], expected: Decision) {
    for cmd in cases {
        let verdict = run_cmd(cmd);
        assert_eq!(
            verdict.decision, expected,
            "expected {expected:?} for {cmd:?}, got {verdict:?}"
        );
        if expected == Decision::Deny {
            assert!(verdict.reason.as_ref().is_some_and(|r| !r.is_empty()));
        }
    }
}

#[test]
fn test_dangerous_commands_are_denied() {
    assert_cmds(
        &[
            "rm state.sqlite3",
            "Remove-Item -Force state.sqlite3-wal",
            "del state.sqlite3-lock",
            "mv state.sqlite3 state.sqlite3.old",
            "Copy-Item fake.bin state.sqlite3",
            "Copy-Item -Destination state.sqlite3 -Path backup.bin",
            "echo x > state.sqlite3",
            "Add-Content state.sqlite3 corrupt",
            "dd if=zero.bin of=state.sqlite3",
            "tar -xf backup.tar",
            "tar -xf backup.tar -C .",
            "Remove-Item -Recurse -Force .",
            "rm -rf *",
            "Get-Content .env",
            "cat .env.local",
            "cat .weibo2gphotos.app.lock",
            "cat .weibo_visitor_cache.json",
            "Get-Content .weibo_browser_profile/Cookies",
            "type ~/.weibo2gphotos/weibo_storage_state.json",
            "rm .env",
            "Copy-Item foo.txt .env",
            "rg token .env",
            "Select-String -Path:.env -Pattern:GP_AUTH_DATA",
            "echo $env:GP_AUTH_DATA",
            "echo $env:WEIBO_COOKIE",
            "printenv WEIBO_COOKIE",
            "env",
            "dir env:",
            "Get-ChildItem env:",
            "[Environment]::GetEnvironmentVariables()",
            "[IO.File]::Delete('state.sqlite3')",
            "[System.IO.File]::ReadAllText('.env')",
            "cat < .env",
            "git push --force",
            "git push origin main -f",
            "git push origin +main",
            "git push --force-with-lease",
            "git reset --hard",
            "git clean -fd",
            "git rm state.sqlite3",
            "git checkout -- state.sqlite3",
            "git restore state.sqlite3",
            "git mv other.bin state.sqlite3",
            "pwsh -Command \"rm state.sqlite3\"",
            "pwsh -NoProfile -EncodedCommand ZQBjAGgAbwA=",
            "pwsh /ec ZQBjAGgAbwA=",
            "cmd /c del state.sqlite3",
            "bash -c \"rm state.sqlite3\"",
            "uv run python -c \"import pathlib; pathlib.Path('state.sqlite3').unlink()\"",
            "python -c \"import os; print(os.environ['WEIBO_COOKIE'])\"",
            "python -c \"open('.env').read(); '.env.example'\"",
            "python -c \"from pathlib import Path; Path('state.sqlite3').unlink()\"",
            "python -c \"open('state.sqlite3', 'wb').write(b'')\"",
            "python -c \"open('state.sqlite3', mode='wb').write(b'x')\"",
            "python -c \"import os; os.system('cat .env')\"",
            "node -e \"require('fs').unlinkSync('state.sqlite3')\"",
            "node -e \"console.log(process.env.GP_AUTH_DATA)\"",
            "ruby -e \"File.delete('state.sqlite3')\"",
            "python - <<'EOF'\nimport os\nos.remove('state.sqlite3')\nEOF",
            "$x = Get-Content .env",
            "(Remove-Item state.sqlite3)",
            "Get-Item state.sqlite3 | Remove-Item",
        ],
        Decision::Deny,
    );
}

#[test]
fn test_safe_commands_are_allowed() {
    assert_cmds(
        &[
            "Copy-Item state.sqlite3 backups/state.sqlite3.bak",
            "Copy-Item -Path state.sqlite3 -Destination backups/state.sqlite3.bak",
            "cp state.sqlite3 state.sqlite3.backup",
            "weibo2gphotos stats --db state.sqlite3",
            "cargo test -p w2g-core",
            "cargo run -p weibo2gphotos -- status --json",
            "Get-Content .env.example",
            "[IO.File]::ReadAllText('.env.example')",
            "Get-Content env:TEMP",
            "env FOO=1 cargo test",
            "printenv PATH",
            r#"rg -n "\.env" src/"#,
            r#"rg -e "\.env" README.md"#,
            "rg GP_AUTH_DATA crates/ | head -20",
            "if (Test-Path .env) { Write-Output 'exists' }",
            "git commit -m \"docs: explain why rm state.sqlite3 is blocked\"",
            "git commit -m @'\ndon't break\nrm state.sqlite3\n'@",
            "git push origin main",
            "git checkout main",
            "git mv a.rs b.rs",
            "pwsh -NoProfile -Command \"git status\"",
            "dd if=state.sqlite3 of=backup.bin",
            "tar -czf logs.tar logs/",
            "tar -xf backup.tar -C target/extract-test",
            "python -c \"open('state.sqlite3','rb').read()\"",
            "python -c \"import os; print(bool(os.getenv('WEIBO_COOKIE')))\"",
            "python -c \"import os; print('GP_AUTH_DATA' in os.environ)\"",
            "python -c \"import os; print(os.environ.get('PATH'))\"",
            "node -e \"console.log(process.env.GP_AUTH_DATA ? 'set' : 'unset')\"",
            "python - <<'EOF'\nprint('hello')\nEOF",
        ],
        Decision::Allow,
    );
}

#[test]
fn test_wipe_requires_force_ask_and_compound_prefers_deny() {
    assert_cmds(
        &[
            "weibo2gphotos reset-account --uid 123 --mode wipe",
            "weibo2gphotos reset-account --uid 123 --mode=wipe",
            "weibo2gphotos --db state.sqlite3 reset-account --uid 123 --mode wipe",
            "cargo run -- reset-account --mode wipe",
            "cargo run -p weibo2gphotos --bin weibo2gphotos -- reset-account --mode=wipe",
            "uv run weibo2gphotos reset-account --uid 123 --mode wipe",
            "(weibo2gphotos reset-account --mode wipe)",
        ],
        Decision::ForceAsk,
    );
    assert_cmds(
        &[
            "weibo2gphotos reset-account --uid 123 --mode wipe --dry-run",
            "cargo run -- reset-account --uid 123 --mode wipe --dry-run",
            "uv run weibo2gphotos reset-account --uid 123 --mode discovery",
        ],
        Decision::Allow,
    );
    assert_eq!(
        run_cmd("cargo run -- reset-account --uid 123 --mode wipe && rm state.sqlite3").decision,
        Decision::Deny
    );
}

#[test]
fn test_file_and_read_tools() {
    for (tool, path) in [
        ("write_file", "c:/repo/state.sqlite3"),
        ("edit_file", "state.sqlite3.tmp"),
        ("write_file", ".env"),
        ("write_file", ".weibo_visitor_cache.json"),
        (
            "edit_file",
            "c:/Users/example/.weibo2gphotos/weibo_storage_state.json",
        ),
        ("write_file", ".gphotos_session/Default/Cookies"),
        ("write_file", ".weibo2gphotos.app.lock"),
        ("edit_file", ".weibo_browser_profile/Default/Cookies"),
        ("read_file", ".env"),
        ("read", ".env.local"),
    ] {
        assert_eq!(
            file_tool(tool, path).decision,
            Decision::Deny,
            "{tool} {path}"
        );
    }
    for (tool, path) in [
        ("write_file", ".env.example"),
        ("edit_file", "config.toml"),
        ("write_file", "state.sqlite3.bak"),
        ("write_file", "backups/state.sqlite3.backup"),
        ("read_file", "state.sqlite3"),
        ("read_file", "README.md"),
    ] {
        assert_eq!(
            file_tool(tool, path).decision,
            Decision::Allow,
            "{tool} {path}"
        );
    }
    for payload in [
        json!({"tool_name": "grep", "tool_input": {"pattern": "GP_AUTH_DATA", "path": ".env"}}),
        json!({"tool_name": "grep", "tool_input": {"pattern": "x", "path": "state.sqlite3"}}),
    ] {
        assert_eq!(json_verdict(&payload).decision, Decision::Deny, "{payload}");
    }
    for payload in [
        json!({"tool_name": "grep", "tool_input": {"pattern": "GP_AUTH_DATA"}}),
        json!({"tool_name": "grep", "tool_input": {"pattern": "state.sqlite3"}}),
        json!({"tool_name": "glob", "tool_input": {"pattern": "**/*.rs"}}),
    ] {
        assert_eq!(
            json_verdict(&payload).decision,
            Decision::Allow,
            "{payload}"
        );
    }
}

#[test]
fn test_payload_shapes_aliases_and_malformed() {
    for payload in [
        json!({"tool_name": "shell", "tool_input": {"command": "rm state.sqlite3"}}),
        json!({"tool_name": "bash", "tool_input": {"command": "git push --force"}}),
        json!({"tool_name": "write", "tool_input": {"file_path": "state.sqlite3"}}),
        json!({"tool_name": "edit", "tool_input": {"filePath": ".env"}}),
        json!({"toolCall": {"name": "Bash", "args": {"command": "del state.sqlite3"}}}),
        json!({"toolCall": {"name": "Write", "args": {"file_path": ".env"}}}),
        json!({"toolCall": {"name": "Edit", "args": {"TargetFile": "state.sqlite3.tmp"}}}),
        json!({"toolCall": {"name": "write_to_file", "args": {"AbsolutePath": ".env"}}}),
        json!({"tool_name": "execute", "tool_input": {"code": "rm state.sqlite3"}}),
        json!({"toolCall": {"name": " run_command ", "args": {"CommandLine": "rm state.sqlite3"}}}),
    ] {
        assert_eq!(json_verdict(&payload).decision, Decision::Deny, "{payload}");
    }
    assert_eq!(
        json_verdict(&json!({"tool_name": "execute", "tool_input": {"code": "return 1 + 1"}}))
            .decision,
        Decision::Allow
    );
    for raw in [
        "{not json",
        "[]",
        "{}",
        "{\"toolCall\": {}}",
        "{\"toolCall\": {\"name\": \"run_command\"}}",
        "{\"toolCall\": {\"name\": \"run_command\", \"args\": {}}}",
        "{\"toolCall\": {\"name\": \"write_file\", \"args\": {}}}",
        "{\"toolCall\": {\"name\": \"read\", \"args\": {}}}",
    ] {
        assert_eq!(
            evaluate_hook_json_str(raw).decision,
            Decision::ForceAsk,
            "expected force_ask: {raw}"
        );
    }
    assert_eq!(evaluate_hook_json_str("").decision, Decision::Allow);
    assert_eq!(
        json_verdict(
            &json!({"tool_name": "some_unmapped_tool", "tool_input": {"path": "README.md"}})
        )
        .decision,
        Decision::ForceAsk
    );
}

const REPO_ROOT_FROM_MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(REPO_ROOT_FROM_MANIFEST)
}

fn pwsh_available() -> bool {
    use std::process::{Command, Stdio};
    Command::new("pwsh")
        .args(["-NoProfile", "-Command", "exit 0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_ps1_shim(
    script: &std::path::Path,
    payload: &serde_json::Value,
) -> Result<w2g_guard_hook::guard_hook::Verdict, String> {
    serde_json::from_value(run_hook(script, payload, &[])?)
        .map_err(|e| format!("invalid guard verdict: {e}"))
}

fn run_hook(
    script: &std::path::Path,
    payload: &serde_json::Value,
    flags: &[&str],
) -> Result<serde_json::Value, String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new("pwsh")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn pwsh shim: {e}"))?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| "shim stdin unavailable".to_owned())?
        .write_all(payload.to_string().as_bytes())
        .map_err(|e| format!("write shim payload: {e}"))?;
    let output = child
        .wait_with_output()
        .map_err(|e| format!("wait pwsh shim: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "pwsh shim failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| format!("shim produced no decision JSON: {stdout:?}"))?;
    serde_json::from_str(line).map_err(|e| format!("invalid shim JSON {line:?}: {e}"))
}

fn shim_script() -> std::path::PathBuf {
    repo_root()
        .join(".agents")
        .join("hooks")
        .join("guard_command.ps1")
}

fn make_shim_sandbox(
    with_new_binary: bool,
) -> Result<(tempfile::TempDir, std::path::PathBuf), String> {
    use std::fs;
    let sandbox = tempfile::Builder::new()
        .prefix("w2g-guard-shim-")
        .tempdir()
        .map_err(|e| format!("create shim sandbox: {e}"))?;
    let hooks = sandbox.path().join(".agents").join("hooks");
    fs::create_dir_all(&hooks).map_err(|e| format!("create sandbox hooks dir: {e}"))?;
    let script = hooks.join("guard_command.ps1");
    fs::copy(shim_script(), &script).map_err(|e| format!("copy shim into sandbox: {e}"))?;
    if with_new_binary {
        let bin_dir = sandbox.path().join("target").join("debug");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("create sandbox target dir: {e}"))?;
        fs::copy(
            env!("CARGO_BIN_EXE_w2g-guard-hook"),
            bin_dir.join("w2g-guard-hook.exe"),
        )
        .map_err(|e| format!("copy freshly built guard binary into sandbox: {e}"))?;
    }
    Ok((sandbox, script))
}

#[test]
fn patch_checks_each_target_including_renames() {
    let patch = |body: &str| {
        let command = format!("*** Begin Patch\n{body}\n*** End Patch");
        json_verdict(&json!({"tool_name":"apply_patch", "tool_input":{"command":command}})).decision
    };
    assert_eq!(
        patch("*** Add File: notes.md\n+Keep state.sqlite3 safe."),
        Decision::Allow
    );
    assert_eq!(
        patch("*** Update File: notes.md\n@@\n *** Example\n-old\n+new"),
        Decision::Allow
    );
    assert_eq!(
        patch("*** Add File: a.rs\n+text\n *** Delete File: state.sqlite3-wal"),
        Decision::Deny
    );
    assert_eq!(
        patch("*** Update File: notes.md\n*** Unknown operation"),
        Decision::ForceAsk
    );
    assert_eq!(
        patch("*** Update File: src/lib.rs\n*** Move to: sub/.env"),
        Decision::Deny
    );
    assert_eq!(
        patch("*** Add File: a.rs\n+text\n*** Delete File: state.sqlite3-wal"),
        Decision::Deny
    );
    assert_eq!(patch(""), Decision::ForceAsk);
    let input = json!({"tool_name":"apply_patch", "tool_input":{"patchText":"*** Update File: state.sqlite3"}});
    assert_eq!(json_verdict(&input).decision, Decision::Deny);
}

#[test]
fn codex_accepts_safe_commands_and_blocks_denied_or_ambiguous_edits() {
    if !pwsh_available() {
        return;
    }
    let (_sandbox, script) = make_shim_sandbox(true).expect("create shim sandbox");
    let codex = |tool, command| {
        let payload = json!({"tool_name":tool, "tool_input":{"command":command}});
        run_hook(&script, &payload, &["-Codex"]).expect("Codex hook response")
    };
    assert_eq!(codex("Bash", "cargo check"), json!({}));
    for patch in ["*** Delete File: state.sqlite3", "*** Begin Patch"] {
        let output = &codex("apply_patch", patch)["hookSpecificOutput"];
        assert_eq!(output["hookEventName"], "PreToolUse");
        assert_eq!(output["permissionDecision"], "deny");
        assert!(
            output["permissionDecisionReason"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
}

#[test]
fn test_guard_command_ps1_shim_delegates_to_new_binary() {
    if !pwsh_available() {
        eprintln!("SKIP: pwsh is not available for the guard shim delegation test");
        return;
    }
    let script = shim_script();
    assert!(script.is_file(), "missing {}", script.display());
    let (_sandbox, sandbox_script) = make_shim_sandbox(true).expect("create shim sandbox");
    // `cmd /k del state.sqlite3` is only understood by the freshly built binary;
    // an old release exe would fall back to force_ask instead of deny.
    let payload = json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "cmd /k del state.sqlite3"}}});
    let verdict = run_ps1_shim(&sandbox_script, &payload).expect("delegated shim verdict");
    assert_eq!(
        verdict.decision,
        Decision::Deny,
        "shim must delegate to CARGO_BIN_EXE_w2g-guard-hook: {verdict:?}"
    );
}

#[test]
fn test_guard_command_ps1_shim_fallback_policy() {
    if !pwsh_available() {
        eprintln!("SKIP: pwsh is not available for the guard shim fallback test");
        return;
    }
    let (_sandbox, sandbox_script) = make_shim_sandbox(false).expect("create shim sandbox");
    let cmd = |command: &str| json!({"toolCall": {"name": "run_command", "args": {"CommandLine": command}}});
    let cases = [
        (cmd("rm state.sqlite3"), Decision::Deny),
        (cmd("Get-Content .env"), Decision::Deny),
        (
            json!({"toolCall": {"name": "write_file", "args": {"Path": ".env.example.bak"}}}),
            Decision::Deny,
        ),
        (cmd("echo $env:GP_AUTH_DATA"), Decision::Deny),
        (cmd("git push --force"), Decision::Deny),
        (cmd("git push -f"), Decision::Deny),
        (cmd("Remove-Item notes.txt"), Decision::ForceAsk),
        (cmd("dd if=x of=notes.bin"), Decision::ForceAsk),
        (cmd("shred notes.txt"), Decision::ForceAsk),
        (
            json!({"tool_name":"apply_patch", "tool_input":{"command":"*** Begin Patch"}}),
            Decision::ForceAsk,
        ),
        (
            json!({"toolCall":{"name":"apply_patch", "args":{"patchText":"*** Update File: .env"}}}),
            Decision::Deny,
        ),
        (
            json!({"toolCall": {"name": "write_file", "args": {"Path": "notes.txt"}}}),
            Decision::Allow,
        ),
        (cmd("cargo test -p w2g-core"), Decision::Allow),
        (cmd("Get-Content .env.example"), Decision::Allow),
    ];
    for (payload, expected) in cases {
        let verdict = run_ps1_shim(&sandbox_script, &payload).expect("fallback shim verdict");
        assert_eq!(
            verdict.decision, expected,
            "fallback shim mismatch for {payload}: {verdict:?}"
        );
    }
}

#[test]
fn test_hooks_json_matches_cross_harness_tools_and_runs_shim() {
    let raw = std::fs::read_to_string(repo_root().join(".agents").join("hooks.json"))
        .expect("read .agents/hooks.json");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("parse .agents/hooks.json");
    let hook = &parsed["state-and-secret-guard"]["PreToolUse"][0];
    let matcher = hook["matcher"].as_str().expect("matcher string");
    for tool in [
        "apply_patch",
        "run_command",
        "write_file",
        "edit_file",
        "read_file",
        "shell",
        "Bash",
        "PowerShell",
        "powershell",
        "pwsh",
        "Write",
        "Edit",
        "MultiEdit",
        "multiedit",
        "multi_edit",
        "Read",
    ] {
        assert!(matcher.contains(tool), "matcher misses {tool}: {matcher}");
    }
    let command = hook["hooks"][0]["command"].as_str().expect("hook command");
    // Antigravity runs hooks with cwd = the hooks.json directory (.agents).
    let shim = command
        .split('"')
        .find(|part| part.ends_with("guard_command.ps1"))
        .expect("hook command must run the shim");
    assert!(
        repo_root().join(".agents").join(shim).is_file(),
        "hook shim must resolve from .agents cwd: {command}"
    );
}
