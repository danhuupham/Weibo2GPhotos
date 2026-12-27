//! Check source paths documented outside Markdown links.

use std::fs;
use std::path::Path;

use crate::CheckIssue;
use crate::check_docs::{BACKTICK_PREFIXES, is_placeholder_or_glob, strip_path_suffixes};

pub(crate) fn list_crate_dirs(root: &Path) -> Vec<String> {
    let crates_root = root.join("crates");
    let Ok(entries) = fs::read_dir(&crates_root) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path.join("Cargo.toml").is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
}

pub(crate) fn check_source_paths(
    root: &Path,
    crate_dirs: &[String],
    rel: &str,
    line_no: usize,
    line: &str,
    code_spans: &[(usize, usize, usize)],
    link_label_ranges: &[(usize, usize)],
    issues: &mut Vec<CheckIssue>,
) {
    for &(start, end, content_start) in code_spans {
        let tick_len = content_start - start;
        let content_end = end.saturating_sub(tick_len);
        if content_start >= content_end {
            continue;
        }
        let Some(token) = line.get(content_start..content_end).map(str::trim) else {
            continue;
        };
        if token.is_empty() || token.contains(char::is_whitespace) || is_placeholder_or_glob(token)
        {
            continue;
        }
        if is_inside_any_range(start, link_label_ranges) {
            continue;
        }
        if BACKTICK_PREFIXES
            .iter()
            .any(|prefix| token.starts_with(prefix))
        {
            continue;
        }
        let cleaned = strip_path_suffixes(token);
        if cleaned.contains('/')
            && Path::new(cleaned)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
            && !resolves_to_source_file(root, crate_dirs, cleaned)
        {
            issues.push(CheckIssue {
                file: rel.to_owned(),
                line: line_no,
                message: format!(
                    "unresolved source path `{token}` (use a verified Markdown link to `crates/...`)"
                ),
            });
        }
    }
}

fn is_inside_any_range(pos: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(start, end)| pos >= start && pos < end)
}

fn resolves_to_source_file(root: &Path, crate_dirs: &[String], rel_rs: &str) -> bool {
    if root.join(rel_rs).is_file() || root.join("crates").join(rel_rs).is_file() {
        return true;
    }
    crate_dirs.iter().any(|crate_dir| {
        root.join("crates")
            .join(crate_dir)
            .join("src")
            .join(rel_rs)
            .is_file()
    })
}
