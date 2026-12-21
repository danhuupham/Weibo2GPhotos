//! Markdown link, heading-anchor, git-ignored target, source-path, and drift validator.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use percent_encoding::percent_decode_str;

use crate::check_docs_guards::{
    check_architecture_table_rows, check_decision_index, check_doc_flags, check_docs_readme_index,
    check_page_tocs, check_schema_version_mentions, check_source_paths, check_tuning_constants,
    check_workspace_crates_in_architecture, current_schema_version, list_crate_dirs,
};

const ROOT_DOC_FILES: &[&str] = &[
    "ACCESSIBILITY.md",
    "AGENTS.md",
    "CODE_OF_CONDUCT.md",
    "CONTRIBUTING.md",
    "DESIGN.md",
    "README.md",
    "SECURITY.md",
    "THIRD_PARTY_NOTICES.md",
];
const DOC_SCAN_DIRS: &[&str] = &["docs", ".agents/skills", ".github", "crates"];
/// Vendored verbatim from `longbridge/gpui-kit` (pinned in `skills-lock.json`):
/// their relative links and flags resolve against the upstream repo, not here.
const VENDORED_DOC_DIRS: &[&str] = &[
    ".agents/skills/gpui-kit",
    ".agents/skills/gpui-kit-design-guides",
];
pub(crate) const BACKTICK_PREFIXES: &[&str] = &["crates/", "docs/", ".agents/"];
const STATIC_IGNORED_ROOT_FILES: &[&str] = &[
    "config.toml",
    "state.sqlite3",
    ".weibo2gphotos.lock",
    ".weibo2gphotos.app.lock",
    ".weibo_visitor_cache.json",
    ".search_rpc_budget.json",
];
const STATIC_IGNORED_DIRS: &[&str] = &["target", "logs", "models", ".worktrees"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocIssue {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) message: String,
}

#[derive(Debug)]
pub(crate) struct CheckDocsReport {
    pub(crate) files_checked: usize,
    pub(crate) issues: Vec<DocIssue>,
}

#[derive(Debug)]
pub(crate) struct PendingLink {
    pub(crate) source_rel: String,
    pub(crate) line: usize,
    pub(crate) raw_target: String,
    pub(crate) resolved_rel: String,
    pub(crate) resolved_abs: PathBuf,
    pub(crate) anchor: Option<String>,
}

pub(crate) fn run(root: &Path) -> Result<CheckDocsReport, String> {
    let files = collect_doc_files(root)?;
    let crate_dirs = list_crate_dirs(root);
    let schema_version = current_schema_version(root);
    let mut pending_links = Vec::new();
    let mut issues = Vec::new();
    let mut heading_cache: HashMap<PathBuf, HashSet<String>> = HashMap::new();

    for abs_path in &files {
        let rel = display_rel(root, abs_path);
        let content =
            fs::read_to_string(abs_path).map_err(|err| format!("failed to read {rel}: {err}"))?;
        heading_cache.insert(abs_path.clone(), extract_heading_slugs(&content));
        scan_markdown_file(
            root,
            schema_version,
            &crate_dirs,
            abs_path,
            &rel,
            &content,
            &mut pending_links,
            &mut issues,
        );
    }

    let ignored_set = check_git_ignored(
        root,
        &pending_links
            .iter()
            .map(|link| link.resolved_rel.clone())
            .collect::<Vec<_>>(),
    );

    for link in &pending_links {
        validate_pending_link(root, link, &ignored_set, &mut heading_cache, &mut issues);
    }

    check_workspace_crates_in_architecture(root, &crate_dirs, &pending_links, &mut issues);
    check_docs_readme_index(root, &files, &pending_links, &mut issues);
    check_decision_index(root, &files, &pending_links, &mut issues);
    check_page_tocs(root, &files, &pending_links, &mut issues);
    check_architecture_table_rows(root, &crate_dirs, &pending_links, &mut issues);
    check_tuning_constants(root, &crate_dirs, &files, &mut issues);
    check_doc_flags(root, &files, &mut issues);

    issues.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.message.cmp(&b.message))
    });

    Ok(CheckDocsReport {
        files_checked: files.len(),
        issues,
    })
}

