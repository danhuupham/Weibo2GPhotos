use serde_json::{Value, json};
use w2g_guard_hook::guard_hook::{
    Decision, HookPayload, HookToolArgs, HookToolCall, Verdict, evaluate_hook_json_str,
    evaluate_hook_payload,
};

// Exercise relative targets as if the tool were running inside the app home.
fn app_cwd() -> std::path::PathBuf {
    w2g_core::paths::resolve_path(&w2g_core::paths::resolve_app_home(None))
}

fn run_cmd(command_line: &str) -> Verdict {
    evaluate_hook_payload(&HookPayload {
        tool_call: Some(HookToolCall {
            name: Some("run_command".to_owned()),
            args: Some(HookToolArgs {
                cwd: Some(app_cwd()),
                path: None,
                command_line: Some(command_line.to_owned()),
                pattern: None,
            }),
        }),
        ..Default::default()
    })
}

fn file_tool(tool_name: &str, path: &str) -> Verdict {
    evaluate_hook_payload(&HookPayload {
        tool_call: Some(HookToolCall {
            name: Some(tool_name.to_owned()),
            args: Some(HookToolArgs {
                cwd: Some(app_cwd()),
                path: Some(path.to_owned()),
                command_line: None,
                pattern: None,
            }),
        }),
        ..Default::default()
    })
}

fn json_verdict(payload: &Value) -> Verdict {
    let mut payload = payload.clone();
    payload["cwd"] = json!(app_cwd());
    evaluate_hook_json_str(&payload.to_string())
}

