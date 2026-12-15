//! Application home directory, lexical path normalization, atomic writes, and `.env` loading helpers.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use rand::RngExt;
use serde::Serialize;

use crate::config_profiles::ConfigError;

/// Default configuration filename stored inside the app home directory.
pub const DEFAULT_CONFIG_FILENAME: &str = "config.toml";

/// Default state database filename (`state.sqlite3`) stored inside the app home directory.
pub const DEFAULT_DB_FILENAME: &str = "state.sqlite3";

/// Cached `YuNet` model path relative to the app home directory.
pub const YUNET_DEFAULT_REL_PATH: &str = "models/face_detection_yunet_2026may.onnx";

const APP_HOME_FOLDER_NAME: &str = "Weibo2GPhotos";
const MAX_EXE_ANCESTORS: usize = 3;

fn has_app_markers(dir: &Path) -> bool {
    dir.join(DEFAULT_CONFIG_FILENAME).is_file() || dir.join(DEFAULT_DB_FILENAME).is_file()
}

/// Resolve the application home directory using an explicit precedence chain:
///
/// 1. `explicit` argument when provided and non-empty
/// 2. `W2G_HOME` environment variable when set and non-empty
/// 3. `current_dir` if it contains `config.toml` or `state.sqlite3`
/// 4. Up to 3 parent ancestors of `current_exe()` if one contains `config.toml` or `state.sqlite3`
/// 5. `%LOCALAPPDATA%\Weibo2GPhotos` (or `current_dir` fallback when `LOCALAPPDATA` is unset)
#[must_use]
pub fn resolve_app_home(explicit: Option<&Path>) -> PathBuf {
    let w2g_home = std::env::var("W2G_HOME").ok();
    let cwd = std::env::current_dir().ok();
    let exe = std::env::current_exe().ok();
    let local_app_data = std::env::var("LOCALAPPDATA").ok();
    resolve_app_home_with(
        explicit,
        w2g_home.as_deref(),
        cwd.as_deref(),
        exe.as_deref(),
        local_app_data.as_deref(),
    )
}

/// Pure, testable helper for [`resolve_app_home`] accepting explicit environment inputs.
#[must_use]
pub fn resolve_app_home_with(
    explicit: Option<&Path>,
    w2g_home_env: Option<&str>,
    cwd: Option<&Path>,
    exe_path: Option<&Path>,
    local_app_data: Option<&str>,
) -> PathBuf {
    if let Some(path) = explicit
        && !path.as_os_str().is_empty()
    {
        return path.to_path_buf();
    }

    if let Some(env_home) = w2g_home_env.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(env_home);
    }

    if let Some(dir) = cwd
        && has_app_markers(dir)
    {
        return dir.to_path_buf();
    }

    if let Some(exe) = exe_path {
        for ancestor in exe.ancestors().skip(1).take(MAX_EXE_ANCESTORS) {
            if has_app_markers(ancestor) {
                return ancestor.to_path_buf();
            }
        }
    }

    if let Some(lad) = local_app_data.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(lad).join(APP_HOME_FOLDER_NAME);
    }

    cwd.map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Resolve a relative path against `project_root`, or normalize an absolute path.
#[must_use]
pub fn resolve_path_from_root(project_root: &Path, p: &Path) -> PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        project_root.join(p)
    };
    normalize_lexical_or_canonical(&joined)
}

/// Resolve a relative path against the current working directory.
#[must_use]
pub fn resolve_path(p: &Path) -> PathBuf {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_path_from_root(&root, p)
}

fn normalize_lexical_or_canonical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return strip_verbatim_prefix(canon);
    }
    for ancestor in path.ancestors() {
        if ancestor.exists()
            && let Ok(canon) = fs::canonicalize(ancestor)
        {
            let mut out = strip_verbatim_prefix(canon);
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            for component in path.strip_prefix(ancestor).unwrap_or(path).components() {
                match component {
                    Component::ParentDir => {
                        if tail.pop().is_none() {
                            out.pop();
                        }
                    }
                    Component::Normal(name) => tail.push(name.to_os_string()),
                    Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
                }
            }
            for name in tail {
                out.push(name);
            }
            return out;
        }
    }
    path.to_path_buf()
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    // `\\?\UNC\server\share` is the verbatim form of `\\server\share`; stripping only
    // `\\?\` would turn it into the relative `UNC\server\share`.
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(stripped) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(stripped);
    }
    path
}

