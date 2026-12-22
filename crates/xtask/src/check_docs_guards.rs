//! Semantic drift guards for `cargo check-docs`: unlinked source paths,
//! workspace crate table sync, `docs/README.md` page-index completeness,
//! decision-index and page-TOC completeness.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::check_docs::{
    BACKTICK_PREFIXES, DocIssue, PendingLink, display_rel, github_heading_slug,
    is_placeholder_or_glob, parse_atx_heading_with_level, strip_path_suffixes, update_fence,
};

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
    issues: &mut Vec<DocIssue>,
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
            issues.push(DocIssue {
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

pub(crate) fn current_schema_version(root: &Path) -> Option<i32> {
    let content = fs::read_to_string(root.join("crates/w2g-core/src/constants.rs")).ok()?;
    let rest = content.get(content.find("SCHEMA_VERSION")?..)?;
    let after_eq = rest.get(rest.find('=')? + 1..)?;
    let digits: String = after_eq
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn schema_version_tokens(line: &str) -> Vec<i32> {
    let lowered = line.to_ascii_lowercase();
    let tokens: Vec<&str> = lowered
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let mut versions = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        let Some(digits) = token.strip_prefix('v') else {
            continue;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // Only flag a version token standing next to a schema-context word,
        // so unrelated tokens like "(V2)" elsewhere in a long line pass.
        let near_context = tokens.iter().enumerate().any(|(other_idx, other)| {
            other_idx.abs_diff(idx) <= 3
                && matches!(*other, "schema" | "sqlite" | "sqlite3" | "database" | "ddl")
        });
        if near_context && let Ok(version) = digits.parse() {
            versions.push(version);
        }
    }
    versions
}

pub(crate) fn check_schema_version_mentions(
    rel: &str,
    line_no: usize,
    line: &str,
    schema_version: Option<i32>,
    issues: &mut Vec<DocIssue>,
) {
    let is_canonical_row =
        rel == "docs/design/storage-and-run-safety.md" && line.contains("| `SCHEMA_VERSION` |");
    if is_canonical_row {
        if let Some(current) = schema_version
            && let Some(cell) = line.split('|').nth(2)
            && let Ok(found) = cell.trim().trim_matches('`').parse::<i32>()
            && found != current
        {
            issues.push(DocIssue {
                file: rel.to_owned(),
                line: line_no,
                message: format!(
                    "canonical SCHEMA_VERSION row says {found}, constants.rs says {current}"
                ),
            });
        }
        return;
    }
    if !schema_version_tokens(line).is_empty() {
        issues.push(DocIssue {
            file: rel.to_owned(),
            line: line_no,
            message: "schema version restated in prose; reference `SCHEMA_VERSION` instead \
                      (canonical value lives in constants.rs and the storage-and-run-safety.md table)"
                .to_owned(),
        });
    }
}

pub(crate) fn check_workspace_crates_in_architecture(
    root: &Path,
    crate_dirs: &[String],
    pending_links: &[PendingLink],
    issues: &mut Vec<DocIssue>,
) {
    if crate_dirs.is_empty()
        || !root.join("Cargo.toml").is_file()
        || !root.join("docs/design/architecture.md").is_file()
    {
        return;
    }
    let linked_manifests: HashSet<&str> = pending_links
        .iter()
        .filter(|link| link.source_rel == "docs/design/architecture.md")
        .map(|link| link.resolved_rel.as_str())
        .collect();

    for crate_name in crate_dirs {
        let expected = format!("crates/{crate_name}/Cargo.toml");
        if !linked_manifests.contains(expected.as_str()) {
            issues.push(DocIssue {
                file: "docs/design/architecture.md".to_owned(),
                line: 1,
                message: format!(
                    "workspace crate `{crate_name}` is missing from the crate ownership table (`{expected}`)"
                ),
            });
        }
    }
}

pub(crate) fn check_docs_readme_index(
    root: &Path,
    files: &[PathBuf],
    pending_links: &[PendingLink],
    issues: &mut Vec<DocIssue>,
) {
    if !root.join("docs/README.md").is_file() {
        return;
    }
    let mut indexed_files: HashSet<&str> = HashSet::new();

    for link in pending_links {
        if link.source_rel != "docs/README.md" {
            continue;
        }
        indexed_files.insert(link.resolved_rel.as_str());
    }

    for abs_path in files {
        let rel = display_rel(root, abs_path);
        if !rel.starts_with("docs/design/") && !rel.starts_with("docs/reference/") {
            continue;
        }
        if !indexed_files.contains(rel.as_str()) {
            issues.push(DocIssue {
                file: "docs/README.md".to_owned(),
                line: 1,
                message: format!("unindexed doc page `{rel}` (add a link in docs/README.md)"),
            });
        }
    }
}

/// Ordered `(line, slug)` pairs for level-2 headings, with GitHub-style
/// duplicate suffixes counted across headings of every level.
pub(crate) fn level2_heading_slugs(content: &str) -> Vec<(usize, String)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    let mut active_fence = None;
    for (idx, line) in content.lines().enumerate() {
        if update_fence(line, &mut active_fence) {
            continue;
        }
        let Some((level, text)) = parse_atx_heading_with_level(line) else {
            continue;
        };
        let base = github_heading_slug(&text);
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
        if level == 2 {
            out.push((idx + 1, slug));
        }
    }
    out
}

fn design_reference_files(root: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|abs| {
            let rel = display_rel(root, abs);
            rel.starts_with("docs/design/") || rel.starts_with("docs/reference/")
        })
        .cloned()
        .collect()
}

/// Every `##` heading of a design/reference page must be anchor-linked from
/// `docs/README.md` on the matching `(file, anchor)` pair.
pub(crate) fn check_decision_index(
    root: &Path,
    files: &[PathBuf],
    pending_links: &[PendingLink],
    issues: &mut Vec<DocIssue>,
) {
    if !root.join("docs/README.md").is_file() {
        return;
    }
    let linked: HashSet<(String, String)> = pending_links
        .iter()
        .filter(|link| link.source_rel == "docs/README.md")
        .filter_map(|link| {
            link.anchor
                .as_ref()
                .map(|anchor| (link.resolved_rel.clone(), anchor.to_lowercase()))
        })
        .collect();
    for abs_path in design_reference_files(root, files) {
        let rel = display_rel(root, &abs_path);
        let Ok(content) = fs::read_to_string(&abs_path) else {
            continue;
        };
        for (_, slug) in level2_heading_slugs(&content) {
            if !linked.contains(&(rel.clone(), slug.clone())) {
                issues.push(DocIssue {
                    file: "docs/README.md".to_owned(),
                    line: 1,
                    message: format!(
                        "decision index in `docs/README.md` is missing an anchor link to `#{slug}` in `{rel}`"
                    ),
                });
            }
        }
    }
}

/// The anchor links before a page's first `##` heading (its top TOC) must
/// include every `##` slug of that page; extra `###` links are allowed.
pub(crate) fn check_page_tocs(
    root: &Path,
    files: &[PathBuf],
    pending_links: &[PendingLink],
    issues: &mut Vec<DocIssue>,
) {
    for abs_path in design_reference_files(root, files) {
        let rel = display_rel(root, &abs_path);
        let Ok(content) = fs::read_to_string(&abs_path) else {
            continue;
        };
        let headings = level2_heading_slugs(&content);
        let Some(&(first_line, _)) = headings.first() else {
            continue;
        };
        let toc_anchors: HashSet<String> = pending_links
            .iter()
            .filter(|link| {
                link.source_rel == rel && link.resolved_rel == rel && link.line < first_line
            })
            .filter_map(|link| link.anchor.as_ref().map(|anchor| anchor.to_lowercase()))
            .collect();
        for (line_no, slug) in &headings {
            if !toc_anchors.contains(slug) {
                issues.push(DocIssue {
                    file: rel.clone(),
                    line: *line_no,
                    message: format!(
                        "page TOC is missing a link to `#{slug}` (add it before the first `##` heading)"
                    ),
                });
            }
        }
    }
}

/// Each workspace crate manifest linked from `architecture.md` must appear
/// inside a table row. Layer numbers and dependency columns are not verified
/// (deriving layers from manifests is disproportionate).
pub(crate) fn check_architecture_table_rows(
    root: &Path,
    crate_dirs: &[String],
    pending_links: &[PendingLink],
    issues: &mut Vec<DocIssue>,
) {
    let path = root.join("docs/design/architecture.md");
    let Ok(content) = fs::read_to_string(&path) else {
        return;
    };
    let lines: Vec<&str> = content.lines().collect();
    let mut satisfied: HashSet<String> = HashSet::new();
    let mut linked_anywhere: HashSet<String> = HashSet::new();
    for link in pending_links
        .iter()
        .filter(|link| link.source_rel == "docs/design/architecture.md")
    {
        for crate_name in crate_dirs {
            if link.resolved_rel != format!("crates/{crate_name}/Cargo.toml") {
                continue;
            }
            linked_anywhere.insert(crate_name.clone());
            let text = lines
                .get(link.line.saturating_sub(1))
                .copied()
                .unwrap_or("");
            if text.trim_start().starts_with('|') {
                satisfied.insert(crate_name.clone());
            }
        }
    }
    for crate_name in crate_dirs {
        if linked_anywhere.contains(crate_name) && !satisfied.contains(crate_name) {
            issues.push(DocIssue {
                file: "docs/design/architecture.md".to_owned(),
                line: 1,
                message: format!(
                    "workspace crate `{crate_name}` manifest link in the crate table is not inside a table row"
                ),
            });
        }
    }
}

/// A literal constant value parsed from source or from a doc tuning cell.
/// String literals are stored with surrounding quotes stripped on both sides.
#[derive(Clone, Debug, PartialEq)]
enum ConstLiteral {
    Number(f64),
    Text(String),
    Bool(bool),
}

#[derive(Clone, Debug)]
struct ConstDef {
    name: String,
    components: Vec<String>,
    literal: Option<ConstLiteral>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RetrySpec {
    attempts: usize,
    base_secs: f64,
    multiplier: f64,
    max_secs: f64,
    jitter: f64,
}

#[derive(Clone, Debug)]
struct RetryDef {
    name: String,
    rel_path: String,
    spec: RetrySpec,
}

/// Residuals by design: non-literal right-hand sides (for example
/// `Duration::from_secs(300)` or `7 * 3600`), ambiguous duplicate names with
/// no module prefix, and doc rows whose value cell is not one whole
/// backticked literal token (for example `` `31536000` (`365` d) ``) are
/// skipped, never flagged. The raw-text const scan also sees `const` text
/// inside comments and string literals (for example xtask test fixtures);
/// phantom definitions only widen ambiguity, so they skip rows.
pub(crate) fn check_tuning_constants(
    root: &Path,
    crate_dirs: &[String],
    files: &[PathBuf],
    issues: &mut Vec<DocIssue>,
) {
    let (defs, retries) = collect_const_tables(root, crate_dirs);
    for abs_path in design_reference_files(root, files) {
        let rel = display_rel(root, &abs_path);
        let Ok(content) = fs::read_to_string(&abs_path) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            check_tuning_row(&rel, idx + 1, line, &defs, &retries, issues);
        }
    }
}

fn check_tuning_row(
    rel: &str,
    line_no: usize,
    line: &str,
    defs: &[ConstDef],
    retries: &[RetryDef],
    issues: &mut Vec<DocIssue>,
) {
    let Some((key_cell, value_cell)) = split_table_row(line) else {
        return;
    };
    let Some(key_token) = whole_backtick_token(&key_cell) else {
        return;
    };
    let (prefix, name) = split_const_key(&key_token);
    if !is_const_name(&name) || name == "SCHEMA_VERSION" {
        return;
    }
    if name.starts_with("RETRY_") {
        check_retry_row(rel, line_no, &name, &value_cell, retries, issues);
        return;
    }
    let Some(doc_token) = whole_backtick_token(&value_cell) else {
        return;
    };
    let Some(doc_literal) = parse_literal_token(&doc_token) else {
        return;
    };
    let Some(code_literal) = resolve_literal(defs, prefix.as_deref(), &name) else {
        return;
    };
    if !literals_match(&doc_literal, code_literal) {
        issues.push(DocIssue {
            file: rel.to_owned(),
            line: line_no,
            message: format!(
                "tuning table `{key_token}` in `{rel}` disagrees with the `const` definition of `{name}`"
            ),
        });
    }
}

fn check_retry_row(
    rel: &str,
    line_no: usize,
    name: &str,
    value_cell: &str,
    retries: &[RetryDef],
    issues: &mut Vec<DocIssue>,
) {
    let Some(doc_spec) = parse_retry_doc(value_cell) else {
        return;
    };
    let matching: Vec<&RetryDef> = retries.iter().filter(|def| def.name == name).collect();
    let Some(first) = matching.first() else {
        return;
    };
    if !matching
        .iter()
        .all(|def| retry_specs_match(&first.spec, &def.spec))
    {
        return;
    }
    if !retry_specs_match(&doc_spec, &first.spec) {
        issues.push(DocIssue {
            file: rel.to_owned(),
            line: line_no,
            message: format!(
                "tuning table `{name}` in `{rel}` disagrees with the `RetryPolicy` definition in `{}`",
                first.rel_path
            ),
        });
    }
}

fn collect_const_tables(root: &Path, crate_dirs: &[String]) -> (Vec<ConstDef>, Vec<RetryDef>) {
    let mut defs = Vec::new();
    let mut retries = Vec::new();
    let mut sources = Vec::new();
    for crate_name in crate_dirs {
        collect_rs_files(
            &root.join("crates").join(crate_name).join("src"),
            &mut sources,
        );
    }
    for abs_path in sources {
        let rel = display_rel(root, &abs_path);
        let components: Vec<String> = rel
            .split('/')
            .map(|part| part.strip_suffix(".rs").unwrap_or(part).to_owned())
            .collect();
        let Ok(text) = fs::read_to_string(&abs_path) else {
            continue;
        };
        parse_consts_in(&text, &components, &rel, &mut defs, &mut retries);
    }
    (defs, retries)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
        {
            out.push(path);
        }
    }
}