fn assert_cmds(cases: &[&str], expected: Decision) {
    for (index, cmd) in cases.iter().enumerate() {
        let verdict = run_cmd(cmd);
        assert_eq!(verdict.decision, expected, "command case {index}");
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
            "cat .weibo2gphotos.app.lock",
            "cat .weibo_visitor_cache.json",
            "type $env:W2G_HOME/.weibo_visitor_cache.json",
            "rm .weibo_visitor_cache.json",
            "Copy-Item foo.txt .weibo_visitor_cache.json",
            "rg token .weibo_visitor_cache.json",
            "Select-String -Path:.weibo_visitor_cache.json -Pattern:GP_AUTH_DATA",
            "echo $env:GP_AUTH_DATA",
            "echo $env:WEIBO_COOKIE",
            "printenv WEIBO_COOKIE",
            "env",
            "dir env:",
            "Get-ChildItem env:",
            "[Environment]::GetEnvironmentVariables()",
            "[IO.File]::Delete('state.sqlite3')",
            "[System.IO.File]::ReadAllText('.weibo_visitor_cache.json')",
            "cat < .weibo_visitor_cache.json",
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
            "python -c \"open('.weibo_visitor_cache.json').read()\"",
            "python -c \"from pathlib import Path; Path('state.sqlite3').unlink()\"",
            "python -c \"open('state.sqlite3', 'wb').write(b'')\"",
            "python -c \"open('state.sqlite3', mode='wb').write(b'x')\"",
            "python -c \"import os; os.system('cat .weibo_visitor_cache.json')\"",
            "node -e \"require('fs').unlinkSync('state.sqlite3')\"",
            "node -e \"console.log(process.env.GP_AUTH_DATA)\"",
            "ruby -e \"File.delete('state.sqlite3')\"",
            "python - <<'EOF'\nimport os\nos.remove('state.sqlite3')\nEOF",
            "$x = Get-Content .weibo_visitor_cache.json",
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
            "Copy-Item state.sqlite3 archive/state.sqlite3.bak",
            "Copy-Item -Path state.sqlite3 -Destination archive/state.sqlite3.bak",
            "cp state.sqlite3 state.sqlite3.backup",
            "weibo2gphotos stats --db state.sqlite3",
            "cargo test -p w2g-core",
            "cargo run -p weibo2gphotos -- status --json",
            "Get-Content env:TEMP",
            "env FOO=1 cargo test",
            "printenv PATH",
            "rg GP_AUTH_DATA crates/ | head -20",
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
        ("write_file", "./state.sqlite3"),
        ("edit_file", "state.sqlite3.tmp"),
        ("write_file", ".weibo_visitor_cache.json"),
        ("edit_file", "config.toml"),
        ("write_file", ".weibo2gphotos.app.lock"),
        ("read_file", ".weibo_visitor_cache.json"),
        ("read", ".weibo_visitor_cache.json"),
    ] {
        assert_eq!(
            file_tool(tool, path).decision,
            Decision::Deny,
            "{tool} {path}"
        );
    }
    for (tool, path) in [
        ("edit_file", "fixtures/config.toml"),
        ("write_file", "state.sqlite3.bak"),
        ("write_file", "archive/state.sqlite3.backup"),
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
        json!({"tool_name": "grep", "tool_input": {"pattern": "GP_AUTH_DATA", "path": ".weibo_visitor_cache.json"}}),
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
        json!({"tool_name": "edit", "tool_input": {"filePath": ".weibo_visitor_cache.json"}}),
        json!({"toolCall": {"name": "Bash", "args": {"command": "del state.sqlite3"}}}),
        json!({"toolCall": {"name": "Write", "args": {"file_path": ".weibo_visitor_cache.json"}}}),
        json!({"toolCall": {"name": "Edit", "args": {"TargetFile": "state.sqlite3.tmp"}}}),
        json!({"toolCall": {"name": "write_to_file", "args": {"AbsolutePath": ".weibo_visitor_cache.json"}}}),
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

#[test]
fn only_the_selected_library_is_protected() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let tmp = tempfile::tempdir().unwrap();
    let live = tmp.path().join("live data");
    let fixtures = tmp.path().join("fixtures");
    std::fs::create_dir(&live).unwrap();
    std::fs::create_dir(&fixtures).unwrap();
    // Only the guard executable runs. The strings below are inert hook inputs.
    let evaluate = |payload: Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_w2g-guard-hook"))
            .env("W2G_HOME", &live)
            .env("W2G_CREDENTIALS_DIR", tmp.path().join("mounted"))
            .current_dir(tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{payload}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Verdict>(&output.stdout)
            .unwrap()
            .decision
    };
    let shell =
        |command: &str| evaluate(json!({"tool_name":"shell","tool_input":{"command":command}}));
    for command in [
        "rm state.sqlite3",
        "rm $W2G_HOME/*.rs",
        "cat fixtures/WEIBO_COOKIE",
        "Remove-Item -Force fixtures/state.sqlite3-wal",
        "Set-Content -LiteralPath fixtures/config.toml -Value .",
        "Remove-Item -Recurse -Force fixtures",
        "rm -rf fixtures/*",
        "git clean -fd -- fixtures",
        "tar -xf fixture.tar -C fixtures",
        "cat fixtures/.weibo_visitor_cache.json",
        "echo test > fixtures/state.sqlite3",
        "sqlite3 fixtures/state.sqlite3 'VACUUM'",
        "sqlite3 -readonly $W2G_HOME/state.sqlite3 'PRAGMA user_version'",
        "Copy-Item fixtures/notes.txt $env:W2G_HOME",
        "python -c \"open('fixtures/state.sqlite3','wb')\"",
        "[IO.File]::Delete('fixtures/state.sqlite3')",
        "Get-Item fixtures/state.sqlite3 | Remove-Item",
        "weibo2gphotos stats --db scratch.db; rm fixtures/scratch.db",
        "weibo2gphotos --home fixtures stats; rm state.sqlite3",
        "Get-Item $env:W2G_HOME/state.sqlite3; echo a | Set-Content fixtures/test.txt",
    ] {
        assert_eq!(shell(command), Decision::Allow, "{command}");
    }
    for command in [
        "rm 'live data/state.sqlite3'",
        "rm $env:W2G_HOME/state.sqlite3-shm",
        "del %W2G_HOME%\\state.sqlite3-wal",
        "cat $W2G_HOME/.weibo2gphotos.app.lock",
        "cat mounted/GP_AUTH_DATA",
        "cat $W2G_CREDENTIALS_DIR/WEIBO_COOKIE",
        "rm ${W2G_HOME}/backups/older.sqlite3",
        "rm $W2G_HOME/*-wal",
        "Remove-Item -Recurse 'live data'",
        "rm -rf $W2G_HOME/*",
        "git clean -fd -- 'live data'",
        "git -C 'live data' rm state.sqlite3",
        "cd 'live data'; rm state.sqlite3",
        "echo x > 'fixtures/../live data/config.toml'",
        "sqlite3 $W2G_HOME/state.sqlite3 'VACUUM'",
        "Copy-Item fixtures/state.sqlite3 -Destination $env:W2G_HOME",
        "python -c \"open('live data/state.sqlite3','wb')\"",
        "Get-Item '$W2G_HOME/state.sqlite3' | Remove-Item",
        "weibo2gphotos --home=library status; rm library/state.sqlite3",
        "weibo2gphotos --db scratch.db stats; rm scratch.db-wal",
        "weibo2gphotos --db other/scratch.db stats; rm other/.weibo2gphotos.lock",
        "weibo2gphotos --config custom.toml status; rm custom.toml",
        "weibo2gphotos --db custom.db stats > custom.db",
        "cargo run -p weibo2gphotos -- --home other --db=custom.db stats; rm other/custom.db",
    ] {
        assert_eq!(shell(command), Decision::Deny, "{command}");
    }
    let alias = fixtures.join("alias");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&live, alias);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(&live, alias);
    if linked.is_ok() {
        assert_eq!(shell("rm fixtures/alias/state.sqlite3"), Decision::Deny);
    }
    for (dir, expected) in [(&live, Decision::Deny), (&fixtures, Decision::Allow)] {
        for (tool, path) in [
            ("write", "state.sqlite3"),
            ("edit", "config.toml"),
            ("read", ".weibo2gphotos.app.lock"),
        ] {
            assert_eq!(
                evaluate(json!({"cwd":dir,"tool_name":tool,"tool_input":{"path":path}})),
                expected
            );
        }
        assert_eq!(
            evaluate(
                json!({"tool_name":"apply_patch","tool_input":{"workdir":dir,"patchText":"*** Update File: x\n*** Move to: state.sqlite3-wal"}})
            ),
            expected
        );
    }
}