fn is_valid_dotenv_key(lhs: &str) -> bool {
    let trimmed = lhs.trim_matches([' ', '\t']);
    let ident = match trimmed.strip_prefix("export") {
        Some(rest) if rest.starts_with([' ', '\t']) => rest.trim_start_matches([' ', '\t']),
        _ => trimmed,
    };
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn try_quote_unquoted_space_assignment(line_no_nl: &str) -> Option<String> {
    let (body, cr) = match line_no_nl.strip_suffix('\r') {
        Some(stripped) => (stripped, "\r"),
        None => (line_no_nl, ""),
    };
    let trimmed = body.trim_start_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (lhs, rhs) = trimmed.split_once('=')?;
    if !is_valid_dotenv_key(lhs) {
        return None;
    }
    let rhs_start = rhs.trim_start_matches([' ', '\t']);
    if rhs_start.is_empty() || rhs_start.starts_with(['#', '"', '\'']) {
        return None;
    }

    let mut comment_idx = None;
    let mut prev_ws = false;
    for (idx, ch) in rhs_start.char_indices() {
        if ch == '#' && prev_ws {
            comment_idx = Some(idx);
            break;
        }
        prev_ws = ch == ' ' || ch == '\t';
    }
    let raw_val = comment_idx
        .and_then(|idx| rhs_start.get(..idx))
        .unwrap_or(rhs_start);
    let val = raw_val.trim_end_matches([' ', '\t']);
    if !val.contains([' ', '\t', '"']) {
        return None;
    }

    let mut escaped = String::with_capacity(val.len() + 4);
    for ch in val.chars() {
        if matches!(ch, '\\' | '"' | '$') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    let lhs_clean = lhs.trim_end_matches([' ', '\t']);
    Some(format!("{lhs_clean}=\"{escaped}\"{cr}"))
}

/// Normalize unquoted space-bearing values (e.g. `WEIBO_COOKIE=SUB=...; SUBP=...;`)
/// and escape `$` outside single-quoted spans so `dotenvy` preserves literal `$` sequences.
fn preprocess_dotenv_for_dotenvy(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut in_single = false;
    let mut in_double = false;

    for raw_line in text.split_inclusive('\n') {
        let (line_no_nl, nl) = match raw_line.strip_suffix('\n') {
            Some(stripped) => (stripped, "\n"),
            None => (raw_line, ""),
        };
        if !in_single
            && !in_double
            && let Some(rewritten) = try_quote_unquoted_space_assignment(line_no_nl)
        {
            out.push_str(&rewritten);
            out.push_str(nl);
            continue;
        }

        let mut in_comment = false;
        let mut escaped = false;
        for ch in raw_line.chars() {
            if ch == '\n' || ch == '\r' {
                in_comment = false;
                escaped = false;
                out.push(ch);
                continue;
            }
            if in_comment {
                out.push(ch);
                continue;
            }
            if escaped {
                escaped = false;
                out.push(ch);
                continue;
            }
            if !in_single && ch == '\\' {
                escaped = true;
                out.push(ch);
                continue;
            }
            if !in_double && ch == '\'' {
                in_single = !in_single;
                out.push(ch);
                continue;
            }
            if !in_single && ch == '"' {
                in_double = !in_double;
                out.push(ch);
                continue;
            }
            if !in_single && !in_double && ch == '#' {
                in_comment = true;
                out.push(ch);
                continue;
            }
            if !in_single && ch == '$' {
                out.push('\\');
            }
            out.push(ch);
        }
    }

    out
}

/// Parse `.env` entries (UTF-8 with optional BOM) without mutating process environment.
pub fn parse_dotenv(env_path: &Path) -> Result<Vec<(String, String)>, ConfigError> {
    if !env_path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(env_path).map_err(|source| ConfigError::Io {
        path: env_path.to_path_buf(),
        source,
    })?;
    let text = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let preprocessed = preprocess_dotenv_for_dotenvy(text);
    let mut pairs = Vec::new();
    for item in dotenvy::from_read_iter(preprocessed.as_bytes()) {
        match item {
            Ok((key, value)) if !key.is_empty() => pairs.push((key, value)),
            Err(dotenvy::Error::Io(source)) => {
                return Err(ConfigError::Io {
                    path: env_path.to_path_buf(),
                    source,
                });
            }
            Ok(_) | Err(_) => {}
        }
    }
    Ok(pairs)
}

/// Load key-value pairs from a `.env` file into `target` if not already present.
pub fn load_dotenv_into(
    env_path: &Path,
    target: &mut HashMap<String, String>,
) -> Result<(), ConfigError> {
    for (key, value) in parse_dotenv(env_path)? {
        target.entry(key).or_insert(value);
    }
    Ok(())
}

const ATOMIC_PERSIST_MAX_ATTEMPTS: u32 = 20;

#[cfg(windows)]
fn is_transient_persist_error(err: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
    err.kind() == io::ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(not(windows))]
const fn is_transient_persist_error(_err: &io::Error) -> bool {
    false
}

/// Atomically write `bytes` to `path` via a sibling temporary file, `sync_all`, and rename.
///
/// Creates missing parent directories automatically; callers that require an existing parent
/// directory should check `parent.exists()` before calling. On Windows, retries transient
/// `ERROR_ACCESS_DENIED` (5), `ERROR_SHARING_VIOLATION` (32), `ERROR_LOCK_VIOLATION` (33),
/// and `PermissionDenied` rename failures with short jittered backoff up to 20 attempts.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path cannot be empty",
        ));
    }
    let Some(raw_name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path must include a file name",
        ));
    };
    if path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("target path is a directory: {}", path.display()),
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = raw_name.to_string_lossy();
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{file_name}."))
        .suffix(".tmp")
        .tempfile_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;

    let mut current_tmp = tmp;
    let mut attempt = 0_u32;
    loop {
        match current_tmp.persist(path) {
            Ok(_) => return Ok(()),
            Err(persist_err)
                if attempt + 1 < ATOMIC_PERSIST_MAX_ATTEMPTS
                    && is_transient_persist_error(&persist_err.error) =>
            {
                current_tmp = persist_err.file;
                let base_ms = (5 * u64::from(attempt + 1)).min(25);
                let jitter_ms = rand::rng().random_range(1_u64..=8);
                std::thread::sleep(std::time::Duration::from_millis(base_ms + jitter_ms));
                attempt += 1;
            }
            Err(persist_err) => return Err(persist_err.error),
        }
    }
}