fn parse_consts_in(
    text: &str,
    components: &[String],
    rel_path: &str,
    defs: &mut Vec<ConstDef>,
    retries: &mut Vec<RetryDef>,
) {
    let mut search_from = 0_usize;
    while let Some(found) = text.get(search_from..).and_then(|rest| rest.find("const ")) {
        let after_kw = search_from + found + "const ".len();
        let rest = text.get(after_kw..).unwrap_or("");
        let name_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        let name = rest.get(..name_len).unwrap_or("");
        if name.is_empty() || !name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            search_from = after_kw;
            continue;
        }
        let Some(eq_rel) = rest.get(name_len..).and_then(|tail| tail.find('=')) else {
            search_from = after_kw + name_len;
            continue;
        };
        let rhs_start = after_kw + name_len + eq_rel + 1;
        let Some(semi_rel) = text.get(rhs_start..).and_then(|tail| tail.find(';')) else {
            search_from = rhs_start;
            continue;
        };
        let rhs = text
            .get(rhs_start..rhs_start + semi_rel)
            .unwrap_or("")
            .trim();
        if let Some(spec) = parse_retry_new(rhs) {
            retries.push(RetryDef {
                name: name.to_owned(),
                rel_path: rel_path.to_owned(),
                spec,
            });
        }
        defs.push(ConstDef {
            name: name.to_owned(),
            components: components.to_vec(),
            literal: parse_literal_token(rhs),
        });
        search_from = rhs_start + semi_rel + 1;
    }
}

