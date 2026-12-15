//! Pure-Rust `pre-commit` and `commit-msg` git hook implementations for `xtask`.

use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

use crate::runner::{write_stderr_line, write_stdout_line};

const CRLF_EXEMPT_EXTENSIONS: &[&str] = &["bat", "cmd", "ps1", "png", "ico"];

const GIT_GENERATED_PREFIXES: &[&str] = &[
    "Merge ",
    "Revert ",
    "Squashed ",
    "fixup! ",
    "squash! ",
    "amend! ",
];

const ALLOWED_COMMIT_TYPES: &[&str] = &[
    "feat", "fix", "refactor", "perf", "docs", "test", "build", "ci", "chore", "style", "revert",
];

pub(crate) fn check_forbidden_staged_files(root: &Path) -> Result<(), String> {
    let staged = crate::staged::collect_staged_files(root, "ACMR")?;
    let forbidden = find_forbidden_staged_paths(&staged);
    if !forbidden.is_empty() {
        return Err(format!(
            "refusing to commit:\n{}\nUnstage with: git reset -q",
            forbidden.join("\n")
        ));
    }
    Ok(())
}

pub(crate) fn find_forbidden_staged_paths<S: AsRef<str>>(paths: &[S]) -> Vec<String> {
    paths
        .iter()
        .map(|raw| raw.as_ref().replace('\\', "/"))
        .map(|norm| norm.trim_start_matches("./").to_owned())
        .filter(|path| is_forbidden_staged_path(path))
        .collect()
}

pub(crate) fn is_forbidden_staged_path(raw_path: &str) -> bool {
    let normalized = raw_path.replace('\\', "/");
    let path = normalized.trim_start_matches("./");
    if path.is_empty() {
        return false;
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    is_forbidden_basename(basename) || is_forbidden_repo_path(path)
}

fn is_forbidden_basename(basename: &str) -> bool {
    if basename == ".env.example" {
        return false;
    }
    basename.starts_with(".env")
        || basename.starts_with("state.sqlite3")
        || basename == ".weibo2gphotos.lock"
        || basename == ".weibo2gphotos.app.lock"
        || basename.strip_prefix('.').is_some_and(|rest| {
            rest.rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("lock"))
        })
        || basename.contains("weibo_storage_state")
        || basename == ".weibo_visitor_cache.json"
        || basename == ".search_rpc_budget.json"
}

fn is_forbidden_repo_path(path: &str) -> bool {
    path == "config.toml"
        || path.starts_with(".gphotos_session/")
        || path.starts_with(".webview2_data/")
        || path.starts_with(".weibo_browser_profile/")
        || path.starts_with("models/")
        || path.starts_with("logs/")
        || path.starts_with("tmp_downloads/")
}

