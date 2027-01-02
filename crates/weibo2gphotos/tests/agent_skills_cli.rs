//! The installed CLI keeps private workflows separate from public, compiled skills.

use clap::{CommandFactory as _, Parser as _};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cli(cwd: &Path, args: &[&str]) -> Output {
    let executable = env!("CARGO_BIN_EXE_weibo2gphotos");
    Command::new(executable)
        .current_dir(cwd)
        .arg("--home")
        .arg(cwd.join("unused-app-home"))
        .arg("skills")
        .args(args)
        .env("W2G_CREDENTIALS_DIR", cwd.join("no-credentials"))
        .env_remove("CREDENTIALS_DIRECTORY")
        .env_remove("WEIBO_COOKIE")
        .env_remove("GP_AUTH_DATA")
        .output()
        .expect("start the installed CLI entry point")
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn names(path: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn brief_guide_routes_tasks_without_reading_private_workflow() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    let home = cwd.join("unused-app-home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("personal-workflow.md"), "Private fixture marker").unwrap();
    let full = success(cli(cwd, &["guide"]));
    let brief = success(cli(cwd, &["guide", "--brief"]));
    let brief = std::str::from_utf8(&brief).unwrap();
    assert!(brief.len() < full.len() / 4);
    assert!(!brief.contains("Private fixture marker"));
    for required in [
        "--home",
        "--toon",
        "auth-and-verify",
        "library-ops",
        "operations",
        "photo-cleanup",
        "sync-ops",
        "workflow show",
        "explicitly shares",
    ] {
        assert!(brief.contains(required), "missing guidance: {required}");
    }
    assert!(!home.join("state.sqlite3").exists());
}

#[test]
fn standalone_bundle_is_version_matched_and_only_exports_its_allowlist() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    let list = success(cli(cwd, &["list", "--json"]));
    let inventory: serde_json::Value = serde_json::from_slice(&list).unwrap();
    let skills = [
        "auth-and-verify",
        "library-ops",
        "operations",
        "photo-cleanup",
        "sync-ops",
    ];
    assert_eq!(inventory["skills"], serde_json::json!(skills));
    assert_eq!(inventory["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        String::from_utf8(success(cli(cwd, &["list", "--toon"])))
            .unwrap()
            .contains("sync-ops")
    );

    let receipt: serde_json::Value =
        serde_json::from_slice(&success(cli(cwd, &["export", "bundle", "--json"]))).unwrap();
    let published = cwd.join("bundle/skills");
    assert_eq!(
        Path::new(receipt["directory"].as_str().unwrap()).file_name(),
        Some(OsStr::new("skills"))
    );
    assert_eq!(
        names(&published),
        [
            "README.md",
            "VERSION",
            "auth-and-verify",
            "library-ops",
            "operations",
            "photo-cleanup",
            "sync-ops"
        ]
    );
    assert_eq!(
        fs::read_to_string(published.join("VERSION"))
            .unwrap()
            .trim(),
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        fs::read(published.join("README.md")).unwrap(),
        success(cli(cwd, &["guide"]))
    );
    let guide = fs::read_to_string(published.join("README.md")).unwrap();
    assert!(guide.starts_with("# Use an AI assistant with the installed app"));
    for required in [
        "AGENTS.md",
        "workflow setup",
        "workflow show",
        "opencode",
        "weibo-follow --uid",
        "album set --create-only",
        "find-uid",
        "sync --plan",
    ] {
        assert!(guide.contains(required), "missing guidance: {required}");
    }
    assert!(!guide.contains("MCP"));
    for name in skills {
        let skill = published.join(name);
        assert_eq!(names(&skill), ["SKILL.md"]);
        let body = fs::read(skill.join("SKILL.md")).unwrap();
        assert_eq!(body, success(cli(cwd, &["show", name])));
        let text = std::str::from_utf8(&body).unwrap();
        assert!(text.starts_with(&format!("---\nname: {name}\ndescription: ")));
        assert!(text.contains("\n---\n"));
        assert!(!text.contains("../") && !text.contains("cargo run"));
        if name == "library-ops" {
            for step in [
                "AGENTS.md",
                "workflow show ABSOLUTE_WORKSPACE",
                "find-uid",
                "album list",
                "next_offset",
                "--offset",
                "album set --create-only",
                "album bind",
                "--create --apply",
                "sync --plan",
            ] {
                assert!(text.contains(step), "missing CLI step: {step}");
            }
        }
    }
    // Existing files never influence skill lookup or permit path traversal.
    fs::write(cwd.join("private-fixture"), b"synthetic-private-sentinel").unwrap();
    for name in ["dev", "private-fixture", "../private-fixture"] {
        let output = cli(cwd, &["show", name]);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("synthetic-private-sentinel"));
    }
    assert!(!cwd.join("unused-app-home").exists());
}

#[test]
fn public_skills_cover_cli_operations_and_examples_parse_without_dispatch() {
    use weibo2gphotos::cli::Cli;

    let temp = tempfile::tempdir().unwrap();
    let inventory: serde_json::Value =
        serde_json::from_slice(&success(cli(temp.path(), &["list", "--json"]))).unwrap();
    let mut guides = String::new();
    for name in inventory["skills"].as_array().unwrap() {
        let guide = String::from_utf8(success(cli(temp.path(), &["show", name.as_str().unwrap()])))
            .unwrap();
        for line in guide
            .lines()
            .filter(|line| line.starts_with("weibo2gphotos "))
        {
            Cli::try_parse_from(line.split_ascii_whitespace())
                .unwrap_or_else(|error| panic!("Unusable installed CLI example: {line}: {error}"));
        }
        guides.push_str(&guide);
        guides.push('\n');
    }
    // Make sure targeted recipes, not just high-level command names, stay available.
    for example in [
        "search-and-trash --album",
        "photo restore --target",
        "schedule show",
    ] {
        assert!(guides.contains(&format!("weibo2gphotos {example}")));
    }
    fn check_leaves(cmd: &clap::Command, parent: &str, guides: &str) {
        for child in cmd.get_subcommands().filter(|child| !child.is_hide_set()) {
            let name = child.get_name();
            // Bootstrap commands are covered by the installed guide and tests above.
            if matches!(name, "skills" | "workflow" | "help") {
                continue;
            }
            let path = format!("{parent}{name}");
            if child.has_subcommands() {
                check_leaves(child, &format!("{path} "), guides);
            } else {
                let spellings = [
                    format!("`{path}`"),
                    format!("`{path} "),
                    format!("weibo2gphotos {path} "),
                ];
                assert!(
                    spellings.iter().any(|s| guides.contains(s)),
                    "No public guide for {path}"
                );
            }
        }
    }
    check_leaves(&Cli::command(), "", &guides);
    assert!(names(temp.path()).is_empty());
}

#[test]
fn workflow_show_reads_only_the_selected_home_and_never_exports_private_text() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("unused-app-home");
    let show = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
            .current_dir(dir.path())
            .arg("--home")
            .arg(&home)
            .args(["workflow", "show"])
            .args(flags)
            .output()
            .unwrap()
    };
    fs::write(dir.path().join("personal-workflow.md"), "wrong home").unwrap();
    fs::write(dir.path().join("config.toml"), "").unwrap();
    let mut agent = Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"));
    agent
        .current_dir(dir.path())
        .env_remove("W2G_HOME")
        .args(["workflow", "show"]);
    let untrusted = agent.output().unwrap();
    assert!(!untrusted.status.success() && untrusted.stdout.is_empty());
    assert!(
        String::from_utf8(untrusted.stderr)
            .unwrap()
            .contains("W2G_HOME")
    );
    let missing = show(&[]);
    assert!(!missing.status.success() && missing.stdout.is_empty());
    assert!(!home.exists());
    let note = "# Synthetic-private-note\n\n- UID: 00123\n- \u{4e2d}\n";
    std::fs::create_dir(&home).unwrap();
    let path = home.join("personal-workflow.md");
    fs::write(&path, note).unwrap();
    assert_eq!(success(show(&[])), note.as_bytes());
    assert_eq!(
        success(agent.env("W2G_HOME", &home).output().unwrap()),
        note.as_bytes()
    );
    let json: serde_json::Value = serde_json::from_slice(&success(show(&["--json"]))).unwrap();
    let toon: serde_json::Value =
        toon_format::decode_strict(std::str::from_utf8(&success(show(&["--toon"]))).unwrap())
            .unwrap();
    assert_eq!(json, serde_json::json!({"ok": true, "markdown": note}));
    assert_eq!(json, toon);
    success(cli(dir.path(), &["export", "skills-bundle"]));
    let guide = fs::read_to_string(dir.path().join("skills-bundle/skills/README.md")).unwrap();
    assert!(!guide.contains("Synthetic-private-note"));
    fs::write(&path, "sensitive-fixture\0").unwrap();
    let invalid = show(&["--json"]);
    assert!(!invalid.status.success() && invalid.stderr.is_empty());
    let error: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(error["ok"], false);
    assert!(!error.to_string().contains("sensitive-fixture"));
    assert!(!home.join("state.sqlite3").exists() && !home.join("logs").exists());
}

