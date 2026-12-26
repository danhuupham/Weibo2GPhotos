//! Git staged-file inspection and change classification for `cargo xtask pre-commit`.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StagedPlan {
    pub(crate) has_rust: bool,
    pub(crate) has_docs: bool,
    pub(crate) total_files: usize,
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
            "--no-renames",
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
    for file in files {
        let path = Path::new(file);
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
            || matches!(
                path.file_name().and_then(|s| s.to_str()),
                Some("Cargo.toml" | "rustfmt.toml" | "rust-toolchain.toml")
            )
        {
            has_rust = true;
        }
        if file == "config.example.toml"
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            has_docs = true;
        }
    }
    StagedPlan {
        has_rust,
        has_docs,
        total_files: files.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::classify_staged_files;

    #[test]
    fn renaming_a_document_still_checks_links_to_the_removed_path() {
        use std::fs;

        let dir = crate::test_support::init_git_repo("staged");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join("docs/removed.md"), "# Bye\n").unwrap();
        crate::test_support::run_git(&dir, &["add", "docs/removed.md"]);
        crate::test_support::run_git(&dir, &["commit", "-q", "-m", "init"]);
        crate::test_support::run_git(&dir, &["mv", "docs/removed.md", "docs/archive.txt"]);

        let staged = super::collect_staged_files(&dir, "ACMRD").unwrap();
        assert_eq!(staged, ["docs/archive.txt", "docs/removed.md"]);
        let plan = classify_staged_files(&staged);
        assert!(plan.has_docs);
    }
}
