//! Workspace lint-hygiene and anti-regression guardrails (tests only).
//!
//! Verifies invariants that Clippy alone cannot protect from silent removal:
//! - Every workspace crate inherits `[lints] workspace = true`.
//! - Every workspace crate declares `#![forbid(unsafe_code)]` in its crate
//!   roots (`src/lib.rs`, `src/main.rs`, `src/bin/*.rs`), except `w2g-platform`
//!   and the one guarded Windows native time query.
//! - Data/protocol crates (`w2g-core`, `w2g-db`, `w2g-gphotos`, `w2g-weibo`)
//!   enable lossy integer cast warnings (`cast_possible_truncation`,
//!   `cast_sign_loss`, `cast_possible_wrap`) via `#![warn(...)]` / `#![deny(...)]`
//!   / `#![forbid(...)]`.
//! - `#[ignore]` attributes only appear on explicitly allowlisted, separately run
//!   tests and always carry a non-empty reason string (`#[ignore = "..."]`).
//! - All crates use Rust 2024 self-named module files (`foo.rs` + `foo/`) with
//!   no `mod.rs` files and no `clippy::mod_module_files` suppressions.
//! - Each crate consolidates its Cargo integration tests into a single
//!   `tests/it/main.rs` binary (plus an optional `tests/ui/main.rs` binary for
//!   Studio UI crates).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// OS platform adapter crate owning all non-time FFI (Win32 lock, `EcoQoS`, session, window wrappers).
const UNSAFE_ALLOWED_CRATE: &str = "w2g-platform";
const NATIVE_TIME_SOURCE: &str = "crates/w2g-native-time/src/lib.rs";
const NATIVE_TIME_UNSAFE_CALL: &str =
    "unsafe { ::windows_sys::Win32::System::Time::GetDynamicTimeZoneInformation(&raw mut info) }";

/// Data/protocol crates that enforce lossy integer cast warnings.
const STRICT_CAST_CRATES: &[&str] = &["w2g-core", "w2g-db", "w2g-gphotos", "w2g-weibo"];

const REQUIRED_CAST_LINTS: &[&str] = &[
    "clippy::cast_possible_truncation",
    "clippy::cast_sign_loss",
    "clippy::cast_possible_wrap",
];

/// Exhaustive allowlist of `(repo-relative path, expected #[ignore] count)`.
const ALLOWED_IGNORED_TESTS: &[(&str, usize)] = &[
    ("crates/w2g-weibo/tests/it/feed.rs", 1),
    // The native keyboard fixture needs a separate, guarded OS input driver.
    // The Windows and X11 jobs each run this exact ignored libtest by name.
    ("crates/w2g-studio/tests/ui/keyboard_sync/native.rs", 1),
];

/// If a Rust string, raw string, or char/byte literal begins at `bytes[start]`,
/// return the index immediately past its closing delimiter.
fn skip_literal(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start).copied()? {
        b'\'' => {
            if bytes.get(start + 1) == Some(&b'\\') {
                let mut i = start + 2;
                if i < bytes.len() {
                    i += 1;
                }
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                bytes.get(i).filter(|&&b| b == b'\'').map(|_| i + 1)
            } else if bytes.get(start + 2) == Some(&b'\'') {
                Some(start + 3)
            } else {
                None
            }
        }
        b'"' => {
            let mut i = start + 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    return Some(i + 1);
                }
                i += 1;
            }
            Some(bytes.len())
        }
        b'r' => {
            if start > 0
                && bytes[start - 1] != b'b'
                && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
            {
                return None;
            }
            let mut j = start + 1;
            while bytes.get(j) == Some(&b'#') {
                j += 1;
            }
            if bytes.get(j) != Some(&b'"') {
                return None;
            }
            let hashes = j - (start + 1);
            let mut i = j + 1;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    let closing = bytes
                        .get(i + 1..)
                        .map_or(0, |tail| tail.iter().take_while(|&&b| b == b'#').count());
                    if closing >= hashes {
                        return Some(i + 1 + hashes);
                    }
                }
                i += 1;
            }
            Some(bytes.len())
        }
        _ => None,
    }
}

/// Strip a `//` line comment while respecting quoted, raw, and char literals.
fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        if let Some(next) = skip_literal(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return line.get(..i).unwrap_or(line);
        }
        i += 1;
    }
    line
}

fn check_manifest_inherits_workspace_lints(rel: &str, content: &str) -> Option<String> {
    let mut in_lints = false;
    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_lints = line == "[lints]";
            continue;
        }
        if in_lints
            && let Some((key, val)) = line.split_once('=')
            && key.trim() == "workspace"
            && val.trim() == "true"
        {
            return None;
        }
    }
    Some(format!("{rel} must declare `[lints] workspace = true`"))
}