#[test]
fn workflow_setup_pins_the_actual_cli_and_reads_the_latest_custom_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("Library ' ($) home");
    let workspace = tmp.path().join("W2G ' ($) portable");
    let config = tmp.path().join("config ' override.toml");
    let db = tmp.path().join("database ' override.sqlite3");
    fs::create_dir(&home).unwrap();
    let legacy = home.join("personal-workflow.md");
    let preferences = "# Private naming fixture\nUse Vietnamese album names.\n";
    fs::write(&legacy, preferences).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
            .current_dir(tmp.path())
            .arg("--home")
            .arg(&home)
            .arg("--config")
            .arg(&config)
            .arg("--db")
            .arg(&db)
            .arg("workflow")
            .args(args)
            .output()
            .unwrap()
    };
    let workspace_text = workspace.to_str().unwrap();
    let output = success(run(&["setup", workspace_text, "--json"]));
    let receipt: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(receipt["created"], true);
    assert_eq!(Path::new(receipt["directory"].as_str().unwrap()), workspace);
    let path = workspace.join("AGENTS.md");
    let initial = fs::read_to_string(&path).unwrap();
    assert!(initial.ends_with(preferences));
    assert!(!String::from_utf8_lossy(&output).contains("Private naming fixture"));
    assert_eq!(fs::read_to_string(&legacy).unwrap(), preferences);
    assert!(!home.join("agent").exists());
    assert_eq!(names(&workspace), ["AGENTS.md"]);
    assert!(!config.exists() && !db.exists());

    let latest = "# Current private fixture\nVietnamese-title-v2\n";
    fs::write(&path, latest).unwrap();
    let second = success(run(&["setup", workspace_text, "--json"]));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&second).unwrap()["created"],
        false
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), latest);
    assert_eq!(success(run(&["show", workspace_text])), latest.as_bytes());
    assert_eq!(success(run(&["show"])), preferences.as_bytes());
    assert!(
        !run(&["show", tmp.path().join("missing").to_str().unwrap()])
            .status
            .success()
    );
    assert!(!run(&["show", "."]).status.success());

    // Execute both actual commands generated for an agent, not just substring
    // assertions. Spaces, apostrophes and shell metacharacters in every path
    // must remain literal, and the first command must read the edited note.
    let invoke = |snippet: &str| {
        #[cfg(windows)]
        let mut cmd = {
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!("[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); {snippet}; exit $LASTEXITCODE"));
            cmd
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", snippet]);
            cmd
        };
        success(cmd.current_dir(&workspace).output().unwrap())
    };
    let read_note = initial
        .lines()
        .find(|line| line.contains(" workflow show "))
        .unwrap();
    let read_skill = initial
        .lines()
        .find(|line| line.contains(" skills show library-ops"))
        .unwrap();
    let note_output = String::from_utf8(invoke(read_note)).unwrap();
    assert!(note_output.contains("Vietnamese-title-v2"));
    assert!(!note_output.contains("Private naming fixture"));
    let skill_output = String::from_utf8(invoke(read_skill)).unwrap();
    assert!(
        skill_output.contains("name: library-ops")
            && skill_output.contains("album set --create-only")
    );
    assert!(!skill_output.contains("Vietnamese-title-v2"));
    assert!(!config.exists() && !db.exists());
    assert_eq!(fs::read_to_string(&legacy).unwrap(), preferences);
}

