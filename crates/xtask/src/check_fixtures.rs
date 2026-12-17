//! De-identification guard for tests, docs, and skills (`check-fixtures`).
//!
//! Scans the whole tree (like `check-docs`, not only staged files) for private
//! album labels, non-synthetic 10-digit UIDs, and opaque media-ID
//! shapes that should never be committed as fixtures. Synthetic values
//! (`Album Mẫu`, `1000000001`, `001SyntheticPidExampl…`) pass.
//!
//! Known limits (v1 reduction guard, not proof of cleanliness):
//! - underscore-grouped numeric literals (e.g. `1_098_765_432`) escape the
//!   plain 10-digit rule;
//! - pre-commit scans the working tree rather than staged blobs (like
//!   `check-docs`), so a violation fixed only in the working tree passes
//!   locally; the committed tree is still checked by `cargo gate` in CI;
//! - pure 16-digit post IDs and 8–9 digit historical UIDs are not covered;
//! - an in-range UID with no `uid`/`idstr`/`/u/` marker within two lines
//!   escapes, as do letter-leading/separator-heavy opaque IDs;
//! - the denylist is only as complete as its entries.
//!
//! This module is the single allowed location for denylist literals
//! (`EXEMPT_PATHS`); keep the list reviewable in one place.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FixtureIssue {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) message: String,
}

#[derive(Debug)]
pub(crate) struct CheckFixturesReport {
    pub(crate) files_checked: usize,
    pub(crate) issues: Vec<FixtureIssue>,
}

const EXEMPT_PATHS: &[&str] = &["crates/xtask/src/check_fixtures.rs"];

const DENYLIST: &[&str] = &[
    "Album Riêng Tư",
    "Album Riêng",
    "Album Rieng",
    "private-album",
    "私人相册",
];

const UID_ALLOWLIST: &[&str] = &[
    "1000000001",
    "1000000002",
    "9999999999",
    "1234567890",
    "2147483647",
    "4294967295",
];

const SCAN_DIRS: &[&str] = &["crates", "docs", ".agents/skills"];
const ROOT_FILES: &[&str] = &[
    "ACCESSIBILITY.md",
    "AGENTS.md",
    "CODE_OF_CONDUCT.md",
    "CONTRIBUTING.md",
    "README.md",
    "SECURITY.md",
    "config.example.toml",
];
const SKIP_DIRS: &[&str] = &["target", ".git", "logs", "node_modules"];

pub(crate) fn run(root: &Path) -> Result<CheckFixturesReport, String> {
    let mut files = collect_scanned_files(root)?;
    files.sort();
    let mut issues = Vec::new();
    let mut files_checked = 0usize;
    for abs_path in &files {
        let rel = rel_string(root, abs_path);
        if is_exempt(&rel) {
            continue;
        }
        let content =
            fs::read_to_string(abs_path).map_err(|err| format!("failed to read {rel}: {err}"))?;
        files_checked += 1;
        scan_content(&rel, &content, &mut issues);
    }
    issues.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.message.cmp(&b.message))
    });
    Ok(CheckFixturesReport {
        files_checked,
        issues,
    })
}

fn is_exempt(rel: &str) -> bool {
    EXEMPT_PATHS.contains(&rel)
}