/// Serialize `value` as pretty-printed UTF-8 JSON with a trailing Unix newline (`\n`)
/// and write it atomically via [`write_bytes_atomic`].
pub fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    let mut json = serde_json::to_string_pretty(value)?;
    json.push('\n');
    write_bytes_atomic(path, json.as_bytes())
}

/// Serialize `value` as compact single-line UTF-8 JSON (no trailing newline)
/// and write it atomically via [`write_bytes_atomic`].
pub fn write_json_compact_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    let json = serde_json::to_string(value)?;
    write_bytes_atomic(path, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_preserves_parent_dir_in_non_existent_tail() {
        let dir = tempfile::TempDir::new().unwrap();
        let existing = dir.path().join("existing_dir");
        fs::create_dir_all(&existing).unwrap();
        let canon = strip_verbatim_prefix(fs::canonicalize(&existing).unwrap());

        assert_eq!(
            normalize_lexical_or_canonical(&existing.join("non_existent").join("..")),
            canon
        );
        assert_eq!(
            normalize_lexical_or_canonical(&existing.join("a").join("..").join("b")),
            canon.join("b")
        );
    }

    #[test]
    fn strip_verbatim_prefix_keeps_unc_paths_absolute() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\dir\state.sqlite3")),
            PathBuf::from(r"\\server\share\dir\state.sqlite3")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\example\state.sqlite3")),
            PathBuf::from(r"C:\Users\example\state.sqlite3")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
    }
}