#[cfg(unix)]
#[test]
fn workflow_never_reads_or_writes_through_a_linked_workspace_spelling() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("library");
    let other = tmp.path().join("outside-workspace");
    let link = tmp.path().join("agent-link");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let note = other.join("AGENTS.md");
    let marker = "synthetic unrelated instructions";
    let run = |action: &str, workspace: &Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
            .current_dir(tmp.path())
            .arg("--home")
            .arg(&home)
            .args(["workflow", action])
            .arg(workspace)
            .arg("--json")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{action} {workspace:?}");
        assert!(output.stderr.is_empty());
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["ok"], false);
        assert!(!result.to_string().contains(marker));
    };
    for spelling in [link.clone(), link.join(""), link.join(".")] {
        fs::write(&note, marker).unwrap();
        run("show", &spelling);
        run("setup", &spelling);
        assert_eq!(fs::read_to_string(&note).unwrap(), marker);
        fs::remove_file(&note).unwrap();
        run("setup", &spelling);
        assert!(!note.exists());
    }
    assert!(names(&home).is_empty());
}

#[test]
fn removed_app_server_is_not_advertised_or_accepted() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
            .current_dir(tmp.path())
            .env_remove("W2G_HOME")
            .args(args)
            .output()
            .unwrap()
    };
    let help = String::from_utf8(success(run(&["--help"]))).unwrap();
    assert!(
        !help
            .lines()
            .any(|line| line.split_whitespace().next() == Some("mcp"))
    );
    assert!(!run(&["mcp"]).status.success());
    assert!(names(tmp.path()).is_empty());
}