fn collect_doc_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for rel in ROOT_DOC_FILES {
        let path = root.join(rel);
        if path.is_file() {
            files.push(path);
        }
    }
    for dir_rel in DOC_SCAN_DIRS {
        let dir = root.join(dir_rel);
        if dir.is_dir() {
            collect_md_tree(&dir, &mut files)?;
        }
    }
    let vendored: Vec<PathBuf> = VENDORED_DOC_DIRS.iter().map(|dir| root.join(dir)).collect();
    files.retain(|path| !vendored.iter().any(|dir| path.starts_with(dir)));
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_md_tree(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|err| format!("failed to read {}: {err}", dir.display()))?
        .map(|entry| entry.map(|item| item.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| format!("failed to list {}: {err}", dir.display()))?;
    entries.sort();

    for path in entries {
        if path.is_dir() {
            collect_md_tree(&path, out)?;
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
    Ok(())
}

pub(crate) fn display_rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn scan_markdown_file(
    root: &Path,
    schema_version: Option<i32>,
    crate_dirs: &[String],
    abs_path: &Path,
    rel: &str,
    content: &str,
    pending_links: &mut Vec<PendingLink>,
    issues: &mut Vec<DocIssue>,
) {
    let parent_dir = abs_path.parent().unwrap_or(root);
    let mut active_fence: Option<(char, usize)> = None;

    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if update_fence(line, &mut active_fence) {
            continue;
        }

        let code_ranges = find_inline_code_spans(line);
        let mut link_label_ranges = Vec::new();
        extract_links_on_line(
            root,
            parent_dir,
            abs_path,
            rel,
            line_no,
            line,
            &code_ranges,
            &mut link_label_ranges,
            pending_links,
            issues,
        );
        check_backtick_paths(root, rel, line_no, line, &code_ranges, issues);
        check_source_paths(
            root,
            crate_dirs,
            rel,
            line_no,
            line,
            &code_ranges,
            &link_label_ranges,
            issues,
        );
        check_schema_version_mentions(rel, line_no, line, schema_version, issues);
    }
}

pub(crate) fn update_fence(line: &str, active_fence: &mut Option<(char, usize)>) -> bool {
    if let Some((fence_ch, fence_len)) = parse_fence_line(line) {
        if let Some((cur_ch, cur_len)) = *active_fence {
            if cur_ch == fence_ch && fence_len >= cur_len && is_closing_fence(line, fence_ch) {
                *active_fence = None;
            }
        } else {
            *active_fence = Some((fence_ch, fence_len));
        }
        return true;
    }
    active_fence.is_some()
}

fn parse_fence_line(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn is_closing_fence(line: &str, fence_ch: char) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && trimmed.chars().all(|c| c == fence_ch)
}

fn find_inline_code_spans(line: &str) -> Vec<(usize, usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            let mut ticks = 0;
            while i < bytes.len() && bytes[i] == b'`' {
                ticks += 1;
                i += 1;
            }
            let content_start = i;
            let mut found_end = None;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let close_start = i;
                    let mut close_ticks = 0;
                    while i < bytes.len() && bytes[i] == b'`' {
                        close_ticks += 1;
                        i += 1;
                    }
                    if close_ticks == ticks {
                        found_end = Some((close_start, i));
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if let Some((content_end, end)) = found_end {
                spans.push((start, end, content_start));
                let _ = content_end;
            }
        } else {
            i += 1;
        }
    }
    spans
}

fn inside_code_span(pos: usize, spans: &[(usize, usize, usize)]) -> bool {
    spans
        .iter()
        .any(|&(start, end, _)| pos >= start && pos < end)
}

fn check_backtick_paths(
    root: &Path,
    rel: &str,
    line_no: usize,
    line: &str,
    spans: &[(usize, usize, usize)],
    issues: &mut Vec<DocIssue>,
) {
    for &(start, end, content_start) in spans {
        let tick_len = content_start - start;
        let content_end = end.saturating_sub(tick_len);
        if content_start >= content_end {
            continue;
        }
        let Some(token) = line.get(content_start..content_end).map(str::trim) else {
            continue;
        };
        if token.contains(char::is_whitespace) {
            continue;
        }
        if !BACKTICK_PREFIXES
            .iter()
            .any(|prefix| token.starts_with(prefix))
        {
            continue;
        }
        if is_placeholder_or_glob(token) {
            continue;
        }
        let cleaned = strip_path_suffixes(token);
        if cleaned.is_empty() {
            continue;
        }
        if !root.join(cleaned).exists() {
            issues.push(DocIssue {
                file: rel.to_owned(),
                line: line_no,
                message: format!("missing backticked path `{token}`"),
            });
        }
    }
}

pub(crate) fn is_placeholder_or_glob(token: &str) -> bool {
    token.contains('*')
        || token.contains('<')
        || token.contains('>')
        || token.contains('{')
        || token.contains('}')
        || token.contains("...")
}

