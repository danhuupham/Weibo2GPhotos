//! Staged-file privacy checks for the Git pre-commit hook.

use std::path::Path;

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
    basename.starts_with("state.sqlite3")
        || basename == ".weibo2gphotos.lock"
        || basename == ".weibo2gphotos.app.lock"
        || basename.strip_prefix('.').is_some_and(|rest| {
            rest.rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("lock"))
        })
        || basename == ".weibo_visitor_cache.json"
        || basename == ".search_rpc_budget.json"
}

fn is_forbidden_repo_path(path: &str) -> bool {
    path == "config.toml" || path.starts_with("models/") || path.starts_with("logs/")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        check_forbidden_staged_files, find_forbidden_staged_paths, is_forbidden_staged_path,
    };
    use crate::test_support::{init_git_repo, run_git};

    #[test]
    fn allows_safe_paths_including_nested_cargo_config() {
        let allowed = [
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
            "state.sqlite3",
            "state.sqlite3.tmp",
            "state.sqlite3-lock",
            "nested/state.sqlite3",
            ".weibo2gphotos.lock",
            ".weibo2gphotos.app.lock",
            ".custom.lock",
            "nested/.session.lock",
            ".weibo_visitor_cache.json",
            ".search_rpc_budget.json",
            "config.toml",
            "models/face_detection_yunet_2026may.onnx",
            "logs/sync.log",
            r".\state.sqlite3",
        ];
        for path in blocked {
            assert!(
                is_forbidden_staged_path(path),
                "expected `{path}` to be blocked"
            );
        }

        let mixed = ["state.sqlite3", "crates/xtask/src/hooks.rs"];
        assert_eq!(
            find_forbidden_staged_paths(&mixed),
            vec!["state.sqlite3".to_owned()]
        );
    }

    #[test]
    fn check_forbidden_staged_files_allows_deletions_and_blocks_additions() {
        let dir = init_git_repo("forbidden-git");

        fs::write(dir.join("state.sqlite3"), b"old").unwrap();
        fs::write(dir.join("notes.txt"), b"seed\n").unwrap();
        run_git(&dir, &["add", "-f", "state.sqlite3", "notes.txt"]);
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
}
