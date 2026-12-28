//! Cargo formats module trees, but does not follow `include!` into test groups.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::runner::{StepOutcome, cargo_bin, run_step_command};

pub(crate) fn run(root: &Path, check: bool, capture: bool) -> StepOutcome {
    let start = Instant::now();
    let args: &[&str] = if check {
        &["fmt", "--all", "--", "--check"]
    } else {
        &["fmt", "--all"]
    };
    let mut result = run_step_command(root, &cargo_bin(), args, &[], capture);
    if !result.ok {
        return result;
    }

    let mut files = Vec::new();
    if let Err(error) = collect_fragments(root, Path::new("crates"), &mut files) {
        return StepOutcome {
            ok: false,
            elapsed_ms: start.elapsed().as_millis(),
            detail: Some(format!("failed to list Rust test groups: {error}")),
        };
    }
    files.sort_unstable();
    let rustfmt = env::var_os("RUSTFMT")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "rustfmt".into());

    // Batch workspace-relative paths to avoid both per-file process startup
    // and oversized command lines on Windows.
    for batch in files.chunks(16) {
        let args: Vec<&OsStr> = check
            .then_some(OsStr::new("--check"))
            .into_iter()
            .chain(batch.iter().map(|path| path.as_os_str()))
            .collect();
        result = run_step_command(root, Path::new(&rustfmt), &args, &[], capture);
        if !result.ok {
            break;
        }
    }
    result.elapsed_ms = start.elapsed().as_millis();
    result
}

fn collect_fragments(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let path = dir.join(&name);
        if kind.is_dir() {
            collect_fragments(root, &path, files)?;
        } else if kind.is_file() && name.as_encoded_bytes().ends_with(b".inc.rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nested_included_groups_without_formatting_regular_modules_twice() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let nested = Path::new("crates/studio/tests/ui groups");
        fs::create_dir_all(root.join(nested)).unwrap();
        let group = nested.join("navigation.inc.rs");
        for file in [
            &group,
            &nested.join("navigation.rs"),
            &nested.join("data.txt"),
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        let mut files = Vec::new();
        collect_fragments(root, Path::new("crates"), &mut files).unwrap();
        assert_eq!(files, [group]);
    }
}