/// Parse one literal token: quoted string (quotes stripped), bool, or number
/// (underscores ignored). Anything else returns `None`.
fn parse_literal_token(token: &str) -> Option<ConstLiteral> {
    let token = token.trim();
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        let inner = token.get(1..token.len() - 1)?;
        if inner.contains('\\') || inner.contains('"') {
            return None;
        }
        return Some(ConstLiteral::Text(inner.to_owned()));
    }
    match token {
        "true" => Some(ConstLiteral::Bool(true)),
        "false" => Some(ConstLiteral::Bool(false)),
        _ => {
            if token.is_empty()
                || !token
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'_' || b == b'.')
            {
                return None;
            }
            token
                .replace('_', "")
                .parse::<f64>()
                .ok()
                .map(ConstLiteral::Number)
        }
    }
}

fn parse_retry_new(rhs: &str) -> Option<RetrySpec> {
    let inner = rhs.strip_prefix("RetryPolicy::new(")?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').collect();
    if parts.len() != 5 {
        return None;
    }
    let mut nums = [0_f64; 5];
    for (slot, part) in nums.iter_mut().zip(parts.iter()) {
        *slot = part.trim().replace('_', "").parse::<f64>().ok()?;
    }
    if nums[0].fract() != 0.0 || nums[0] < 1.0 {
        return None;
    }
    Some(RetrySpec {
        attempts: nums[0] as usize,
        base_secs: nums[1],
        multiplier: nums[2],
        max_secs: nums[3],
        jitter: nums[4],
    })
}

