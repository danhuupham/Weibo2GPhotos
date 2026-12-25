//! Git staged-file inspection and change classification for `cargo xtask pre-commit`.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedPlan {
    pub(crate) has_rust: bool,
    pub(crate) has_docs: bool,
    pub(crate) total_files: usize,
}

impl StagedPlan {
    pub(crate) const fn run_rust_suite(&self) -> bool {
        self.has_rust
    }
}

pub(crate) fn collect_staged_files(root: &Path, diff_filter: &str) -> Result<Vec<String>, String> {
    let filter_arg = format!("--diff-filter={diff_filter}");
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--name-only",
            &filter_arg,
        ])
        .output()
        .map_err(|err| format!("failed to run git diff --cached: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "git diff --cached exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(|line| line.replace('\\', "/"))
        .collect())
}

pub(crate) fn classify_staged_files(files: &[String]) -> StagedPlan {
    let mut has_rust = false;
    let mut has_docs = false;

    for raw in files {
        let path = raw.replace('\\', "/");
        if is_doc_path(&path) {
            has_docs = true;
            continue;
        }
        if is_rust_or_cargo_path(&path) {
            has_rust = true;
        }
    }

    StagedPlan {
        has_rust,
        has_docs,
        total_files: files.len(),
    }
}

fn is_doc_path(path: &str) -> bool {
    path == "AGENTS.md"
        || path == "README.md"
        || path.starts_with("docs/")
        || path.starts_with(".agents/skills/")
        || Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn is_rust_or_cargo_path(path: &str) -> bool {
    path == "Cargo.toml"
        || path == "Cargo.lock"
        || path == "clippy.toml"
        || path == "rustfmt.toml"
        || path == "config.example.toml"
        || path.starts_with(".cargo/")
        || path.starts_with(".config/nextest.toml")
        || path.starts_with(".github/")
        || path.starts_with(".githooks/")
        || path.starts_with(".opencode/")
        || path == ".agents/hooks.json"
        || path.starts_with(".agents/hooks/")
        || path == "opencode.json"
        || path.starts_with("crates/")
        || Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

#[cfg(test)]
mod tests {
    use super::classify_staged_files;

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn docs_only_commit_skips_rust_suite() {
        let plan = classify_staged_files(&owned(&[
            "AGENTS.md",
            "docs/design/architecture.md",
            ".agents/skills/dev/SKILL.md",
        ]));
        assert!(plan.has_docs);
        assert!(!plan.has_rust);
        assert!(!plan.run_rust_suite());
    }

    #[test]
    fn rust_and_cargo_changes_run_rust_suite_only() {
        let plan = classify_staged_files(&owned(&[
            "Cargo.toml",
            "config.example.toml",
            "crates/w2g-core/src/config.rs",
            ".cargo/config.toml",
        ]));
        assert!(plan.has_rust);
        assert!(plan.run_rust_suite());
        assert!(!plan.has_docs);
    }

    #[test]
    fn unrelated_metadata_triggers_nothing() {
        let plan = classify_staged_files(&owned(&[".gitignore"]));
        assert!(!plan.has_docs);
        assert!(!plan.has_rust);
        assert!(!plan.run_rust_suite());
        assert_eq!(plan.total_files, 1);
    }

    #[test]
    fn tooling_paths_run_rust_suite() {
        for path in [
            ".github/workflows/ci.yml",
            ".githooks/pre-commit",
            ".agents/hooks.json",
            ".agents/hooks/guard_command.ps1",
            ".opencode/plugins/w2g-guard/guard-logic.js",
            "opencode.json",
        ] {
            let plan = classify_staged_files(&owned(&[path]));
            assert!(plan.run_rust_suite(), "{path} must run the Rust suite");
        }
    }

    #[test]
    fn collect_staged_files_includes_git_rm_deletions() {
        use std::fs;

        let dir = crate::test_support::init_git_repo("staged");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs/removed.md"), "# Bye\n").unwrap();
        crate::test_support::run_git(&dir, &["add", "docs/removed.md"]);
        crate::test_support::run_git(&dir, &["commit", "-q", "-m", "init"]);
        crate::test_support::run_git(&dir, &["rm", "-q", "docs/removed.md"]);

        let staged = super::collect_staged_files(&dir, "ACMRD").unwrap();
        assert_eq!(staged, vec!["docs/removed.md".to_owned()]);
        let plan = classify_staged_files(&staged);
        assert!(plan.has_docs);
    }
}