fn rel_string(root: &Path, abs_path: &Path) -> String {
    abs_path
        .strip_prefix(root)
        .unwrap_or(abs_path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn collect_scanned_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for rel in ROOT_FILES {
        let path = root.join(rel);
        if path.is_file() {
            files.push(path);
        }
    }
    let mut stack: Vec<PathBuf> = SCAN_DIRS
        .iter()
        .map(|dir| root.join(dir))
        .filter(|dir| dir.is_dir())
        .collect();
    while let Some(dir) = stack.pop() {
        let entries =
            fs::read_dir(&dir).map_err(|err| format!("failed to read {}: {err}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("failed to read {}: {err}", dir.display()))?;
            let path = entry.path();
            if path.is_dir() {
                let is_skip = path
                    .file_name()
                    .is_some_and(|n| SKIP_DIRS.iter().any(|skip| n == *skip));
                if !is_skip {
                    stack.push(path);
                }
            } else if is_scannable(&path) {
                files.push(path);
            }
        }
    }
    Ok(files)
}

fn is_scannable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs") || ext.eq_ignore_ascii_case("md"))
}

fn scan_content(rel: &str, content: &str, issues: &mut Vec<FixtureIssue>) {
    let mut prev2_lower = String::new();
    let mut prev1_lower = String::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line_lower = line.to_lowercase();
        scan_denylist(rel, line_no, line, &line_lower, issues);
        let window_lower = format!("{prev2_lower} {prev1_lower} {line_lower}");
        scan_uid_runs(rel, line_no, line, &window_lower, issues);
        scan_opaque_tokens(rel, line_no, line, issues);
        prev2_lower = prev1_lower;
        prev1_lower = line_lower;
    }
}

fn scan_denylist(
    rel: &str,
    line_no: usize,
    line: &str,
    line_lower: &str,
    issues: &mut Vec<FixtureIssue>,
) {
    let hits: Vec<&str> = DENYLIST
        .iter()
        .copied()
        .filter(|entry| line.contains(entry) || line_lower.contains(&entry.to_lowercase()))
        .collect();
    for &entry in &hits {
        // One issue per name per line: skip an entry contained in a longer hit.
        if hits
            .iter()
            .any(|other| other.len() > entry.len() && other.contains(entry))
        {
            continue;
        }
        issues.push(FixtureIssue {
            file: rel.to_owned(),
            line: line_no,
            message:
                "private album label; use a synthetic placeholder such as Album Mẫu / 示例艺人"
                    .to_owned(),
        });
    }
}

/// True when the context has a `uid` marker at a word start (not inside
/// `guid`/`uuid`), or an `idstr` / `/u/` marker.
fn has_uid_marker(context_lower: &str) -> bool {
    if context_lower.contains("idstr") || context_lower.contains("/u/") {
        return true;
    }
    let bytes = context_lower.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'u'
            && bytes[i + 1] == b'i'
            && bytes[i + 2] == b'd'
            && (i == 0 || !bytes[i - 1].is_ascii_alphabetic())
        {
            return true;
        }
        i += 1;
    }
    false
}

fn scan_uid_runs(
    rel: &str,
    line_no: usize,
    line: &str,
    context_lower: &str,
    issues: &mut Vec<FixtureIssue>,
) {
    for run in bounded_digit_runs(line) {
        if run.len() != 10 || UID_ALLOWLIST.contains(&run.as_str()) {
            continue;
        }
        let Ok(value) = run.parse::<u64>() else {
            continue;
        };
        let line_lower = line.to_lowercase();
        let timestamp_field = [
            "created_at",
            "timestamp",
            "posted_at",
            "expires",
            "deadline",
            "watermark",
        ]
        .iter()
        .any(|marker| line_lower.contains(marker));
        let uid_context = has_uid_marker(context_lower) && !timestamp_field;
        if value > 2_100_000_000 || uid_context {
            issues.push(FixtureIssue {
                file: rel.to_owned(),
                line: line_no,
                message: "non-synthetic 10-digit identifier; use 1000000001/1000000002".to_owned(),
            });
        }
    }
}

fn scan_opaque_tokens(rel: &str, line_no: usize, line: &str, issues: &mut Vec<FixtureIssue>) {
    for token in tokens(line) {
        if token.len() < 20
            || !token.chars().any(|c| c.is_ascii_digit())
            || !token.chars().any(|c| c.is_ascii_alphabetic())
        {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower.contains("ynthetic") {
            continue;
        }
        let bare = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token.as_str());
        let is_hex = bare.len() >= 20 && bare.chars().all(|c| c.is_ascii_hexdigit());
        let digit_leading_alnum = token.starts_with(|c: char| c.is_ascii_digit())
            && token.chars().all(|c| c.is_ascii_alphanumeric());
        let af1qip_shape = token.starts_with("AF1Qip") && token.len() >= 32;
        if (!is_hex && digit_leading_alnum) || af1qip_shape {
            issues.push(FixtureIssue {
                file: rel.to_owned(),
                line: line_no,
                message: "opaque media-ID-shaped token; use a synthetic placeholder such as 001SyntheticPidExampl… or 1000000000000001"
                    .to_owned(),
            });
        }
    }
}