fn check_forbid_unsafe_in_root(rel: &str, content: &str) -> Option<String> {
    let has_forbid = content
        .lines()
        .any(|raw| strip_line_comment(raw).trim() == "#![forbid(unsafe_code)]");
    if has_forbid {
        None
    } else {
        Some(format!(
            "{rel} must declare `#![forbid(unsafe_code)]` (only `{UNSAFE_ALLOWED_CRATE}` and the guarded native time query allow unsafe)"
        ))
    }
}

/// The small native leaf is not a second general platform host. Only the
/// exact Windows-only, read-only query may contain an unsafe token; adding
/// another source file, external Rust inclusion or any other unsafe operation
/// fails this guard.
fn check_native_time_boundary(files: &[(String, String)]) -> Vec<String> {
    let native: Vec<_> = files
        .iter()
        .filter(|(path, _)| path.starts_with("crates/w2g-native-time/"))
        .collect();
    let [(path, source)] = native.as_slice() else {
        return vec!["w2g-native-time must contain exactly one Rust source file".to_owned()];
    };
    let lines: Vec<_> = source
        .lines()
        .map(strip_line_comment)
        .map(str::trim)
        .collect();
    let mut tokens = lines
        .iter()
        .flat_map(|line| line.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_'));
    let unsafe_tokens = tokens.clone().filter(|&token| token == "unsafe").count();
    // Conservatively reject the include token, including imports/aliases,
    // because the .rs collector cannot inspect arbitrary included Rust files.
    let includes_rust = tokens.any(|token| token == "include");
    let canonical = lines.join(" ");
    if path != NATIVE_TIME_SOURCE
        || !lines.contains(&"#![cfg(windows)]")
        || !lines.contains(&"#![deny(unsafe_op_in_unsafe_fn)]")
        || unsafe_tokens != 1
        || includes_rust
        || !canonical.contains(NATIVE_TIME_UNSAFE_CALL)
    {
        vec!["w2g-native-time may only contain the guarded Windows system-zone query".to_owned()]
    } else {
        Vec::new()
    }
}

/// Collect inner `#![warn(...)]` / `#![deny(...)]` / `#![forbid(...)]` attribute bodies.
fn extract_enforcing_inner_lint_bodies(content: &str) -> String {
    let code: String = content
        .lines()
        .map(strip_line_comment)
        .collect::<Vec<_>>()
        .join("\n");
    let mut bodies = String::new();
    let mut cursor = 0_usize;
    while let Some(rel_start) = code.get(cursor..).and_then(|s| s.find("#![")) {
        let attr_start = cursor + rel_start + 3;
        let Some(rest) = code.get(attr_start..) else {
            break;
        };
        let Some(rel_end) = rest.find(']') else {
            break;
        };
        let inner = rest.get(..rel_end).unwrap_or("").trim();
        for level in ["warn", "deny", "forbid"] {
            if let Some(after_level) = inner.strip_prefix(level)
                && let Some(body) = after_level
                    .trim_start()
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
            {
                bodies.push_str(body);
                bodies.push('\n');
            }
        }
        cursor = attr_start + rel_end + 1;
    }
    bodies
}

fn check_cast_lints_in_root(rel: &str, content: &str) -> Vec<String> {
    let bodies = extract_enforcing_inner_lint_bodies(content);
    let enabled: Vec<&str> = bodies
        .split([',', '\n'])
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .collect();
    let mut issues = Vec::new();
    for lint in REQUIRED_CAST_LINTS {
        if !enabled.contains(lint) {
            issues.push(format!("{rel} must enable `#![warn({lint})]`"));
        }
    }
    issues
}

fn has_non_empty_string_reason(value: &str) -> bool {
    let trimmed = value.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return !inner.trim().is_empty();
    }
    if let Some(after_r) = trimmed.strip_prefix('r') {
        let hashes = after_r.bytes().take_while(|&b| b == b'#').count();
        let after_hashes = after_r.get(hashes..).unwrap_or("");
        if let Some(rest) = after_hashes.strip_prefix('"') {
            let suffix = format!("\"{}", "#".repeat(hashes));
            if let Some(inner) = rest.strip_suffix(&suffix) {
                return !inner.trim().is_empty();
            }
        }
    }
    false
}