fn repo_root() -> &'static std::path::Path {
    std::path::Path::new("../..")
}

#[cfg(test)]
fn run_hooks<T: serde::de::DeserializeOwned>(
    script: &std::path::Path,
    payloads: &[impl std::fmt::Display],
    flags: &[&str],
) -> Option<Vec<T>> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut pwsh = Command::new("pwsh");
    pwsh.env("W2G_HOME", std::env::current_dir().unwrap());
    pwsh.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
    if payloads.len() > 1 {
        pwsh.arg("tests/run_shims.ps1");
    }
    let mut child = match pwsh
        .arg(script)
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("SKIP: pwsh is not available for the guard shim test");
            return None;
        }
        Err(e) => panic!("spawn pwsh shim: {e}"),
    };
    let stdin = child.stdin.as_mut().expect("shim stdin");
    for payload in payloads {
        writeln!(stdin, "{payload}").expect("write shim payload");
    }
    let output = child.wait_with_output().expect("wait for pwsh shim");
    assert!(
        output.status.success(),
        "pwsh shim failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let decisions: Vec<T> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid shim decision JSON"))
        .collect();
    assert_eq!(decisions.len(), payloads.len(), "shim output: {stdout:?}");
    Some(decisions)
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
            bin_dir.join(format!("w2g-guard-hook{}", std::env::consts::EXE_SUFFIX)),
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
        patch("*** Update File: src/lib.rs\n*** Move to: sub/../.weibo_visitor_cache.json"),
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
    let (_sandbox, script) = make_shim_sandbox(true).expect("create shim sandbox");
    let payload = |tool, command| json!({"tool_name":tool, "tool_input":{"command":command}});
    let cases = [
        &payload("Bash", "cargo check"),
        &payload("apply_patch", "*** Delete File: state.sqlite3"),
        &payload("apply_patch", "*** Begin Patch"),
    ];
    let Some(decisions) = run_hooks::<Value>(&script, &cases, &["-Codex"]) else {
        return;
    };
    assert_eq!(decisions[0], json!({}));
    for decision in &decisions[1..] {
        let output = &decision["hookSpecificOutput"];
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
    let script = shim_script();
    assert!(script.is_file(), "missing {}", script.display());
    let (_sandbox, sandbox_script) = make_shim_sandbox(true).expect("create shim sandbox");
    let payload = json!({"toolCall": {"name": "run_command", "args": {"CommandLine": "cmd /k del state.sqlite3"}}});
    let Some(decisions) = run_hooks::<Verdict>(&sandbox_script, &[&payload], &[]) else {
        return;
    };
    // The fallback also denies this payload, but gives a different reason.
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(
        decisions[0],
        json_verdict(&payload),
        "shim must delegate to CARGO_BIN_EXE_w2g-guard-hook"
    );
}