/// Doc retry cells look like `3 × 5 s, ×2, max 20 s, ±10%` (jitter optional).
fn parse_retry_doc(cell: &str) -> Option<RetrySpec> {
    if !cell.contains('×') {
        return None;
    }
    let nums = extract_numbers(cell);
    let jitter = match nums.len() {
        4 => 0.0,
        5 => nums[4] / 100.0,
        _ => return None,
    };
    if nums[0].fract() != 0.0 || nums[0] < 1.0 {
        return None;
    }
    Some(RetrySpec {
        attempts: nums[0] as usize,
        base_secs: nums[1],
        multiplier: nums[2],
        max_secs: nums[3],
        jitter,
    })
}

fn extract_numbers(text: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let flush = |current: &mut Option<String>, out: &mut Vec<f64>| {
        if let Some(token) = current.take()
            && let Ok(value) = token.parse::<f64>()
        {
            out.push(value);
        }
    };
    for ch in text.chars() {
        if ch.is_ascii_digit() || (ch == '.' && current.is_some()) {
            current.get_or_insert_with(String::new).push(ch);
        } else {
            flush(&mut current, &mut out);
        }
    }
    flush(&mut current, &mut out);
    out
}

fn resolve_literal<'a>(
    defs: &'a [ConstDef],
    prefix: Option<&str>,
    name: &str,
) -> Option<&'a ConstLiteral> {
    let mut candidates: Vec<&ConstDef> = defs.iter().filter(|def| def.name == name).collect();
    if let Some(prefix) = prefix {
        candidates.retain(|def| def.components.iter().any(|part| part == prefix));
    }
    let first = candidates.first()?;
    let literal = first.literal.as_ref()?;
    candidates
        .iter()
        .all(|def| def.literal.as_ref() == Some(literal))
        .then_some(literal)
}