/// Find outer `#[...]` attribute inner slices on `line`, ignoring `//` comments and literals.
fn outer_attr_inners(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0_usize;
    let mut attr_start: Option<usize> = None;

    while i < bytes.len() {
        if let Some(next) = skip_literal(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if let Some(start) = attr_start {
            if bytes[i] == b']' {
                if let Some(inner) = line.get(start..i) {
                    out.push(inner.trim());
                }
                attr_start = None;
            }
        } else if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'[') {
            attr_start = Some(i + 2);
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// Inspect a single Rust source file for `#[ignore...]` attributes (including same-line attributes).
/// Returns `(total_ignore_attrs, unreasoned_line_numbers)`.
fn scan_ignore_attributes(content: &str) -> (usize, Vec<usize>) {
    let mut count = 0_usize;
    let mut missing_reason = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        for inner in outer_attr_inners(raw_line) {
            if let Some(after_ignore) = inner.strip_prefix("ignore")
                && (after_ignore.is_empty() || after_ignore.starts_with(['=', ' ', '\t']))
            {
                count += 1;
                let has_reason = after_ignore
                    .trim_start()
                    .strip_prefix('=')
                    .is_some_and(has_non_empty_string_reason);
                if !has_reason {
                    missing_reason.push(idx + 1);
                }
            }
        }
    }
    (count, missing_reason)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn check_ignore_allowlist(files: &[(String, String)], allowlist: &[(&str, usize)]) -> Vec<String> {
    let expected: BTreeMap<&str, usize> = allowlist.iter().copied().collect();
    let mut observed: BTreeMap<&str, usize> = BTreeMap::new();
    let mut issues = Vec::new();

    for (rel, content) in files {
        let (count, missing_reason) = scan_ignore_attributes(content);
        for line in missing_reason {
            issues.push(format!(
                "{rel}:{line} uses `#[ignore]` without a non-empty `= \"reason\"`"
            ));
        }
        if count > 0 {
            observed.insert(rel.as_str(), count);
            match expected.get(rel.as_str()) {
                None => issues.push(format!(
                    "{rel} contains {count} unallowlisted `#[ignore]` test(s); fix the test or add it to ALLOWED_IGNORED_TESTS"
                )),
                Some(&allowed) if count != allowed => issues.push(format!(
                    "{rel} has {count} `#[ignore]` test(s), expected {allowed} per ALLOWED_IGNORED_TESTS"
                )),
                Some(_) => {}
            }
        }
    }

    for (&path, &allowed) in &expected {
        if !observed.contains_key(path) {
            issues.push(format!(
                "stale ALLOWED_IGNORED_TESTS entry `{path}` (expected {allowed}, found 0)"
            ));
        }
    }
    issues
}

/// Reject any `mod.rs` file anywhere under `crates/*/src` or `crates/*/tests`.
fn check_no_mod_rs_files(files: &[(String, String)]) -> Vec<String> {
    let mut issues = Vec::new();
    for (rel, _) in files {
        if rel.ends_with("/mod.rs") {
            issues.push(format!(
                "{rel}: use Rust 2024 self-named module layout (`foo.rs` + `foo/`) instead of `mod.rs`"
            ));
        }
    }
    issues
}

/// Strip Rust comments and string/char literals from `source` while preserving
/// newlines and structure, replacing literal contents with spaces so attribute
/// scanning never matches text inside comments or strings.
fn mask_comments_and_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0_usize;
    let mut block_depth = 0_usize;

    while i < bytes.len() {
        if block_depth > 0 {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                block_depth += 1;
                out.push_str("  ");
                i += 2;
            } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                block_depth -= 1;
                out.push_str("  ");
                i += 2;
            } else if bytes[i] == b'\n' {
                out.push('\n');
                i += 1;
            } else {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            block_depth = 1;
            out.push_str("  ");
            i += 2;
            continue;
        }
        if let Some(next) = skip_literal(bytes, i) {
            for &b in &bytes[i..next] {
                out.push(if b == b'\n' { '\n' } else { ' ' });
            }
            i = next;
            continue;
        }
        let ch = source
            .get(i..)
            .and_then(|s| s.chars().next())
            .unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Split top-level comma-separated items inside a parenthesized attribute list.
fn split_top_level_args(body: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0_usize;
    for (idx, ch) in body.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if let Some(part) = body.get(start..idx) {
                    parts.push(part.trim());
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = body.get(start..).unwrap_or("").trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Return `true` when an attribute body suppresses `mod_module_files` via
/// `allow(...)` or `expect(...)`, directly or nested inside `cfg_attr(...)`.
fn attr_suppresses_mod_module_files(raw_attr: &str) -> bool {
    let trimmed = raw_attr.trim();
    let Some(open) = trimmed.find('(') else {
        return false;
    };
    if !trimmed.ends_with(')') {
        return false;
    }
    let head = trimmed.get(..open).unwrap_or("").trim();
    let inner = trimmed
        .get(open + 1..trimmed.len().saturating_sub(1))
        .unwrap_or("");
    match head {
        "allow" | "expect" => split_top_level_args(inner).into_iter().any(|arg| {
            let compact: String = arg.chars().filter(|c| !c.is_whitespace()).collect();
            compact == "mod_module_files" || compact == "clippy::mod_module_files"
        }),
        "cfg_attr" => split_top_level_args(inner)
            .into_iter()
            .skip(1)
            .any(attr_suppresses_mod_module_files),
        _ => false,
    }
}

/// Reject any `allow` or `expect` attribute suppressing `clippy::mod_module_files`.
fn check_no_mod_module_files_suppression(files: &[(String, String)]) -> Vec<String> {
    let mut issues = Vec::new();
    for (rel, content) in files {
        let masked = mask_comments_and_literals(content);
        let bytes = masked.as_bytes();
        let mut i = 0_usize;
        let mut line = 1_usize;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                line += 1;
                i += 1;
                continue;
            }
            let attr_open = if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'[') {
                Some((i + 2, line))
            } else if bytes[i] == b'#'
                && bytes.get(i + 1) == Some(&b'!')
                && bytes.get(i + 2) == Some(&b'[')
            {
                Some((i + 3, line))
            } else {
                None
            };
            let Some((start, start_line)) = attr_open else {
                i += 1;
                continue;
            };
            let mut j = start;
            let mut depth = 1_usize;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'\n' => line += 1,
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth == 0
                && let Some(body) = masked.get(start..j - 1)
                && attr_suppresses_mod_module_files(body)
            {
                issues.push(format!(
                    "{rel}:{start_line}: `clippy::mod_module_files` cannot be suppressed"
                ));
            }
            i = j;
        }
    }
    issues
}

/// Verify root `Cargo.toml` enforces `mod_module_files` in `[workspace.lints.clippy]`.
fn check_root_manifest_enforces_mod_module_files(content: &str) -> Option<String> {
    let mut in_clippy = false;
    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_clippy = line == "[workspace.lints.clippy]";
            continue;
        }
        if in_clippy
            && let Some((key, val)) = line.split_once('=')
            && key.trim() == "mod_module_files"
        {
            let v = val.trim();
            let enforced = matches!(v, "\"warn\"" | "\"deny\"" | "\"forbid\"")
                || (v.starts_with('{')
                    && (v.contains("\"warn\"")
                        || v.contains("\"deny\"")
                        || v.contains("\"forbid\"")));
            if enforced {
                return None;
            }
        }
    }
    Some(
        "Cargo.toml must enforce `mod_module_files` (`warn`/`deny`/`forbid`) in `[workspace.lints.clippy]`"
            .to_owned(),
    )
}