pub(crate) fn strip_path_suffixes(token: &str) -> &str {
    let without_anchor = token.split('#').next().unwrap_or(token);
    let without_line = match without_anchor.rsplit_once(':') {
        Some((head, tail)) if is_line_suffix(tail) => head,
        _ => without_anchor,
    };
    without_line.trim_end_matches('/')
}

fn is_line_suffix(tail: &str) -> bool {
    if tail.is_empty() {
        return false;
    }
    let clean = tail.strip_prefix('L').unwrap_or(tail);
    if let Some((a, b)) = clean.split_once('-') {
        let b_clean = b.strip_prefix('L').unwrap_or(b);
        !a.is_empty()
            && !b_clean.is_empty()
            && a.bytes().all(|c| c.is_ascii_digit())
            && b_clean.bytes().all(|c| c.is_ascii_digit())
    } else {
        clean.bytes().all(|c| c.is_ascii_digit())
    }
}

fn extract_links_on_line(
    root: &Path,
    parent_dir: &Path,
    source_abs: &Path,
    source_rel: &str,
    line_no: usize,
    line: &str,
    code_ranges: &[(usize, usize, usize)],
    link_label_ranges: &mut Vec<(usize, usize)>,
    pending: &mut Vec<PendingLink>,
    issues: &mut Vec<DocIssue>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'[' || inside_code_span(i, code_ranges) {
            i += 1;
            continue;
        }
        let search_from = i + 1;
        let Some(close_bracket) = find_closing_bracket(line, search_from, code_ranges) else {
            i += 1;
            continue;
        };
        if close_bracket + 1 >= bytes.len() || bytes[close_bracket + 1] != b'(' {
            i = close_bracket + 1;
            continue;
        }
        let Some(close_paren) = find_closing_paren(line, close_bracket + 2) else {
            i = close_bracket + 2;
            continue;
        };
        link_label_ranges.push((i + 1, close_bracket));
        let Some(raw) = line.get(close_bracket + 2..close_paren).map(str::trim) else {
            i = close_paren + 1;
            continue;
        };
        process_link_target(
            root, parent_dir, source_abs, source_rel, line_no, raw, pending, issues,
        );
        i = close_paren + 1;
    }
}

fn find_closing_bracket(
    line: &str,
    start: usize,
    code_ranges: &[(usize, usize, usize)],
) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut depth = 1_usize;
    let mut i = start;
    while i < bytes.len() {
        if inside_code_span(i, code_ranges) {
            i += 1;
            continue;
        }
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_closing_paren(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut depth = 1_usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn process_link_target(
    root: &Path,
    parent_dir: &Path,
    source_abs: &Path,
    source_rel: &str,
    line_no: usize,
    raw: &str,
    pending: &mut Vec<PendingLink>,
    issues: &mut Vec<DocIssue>,
) {
    let target = extract_destination(raw);
    if target.is_empty() || is_external_scheme(target) {
        return;
    }
    let (path_part, anchor) = match target.split_once('#') {
        Some((p, a)) => (p, (!a.is_empty()).then(|| a.to_owned())),
        None => (target, None),
    };

    if path_part.is_empty() {
        pending.push(PendingLink {
            source_rel: source_rel.to_owned(),
            line: line_no,
            raw_target: target.to_owned(),
            resolved_rel: source_rel.to_owned(),
            resolved_abs: source_abs.to_path_buf(),
            anchor,
        });
        return;
    }

    let decoded = percent_decode_str(path_part).decode_utf8_lossy();
    if decoded.chars().any(char::is_control) {
        issues.push(DocIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("link target contains control characters: `{target}`"),
        });
        return;
    }
    // A Windows drive-prefixed segment (e.g. `C:` or `C:evil`) embedded in a
    // relative path would be re-interpreted as a prefix by `PathBuf::push`.
    let has_drive_segment = decoded.split(['/', '\\']).any(|seg| {
        seg.len() >= 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':'
    });
    if has_drive_segment {
        issues.push(DocIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("link escapes repository root: `{target}`"),
        });
        return;
    }
    if decoded.contains('\\') {
        issues.push(DocIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("use `/` in local link paths: `{target}`"),
        });
        return;
    }
    let joined = parent_dir.join(&*decoded);
    let Some(normalized) = normalize_within_root(root, &joined) else {
        issues.push(DocIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("link escapes repository root: `{target}`"),
        });
        return;
    };
    let resolved_rel = display_rel(root, &normalized);
    pending.push(PendingLink {
        source_rel: source_rel.to_owned(),
        line: line_no,
        raw_target: target.to_owned(),
        resolved_rel,
        resolved_abs: normalized,
        anchor,
    });
}