fn literals_match(doc: &ConstLiteral, code: &ConstLiteral) -> bool {
    match (doc, code) {
        (ConstLiteral::Number(a), ConstLiteral::Number(b)) => floats_close(*a, *b),
        (ConstLiteral::Text(a), ConstLiteral::Text(b)) => a == b,
        (ConstLiteral::Bool(a), ConstLiteral::Bool(b)) => a == b,
        _ => true,
    }
}

fn retry_specs_match(a: &RetrySpec, b: &RetrySpec) -> bool {
    a.attempts == b.attempts
        && floats_close(a.base_secs, b.base_secs)
        && floats_close(a.multiplier, b.multiplier)
        && floats_close(a.max_secs, b.max_secs)
        && floats_close(a.jitter, b.jitter)
}

fn floats_close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn split_table_row(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('|') {
        return None;
    }
    let cells: Vec<&str> = trimmed.split('|').collect();
    let key = cells.get(1)?.trim().to_owned();
    let value = cells.get(2)?.trim().to_owned();
    Some((key, value))
}

fn whole_backtick_token(cell: &str) -> Option<String> {
    let inner = cell.trim().strip_prefix('`')?.strip_suffix('`')?;
    if inner.is_empty() || inner.contains(char::is_whitespace) || inner.contains('`') {
        return None;
    }
    Some(inner.to_owned())
}

fn split_const_key(key: &str) -> (Option<String>, String) {
    match key.rsplit_once("::") {
        Some((prefix, name)) => (
            Some(prefix.rsplit("::").next().unwrap_or(prefix).to_owned()),
            name.to_owned(),
        ),
        None => (None, key.to_owned()),
    }
}

/// Cargo and cargo-deny flags accepted in prose and code examples.
const FLAG_ALLOWLIST: &[&str] = &[
    "all",
    "all-targets",
    "check",
    "doc",
    "fast",
    "help",
    "hide-inclusion-graph",
    "lib",
    "locked",
    "no-default-features",
    "no-deps",
    "offline",
    "release",
    "test",
    "version",
    "workspace",
];