#[test]
fn export_never_merges_into_existing_targets_or_emits_partial_skills() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    fs::create_dir(cwd.join("empty")).unwrap();
    fs::write(cwd.join("keep"), b"untouched").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(cwd.join("empty"), cwd.join("link")).unwrap();
    for target in ["empty", "keep", "missing-parent/bundle"] {
        assert!(!cli(cwd, &["export", target]).status.success());
    }
    #[cfg(unix)]
    assert!(!cli(cwd, &["export", "link"]).status.success());
    assert!(names(&cwd.join("empty")).is_empty());
    assert_eq!(fs::read(cwd.join("keep")).unwrap(), b"untouched");
    assert!(!cwd.join("missing-parent").exists());
    assert!(
        names(cwd)
            .iter()
            .all(|name| !name.starts_with(".w2g-skills-"))
    );
}

#[test]
fn competing_exports_publish_one_complete_bundle_without_replacing_it() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    let gate = std::sync::Barrier::new(2);
    let successes = std::thread::scope(|scope| {
        let attempts: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    gate.wait();
                    cli(cwd, &["export", "bundle"]).status.success()
                })
            })
            .collect();
        attempts
            .into_iter()
            .filter_map(|t| t.join().unwrap().then_some(()))
            .count()
    });
    assert_eq!(successes, 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(cwd.join("bundle"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "bundle root must be private to its owner");
    }
    let published = cwd.join("bundle/skills");
    assert_eq!(
        names(&published),
        [
            "README.md",
            "VERSION",
            "auth-and-verify",
            "library-ops",
            "operations",
            "photo-cleanup",
            "sync-ops"
        ]
    );
    let edited = published.join("library-ops/SKILL.md");
    fs::write(&edited, b"synthetic user edit").unwrap();
    assert!(!cli(cwd, &["export", "bundle"]).status.success());
    assert_eq!(fs::read(edited).unwrap(), b"synthetic user edit");
}