fn extract_destination(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('<')
        && let Some((dest, _)) = rest.split_once('>')
    {
        return dest.trim();
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

fn is_external_scheme(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
        || lower.starts_with("conversation://")
}

fn normalize_within_root(root: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(root).ok()?;
    let mut stack = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::Normal(seg) => stack.push(seg),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut out = root.to_path_buf();
    for seg in stack {
        out.push(seg);
    }
    // Defense in depth: a push must never have replaced the root prefix.
    out.starts_with(root).then_some(out)
}

fn is_static_ignored(rel: &str) -> bool {
    let normalized = rel.trim_end_matches('/');
    let file_name = normalized.rsplit('/').next().unwrap_or(normalized);
    if file_name == "config.example.toml" {
        return false;
    }
    if STATIC_IGNORED_ROOT_FILES.contains(&normalized) {
        return true;
    }
    let first_seg = normalized.split('/').next().unwrap_or("");
    STATIC_IGNORED_DIRS.contains(&first_seg)
}

fn check_git_ignored(root: &Path, rel_paths: &[String]) -> HashSet<String> {
    let mut ignored = HashSet::new();
    for path in rel_paths {
        if is_static_ignored(path) {
            ignored.insert(path.clone());
        }
    }
    if rel_paths.is_empty() || !root.join(".git").exists() {
        return ignored;
    }

    let mut unique: Vec<&str> = rel_paths
        .iter()
        .map(String::as_str)
        .filter(|p| !p.is_empty())
        .collect();
    unique.sort_unstable();
    unique.dedup();

    let Ok(mut child) = Command::new("git")
        .current_dir(root)
        .args(["check-ignore", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ignored;
    };

    if let Some(mut stdin) = child.stdin.take() {
        for path in unique {
            let _ = writeln!(stdin, "{path}");
        }
    }
    if let Ok(output) = child.wait_with_output() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim().replace('\\', "/");
            if !trimmed.is_empty() {
                ignored.insert(trimmed);
            }
        }
    }
    ignored
}

fn validate_pending_link(
    root: &Path,
    link: &PendingLink,
    ignored: &HashSet<String>,
    heading_cache: &mut HashMap<PathBuf, HashSet<String>>,
    issues: &mut Vec<DocIssue>,
) {
    if ignored.contains(&link.resolved_rel) {
        issues.push(DocIssue {
            file: link.source_rel.clone(),
            line: link.line,
            message: format!(
                "link points to git-ignored path `{}` (`{}`)",
                link.resolved_rel, link.raw_target
            ),
        });
        return;
    }

    if !link.resolved_abs.exists() {
        issues.push(DocIssue {
            file: link.source_rel.clone(),
            line: link.line,
            message: format!(
                "broken link `{}` (missing `{}`)",
                link.raw_target, link.resolved_rel
            ),
        });
        return;
    }

    let Some(anchor) = &link.anchor else {
        return;
    };
    let is_md = link
        .resolved_abs
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if !is_md {
        return;
    }

    let slugs = if let Some(existing) = heading_cache.get(&link.resolved_abs) {
        existing
    } else {
        let parsed = fs::read_to_string(&link.resolved_abs)
            .map_or_default(|text| extract_heading_slugs(&text));
        heading_cache
            .entry(link.resolved_abs.clone())
            .or_insert(parsed)
    };

    let want = anchor.to_lowercase();
    if !slugs.contains(&want) {
        let target_rel = display_rel(root, &link.resolved_abs);
        issues.push(DocIssue {
            file: link.source_rel.clone(),
            line: link.line,
            message: format!("missing heading anchor `#{anchor}` in `{target_rel}`"),
        });
    }
}

pub(crate) fn extract_heading_slugs(markdown: &str) -> HashSet<String> {
    let mut slugs = HashSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut active_fence: Option<(char, usize)> = None;

    for line in markdown.lines() {
        if update_fence(line, &mut active_fence) {
            continue;
        }
        if let Some(heading_text) = parse_atx_heading(line) {
            let base = github_heading_slug(&heading_text);
            if base.is_empty() {
                continue;
            }
            let entry = counts.entry(base.clone()).or_insert(0);
            let slug = if *entry == 0 {
                base
            } else {
                format!("{base}-{}", *entry)
            };
            *entry += 1;
            slugs.insert(slug);
        }
    }
    slugs
}

fn parse_atx_heading(line: &str) -> Option<String> {
    parse_atx_heading_with_level(line).map(|(_, text)| text)
}

pub(crate) fn parse_atx_heading_with_level(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = trimmed.get(hashes..)?;
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let body = after.trim();
    let without_closing = body.trim_end_matches('#').trim_end_matches([' ', '\t']);
    let text = if body.ends_with('#') && body.trim_end_matches('#').ends_with([' ', '\t']) {
        without_closing
    } else {
        body
    };
    Some((hashes, strip_inline_markdown(text)))
}

fn strip_inline_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(close_b) = chars[i + 1..].iter().position(|&c| c == ']')
        {
            let close_b_idx = i + 1 + close_b;
            if chars.get(close_b_idx + 1) == Some(&'(')
                && let Some(close_p) = chars[close_b_idx + 2..].iter().position(|&c| c == ')')
            {
                let label: String = chars[i + 1..close_b_idx].iter().collect();
                out.push_str(&strip_inline_markdown(&label));
                i = close_b_idx + 2 + close_p + 1;
                continue;
            }
        }
        if matches!(chars[i], '`' | '*') {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub(crate) fn github_heading_slug(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    for ch in heading.trim().chars() {
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() || lower == '-' || lower == '_' {
                out.push(lower);
            } else if lower == ' ' {
                out.push('-');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::{DocIssue, extract_heading_slugs, github_heading_slug, process_link_target, run};
    use crate::check_docs_guards::check_schema_version_mentions;
    use crate::test_support::temp_dir;

    #[test]
    fn heading_slugs_match_github_rules_and_duplicates() {
        assert_eq!(
            github_heading_slug("Find the code and tests"),
            "find-the-code-and-tests"
        );
        assert_eq!(github_heading_slug("Edit & verify"), "edit--verify");
        assert_eq!(
            github_heading_slug("`state.sqlite3` v18"),
            "statesqlite3-v18"
        );
        assert_eq!(github_heading_slug("snake_case_fn"), "snake_case_fn");

        let md = "# Title\n## Setup\n## Setup\n## Setup\n```md\n## Ignored Heading\n```\n";
        let slugs = extract_heading_slugs(md);
        assert!(slugs.contains("title"));
        assert!(slugs.contains("setup"));
        assert!(slugs.contains("setup-1"));
        assert!(slugs.contains("setup-2"));
        assert!(!slugs.contains("ignored-heading"));
    }

    #[test]
    fn schema_version_mentions_are_banned_outside_canonical_row() {
        let mut issues: Vec<DocIssue> = Vec::new();
        check_schema_version_mentions(
            "README.md",
            1,
            "`state.sqlite3` schema v18",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues.len(), 1);

        // Even the correct number must not be restated outside the canonical row.
        issues.clear();
        check_schema_version_mentions("AGENTS.md", 2, "SQLite WAL v19", Some(19), &mut issues);
        assert_eq!(issues.len(), 1);

        // Non-schema v<digit> tokens (RPC URL path segment) are not flagged.
        issues.clear();
        check_schema_version_mentions(
            "docs/reference/gphotos-rpc.md",
            3,
            "`POST .../social.frontend.photos.data.v1.PhotosFeService/PhotosSearchItems`",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues, Vec::<DocIssue>::new());

        // A version token far from any schema-context word (e.g. "(V2)" for a
        // tool version mentioned later in a long line) is not flagged.
        issues.clear();
        check_schema_version_mentions(
            "AGENTS.md",
            4,
            "`state.sqlite3` schema (current `SCHEMA_VERSION`) in `schema.rs` on agent harnesses that support it. OpenCode (V2) uses root `opencode.json`.",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues, Vec::<DocIssue>::new());

        // A version token next to "database" is flagged.
        issues.clear();
        check_schema_version_mentions(
            "docs/design/storage-and-run-safety.md",
            5,
            "refuse any non-v19 database on either handle",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues.len(), 1);

        // Canonical row: matching value passes, mismatched value fails.
        issues.clear();
        check_schema_version_mentions(
            "docs/design/storage-and-run-safety.md",
            4,
            "| `SCHEMA_VERSION` | `19` | Active schema version |",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues, Vec::<DocIssue>::new());
        check_schema_version_mentions(
            "docs/design/storage-and-run-safety.md",
            5,
            "| `SCHEMA_VERSION` | `18` | Active schema version |",
            Some(19),
            &mut issues,
        );
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn validates_links_anchors_ignored_targets_and_backticks() {
        let root = temp_dir("validate");
        fs::create_dir_all(root.join("docs/design")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-core/src")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/demo")).unwrap();
        fs::create_dir_all(root.join(".cargo")).unwrap();

        fs::write(root.join("crates/w2g-core/src/config.rs"), "// ok\n").unwrap();
        fs::write(root.join(".cargo/config.toml"), "# tracked cargo config\n").unwrap();
        fs::write(root.join("config.example.toml"), "# ok\n").unwrap();
        fs::write(root.join("config.toml"), "# secret\n").unwrap();
        fs::write(
            root.join("docs/design/guide.md"),
            "# Guide\n\n[Rules](#rules) · [Rules again](#rules-1)\n\n## Rules\n\n## Rules\n",
        )
        .unwrap();
        fs::write(
            root.join("AGENTS.md"),
            concat!(
                "# Agent\n",
                "- Valid link: [guide](docs/design/guide.md#rules-1)\n",
                "- Valid example: [cfg](config.example.toml)\n",
                "- Tracked nested config: [cargo](.cargo/config.toml)\n",
                "- External: [web](https://example.com/no-check)\n",
                "- Broken anchor: [bad](docs/design/guide.md#nope)\n",
                "- Ignored link: [secret](config.toml)\n",
                "- Missing file: [gone](docs/missing.md)\n",
                "- Valid backtick: `crates/w2g-core/src/config.rs:12-20`\n",
                "- Glob skipped: `crates/*/Cargo.toml`\n",
                "- Placeholder skipped: `crates/<crate>/src/<mod>.rs`\n",
                "- Brace skipped: `crates/w2g-core/src/{a,b}.rs`\n",
                "- Broken backtick: `crates/w2g-core/src/nope.rs`\n",
                "```md\n",
                "[in-fence](docs/also-missing.md) `crates/nope/ignored.rs`\n",
                "```\n",
            ),
        )
        .unwrap();

        let report = run(&root).unwrap();

        assert_eq!(report.files_checked, 2);
        let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(msgs.len(), 4, "unexpected issues: {msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("#nope")));
        assert!(
            msgs.iter()
                .any(|m| m.contains("git-ignored path `config.toml`"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("broken link `docs/missing.md`"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("missing backticked path `crates/w2g-core/src/nope.rs`"))
        );
    }

    #[test]
    fn vendored_gpui_kit_skills_are_not_scanned() {
        let root = temp_dir("vendored-skills");
        fs::create_dir_all(root.join(".agents/skills/gpui-kit/references")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/gpui-kit-design-guides")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/demo")).unwrap();

        fs::write(root.join("AGENTS.md"), "# Agent\n").unwrap();
        fs::write(
            root.join(".agents/skills/gpui-kit/SKILL.md"),
            "# Upstream\n\n[gone](../../../examples/missing.rs)\n",
        )
        .unwrap();
        fs::write(
            root.join(".agents/skills/gpui-kit-design-guides/SKILL.md"),
            "# Upstream\n\n[gone](./style)\n",
        )
        .unwrap();
        fs::write(
            root.join(".agents/skills/demo/SKILL.md"),
            "# Demo\n\n[gone](./missing.md)\n",
        )
        .unwrap();

        let report = run(&root).unwrap();

        assert_eq!(report.files_checked, 2);
        assert_eq!(
            report.issues.len(),
            1,
            "unexpected issues: {:?}",
            report.issues
        );
        assert!(
            report.issues[0].file.contains(".agents/skills/demo"),
            "non-vendored skill must still be scanned: {:?}",
            report.issues
        );
    }

    #[test]
    fn catches_drift_in_source_paths_crates_and_index() {
        let root = temp_dir("drift-guards");
        fs::create_dir_all(root.join("docs/design")).unwrap();
        fs::create_dir_all(root.join("docs/reference")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-core/src/rpc")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-missing/src")).unwrap();

        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("crates/w2g-core/Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join("crates/w2g-missing/Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join("crates/w2g-core/src/rpc/gate.rs"), "// ok\n").unwrap();

        fs::write(
            root.join("docs/design/architecture.md"),
            concat!(
                "# Architecture\n\n",
                "[Topology](#topology)\n\n",
                "## Topology\n\n",
                "| Crate | Manifest |\n",
                "| :--- | :--- |\n",
                "| [`w2g-core`](../../crates/w2g-core/Cargo.toml) | core |\n",
                "- Valid relative source path: `rpc/gate.rs`\n",
                "- Stale relative source path: `missing/file.rs`\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("docs/design/orphan-design.md"),
            "# Orphan design\n",
        )
        .unwrap();
        fs::write(root.join("docs/reference/orphan.md"), "# Orphan\n").unwrap();
        fs::write(
            root.join("docs/README.md"),
            "# Docs\n\n- [architecture](design/architecture.md#topology)\n",
        )
        .unwrap();

        let report = run(&root).unwrap();
        let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(msgs.len(), 4, "unexpected drift issues: {msgs:?}");
        assert!(
            msgs.iter()
                .any(|m| m.contains("unresolved source path `missing/file.rs`"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("workspace crate `w2g-missing` is missing"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("unindexed doc page `docs/reference/orphan.md`"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("unindexed doc page `docs/design/orphan-design.md`"))
        );
        assert!(
            msgs.iter().all(|m| !m.contains("not inside a table row")),
            "manifest inside a table row must not be flagged: {msgs:?}"
        );
    }

    #[test]
    fn decision_index_toc_and_table_row_guards() {
        let root = temp_dir("structure-guards");
        fs::create_dir_all(root.join("docs/design")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-core/src")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-missing/src")).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("crates/w2g-core/Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join("crates/w2g-missing/Cargo.toml"), "[package]\n").unwrap();
        fs::write(
            root.join("docs/design/page.md"),
            "# Page\n\n[Alpha](#alpha)\n\n## Alpha\n\n## Beta\n",
        )
        .unwrap();
        fs::write(
            root.join("docs/design/architecture.md"),
            concat!(
                "# Architecture\n\n",
                "[Topology](#topology)\n\n",
                "## Topology\n\n",
                "- Manifest: [`w2g-core`](../../crates/w2g-core/Cargo.toml) in prose.\n",
                "- Other: [`w2g-missing`](../../crates/w2g-missing/Cargo.toml) also prose.\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("docs/README.md"),
            "# Docs\n\n- [page](design/page.md#alpha)\n- [arch](design/architecture.md#topology)\n",
        )
        .unwrap();

        let report = run(&root).unwrap();
        let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(msgs.len(), 4, "unexpected structure issues: {msgs:?}");
        assert!(
            msgs.iter()
                .any(|m| m.contains("decision index") && m.contains("#beta")),
            "missing decision-index issue: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("page TOC is missing a link to `#beta`")),
            "missing TOC issue: {msgs:?}"
        );
        for crate_name in ["w2g-core", "w2g-missing"] {
            assert!(
                msgs.iter().any(|m| m.contains(&format!(
                    "`{crate_name}` manifest link in the crate table is not inside a table row"
                ))),
                "missing table-row issue for {crate_name}: {msgs:?}"
            );
        }
    }

    #[test]
    fn tuning_constants_and_retry_policies_match_code() {
        let root = temp_dir("tuning-guards");
        fs::create_dir_all(root.join("docs/design")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-core/src")).unwrap();
        fs::create_dir_all(root.join("crates/w2g-gphotos/src")).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("crates/w2g-core/Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join("crates/w2g-gphotos/Cargo.toml"), "[package]\n").unwrap();
        fs::write(
            root.join("crates/w2g-core/src/pacing.rs"),
            concat!(
                "pub const FOO_MAX: usize = 20_000;\n",
                "pub const SKIP_ME: u32 = 30;\n",
                "pub const RETRY_DEMO: RetryPolicy = RetryPolicy::new(3, 5.0, 2.0, 20.0, 0.1);\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("crates/w2g-core/src/other.rs"),
            "pub const SKIP_ME: u32 = 1 + 2;\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/w2g-gphotos/src/search.rs"),
            "pub const DEFAULT_MAX_PAGES: usize = 1;\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/w2g-gphotos/src/collections.rs"),
            "pub const DEFAULT_MAX_PAGES: usize = 200;\n",
        )
        .unwrap();
        fs::write(
            root.join("docs/design/page.md"),
            concat!(
                "# Page\n\n[Tuning](#tuning)\n\n## Tuning\n\n",
                "| Key | Default | Effect |\n",
                "| :--- | :--- | :--- |\n",
                "| `FOO_MAX` | `20000` | ok |\n",
                "| `FOO_MAX` | `42` | mismatch |\n",
                "| `search::DEFAULT_MAX_PAGES` | `1` | ok |\n",
                "| `DEFAULT_MAX_PAGES` | `999` | ambiguous, skipped |\n",
                "| `SKIP_ME` | `999` | non-literal duplicate, skipped |\n",
                "| `RETRY_DEMO` | 3 × 5 s, ×2, max 20 s, ±10% | ok |\n",
                "| `RETRY_DEMO` | 2 × 5 s, ×2, max 20 s | mismatch |\n",
            ),
        )
        .unwrap();

        let report = run(&root).unwrap();
        let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(msgs.len(), 2, "unexpected tuning issues: {msgs:?}");
        assert!(
            msgs.iter()
                .any(|m| m.contains("`FOO_MAX`")
                    && m.contains("disagrees with the `const` definition")),
            "missing const mismatch issue: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("`RETRY_DEMO`") && m.contains("`RetryPolicy` definition")),
            "missing retry mismatch issue: {msgs:?}"
        );
    }

    #[test]
    fn documented_flags_exist_in_host_cli() {
        let root = temp_dir("flag-guards");
        fs::create_dir_all(root.join("docs/design")).unwrap();
        fs::create_dir_all(root.join("crates/weibo2gphotos/src/cli")).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(root.join("crates/weibo2gphotos/Cargo.toml"), "[package]\n").unwrap();
        fs::write(
            root.join("crates/weibo2gphotos/src/cli/mod.rs"),
            "struct Cli { wall_pages: u32, json: bool }\n",
        )
        .unwrap();
        fs::write(
            root.join("docs/design/page.md"),
            concat!(
                "# Page\n\n[Run](#run)\n\n## Run\n\n",
                "```powershell\n",
                "cargo run --release -p weibo2gphotos -- sync --wall-pages 1\n",
                "cargo gate --checks-only\n",
                "cargo gate --tests-only\n",
                "cargo llvm-cov --summary-only --json --output-path target/test.json\n",
                "git diff --output=changes.diff HEAD\n",
                "cargo mutants --list --json\n",
                "weibo2gphotos sync --summary-only\n",
                "weibo2gphotos sync --tests-only\n",
                "weibo2gphotos sync --bogus-flag\n",
                "```\n",
            ),
        )
        .unwrap();

        let report = run(&root).unwrap();
        let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(msgs.len(), 3, "unexpected flag issues: {msgs:?}");
        assert!(
            msgs.iter()
                .any(|m| m.contains("unknown CLI flag `--tests-only`"))
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("unknown CLI flag `--summary-only`")),
            "coverage flags must remain invalid for the application: {msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("unknown CLI flag `--bogus-flag`")),
            "missing bogus-flag issue: {msgs:?}"
        );
    }

    #[test]
    fn link_targets_percent_decode_and_stay_in_root() {
        let root = temp_dir("percent-decode");
        let docs = root.join("docs");
        fs::create_dir_all(docs.join("sub")).unwrap();
        let source_abs = docs.join("sub/page.md");

        let resolve = |parent: &Path, raw: &str| {
            let mut pending = Vec::new();
            let mut issues: Vec<DocIssue> = Vec::new();
            process_link_target(
                &root,
                parent,
                &source_abs,
                "docs/sub/page.md",
                1,
                raw,
                &mut pending,
                &mut issues,
            );
            (pending, issues)
        };

        // Encoded space and '#', multi-byte UTF-8, invalid escape, invalid UTF-8.
        for (raw, expected) in [
            ("my%20file%23name.md", "docs/sub/my file#name.md"),
            ("%E2%82%AC.md", "docs/sub/€.md"),
            ("%zz.md", "docs/sub/%zz.md"),
            ("%FF.md", "docs/sub/\u{FFFD}.md"),
        ] {
            let (pending, issues) = resolve(&docs.join("sub"), raw);
            assert!(issues.is_empty(), "{raw}: {issues:?}");
            assert_eq!(pending.len(), 1, "{raw}");
            assert_eq!(pending[0].resolved_rel, expected, "{raw}");
        }

        for raw in [r"sub\page.md", "sub%5Cpage.md", r"sub/nested\page.md"] {
            let (pending, issues) = resolve(&docs, raw);
            assert!(pending.is_empty(), "{raw}");
            assert_eq!(issues.len(), 1, "{raw}");
            assert!(issues[0].message.contains("use `/`"), "{raw}");
        }

        // Encoded traversal that escapes the repository root is rejected.
        let (pending, issues) = resolve(&docs.join("sub"), "..%2F..%2F..%2Fsecret.md");
        assert!(pending.is_empty());
        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("escapes repository root"));

        // Windows drive-prefixed segments (leading or embedded) are rejected:
        // PathBuf::push would reinterpret them as a prefix and escape root.
        for raw in ["C%3Aevil.md", "sub%2FC%3A%5Cevil.md"] {
            let (pending, issues) = resolve(&docs.join("sub"), raw);
            assert!(pending.is_empty(), "{raw}: {issues:?}");
            assert_eq!(issues.len(), 1, "{raw}");
            assert!(
                issues[0].message.contains("escapes repository root"),
                "{raw}: {}",
                issues[0].message
            );
        }

        // Encoded control characters never reach path joining (they would
        // corrupt the line-delimited `git check-ignore --stdin` input).
        for raw in ["a%0Ab.md", "a%0Db.md"] {
            let (pending, issues) = resolve(&docs.join("sub"), raw);
            assert!(pending.is_empty(), "{raw}: {issues:?}");
            assert_eq!(issues.len(), 1, "{raw}");
            assert!(
                issues[0].message.contains("control characters"),
                "{raw}: {}",
                issues[0].message
            );
        }
    }
}