fn is_studio_crate(crate_name: &str) -> bool {
    crate_name == "w2g-studio" || crate_name.starts_with("w2g-studio-")
}

fn is_test_array_header(line: &str) -> bool {
    line.strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .is_some_and(|inner| inner.trim() == "test")
}

fn is_gpui_ui_test_feature_list(val: &str) -> bool {
    val.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|inner| {
            let items: Vec<&str> = inner
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .collect();
            items == ["\"gpui-ui-test\""]
        })
}

fn parse_explicit_test_blocks(content: &str) -> Result<Vec<Vec<(&str, &str)>>, ()> {
    let mut blocks: Vec<Vec<(&str, &str)>> = Vec::new();
    let mut in_table = false;
    let mut in_test = false;
    for raw in content.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if is_test_array_header(line) {
            blocks.push(Vec::new());
            in_table = true;
            in_test = true;
            continue;
        }
        if line.starts_with('[') {
            in_table = true;
            in_test = false;
            continue;
        }
        if !in_table
            && line
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == "test")
        {
            return Err(());
        }
        if in_test
            && let Some((key, val)) = line.split_once('=')
            && let Some(current) = blocks.last_mut()
        {
            current.push((key.trim(), val.trim()));
        }
    }
    Ok(blocks)
}

fn is_valid_studio_ui_test_block(entries: &[(&str, &str)]) -> bool {
    entries.len() == 3
        && entries.iter().any(|&(k, v)| k == "name" && v == "\"ui\"")
        && entries
            .iter()
            .any(|&(k, v)| k == "path" && v == "\"tests/ui/main.rs\"")
        && entries
            .iter()
            .any(|&(k, v)| k == "required-features" && is_gpui_ui_test_feature_list(v))
}

fn manifest_declares_studio_ui_test(content: &str) -> bool {
    parse_explicit_test_blocks(content)
        .is_ok_and(|blocks| blocks.len() == 1 && is_valid_studio_ui_test_block(&blocks[0]))
}

/// Reject explicit `[[test]]` declarations in crate manifests so integration
/// tests stay consolidated in `tests/it/main.rs`, permitting only the feature-gated
/// `tests/ui/main.rs` target (`required-features = ["gpui-ui-test"]`) in `w2g-studio*` crates.
fn check_no_explicit_test_targets(
    crate_name: &str,
    manifest_rel: &str,
    content: &str,
) -> Option<String> {
    let err = || {
        format!(
            "{manifest_rel} must not declare extra `[[test]]` targets; consolidate integration tests into `tests/it/main.rs` (only `w2g-studio*` may declare `name = \"ui\"`, `path = \"tests/ui/main.rs\"`, `required-features = [\"gpui-ui-test\"]`)"
        )
    };
    let Ok(blocks) = parse_explicit_test_blocks(content) else {
        return Some(err());
    };
    if blocks.is_empty() {
        return None;
    }
    if is_studio_crate(crate_name) && blocks.len() == 1 && is_valid_studio_ui_test_block(&blocks[0])
    {
        None
    } else {
        Some(err())
    }
}