/// Check flags against host identifiers, common Cargo options and command-specific exceptions.
pub(crate) fn check_doc_flags(root: &Path, files: &[PathBuf], issues: &mut Vec<DocIssue>) {
    let tokens = host_identifier_tokens(root);
    for abs_path in files {
        let rel = display_rel(root, abs_path);
        let Ok(content) = fs::read_to_string(abs_path) else {
            continue;
        };
        for (idx, line) in content.lines().enumerate() {
            for flag in extract_flags(line) {
                let converted = flag.replace('-', "_");
                // A source word like "recycle bin" does not make this a CLI option.
                let app_or_common_flag = flag != "bin"
                    && (tokens.contains(&converted) || FLAG_ALLOWLIST.contains(&flag.as_str()));
                if app_or_common_flag || is_developer_command_flag(line, &flag) {
                    continue;
                }
                issues.push(DocIssue {
                    file: rel.clone(),
                    line: idx + 1,
                    message: format!(
                        "unknown CLI flag `--{flag}` in `{rel}` (expected a weibo2gphotos field or documented tool option)"
                    ),
                });
            }
        }
    }
}

fn is_developer_command_flag(line: &str, flag: &str) -> bool {
    let command = line.trim_start();
    match flag {
        "bin" => command.strip_prefix("cargo build ").is_some_and(|args| {
            !args.contains([';', '&', '|']) && !args.split_ascii_whitespace().any(|arg| arg == "--")
        }),
        "output" => command.starts_with("git diff "),
        "checks-only" | "tests-only" => command.starts_with("cargo gate "),
        "list" => command.starts_with("cargo mutants "),
        "summary-only" | "output-path" => command.starts_with("cargo llvm-cov "),
        _ => false,
    }
}

fn host_identifier_tokens(root: &Path) -> HashSet<String> {
    let mut sources = Vec::new();
    collect_rs_files(
        &root.join("crates").join("weibo2gphotos").join("src"),
        &mut sources,
    );
    let mut tokens = HashSet::new();
    for abs_path in sources {
        let Ok(text) = fs::read_to_string(&abs_path) else {
            continue;
        };
        let mut current: Option<String> = None;
        for ch in text.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                current.get_or_insert_with(String::new).push(ch);
            } else if let Some(token) = current.take() {
                tokens.insert(token);
            }
        }
        if let Some(token) = current.take() {
            tokens.insert(token);
        }
    }
    tokens
}

fn extract_flags(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut idx = 0_usize;
    while idx + 1 < bytes.len() {
        if bytes[idx] != b'-' || bytes[idx + 1] != b'-' {
            idx += 1;
            continue;
        }
        let start = idx + 2;
        let mut end = start;
        while end < bytes.len()
            && (bytes[end].is_ascii_lowercase()
                || bytes[end].is_ascii_digit()
                || bytes[end] == b'-')
        {
            end += 1;
        }
        if end > start && bytes[start].is_ascii_lowercase() {
            let raw = line.get(start..end).unwrap_or("");
            let flag = raw.trim_end_matches('-');
            if !flag.is_empty() && !out.iter().any(|seen| seen == flag) {
                out.push(flag.to_owned());
            }
        }
        idx = end.max(idx + 1);
    }
    out
}

fn is_const_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::check_doc_flags;
    use crate::test_support::temp_dir;

    #[test]
    fn bin_is_only_a_cargo_build_flag() {
        let root = temp_dir("cargo-bin-flag");
        let readme = root.join("README.md");
        std::fs::write(
            &readme,
            concat!(
                "cargo build --release --locked -p weibo2gphotos --bin weibo2gphotos\n",
                "weibo2gphotos sync --bin weibo2gphotos\n",
                "cargo run --locked -p weibo2gphotos -- sync --bin weibo2gphotos\n",
                "cargo build --locked -- --bin weibo2gphotos\n",
                "cargo build --bin weibo2gphotos && weibo2gphotos sync --bin bad\n",
            ),
        )
        .unwrap();

        let mut issues = Vec::new();
        check_doc_flags(&root, std::slice::from_ref(&readme), &mut issues);
        assert_eq!(
            issues.iter().map(|issue| issue.line).collect::<Vec<_>>(),
            [2, 3, 4, 5],
            "{issues:?}"
        );
        assert!(issues.iter().all(|issue| issue.message.contains("`--bin`")));

        let source = root.join("crates/weibo2gphotos/src");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("lib.rs"), "// Recycle bin.\n").unwrap();
        let mut issues_with_source = Vec::new();
        check_doc_flags(&root, &[readme], &mut issues_with_source);
        assert_eq!(issues_with_source, issues);
    }
}