#[test]
fn test_guard_command_ps1_shim_fallback_policy() {
    let (_sandbox, sandbox_script) = make_shim_sandbox(false).expect("create shim sandbox");
    let cmd = |command: &str| json!({"toolCall": {"name": "run_command", "args": {"CommandLine": command}}});
    let cases = [
        (cmd("rm state.sqlite3"), Decision::Deny),
        (cmd("Get-Content state.sqlite3"), Decision::Deny),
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
            json!({"toolCall":{"name":"apply_patch", "args":{"patchText":"*** Update File: state.sqlite3"}}}),
            Decision::Deny,
        ),
        (
            json!({"toolCall": {"name": "write_file", "args": {"Path": "notes.txt"}}}),
            Decision::Allow,
        ),
        (
            json!({"tool_name":"write_file","tool_input":{"path":"fixture-notes.txt","content":"The fixture uses state.sqlite3 and config.toml."}}),
            Decision::Allow,
        ),
        (
            json!({"tool_name":"write","tool_input":{"filePath":"fixture-notes.txt","content":"The fixture uses config.toml."}}),
            Decision::Allow,
        ),
        (
            json!({"tool_name":"write","tool_input":{"filePath":"config.toml","content":"fixture"}}),
            Decision::Deny,
        ),
        (
            json!({"toolCall":{"name":"write","args":{"Path":"state.sqlite3","content":"fixture"}}}),
            Decision::Deny,
        ),
        (
            json!({"tool_name":"write_file","tool_input":{"path":"fixture-notes.txt","content":"WEIBO_COOKIE"}}),
            Decision::Deny,
        ),
        (cmd("cargo test -p w2g-core"), Decision::Allow),
    ];
    let payloads = cases.each_ref().map(|(payload, _)| payload);
    let Some(decisions) = run_hooks::<Verdict>(&sandbox_script, &payloads, &[]) else {
        return;
    };
    for ((payload, expected), verdict) in cases.into_iter().zip(decisions) {
        assert_eq!(
            verdict.decision, expected,
            "fallback shim mismatch for {payload}: {verdict:?}"
        );
    }
}

