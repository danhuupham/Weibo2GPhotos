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

use crate::{CheckIssue, CheckReport};

const EXEMPT_PATHS: &[&str] = &["crates/xtask/src/check_fixtures.rs"];

const DENYLIST: &[&str] = &[
    "album riêng tư",
    "album riêng",
    "album rieng",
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

pub(crate) fn run(root: &Path) -> Result<CheckReport, String> {
    let mut files = collect_scanned_files(root)?;
    files.sort();
    let mut issues = Vec::new();
    let mut files_checked = 0usize;
    for abs_path in &files {
        let rel = crate::check_docs::display_rel(root, abs_path);
        if is_exempt(&rel) {
            continue;
        }
        let content =
            fs::read_to_string(abs_path).map_err(|err| format!("failed to read {rel}: {err}"))?;
        files_checked += 1;
        scan_content(&rel, &content, &mut issues);
    }
    CheckReport::new(files_checked, issues)
}

fn is_exempt(rel: &str) -> bool {
    EXEMPT_PATHS.contains(&rel)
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

fn scan_content(rel: &str, content: &str, issues: &mut Vec<CheckIssue>) {
    let mut prev2 = String::new();
    let mut prev1 = String::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let lower = line.to_lowercase();
        scan_denylist(rel, line_no, &lower, issues);
        if line.len() >= 10 && line.as_bytes().iter().any(u8::is_ascii_digit) {
            scan_uid_runs(rel, line_no, line, &lower, [&prev2, &prev1], issues);
            if line.len() >= 20 {
                scan_opaque_tokens(rel, line_no, line, issues);
            }
        }
        prev2 = prev1;
        prev1 = lower;
    }
}

fn scan_denylist(rel: &str, line_no: usize, lower: &str, issues: &mut Vec<CheckIssue>) {
    let hits: Vec<&str> = DENYLIST
        .iter()
        .copied()
        .filter(|entry| lower.contains(entry))
        .collect();
    for &entry in &hits {
        // One issue per name per line: skip an entry contained in a longer hit.
        if hits
            .iter()
            .any(|other| other.len() > entry.len() && other.contains(entry))
        {
            continue;
        }
        issues.push(CheckIssue {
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
    context_lower
        .match_indices("uid")
        .any(|(i, _)| i == 0 || !context_lower.as_bytes()[i - 1].is_ascii_alphabetic())
}

fn scan_uid_runs(
    rel: &str,
    line_no: usize,
    line: &str,
    line_lower: &str,
    previous: [&str; 2],
    issues: &mut Vec<CheckIssue>,
) {
    // Unicode letters beside a number also disqualify it as a standalone UID.
    for run in line.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')) {
        if run.len() != 10 || UID_ALLOWLIST.contains(&run) {
            continue;
        }
        let Ok(value) = run.parse::<u64>() else {
            continue;
        };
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
        let uid_context = !timestamp_field
            && (has_uid_marker(line_lower) || previous.into_iter().any(has_uid_marker));
        if value > 2_100_000_000 || uid_context {
            issues.push(CheckIssue {
                file: rel.to_owned(),
                line: line_no,
                message: "non-synthetic 10-digit identifier; use 1000000001/1000000002".to_owned(),
            });
        }
    }
}

fn scan_opaque_tokens(rel: &str, line_no: usize, line: &str, issues: &mut Vec<CheckIssue>) {
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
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
            .unwrap_or(token);
        let is_hex = bare.len() >= 20 && bare.chars().all(|c| c.is_ascii_hexdigit());
        let digit_leading_alnum = token.starts_with(|c: char| c.is_ascii_digit())
            && token.chars().all(|c| c.is_ascii_alphanumeric());
        let af1qip_shape = token.starts_with("AF1Qip") && token.len() >= 32;
        if (!is_hex && digit_leading_alnum) || af1qip_shape {
            issues.push(CheckIssue {
                file: rel.to_owned(),
                line: line_no,
                message: "opaque media-ID-shaped token; use a synthetic placeholder such as 001SyntheticPidExampl… or 1000000000000001"
                    .to_owned(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CheckIssue, EXEMPT_PATHS, scan_content};

    fn scan(content: &str) -> Vec<CheckIssue> {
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
    fn uid_context_expires_after_two_lines_and_respects_token_boundaries() {
        let hits = scan("UID\n\n1098765432\n1098765432\n");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 3);
        assert_clean("uid\ncreated_at = 1098765432\n");
        assert_clean("例8765432109 8765432109à a-8765432109 8765432109_0");
        assert_eq!(scan("8765432109,8765432109").len(), 2);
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