/// Enforce at most one Cargo integration test binary (`tests/it/main.rs`) per
/// crate, plus an optional feature-gated `tests/ui/main.rs` binary exclusively
/// for `w2g-studio*` crates.
fn check_single_integration_test_binary(root: &Path, crate_dirs: &[String]) -> Vec<String> {
    let mut issues = Vec::new();
    for crate_name in crate_dirs {
        let crate_dir = root.join("crates").join(crate_name);
        let tests_dir = crate_dir.join("tests");
        if !tests_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&tests_dir) else {
            continue;
        };
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(fs::DirEntry::file_name);
        for entry in names {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if path.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                issues.push(format!(
                    "crates/{crate_name}/tests/{name}: consolidate integration tests into `tests/it/main.rs`"
                ));
            } else if path.is_dir() && path.join("main.rs").is_file() {
                if name == "it" {
                    continue;
                }
                if name == "ui" && is_studio_crate(crate_name) {
                    let manifest =
                        fs::read_to_string(crate_dir.join("Cargo.toml")).unwrap_or_default();
                    if !manifest_declares_studio_ui_test(&manifest) {
                        issues.push(format!(
                            "crates/{crate_name}/tests/ui/main.rs requires a `[[test]]` entry with `name = \"ui\"`, `path = \"tests/ui/main.rs\"`, and `required-features = [\"gpui-ui-test\"]` in `crates/{crate_name}/Cargo.toml`"
                        ));
                    }
                    continue;
                }
                issues.push(format!(
                    "crates/{crate_name}/tests/{name}/main.rs: only `tests/it/main.rs` (and feature-gated `tests/ui/main.rs` in `w2g-studio*` crates) integration test binaries are allowed"
                ));
            }
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        ALLOWED_IGNORED_TESTS, NATIVE_TIME_SOURCE, NATIVE_TIME_UNSAFE_CALL, STRICT_CAST_CRATES,
        UNSAFE_ALLOWED_CRATE, check_cast_lints_in_root, check_forbid_unsafe_in_root,
        check_ignore_allowlist, check_manifest_inherits_workspace_lints,
        check_native_time_boundary, check_no_explicit_test_targets,
        check_no_mod_module_files_suppression, check_no_mod_rs_files,
        check_root_manifest_enforces_mod_module_files, check_single_integration_test_binary,
        collect_rs_files,
    };
    use crate::check_docs::display_rel;
    use crate::check_docs_guards::list_crate_dirs;
    use crate::runner::workspace_root;

    #[test]
    fn manifest_lint_inheritance_checker_flags_missing_section() {
        assert!(
            check_manifest_inherits_workspace_lints(
                "crates/a/Cargo.toml",
                "[package]\nname = \"a\"\n\n[lints]\nworkspace = true\n"
            )
            .is_none()
        );
        assert!(
            check_manifest_inherits_workspace_lints(
                "crates/b/Cargo.toml",
                "[package]\nname = \"b\"\n"
            )
            .is_some()
        );
        assert!(
            check_manifest_inherits_workspace_lints(
                "crates/c/Cargo.toml",
                "[lints]\n# workspace = true\n"
            )
            .is_some()
        );
    }

    #[test]
    fn forbid_unsafe_and_cast_checkers_detect_missing_or_weakened_attributes() {
        assert!(
            check_forbid_unsafe_in_root("crates/a/src/lib.rs", "#![forbid(unsafe_code)]\n")
                .is_none()
        );
        assert!(
            check_forbid_unsafe_in_root(
                "crates/a/src/lib.rs",
                "pub mod foo; // #![forbid(unsafe_code)]\n"
            )
            .is_some()
        );

        let full_casts = "#![warn(\n    clippy::cast_possible_truncation,\n    clippy::cast_sign_loss,\n    clippy::cast_possible_wrap\n)]\n";
        assert_eq!(
            check_cast_lints_in_root("crates/a/src/lib.rs", full_casts),
            Vec::<String>::new()
        );
        let allowed_casts = "#![allow(\n    clippy::cast_possible_truncation,\n    clippy::cast_sign_loss,\n    clippy::cast_possible_wrap\n)]\n";
        assert_eq!(
            check_cast_lints_in_root("crates/a/src/lib.rs", allowed_casts).len(),
            3
        );
        let trailing_comment = "pub mod x; // clippy::cast_possible_truncation clippy::cast_sign_loss clippy::cast_possible_wrap\n";
        assert_eq!(
            check_cast_lints_in_root("crates/a/src/lib.rs", trailing_comment).len(),
            3
        );
    }

    #[test]
    fn native_time_boundary_only_allows_single_windows_query() {
        let valid = format!(
            "#![cfg(windows)]\n#![deny(unsafe_op_in_unsafe_fn)]\n{NATIVE_TIME_UNSAFE_CALL}\n"
        );
        let source = |content: String| (NATIVE_TIME_SOURCE.to_owned(), content);
        assert_eq!(
            check_native_time_boundary(&[source(valid.clone())]),
            Vec::<String>::new()
        );
        assert_ne!(
            check_native_time_boundary(&[source(format!("{valid}unsafe {{ other_call() }};"))]),
            Vec::<String>::new()
        );
        assert_ne!(
            check_native_time_boundary(&[source(valid.replace(
                NATIVE_TIME_UNSAFE_CALL,
                "unsafe { GetDynamicTimeZoneInformation(&raw mut info) }"
            ))]),
            Vec::<String>::new()
        );
        assert_ne!(
            check_native_time_boundary(&[source(valid.replace(
                "GetDynamicTimeZoneInformation",
                "SetDynamicTimeZoneInformation"
            ))]),
            Vec::<String>::new()
        );
        assert_ne!(
            check_native_time_boundary(&[source(valid.replace("#![cfg(windows)]", ""))]),
            Vec::<String>::new()
        );
        assert_ne!(
            check_native_time_boundary(&[
                source(valid),
                (
                    "crates/w2g-native-time/src/extra.rs".to_owned(),
                    String::new()
                )
            ]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn native_time_boundary_rejects_external_rust_includes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NATIVE_TIME_SOURCE);
        let src_dir = path.parent().unwrap();
        fs::create_dir_all(src_dir).unwrap();
        fs::write(src_dir.join("payload.inc"), "unsafe { other_call() };").unwrap();
        let valid = format!(
            "#![cfg(windows)]\n#![deny(unsafe_op_in_unsafe_fn)]\n{NATIVE_TIME_UNSAFE_CALL}\n"
        );
        for (extra, rejected) in [
            ("// include!(\"payload.inc\");", false),
            ("include!(\"payload.inc\");", true),
            ("include /* external Rust */ ! { \"payload.inc\" }", true),
            (
                "use std::include as external; external!(\"payload.inc\");",
                true,
            ),
        ] {
            fs::write(&path, format!("{valid}{extra}")).unwrap();
            let mut paths = Vec::new();
            collect_rs_files(root.path(), &mut paths);
            // The .inc is not scanned as Rust.
            assert_eq!(paths.as_slice(), std::slice::from_ref(&path));
            let loaded = paths
                .iter()
                .map(|p| (display_rel(root.path(), p), fs::read_to_string(p).unwrap()))
                .collect::<Vec<_>>();
            assert_eq!(
                !check_native_time_boundary(&loaded).is_empty(),
                rejected,
                "{extra}"
            );
        }
    }

    #[test]
    fn ignore_allowlist_flags_same_line_empty_reason_unallowlisted_and_stale_entries() {
        let attr_reason = concat!(
            "#[",
            "ignore = r#\"live [bracket] https://weibo.com probe\"#]\nlet msg = \"#[ignore]\";\n#[test]\nfn live() {}"
        );
        let attr_same_line = concat!("#[test] #[", "ignore]\nfn skipped() {}");
        let attr_empty = concat!("#[", "ignore = \"   \"]\n#[test]\nfn blank() {}");
        let files = vec![
            ("crates/a/tests/ok.rs".to_owned(), attr_reason.to_owned()),
            (
                "crates/d/tests/driver.rs".to_owned(),
                [attr_reason, attr_reason].join("\n"),
            ),
            (
                "crates/b/tests/bad.rs".to_owned(),
                format!("{attr_same_line}\n{attr_empty}"),
            ),
        ];
        let issues = check_ignore_allowlist(
            &files,
            &[
                ("crates/a/tests/ok.rs", 1),
                ("crates/c/tests/stale.rs", 1),
                ("crates/d/tests/driver.rs", 1),
            ],
        );
        assert!(
            issues
                .iter()
                .any(|m| m.contains("crates/b/tests/bad.rs:1") && m.contains("non-empty")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|m| m.contains("crates/b/tests/bad.rs:3") && m.contains("non-empty")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|m| m.contains("crates/b/tests/bad.rs") && m.contains("unallowlisted")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|m| m.contains("crates/d/tests/driver.rs") && m.contains("expected 1")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|m| m.contains("crates/c/tests/stale.rs") && m.contains("stale")),
            "{issues:?}"
        );
    }

    #[test]
    fn real_workspace_satisfies_lint_unsafe_cast_and_ignore_guards() {
        let root = workspace_root().unwrap();
        let crate_dirs = list_crate_dirs(&root);
        assert_ne!(crate_dirs, Vec::<String>::new());

        let mut issues = Vec::new();
        let root_manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        if let Some(msg) = check_root_manifest_enforces_mod_module_files(&root_manifest) {
            issues.push(msg);
        }
        for crate_name in &crate_dirs {
            let manifest_rel = format!("crates/{crate_name}/Cargo.toml");
            let manifest = fs::read_to_string(root.join(&manifest_rel)).unwrap();
            if let Some(msg) = check_manifest_inherits_workspace_lints(&manifest_rel, &manifest) {
                issues.push(msg);
            }
            if let Some(msg) = check_no_explicit_test_targets(crate_name, &manifest_rel, &manifest)
            {
                issues.push(msg);
            }

            let src_dir = root.join("crates").join(crate_name).join("src");
            let mut crate_roots: Vec<(String, std::path::PathBuf, bool)> = Vec::new();
            for root_file in ["lib.rs", "main.rs"] {
                let candidate = src_dir.join(root_file);
                if candidate.is_file() {
                    crate_roots.push((
                        format!("crates/{crate_name}/src/{root_file}"),
                        candidate,
                        root_file == "lib.rs",
                    ));
                }
            }
            let bin_dir = src_dir.join("bin");
            if let Ok(entries) = fs::read_dir(&bin_dir) {
                let mut bin_paths: Vec<std::path::PathBuf> = entries
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "rs"))
                    .collect();
                bin_paths.sort();
                for path in bin_paths {
                    crate_roots.push((display_rel(&root, &path), path, false));
                }
            }
            for (rel, candidate, is_lib) in crate_roots {
                let content = fs::read_to_string(&candidate).unwrap();
                if crate_name != UNSAFE_ALLOWED_CRATE
                    && rel != NATIVE_TIME_SOURCE
                    && let Some(msg) = check_forbid_unsafe_in_root(&rel, &content)
                {
                    issues.push(msg);
                }
                if is_lib && STRICT_CAST_CRATES.contains(&crate_name.as_str()) {
                    issues.extend(check_cast_lints_in_root(&rel, &content));
                }
            }
        }

        let mut rs_paths = Vec::new();
        collect_rs_files(&root.join("crates"), &mut rs_paths);
        rs_paths.sort();
        let loaded: Vec<(String, String)> = rs_paths
            .iter()
            .map(|p| (display_rel(&root, p), fs::read_to_string(p).unwrap()))
            .collect();
        issues.extend(check_native_time_boundary(&loaded));
        issues.extend(check_ignore_allowlist(&loaded, ALLOWED_IGNORED_TESTS));
        issues.extend(check_no_mod_rs_files(&loaded));
        issues.extend(check_no_mod_module_files_suppression(&loaded));
        issues.extend(check_single_integration_test_binary(&root, &crate_dirs));

        assert!(
            issues.is_empty(),
            "workspace guard violations:\n{}",
            issues.join("\n")
        );
    }

    #[test]
    fn module_layout_and_single_integration_binary_guards_catch_violations() {
        let mod_issues = check_no_mod_rs_files(&[
            ("crates/a/src/foo.rs".to_owned(), String::new()),
            ("crates/a/src/foo/mod.rs".to_owned(), String::new()),
        ]);
        assert_eq!(mod_issues.len(), 1, "{mod_issues:?}");
        assert!(mod_issues[0].contains("crates/a/src/foo/mod.rs"));

        let suppress_issues = check_no_mod_module_files_suppression(&[
            (
                "crates/a/src/foo.rs".to_owned(),
                "#[expect(clippy::mod_module_files, reason = \"no\")]\n".to_owned(),
            ),
            (
                "crates/a/src/multiline_cfg.rs".to_owned(),
                "#[cfg_attr(\n    test,\n    allow(clippy::mod_module_files)\n)]\n".to_owned(),
            ),
            (
                "crates/a/src/multi_lint.rs".to_owned(),
                "#![expect(\n    dead_code, clippy::mod_module_files,\n    reason = \"x\"\n)]\n"
                    .to_owned(),
            ),
            (
                "crates/a/src/comment_prefix.rs".to_owned(),
                "/* note */ #[allow(clippy::mod_module_files)]\n".to_owned(),
            ),
            (
                "crates/a/src/bar.rs".to_owned(),
                concat!(
                    "// #[allow(clippy::mod_module_files)]\n",
                    "#![deny(clippy::mod_module_files)]\n",
                    "#![warn(clippy::mod_module_files)]\n",
                    "#[allow(dead_code, reason = \"clippy::mod_module_files\")]\n",
                    "const RAW: &str = r#\"\n#[allow(clippy::mod_module_files)]\n\"#;\n",
                )
                .to_owned(),
            ),
        ]);
        assert_eq!(suppress_issues.len(), 4, "{suppress_issues:?}");
        assert!(suppress_issues.iter().any(|m| m.contains("foo.rs:1")));
        assert!(
            suppress_issues
                .iter()
                .any(|m| m.contains("multiline_cfg.rs:1"))
        );
        assert!(
            suppress_issues
                .iter()
                .any(|m| m.contains("multi_lint.rs:1"))
        );
        assert!(
            suppress_issues
                .iter()
                .any(|m| m.contains("comment_prefix.rs:1"))
        );

        assert!(
            check_root_manifest_enforces_mod_module_files(
                "[workspace.lints.clippy]\nmod_module_files = \"warn\"\n"
            )
            .is_none()
        );
        assert!(
            check_root_manifest_enforces_mod_module_files(
                "[workspace.lints.clippy]\nmod_module_files = \"allow\"\n"
            )
            .is_some()
        );
        assert!(
            check_root_manifest_enforces_mod_module_files("[workspace.lints.clippy]\n").is_some()
        );
    }

    #[test]
    fn single_integration_binary_guard_enforces_it_and_studio_ui_only() {
        let valid_studio_ui = concat!(
            "[package]\nname = \"w2g-studio\"\n",
            "[[test]]\nname = \"ui\"\npath = \"tests/ui/main.rs\"\n",
            "required-features = [\"gpui-ui-test\"]\n",
        );
        for (crate_name, manifest, rejected) in [
            ("demo", "[package]\nname = \"demo\"\n", false),
            (
                "demo",
                "[package]\nname = \"demo\"\n[[test]]\nname = \"extra\"\n",
                true,
            ),
            (
                "demo",
                "[package]\nname = \"demo\"\n[[ test ]]\nname = \"extra\"\n",
                true,
            ),
            (
                "demo",
                "test = [{ name = \"extra\", path = \"tests/extra.rs\" }]\n[package]\nname = \"demo\"\n",
                true,
            ),
            ("demo", valid_studio_ui, true),
            ("w2g-studio", valid_studio_ui, false),
            (
                "w2g-studio",
                "[package]\nname = \"w2g-studio\"\n[[test]]\nname = \"ui\"\npath = \"tests/ui/main.rs\"\n",
                true,
            ),
            (
                "w2g-studio",
                "[package]\nname = \"w2g-studio\"\n[[test]]\nname = \"ui\"\npath = \"tests/ui/main.rs\"\nrequired-features = [\"gpui-ui-test\"]\nharness = false\n",
                true,
            ),
            (
                "w2g-studio",
                "[package]\nname = \"w2g-studio\"\n[[test]]\nname = \"ui\"\npath = \"tests/ui/main.rs\"\nrequired-features = [\"gpui-ui-test\"]\n[[test]]\nname = \"extra\"\n",
                true,
            ),
        ] {
            let rel = format!("crates/{crate_name}/Cargo.toml");
            assert_eq!(
                check_no_explicit_test_targets(crate_name, &rel, manifest).is_some(),
                rejected,
                "{crate_name}: {manifest}"
            );
        }

        let root = tempfile::tempdir().unwrap();
        let demo_tests = root.path().join("crates/demo/tests");
        fs::create_dir_all(demo_tests.join("it")).unwrap();
        fs::create_dir_all(demo_tests.join("ui")).unwrap();
        fs::create_dir_all(demo_tests.join("extra")).unwrap();
        fs::create_dir_all(demo_tests.join("fixtures")).unwrap();
        fs::write(demo_tests.join("it/main.rs"), "").unwrap();
        fs::write(demo_tests.join("ui/main.rs"), "").unwrap();
        fs::write(demo_tests.join("extra/main.rs"), "").unwrap();
        fs::write(demo_tests.join("stray.rs"), "").unwrap();
        fs::write(demo_tests.join("run_shims.ps1"), "").unwrap();

        let studio_dir = root.path().join("crates/w2g-studio");
        fs::create_dir_all(studio_dir.join("tests/ui")).unwrap();
        fs::write(studio_dir.join("Cargo.toml"), valid_studio_ui).unwrap();
        fs::write(studio_dir.join("tests/ui/main.rs"), "").unwrap();

        let ungated_studio = root.path().join("crates/w2g-studio-albums");
        fs::create_dir_all(ungated_studio.join("tests/ui")).unwrap();
        fs::write(
            ungated_studio.join("Cargo.toml"),
            "[package]\nname = \"w2g-studio-albums\"\n",
        )
        .unwrap();
        fs::write(ungated_studio.join("tests/ui/main.rs"), "").unwrap();

        let it_issues = check_single_integration_test_binary(
            root.path(),
            &[
                String::from("demo"),
                String::from("w2g-studio"),
                String::from("w2g-studio-albums"),
            ],
        );
        assert_eq!(it_issues.len(), 4, "{it_issues:?}");
        assert!(it_issues.iter().any(|m| m.contains("demo/tests/stray.rs")));
        assert!(
            it_issues
                .iter()
                .any(|m| m.contains("demo/tests/extra/main.rs"))
        );
        assert!(
            it_issues
                .iter()
                .any(|m| m.contains("demo/tests/ui/main.rs"))
        );
        assert!(
            it_issues
                .iter()
                .any(|m| m.contains("w2g-studio-albums/tests/ui/main.rs"))
        );
    }
}