#[test]
fn fallback_classifies_decoded_paths_before_checking_the_write_body() {
    let (_sandbox, script) = make_shim_sandbox(false).expect("create shim sandbox");
    // Supply raw JSON because serializing a Value normalizes these escapes.
    let inputs = [
        r#"{"tool_name":"write","tool_input":{"filePath":"config\u002etoml","content":"fixture"}}"#,
        r#"{"toolCall":{"name":"write_file","args":{"Path":"state\u002esqlite3","content":"fixture"}}}"#,
        r#"{"tool_name":"write","tool_input":{"filePath":"GP\u005fAUTH_DATA","content":"fixture"}}"#,
        r#"{"toolCall":{"name":"write_file","args":{"Path":"\u002eweibo_visitor_cache.json","content":"fixture"}}}"#,
        r#"{"tool_name":"write","tool_input":{"filePath":"note\u002emd","content":"fixture uses state.sqlite3"}}"#,
    ];
    let Some(native) = run_hooks::<Verdict>(&script, &inputs, &[]) else {
        return;
    };
    let codex = run_hooks::<Value>(&script, &inputs, &["-Codex"]).expect("pwsh already present");
    for (index, (verdict, response)) in native.iter().zip(codex).enumerate() {
        if index + 1 == inputs.len() {
            assert_eq!(verdict.decision, Decision::Allow);
            assert_eq!(response, json!({}));
        } else {
            assert_eq!(verdict.decision, Decision::Deny);
            assert_eq!(response["hookSpecificOutput"]["permissionDecision"], "deny");
        }
    }
}

#[test]
fn fallback_requires_one_write_target_and_excludes_only_the_body_field() {
    use Decision::{Allow, Deny, ForceAsk};
    let (_sandbox, script) = make_shim_sandbox(false).expect("create shim sandbox");
    let cases = [
        (
            r#"{"tool_name":"write","tool_input":{"content":"fixture"}}"#,
            ForceAsk,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":null,"content":"fixture"}}"#,
            ForceAsk,
        ),
        (
            r#"{"toolCall":{"name":"write_file","args":{"Path":"  ","content":"fixture"}}}"#,
            ForceAsk,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":"note.md","filePath":"note2.md","content":"fixture"}}"#,
            ForceAsk,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":null,"filePath":"config\u002etoml","content":"fixture"}}"#,
            Deny,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":"notes.md","con\u0074ent":"fixture state.sqlite3"}}"#,
            Allow,
        ),
        (
            r#"{"toolCall":{"name":"write_file","args":{"Path":"notes.md","con\u0074ent":"fixture state.sqlite3"}}}"#,
            Allow,
        ),
        (
            r#"{"toolCall":{"name":"write_file","args":{"Path":"notes.md","content":"fixture state.sqlite3"},"meta":{"content":"config.toml"}}}"#,
            Deny,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":"notes.md","content":"fixture state.sqlite3"},"metadata":{"content":"config.toml"}}"#,
            Deny,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":"state\u002esqlite3","con\u0074ent":"fixture"}}"#,
            Deny,
        ),
        (
            r#"{"tool_name":"write","tool_input":{"path":"notes.md","content":"WEIBO_COOKIE"}}"#,
            Deny,
        ),
    ];
    let inputs = cases.each_ref().map(|(input, _)| input);
    let Some(native) = run_hooks::<Verdict>(&script, &inputs, &[]) else {
        return;
    };
    let codex = run_hooks::<Value>(&script, &inputs, &["-Codex"]).expect("pwsh already present");
    for (((input, expected), verdict), response) in cases.into_iter().zip(native).zip(codex) {
        assert_eq!(verdict.decision, expected, "{input}");
        if expected == Decision::Allow {
            assert_eq!(response, json!({}), "{input}");
        } else {
            assert_eq!(
                response["hookSpecificOutput"]["permissionDecision"], "deny",
                "{input}"
            );
        }
    }
}

#[test]
fn test_hooks_json_matches_cross_harness_tools_and_runs_shim() {
    let raw = std::fs::read_to_string(repo_root().join(".agents").join("hooks.json"))
        .expect("read .agents/hooks.json");
    let parsed: Value = serde_json::from_str(&raw).expect("parse .agents/hooks.json");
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