pub(crate) fn normalize_working_tree_lf(root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["-c", "core.quotepath=false", "ls-files", "--eol"])
        .output()
        .map_err(|err| format!("failed to run git ls-files --eol: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "git ls-files --eol exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let candidates = parse_ls_files_crlf_candidates(&stdout);
    let mut rewritten = Vec::new();

    for rel_file in candidates {
        let abs_path = root.join(&rel_file);
        if !abs_path.is_file() {
            continue;
        }
        let bytes =
            fs::read(&abs_path).map_err(|err| format!("failed to read {rel_file}: {err}"))?;
        if bytes.contains(&0) {
            continue;
        }
        let normalized = strip_crlf_bytes(&bytes);
        if normalized == bytes {
            continue;
        }
        write_stdout_line(&format!("pre-commit: eol normalize: {rel_file}"));
        fs::write(&abs_path, &normalized)
            .map_err(|err| format!("failed to write {rel_file}: {err}"))?;
        refresh_index_if_clean(root, &rel_file)?;
        rewritten.push(rel_file);
    }
    Ok(rewritten)
}

fn refresh_index_if_clean(root: &Path, rel_file: &str) -> Result<(), String> {
    let diff_status = Command::new("git")
        .current_dir(root)
        .args(["diff", "--quiet", "--", rel_file])
        .status()
        .map_err(|err| format!("failed to run git diff --quiet on {rel_file}: {err}"))?;
    if !diff_status.success() {
        return Ok(());
    }
    let add_output = Command::new("git")
        .current_dir(root)
        .args(["add", "--", rel_file])
        .output()
        .map_err(|err| format!("failed to run git add on {rel_file}: {err}"))?;
    if !add_output.status.success() {
        let stderr = String::from_utf8_lossy(&add_output.stderr);
        return Err(format!(
            "git add -- {rel_file} exited with {}: {}",
            add_output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

pub(crate) fn parse_ls_files_crlf_candidates(ls_files_eol_stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in ls_files_eol_stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some((meta, raw_file)) = line.split_once('\t') else {
            continue;
        };
        let mut has_crlf = false;
        let mut skip_by_attr = false;
        for tok in meta.split_whitespace() {
            if tok == "w/crlf" || tok == "w/mixed" {
                has_crlf = true;
            }
            let attr_tok = tok.strip_prefix("attr/").unwrap_or(tok);
            if matches!(tok, "i/-text" | "w/-text")
                || matches!(attr_tok, "eol=crlf" | "-text" | "binary")
            {
                skip_by_attr = true;
            }
        }
        if !has_crlf || skip_by_attr {
            continue;
        }
        let file = raw_file.replace('\\', "/");
        if file.is_empty() || is_eol_normalize_exempt(&file) {
            continue;
        }
        out.push(file);
    }
    out
}

pub(crate) fn is_eol_normalize_exempt(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|ext| {
        CRLF_EXEMPT_EXTENSIONS
            .iter()
            .any(|exempt| ext.eq_ignore_ascii_case(exempt))
    })
}

pub(crate) fn strip_crlf_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn run_commit_msg_cmd(args: &[String]) -> ExitCode {
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        write_stdout_line("Usage: cargo xtask commit-msg <file>");
        return ExitCode::SUCCESS;
    }
    let Some(path_arg) = args.first() else {
        write_stderr_line("commit-msg: missing commit message file argument.");
        return ExitCode::FAILURE;
    };
    let msg_path = Path::new(path_arg);
    if !msg_path.is_file() {
        write_stderr_line("commit-msg: missing commit message file argument.");
        return ExitCode::FAILURE;
    }
    let bytes = match fs::read(msg_path) {
        Ok(raw) => raw,
        Err(err) => {
            write_stderr_line(&format!("commit-msg: failed to read {path_arg}: {err}"));
            return ExitCode::FAILURE;
        }
    };
    let content = String::from_utf8_lossy(&bytes);
    let subject = extract_commit_subject(&content);
    if validate_commit_subject(&subject) {
        return ExitCode::SUCCESS;
    }
    write_stderr_line(&format!(
        "commit-msg: invalid commit message subject: \"{subject}\"\n\
         Expected: <type>(<scope>): <subject>  (e.g. feat(core): add types)\n\
         Allowed types: feat, fix, refactor, perf, docs, test, build, ci, chore, style, revert\n\
         Allowed git prefixes: Merge , Revert , Squashed , fixup! , squash! , amend! "
    ));
    ExitCode::FAILURE
}

pub(crate) fn extract_commit_subject(msg_content: &str) -> String {
    for raw_line in msg_content.lines() {
        let line = raw_line.replace('\r', "");
        if line.starts_with('#') {
            continue;
        }
        return line;
    }
    String::new()
}

pub(crate) fn validate_commit_subject(subject: &str) -> bool {
    if GIT_GENERATED_PREFIXES
        .iter()
        .any(|prefix| subject.starts_with(prefix))
    {
        return true;
    }
    let Some(rest) = ALLOWED_COMMIT_TYPES
        .iter()
        .find_map(|cc_type| subject.strip_prefix(cc_type))
    else {
        return false;
    };
    let rest = if let Some(after_open) = rest.strip_prefix('(') {
        let Some((scope, after_close)) = after_open.split_once(')') else {
            return false;
        };
        if scope.is_empty() || !scope.bytes().all(is_valid_scope_byte) {
            return false;
        }
        after_close
    } else {
        rest
    };
    let rest = rest.strip_prefix('!').unwrap_or(rest);
    let Some(description) = rest.strip_prefix(": ") else {
        return false;
    };
    !description.trim().is_empty()
}

const fn is_valid_scope_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'/' | b'-')
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::ExitCode;

    use super::{
        check_forbidden_staged_files, extract_commit_subject, find_forbidden_staged_paths,
        is_eol_normalize_exempt, is_forbidden_staged_path, normalize_working_tree_lf,
        parse_ls_files_crlf_candidates, run_commit_msg_cmd, strip_crlf_bytes,
        validate_commit_subject,
    };
    use crate::test_support::{git_cmd, init_git_repo, run_git, temp_dir};

    #[test]
    fn allows_safe_paths_including_env_example_and_nested_cargo_config() {
        let allowed = [
            ".env.example",
            "docs/.env.example",
            "config.example.toml",
            ".cargo/config.toml",
            "Cargo.toml",
            "Cargo.lock",
            ".lock",
            "crates/xtask/src/main.rs",
            "crates/w2g-core/src/config.rs",
            "README.md",
        ];
        for path in allowed {
            assert!(
                !is_forbidden_staged_path(path),
                "expected `{path}` to be allowed"
            );
        }
    }

    #[test]
    fn blocks_forbidden_basenames_and_repo_paths() {
        let blocked = [
            ".env",
            ".env.local",
            ".env.production",
            "nested/.env",
            "state.sqlite3",
            "state.sqlite3.tmp",
            "state.sqlite3-lock",
            "nested/state.sqlite3",
            ".weibo2gphotos.lock",
            ".weibo2gphotos.app.lock",
            ".custom.lock",
            "nested/.session.lock",
            "weibo_storage_state.json",
            ".weibo_storage_state",
            "sub/my_weibo_storage_state_bak.json",
            ".weibo_visitor_cache.json",
            ".search_rpc_budget.json",
            "config.toml",
            ".gphotos_session/token.json",
            ".webview2_data/Default/Preferences",
            ".weibo_browser_profile/Cookies",
            "models/face_detection_yunet_2026may.onnx",
            "logs/sync.log",
            "tmp_downloads/photo.jpg",
            r".\state.sqlite3",
        ];
        for path in blocked {
            assert!(
                is_forbidden_staged_path(path),
                "expected `{path}` to be blocked"
            );
        }

        let mixed = [
            ".env.example",
            ".env",
            "state.sqlite3",
            "crates/xtask/src/hooks.rs",
        ];
        assert_eq!(
            find_forbidden_staged_paths(&mixed),
            vec![".env".to_owned(), "state.sqlite3".to_owned()]
        );
    }

    #[test]
    fn check_forbidden_staged_files_allows_deletions_and_blocks_additions() {
        let dir = init_git_repo("forbidden-git");

        fs::write(dir.join("state.sqlite3"), b"old").unwrap();
        fs::write(dir.join(".env.example"), b"GP_AUTH_DATA=\n").unwrap();
        run_git(&dir, &["add", "-f", "state.sqlite3", ".env.example"]);
        run_git(&dir, &["commit", "-q", "-m", "seed"]);

        // Deleting a previously tracked forbidden file must remain legal.
        run_git(&dir, &["rm", "-q", "state.sqlite3"]);
        assert!(check_forbidden_staged_files(&dir).is_ok());

        // Staging forbidden files must fail with clear reset instructions.
        fs::create_dir_all(dir.join("logs")).unwrap();
        fs::write(dir.join("state.sqlite3.tmp"), b"db").unwrap();
        fs::write(dir.join("logs/sync.log"), b"{}").unwrap();
        run_git(&dir, &["add", "-f", "state.sqlite3.tmp", "logs/sync.log"]);
        let err = check_forbidden_staged_files(&dir).unwrap_err();

        assert!(err.contains("refusing to commit:"), "{err}");
        assert!(err.contains("state.sqlite3.tmp"), "{err}");
        assert!(err.contains("logs/sync.log"), "{err}");
        assert!(err.contains("Unstage with: git reset -q"), "{err}");
    }

    #[test]
    fn strip_crlf_bytes_rewrites_crlf_pairs_only() {
        assert_eq!(strip_crlf_bytes(b""), b"");
        assert_eq!(strip_crlf_bytes(b"unix\nlines\n"), b"unix\nlines\n");
        assert_eq!(strip_crlf_bytes(b"win\r\nlines\r\n"), b"win\nlines\n");
        assert_eq!(
            strip_crlf_bytes(b"mixed\r\nlf\ncrlf\r\n"),
            b"mixed\nlf\ncrlf\n"
        );
        // Standalone CR not followed by LF is preserved untouched.
        assert_eq!(strip_crlf_bytes(b"lone\rcr\r\n"), b"lone\rcr\n");
    }

    #[test]
    fn parse_ls_files_crlf_candidates_skips_lf_binary_attr_and_exempt_extensions() {
        let sample = concat!(
            "i/lf    w/lf    attr/text=auto eol=lf \tcrates/xtask/src/main.rs\n",
            "i/lf    w/crlf  attr/text=auto eol=lf \tcrates/xtask/src/hooks.rs\n",
            "i/lf    w/mixed attr/text=auto eol=lf \tREADME.md\n",
            "i/crlf  w/crlf  attr/text eol=crlf    \tscripts/run.ps1\n",
            "i/crlf  w/crlf  attr/text eol=crlf    \tscripts/build.bat\n",
            "i/crlf  w/crlf  attr/text eol=crlf    \tscripts/setup.CMD\n",
            "i/crlf  w/crlf  attr/text eol=crlf    \tscripts/custom.txt\n",
            "i/crlf  w/crlf  attr/eol=crlf         \tscripts/direct_attr.txt\n",
            "i/lf    w/crlf  attr/-text            \tassets/custom.dat\n",
            "i/lf    w/crlf  attr/text=auto -text  \tassets/override.dat\n",
            "i/lf    w/crlf  attr/binary           \tassets/opaque.bin\n",
            "i/-text w/crlf  attr/                 \tassets/logo.png\n",
            "i/-text w/crlf  attr/                 \tassets/app.ICO\n",
            "i/-text w/crlf  attr/                 \tassets/index_binary.dat\n",
            "i/-text w/-text attr/                 \tassets/raw.bin\n",
        );
        assert_eq!(
            parse_ls_files_crlf_candidates(sample),
            vec![
                "crates/xtask/src/hooks.rs".to_owned(),
                "README.md".to_owned()
            ]
        );
        assert!(is_eol_normalize_exempt("a/b.ps1"));
        assert!(is_eol_normalize_exempt("a/b.PNG"));
        assert!(is_eol_normalize_exempt("a/b.ico"));
        assert!(!is_eol_normalize_exempt("a/b.rs"));
    }

    #[test]
    fn normalize_working_tree_lf_skips_binary_files_with_nul_after_8kb() {
        let dir = init_git_repo("eol-nul-binary");
        run_git(&dir, &["config", "core.autocrlf", "false"]);

        fs::write(dir.join(".gitattributes"), "* text=auto eol=lf\n").unwrap();
        // >8 KB ASCII CRLF prefix fools git's 8 KB binary probe; trailing NUL marks binary.
        let mut payload = Vec::with_capacity(9_010);
        while payload.len() < 9_000 {
            payload.extend_from_slice(b"ascii-header-line\r\n");
        }
        payload.extend_from_slice(b"\x00\x01binary-tail\r\n");
        fs::write(dir.join("large_header.dat"), &payload).unwrap();
        run_git(&dir, &["add", ".gitattributes", "large_header.dat"]);

        let rewritten = normalize_working_tree_lf(&dir).unwrap();
        let disk = fs::read(dir.join("large_header.dat")).unwrap();

        assert!(
            rewritten.is_empty(),
            "binary file was rewritten: {rewritten:?}"
        );
        assert_eq!(disk, payload);
    }

    #[test]
    fn normalize_working_tree_lf_rewrites_lf_and_preserves_partial_staging_and_ps1() {
        let dir = init_git_repo("eol-git");
        run_git(&dir, &["config", "core.autocrlf", "false"]);

        fs::write(
            dir.join(".gitattributes"),
            "* text=auto eol=lf\n*.ps1 text eol=crlf\n",
        )
        .unwrap();
        fs::write(dir.join("clean.rs"), b"fn a() {}\r\n").unwrap();
        fs::write(dir.join("partial.rs"), b"fn v1() {}\r\n").unwrap();
        fs::write(dir.join("script.ps1"), b"Write-Host 'hi'\r\n").unwrap();
        run_git(
            &dir,
            &[
                "add",
                ".gitattributes",
                "clean.rs",
                "partial.rs",
                "script.ps1",
            ],
        );

        // Create an unstaged modification in partial.rs with CRLF.
        fs::write(
            dir.join("partial.rs"),
            b"fn v1() {}\r\nfn unstaged() {}\r\n",
        )
        .unwrap();

        let rewritten = normalize_working_tree_lf(&dir).unwrap();
        assert_eq!(
            rewritten,
            vec!["clean.rs".to_owned(), "partial.rs".to_owned()]
        );
        assert_eq!(fs::read(dir.join("clean.rs")).unwrap(), b"fn a() {}\n");
        assert_eq!(
            fs::read(dir.join("partial.rs")).unwrap(),
            b"fn v1() {}\nfn unstaged() {}\n"
        );
        assert_eq!(
            fs::read(dir.join("script.ps1")).unwrap(),
            b"Write-Host 'hi'\r\n"
        );

        // Verify unstaged hunk in partial.rs was NOT staged into the index.
        let cached = git_cmd(&dir)
            .args(["show", ":partial.rs"])
            .output()
            .unwrap();
        assert_eq!(cached.stdout, b"fn v1() {}\n");
    }

    #[test]
    fn commit_subject_validation_covers_types_scopes_bang_prefixes_and_invalid_inputs() {
        let valid = [
            "feat: add pure-Rust hooks",
            "fix(xtask): handle CRLF files",
            "refactor(w2g-db/sqlite_v2.1,core)!: migrate storage engine",
            "perf!: avoid full table scan",
            "docs(README.md): document pure-Rust architecture",
            "test(hooks): cover commit-msg edge cases",
            "build: update workspace dependencies",
            "ci(windows): drop bun setup steps",
            "chore: tidy gitignore",
            "style(studio): format layout constants",
            "revert: restore previous threshold",
            "Merge branch 'swarm/xtask-ci' into swarm/integrated",
            "Revert \"feat(xtask): add temporary flag\"",
            "Squashed commit of the following:",
            "fixup! feat(xtask): add commit-msg command",
            "squash! fix(xtask): trim carriage returns",
            "amend! docs: clarify hook setup",
        ];
        for subject in valid {
            assert!(
                validate_commit_subject(subject),
                "expected valid commit subject: `{subject}`"
            );
        }

        let invalid = [
            "",
            "   ",
            "feat:no space after colon",
            "feat:",
            "feat: ",
            "feat:    ",
            "Feat: uppercase type",
            "feature: unknown type",
            "wip(xtask): not allowed",
            "feat(): empty scope",
            "feat(bad scope): spaces in scope",
            "feat(bad:scope): colon in scope",
            "feat!(xtask): bang before scope",
            "feat(xtask)!!: double bang",
            "merge branch lowercase",
            "fixup!missing-space",
        ];
        for subject in invalid {
            assert!(
                !validate_commit_subject(subject),
                "expected invalid commit subject: `{subject}`"
            );
        }
    }

    #[test]
    fn extract_commit_subject_skips_comments_and_handles_crlf_and_blank_first_line() {
        assert_eq!(
            extract_commit_subject(
                "# Please enter message\r\n# Another comment\r\nfeat: ok\r\n\r\nBody\r\n"
            ),
            "feat: ok"
        );
        assert_eq!(extract_commit_subject("# comment only\n# second\n"), "");
        assert_eq!(extract_commit_subject("\nfeat: leading blank line\n"), "");
    }

    #[test]
    fn run_commit_msg_cmd_checks_file_on_disk() {
        let dir = temp_dir("commit-msg");
        let good = dir.join("COMMIT_EDITMSG_OK");
        let mut raw =
            b"# Comment header\r\nrefactor(xtask): move hooks to pure Rust\r\n\r\n# diff:\r\n"
                .to_vec();
        raw.extend_from_slice(&[0xff, 0xfe, b'\n']);
        fs::write(&good, raw).unwrap();

        let bad = dir.join("COMMIT_EDITMSG_BAD");
        fs::write(&bad, "update stuff without conventional prefix\n").unwrap();

        assert_eq!(
            run_commit_msg_cmd(&[good.to_string_lossy().into_owned()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            run_commit_msg_cmd(&[bad.to_string_lossy().into_owned()]),
            ExitCode::FAILURE
        );
        assert_eq!(
            run_commit_msg_cmd(&[dir.join("missing").to_string_lossy().into_owned()]),
            ExitCode::FAILURE
        );
        assert_eq!(run_commit_msg_cmd(&[]), ExitCode::FAILURE);
    }
}