/// Maximal `[A-Za-z0-9_-]` runs in the line.
fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in line.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Plain digit runs bounded by non-token characters on both sides.
/// Underscore-grouped numbers therefore yield only short groups.
fn bounded_digit_runs(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start_ok = true;
    let mut prev: Option<char> = None;
    for ch in line.chars() {
        if ch.is_ascii_digit() {
            if cur.is_empty() {
                start_ok = prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == '-'));
            }
            cur.push(ch);
        } else if !cur.is_empty() {
            let end_ok = !(ch.is_alphanumeric() || ch == '_' || ch == '-');
            if start_ok && end_ok {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
        prev = Some(ch);
    }
    if !cur.is_empty() && start_ok {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{EXEMPT_PATHS, FixtureIssue, scan_content};

    fn scan(content: &str) -> Vec<FixtureIssue> {
        let mut issues = Vec::new();
        scan_content("crates/w2g-core/tests/fixture.rs", content, &mut issues);
        issues
    }

    fn assert_clean(content: &str) {
        assert_eq!(scan(content), Vec::new());
    }

    #[test]
    fn exemption_list_is_exactly_the_guard_file() {
        assert_eq!(EXEMPT_PATHS, &["crates/xtask/src/check_fixtures.rs"]);
    }

    #[test]
    fn denylist_flags_private_labels_and_case_variants() {
        assert_eq!(scan("Album Riêng Tư").len(), 1);
        assert_eq!(scan("ALBUM RIÊNG").len(), 1);
        assert_eq!(scan("album rieng").len(), 1);
        assert_eq!(scan("PRIVATE-ALBUM.jpg").len(), 1);
        assert_eq!(scan("私人相册").len(), 1);
        assert_clean("Album Mẫu");
    }

    #[test]
    fn uid_rule_flags_non_synthetic_and_allows_templates_and_timestamps() {
        assert_eq!(scan("let u = \"8765432109\";\n").len(), 1);
        assert_eq!(
            scan("<a href=\"//weibo.com/u/1098765432\">x</a>\n").len(),
            1
        );
        assert_clean("let uid = \"1000000001\";\nlet created_at = 1700000000;\n");
        assert_clean("let guid = \"1700000000\";\n");
        assert_clean("let u = \"1000000001\";\n");
        assert_clean("let t = 1700000000;\n");
        assert_clean("let u = \"https://example/?Expires=1795491539\";\n");
        // Known v1 limit: underscore-grouped literals are not plain runs.
        assert_clean("let u = 1_098_765_432_u64;\n");
    }

    #[test]
    fn opaque_rule_flags_real_shapes_and_allows_synthetic_and_hex() {
        assert_eq!(
            scan("let pid = \"007ExamplePidFixture000000000001\";\n").len(),
            1
        );
        assert_clean("let pid = \"001SyntheticPidExamplj31sb2d9q00\";\n");
        assert_eq!(
            scan("let k = \"AF1QipAAAAAAAAAAAAAAAAAAAAAAAAAAAA\";\n").len(),
            1
        );
        assert_clean("let k = \"AF1QipSyntheticExample001000000000\";\n");
        assert_clean(
            "let h = \"07fce76bf084918f3c90ba910254703104446abd67a60ca25e9af5d2fa9e9610\";\n",
        );
        assert_clean("let small = \"AF1QipSecondPhoto\";\n");
        assert_clean("let h = 0x1234567890abcdef0120;\n");
    }
}
