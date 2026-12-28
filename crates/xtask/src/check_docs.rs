//! Markdown link, heading-anchor, git-ignored target and source-path validator.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use percent_encoding::percent_decode_str;

use crate::check_docs_guards::{check_source_paths, list_crate_dirs};
use crate::{CheckIssue, CheckReport};

const ROOT_DOC_FILES: &[&str] = &[
    "ACCESSIBILITY.md",
    "AGENTS.md",
    "CODE_OF_CONDUCT.md",
    "CONTRIBUTING.md",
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

#[derive(Debug)]
struct PendingLink {
    source_rel: String,
    line: usize,
    raw_target: String,
    resolved_rel: String,
    resolved_abs: PathBuf,
    anchor: Option<String>,
}

pub(crate) fn run(root: &Path) -> Result<CheckReport, String> {
    let files = collect_doc_files(root)?;
    let crate_dirs = list_crate_dirs(root);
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

    CheckReport::new(files.len(), issues)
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
    crate_dirs: &[String],
    abs_path: &Path,
    rel: &str,
    content: &str,
    pending_links: &mut Vec<PendingLink>,
    issues: &mut Vec<CheckIssue>,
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
    }
}

fn update_fence(line: &str, active_fence: &mut Option<(char, usize)>) -> bool {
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
    issues: &mut Vec<CheckIssue>,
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
            issues.push(CheckIssue {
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
    issues: &mut Vec<CheckIssue>,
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
    issues: &mut Vec<CheckIssue>,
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
        issues.push(CheckIssue {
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
        issues.push(CheckIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("link escapes repository root: `{target}`"),
        });
        return;
    }
    if decoded.contains('\\') {
        issues.push(CheckIssue {
            file: source_rel.to_owned(),
            line: line_no,
            message: format!("use `/` in local link paths: `{target}`"),
        });
        return;
    }
    let joined = parent_dir.join(&*decoded);
    let Some(normalized) = normalize_within_root(root, &joined) else {
        issues.push(CheckIssue {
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
    issues: &mut Vec<CheckIssue>,
) {
    if ignored.contains(&link.resolved_rel) {
        issues.push(CheckIssue {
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
        issues.push(CheckIssue {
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
        issues.push(CheckIssue {
            file: link.source_rel.clone(),
            line: link.line,
            message: format!("missing heading anchor `#{anchor}` in `{target_rel}`"),
        });
    }
}

fn extract_heading_slugs(markdown: &str) -> HashSet<String> {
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
    Some(strip_inline_markdown(text))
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

fn github_heading_slug(heading: &str) -> String {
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
mod tests;
