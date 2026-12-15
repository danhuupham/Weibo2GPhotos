//! `PreToolUse` safety guard hook for `Weibo2GPhotos` agent harnesses.

#![forbid(unsafe_code)]

pub mod guard_hook {
    //! Self-contained `PreToolUse` safety hook: evaluates `PreToolUse` JSON
    //! (`toolCall` or `tool_name`/`tool_input`, `Path`/`path`/`file_path`
    //! style aliases) for shell, file-write/edit, and file-read tools and
    //! emits `{"decision":"allow"|"deny"|"force_ask", ...}`. The state
    //! database (`state.sqlite3`) stays blocked outside CLI maintenance.

    use std::io::{self, Read};
    use std::sync::LazyLock;

    use regex::Regex;
    use serde::{Deserialize, Serialize};

    /// Hook policy decision.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Decision {
        Allow,
        Deny,
        ForceAsk,
    }

    /// Evaluated verdict emitted on stdout by the `PreToolUse` hook.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Verdict {
        pub decision: Decision,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub reason: Option<String>,
    }

    impl Verdict {
        #[must_use]
        pub const fn allow() -> Self {
            Self {
                decision: Decision::Allow,
                reason: None,
            }
        }
        #[must_use]
        pub fn deny(reason: impl Into<String>) -> Self {
            Self {
                decision: Decision::Deny,
                reason: Some(reason.into()),
            }
        }
        #[must_use]
        pub fn force_ask(reason: impl Into<String>) -> Self {
            Self {
                decision: Decision::ForceAsk,
                reason: Some(reason.into()),
            }
        }
    }

    /// Typed `PreToolUse` payload deserialized from stdin.
    #[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
    #[serde(default)]
    pub struct HookPayload {
        #[serde(rename = "toolCall")]
        pub tool_call: Option<HookToolCall>,
        #[serde(rename = "tool_name")]
        pub tool_name: Option<String>,
        #[serde(rename = "tool_input")]
        pub tool_input: Option<HookToolArgs>,
    }

    /// Inner `toolCall` descriptor of a [`HookPayload`].
    #[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
    #[serde(default)]
    pub struct HookToolCall {
        pub name: Option<String>,
        pub args: Option<HookToolArgs>,
    }

    /// Tool arguments subset inspected by [`evaluate_hook_payload`].
    #[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
    #[serde(default)]
    pub struct HookToolArgs {
        #[serde(
            rename = "Path",
            alias = "path",
            alias = "file_path",
            alias = "filePath",
            alias = "TargetFile",
            alias = "AbsolutePath"
        )]
        pub path: Option<String>,
        // `code` carries JavaScript for execute-style tools; the shell
        // scanner applied to it below is best-effort for JS text.
        #[serde(
            rename = "CommandLine",
            alias = "commandLine",
            alias = "command",
            alias = "patchText",
            alias = "code"
        )]
        pub command_line: Option<String>,
        #[serde(rename = "pattern", alias = "Pattern", alias = "query")]
        pub pattern: Option<String>,
    }

    macro_rules! lazy_re {
        ($pat:literal) => {
            LazyLock::new(|| w2g_core::compile_regex($pat))
        };
    }

    static PYTHON_DESTRUCTIVE_RE: LazyLock<Regex> = lazy_re!(
        r#"(?i)(?:\.(?:unlink|rmtree|rename|truncate|write_bytes|write_text)\s*\(|\bos\.(?:remove|unlink|rename|replace|truncate|system|popen)\b|\bsubprocess\.\w+|\bshutil\.(?:rmtree|move)\b|\bPath\([^)]*state\.sqlite3[^)]*\)\.replace\s*\(|\bPath\([^)]*state\.sqlite3[^)]*\)\.open\s*\(\s*(?:[^)]*,\s*mode\s*=\s*|mode\s*=\s*)?['"][rwxabt+u]*[wax+][rwxabt+u]*['"]|\bopen\s*\([^)]*state\.sqlite3[^),]*,\s*(?:[^)]*,\s*mode\s*=\s*|mode\s*=\s*)?['"][rwxabt+u]*[wax+][rwxabt+u]*['"]|\bopen\s*\([^)]*mode\s*=\s*['"][rwxabt+u]*[wax+][rwxabt+u]*['"][^)]*state\.sqlite3)"#
    );
    static INLINE_DESTRUCTIVE_RE: LazyLock<Regex> = lazy_re!(
        r#"(?i)(?:unlink(?:sync)?|rm(?:sync|dir(?:sync)?)|writefile(?:sync)?|appendfile(?:sync)?|truncate(?:sync)?|rename(?:sync)?|copyfile(?:sync)?|createwritestream|file\.(?:delete|write|open|rename)|io\.write|open\s*\([^)]*['"][wa]|system\s*\(|exec(?:sync|file)?\s*\(|spawn(?:sync)?\s*\(|popen)"#
    );
    static SECRET_FILE_READ_RE: LazyLock<Regex> = lazy_re!(
        r"(?i)(\bopen\s*\(|\bread_text\b|\bread_bytes\b|readFile|createReadStream|openSync|readSync|dotenv\w*|copyfile|shutil\s*\.\s*copy\w*|File\s*\.\s*(?:read|open|new)\b|IO\s*\.\s*read\b|\breadlines?\b|\bslurp\b|\.\s*read\s*\()"
    );
    static SECRET_ENV_ACCESS_RE: LazyLock<Regex> = lazy_re!(
        r"(?i)(?:os\.environ\s*\[|os\.environ\.get\s*\(|os\.getenv\s*\(|\bgetenv\s*\(|\benviron\.get\s*\(|process\.env\s*(?:\.|\[)|\$env:\w+|\bENV\s*\[|\bENV\.fetch\s*\(|\$ENV\s*\{)"
    );
    static SECRET_PRESENCE_RE: LazyLock<Regex> = lazy_re!(
        r"(?i)(?:\bbool\s*\(\s*(?:os\.getenv|os\.environ\.get|getenv|environ\.get|ENV\.fetch)\s*\([^)]*\)|\blen\s*\(\s*(?:(?:os\.getenv|os\.environ\.get|getenv|environ\.get)\s*\([^)]*\)|os\.environ\s*\[[^\]]*\]\s*\))|\bBoolean\s*\(\s*process\.env\s*(?:\.\w+|\[[^\]]*\])\s*\)|!!\s*process\.env\s*(?:\.\w+|\[[^\]]*\])|process\.env\s*(?:\.\w+|\[[^\]]*\])\s*\?|process\.env\s*(?:\.\w+|\[[^\]]*\])\s*(?:!==|===|!=|==)\s*undefined|(?:os\.getenv|os\.environ\.get|getenv)\s*\([^)]*\)\s*(?:is\s+(?:not\s+)?None|==|!=))"
    );
    static ENVIRON_DUMP_RE: LazyLock<Regex> = lazy_re!(
        r"(?i)\b(?:dict|list|set|tuple)\s*\(\s*os\.environ\s*\)|\bprint\s*\(\s*os\.environ\s*\)|\bos\.environ\.copy\s*\(|\bfor\s+\w+(?:\s*,\s*\w+)?\s+in\s+os\.environ\b"
    );
    static SECRET_ENV_VAR_RE: LazyLock<Regex> = lazy_re!(
        r"(?i)(?:\$env:(?:GP_AUTH_DATA|WEIBO_COOKIE)|\$(?:GP_AUTH_DATA|WEIBO_COOKIE)|\$\{(?:GP_AUTH_DATA|WEIBO_COOKIE)\}|%(?:GP_AUTH_DATA|WEIBO_COOKIE)%)"
    );
    static HEREDOC_RE: LazyLock<Regex> =
        lazy_re!(r#"<<-?\s*['"]?[A-Za-z_][A-Za-z0-9_]*['"]?\s*(?:\r?\n|$)"#);
    static REDIRECTION_RE: LazyLock<Regex> =
        lazy_re!(r#"^(?:(\d*>>?)|(<))\s*("[^"]+"|'[^']+'|[^\s;&|<)]+)"#);
    static PS_ASSIGN_RE: LazyLock<Regex> =
        lazy_re!(r"^(?:\$(?:[A-Za-z_][A-Za-z0-9_]*:)?[A-Za-z_][A-Za-z0-9_]*)\s*=\s*");

    const DESTRUCTIVE: &str = "rm rmdir del erase ri remove-item mv move mi move-item ren rename rename-item rni add-content ac clear-content clc clear-item ci set-content sc set-item si out-file rd tee tee-object new-item ni tar truncate unlink shred";
    const COPY_VERBS: &str = "cp copy copy-item cpi xcopy robocopy";
    const READ_VERBS: &str = "cat gc get-content type more less head tail bat clip sed awk get-item gi get-childitem gci dir ls";
    const SEARCH_VERBS: &str = "rg grep findstr select-string sls";
    const PRINT_VERBS: &str = "echo write-output write-host printenv print";
    const SEARCH_SKIP_FLAGS: &str = "--glob --iglob --type --type-not --after-context --before-context --context -context --max-count --max-depth --max-columns --max-filesize --threads --color --colors --engine --pre --pre-glob --encoding -encoding --exclude -exclude --exclude-dir --include -include --sort --sortr --field-match-separator --path-separator --replace --label";
    const PS_VALUE_FLAGS: &[&str] = &[
        "-executionpolicy",
        "-ep",
        "-workingdirectory",
        "-wd",
        "-windowstyle",
        "-w",
        "-inputformat",
        "-if",
        "-outputformat",
        "-of",
        "-settingsfile",
        "-custompipename",
        "-configurationname",
        "-version",
        "-v",
    ];
    const CARGO_RUN_VALUE_FLAGS: &str = "-p --package --bin --example --test --bench --manifest-path --target --target-dir -j --jobs -f --features --config -z --color --message-format --lockfile-path --profile";
    const SECRET_NAMES: &[&str] = &[
        "weibo_storage_state",
        ".weibo_visitor_cache",
        ".gphotos_session",
        ".weibo_browser_profile",
        ".weibo2gphotos.app.lock",
        "gp_auth_data",
        "weibo_cookie",
    ];

    fn verb_in(list: &str, verb: &str) -> bool {
        list.split_whitespace().any(|word| word == verb)
    }

    fn normalize_parts(raw: &str) -> (String, Vec<String>) {
        let cleaned = raw
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .replace('`', "")
            .replace('\\', "/");
        let mut parts: Vec<String> = Vec::new();
        for part in cleaned.split('/').filter(|part| !part.is_empty()) {
            let part = part.to_ascii_lowercase();
            match part.as_str() {
                "." => {}
                ".." if parts.last().is_some_and(|last| last != "..") => {
                    parts.pop();
                }
                _ => parts.push(part),
            }
        }
        if parts.is_empty() {
            parts.push(".".to_owned());
        }
        let name = parts.last().cloned().unwrap_or_default();
        (name, parts)
    }

    fn verb_name(token: &str) -> String {
        let (name, _) = normalize_parts(token);
        name.strip_suffix(".exe").unwrap_or(&name).to_owned()
    }

    fn split_flag_value(arg: &str) -> Option<(&str, &str)> {
        if !arg.starts_with('-') {
            return None;
        }
        let split_idx = match (arg.find('='), arg.find(':')) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }?;
        Some((arg.get(..split_idx)?, arg.get(split_idx + 1..)?))
    }

    fn arg_candidate(arg: &str) -> &str {
        if !arg.starts_with('-') {
            return arg;
        }
        split_flag_value(arg).map_or("", |(_, val)| val)
    }

    fn is_db_name(name: &str) -> bool {
        let glob = name.contains(['*', '?', '[']);
        let sqlite_ext = std::path::Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sqlite3"));
        if glob && (sqlite_ext || name.contains("state.sqlite3")) {
            return true;
        }
        if !name.starts_with("state.sqlite3") {
            return false;
        }
        !std::path::Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("bak") || e.eq_ignore_ascii_case("backup"))
    }

    fn is_db_target(raw: &str) -> bool {
        let (name, _) = normalize_parts(raw);
        is_db_name(&name)
    }

    fn any_db_target(raw: &str) -> bool {
        raw.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .any(is_db_target)
    }

    fn is_env_file(name: &str) -> bool {
        name != ".env.example"
            && (name == ".env"
                || name.starts_with(".env.")
                || name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("env")))
    }

    fn is_secret_target(raw: &str) -> bool {
        let (name, parts) = normalize_parts(raw);
        if name.is_empty() {
            return false;
        }
        let globless = name.trim_matches(|c: char| matches!(c, '*' | '?' | '[' | ']'));
        is_env_file(&name)
            || is_env_file(globless)
            || name == ".weibo2gphotos.app.lock"
            || name == ".weibo_visitor_cache.json"
            || name.contains("weibo_storage_state")
            || parts
                .iter()
                .any(|p| p == ".gphotos_session" || p == ".weibo_browser_profile")
    }

    fn any_secret_target(raw: &str) -> bool {
        raw.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .any(is_secret_target)
    }

    fn contains_env_secret(text: &str) -> bool {
        let lowered = text.to_ascii_lowercase();
        let mut start = 0usize;
        while let Some(rel) = lowered.get(start..).and_then(|s| s.find(".env")) {
            let pos = start + rel;
            let after = pos + 4;
            if let Some(rest) = lowered.get(after..) {
                let wordy = |s: &str| {
                    s.chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                };
                if wordy(rest) {
                    start = pos + 1;
                    continue;
                }
                if let Some(stripped) = rest.strip_prefix(".example")
                    && !wordy(stripped)
                {
                    start = pos + 1;
                    continue;
                }
            }
            return true;
        }
        false
    }

    fn mentions_secret(text: &str) -> bool {
        let lowered = text.to_ascii_lowercase();
        contains_env_secret(text) || SECRET_NAMES.iter().any(|name| lowered.contains(name))
    }

    fn mentions_db(text: &str) -> bool {
        text.to_ascii_lowercase().contains("state.sqlite3")
    }

    fn evaluate_write_path(raw_path: &str) -> Verdict {
        if raw_path.trim().is_empty() {
            return Verdict::force_ask(
                "File tool payload is missing a path; confirm before proceeding.",
            );
        }
        if is_db_target(raw_path) {
            return Verdict::deny(
                "Direct edits to state.sqlite3 or sidecar files are blocked; use CLI maintenance commands instead.",
            );
        }
        if is_secret_target(raw_path) {
            return Verdict::deny(
                "Direct edits to live credential files (.env, weibo_storage_state, .gphotos_session) are blocked.",
            );
        }
        Verdict::allow()
    }

    // Only headers name targets. A documentation edit can mention protected paths in its body.
    fn evaluate_patch(patch: &str) -> Verdict {
        let mut found_file = false;
        for line in patch.lines() {
            let Some(header) = line.trim().strip_prefix("*** ") else {
                continue;
            };
            if matches!(header, "Begin Patch" | "End Patch" | "End of File") {
                continue;
            }
            let Some(target) = ["Add File:", "Update File:", "Delete File:", "Move to:"]
                .iter()
                .find_map(|prefix| header.strip_prefix(prefix))
            else {
                // A space marks unchanged context. Still check indented file targets above.
                if line.starts_with(' ') {
                    continue;
                }
                return Verdict::force_ask("Unrecognized patch header.");
            };
            let verdict = evaluate_write_path(target.trim());
            if verdict.decision != Decision::Allow {
                return verdict;
            }
            found_file = true;
        }
        if found_file {
            Verdict::allow()
        } else {
            Verdict::force_ask("Patch has no file targets.")
        }
    }

    fn evaluate_read_tool(args: &HookToolArgs) -> Verdict {
        let raw_path = args.path.as_deref().unwrap_or("");
        let pattern = args.pattern.as_deref().unwrap_or("");
        if !pattern.is_empty() && (is_secret_target(raw_path) || is_db_target(raw_path)) {
            return Verdict::deny(
                "Searching live credential files or the state database for secret values is blocked; scope searches to source or docs paths.",
            );
        }
        if raw_path.trim().is_empty() {
            return if pattern.is_empty() {
                Verdict::force_ask(
                    "Read tool payload is missing a path; confirm before proceeding.",
                )
            } else {
                Verdict::allow()
            };
        }
        if is_secret_target(raw_path) {
            return Verdict::deny(
                "Reading live credential files (.env / weibo_storage_state / .gphotos_session) is blocked.",
            );
        }
        Verdict::allow()
    }

    fn scan_quoted(text: &str, index: usize) -> Option<(usize, String)> {
        let rest = text.get(index..)?;
        let bytes = rest.as_bytes();
        // PowerShell here-string @'...'@ / @"..."@ : body runs to a line
        // closed by `'\n<quote>@` (simple first-match search, fail-safe).
        if bytes.len() >= 2 && bytes[0] == b'@' && matches!(bytes[1], b'\'' | b'"') {
            let quote = bytes[1] as char;
            let after = rest.get(2..)?;
            let nl = after.find('\n')?;
            if after.get(..nl)?.trim().is_empty() {
                let body_start = index + 2 + nl + 1;
                let close = format!("\n{quote}@");
                let tail = text.get(body_start..)?;
                return match tail.find(&close) {
                    Some(rel) => {
                        Some((body_start + rel + close.len(), tail.get(..rel)?.to_owned()))
                    }
                    None => Some((text.len(), tail.to_owned())),
                };
            }
            return None;
        }
        if index >= text.len() || !matches!(bytes.first(), Some(b'\'' | b'"')) {
            return None;
        }
        let quote = bytes[0];
        let mut pos = index + 1;
        let mut buf = String::new();
        while pos < text.len() {
            let b = text.as_bytes()[pos];
            if quote == b'\'' && b == b'\'' {
                if text.as_bytes().get(pos + 1) == Some(&b'\'') {
                    buf.push('\'');
                    pos += 2;
                    continue;
                }
                return Some((pos + 1, buf));
            }
            if quote == b'"' {
                if pos + 1 < text.len()
                    && ((b == b'\\' && matches!(text.as_bytes()[pos + 1], b'"' | b'\\'))
                        || (b == b'`' && matches!(text.as_bytes()[pos + 1], b'"' | b'`')))
                {
                    buf.push(text.as_bytes()[pos + 1] as char);
                    pos += 2;
                    continue;
                }
                if b == b'"' {
                    return Some((pos + 1, buf));
                }
            }
            let ch = text.get(pos..)?.chars().next()?;
            buf.push(ch);
            pos += ch.len_utf8();
        }
        Some((text.len(), buf))
    }

    fn normalize_continuations(command: &str) -> String {
        let mut out = String::with_capacity(command.len());
        let mut chars = command.chars().peekable();
        while let Some(ch) = chars.next() {
            if matches!(ch, '`' | '^' | '\\') {
                match chars.peek() {
                    Some('\n') => {
                        chars.next();
                        continue;
                    }
                    Some('\r') => {
                        let mut look = chars.clone();
                        look.next();
                        if look.next() == Some('\n') {
                            chars.next();
                            chars.next();
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            out.push(ch);
        }
        out
    }

    fn split_segments(command: &str) -> Vec<String> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let bytes = command.as_bytes();
        let mut index = 0usize;
        while index < bytes.len() {
            if let Some((next, _)) = scan_quoted(command, index) {
                if let Some(quoted) = command.get(index..next) {
                    current.push_str(quoted);
                }
                index = next;
                continue;
            }
            match bytes[index] {
                b'\n' | b'\r' | b';' | b'&' => {
                    if bytes[index] == b'&' && bytes.get(index + 1) == Some(&b'&') {
                        index += 1;
                    }
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        segments.push(trimmed.to_owned());
                    }
                    current.clear();
                    index += 1;
                }
                b'|' => {
                    if bytes.get(index + 1) == Some(&b'|') {
                        index += 1;
                    }
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        segments.push(trimmed.to_owned());
                    }
                    current.clear();
                    index += 1;
                }
                _ => {
                    let Some(ch) = command.get(index..).and_then(|s| s.chars().next()) else {
                        break;
                    };
                    current.push(ch);
                    index += ch.len_utf8();
                }
            }
        }
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            segments.push(trimmed.to_owned());
        }
        segments
    }

    fn tokenize(segment: &str) -> Vec<(String, bool)> {
        let mut tokens = Vec::new();
        let mut buf = String::new();
        let mut was_quoted = false;
        let mut in_token = false;
        let mut index = 0usize;
        while index < segment.len() {
            if let Some((next, value)) = scan_quoted(segment, index) {
                buf.push_str(&value);
                was_quoted = true;
                in_token = true;
                index = next;
                continue;
            }
            let Some(ch) = segment.get(index..).and_then(|s| s.chars().next()) else {
                break;
            };
            if ch.is_whitespace() {
                if in_token {
                    tokens.push((std::mem::take(&mut buf), was_quoted));
                    was_quoted = false;
                    in_token = false;
                }
            } else {
                buf.push(ch);
                in_token = true;
            }
            index += ch.len_utf8();
        }
        if in_token {
            tokens.push((buf, was_quoted));
        }
        tokens
    }

    fn strip_redirections(segment: &str) -> (String, Vec<String>, Vec<String>) {
        let mut output = Vec::new();
        let mut input = Vec::new();
        let mut out = String::new();
        let mut index = 0usize;
        while index < segment.len() {
            if let Some((next, _)) = scan_quoted(segment, index) {
                if let Some(quoted) = segment.get(index..next) {
                    out.push_str(quoted);
                }
                index = next;
                continue;
            }
            let bytes = segment.as_bytes();
            if bytes[index] == b'<' && bytes.get(index + 1) == Some(&b'<') {
                out.push_str("<<");
                index += 2;
                continue;
            }
            if let Some(rest) = segment.get(index..)
                && let Some(caps) = REDIRECTION_RE.captures(rest)
                && let (Some(full), Some(target)) = (caps.get(0), caps.get(3))
            {
                if caps.get(1).is_some() {
                    output.push(target.as_str().to_owned());
                } else if caps.get(2).is_some() {
                    input.push(target.as_str().to_owned());
                }
                index += full.end();
                continue;
            }
            let Some(ch) = segment.get(index..).and_then(|s| s.chars().next()) else {
                break;
            };
            out.push(ch);
            index += ch.len_utf8();
        }
        (out, output, input)
    }

    fn unwrap_parens_once(s: &str) -> Option<&str> {
        let trimmed = s.trim();
        let (open_pos, rest) = if let Some(inner) = trimmed.strip_prefix("$(") {
            (1usize, inner)
        } else if let Some(inner) = trimmed.strip_prefix("@(") {
            (1usize, inner)
        } else {
            (0usize, trimmed.strip_prefix('(')?)
        };
        if !rest.ends_with(')') {
            return None;
        }
        let bytes = trimmed.as_bytes();
        let mut depth = 0usize;
        let mut idx = open_pos;
        while idx < bytes.len() {
            if let Some((next, _)) = scan_quoted(trimmed, idx) {
                idx = next;
                continue;
            }
            match bytes[idx] {
                b'(' => depth += 1,
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return (idx + 1 == bytes.len())
                            .then(|| trimmed.get(open_pos + 1..idx).map(str::trim))
                            .flatten();
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        None
    }

    fn unwrap_ps_prefix(mut segment: &str) -> &str {
        loop {
            let trimmed = segment.trim();
            if let Some(m) = PS_ASSIGN_RE.find(trimmed)
                && let Some(rest) = trimmed.get(m.end()..)
            {
                segment = rest;
                continue;
            }
            if let Some(inner) = unwrap_parens_once(trimmed) {
                segment = inner;
                continue;
            }
            return trimmed;
        }
    }

    fn evaluate_git(args: &[String]) -> Verdict {
        let mut iter = args.iter();
        let mut subcommand = String::new();
        while let Some(arg) = iter.next() {
            if matches!(arg.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree") {
                iter.next();
            } else if !arg.starts_with('-') {
                subcommand = arg.to_ascii_lowercase();
                break;
            }
        }
        let rest: Vec<&str> = iter.map(String::as_str).collect();
        let short_f = |a: &&str| {
            a.starts_with('-')
                && !a.starts_with("--")
                && a.get(1..).is_some_and(|s| s.contains('f'))
        };
        if subcommand == "push"
            && rest.iter().any(|a| {
                matches!(*a, "--force" | "--force-with-lease" | "--force-if-includes")
                    || a.starts_with("--force-with-lease=")
                    || short_f(a)
                    || (!a.starts_with('-') && a.starts_with('+'))
            })
        {
            return Verdict::deny("Force-pushing git history is blocked.");
        }
        if subcommand == "reset" && rest.contains(&"--hard") {
            return Verdict::deny("Destructive 'git reset --hard' is blocked.");
        }
        if subcommand == "clean" && rest.iter().any(|a| *a == "--force" || short_f(a)) {
            return Verdict::deny("Destructive 'git clean -f' is blocked.");
        }
        if matches!(subcommand.as_str(), "rm" | "checkout" | "restore" | "mv")
            && rest.iter().any(|a| !a.starts_with('-') && is_db_target(a))
        {
            return Verdict::deny(format!(
                "'git {subcommand}' overwriting or removing state.sqlite3 is blocked."
            ));
        }
        Verdict::allow()
    }

    fn is_python(verb: &str) -> bool {
        matches!(verb, "python" | "python3" | "pythonw" | "py") || verb.starts_with("python3.")
    }

    fn inline_codes<'a>(verb: &str, args: &'a [String]) -> Vec<&'a str> {
        let flags: &[&str] = if is_python(verb) {
            &["-c"]
        } else if matches!(verb, "node" | "nodejs") {
            &["--eval", "--print", "-e", "-p"]
        } else if verb == "perl" {
            &["-ne", "-pe", "-e", "-E"]
        } else {
            &["--execute", "--eval", "-ne", "-pe", "-e"]
        };
        let mut codes = Vec::new();
        let mut idx = 0usize;
        while idx < args.len() {
            let arg = &args[idx];
            let lowered = arg.to_ascii_lowercase();
            if let Some(flag) = flags.iter().find(|f| lowered.starts_with(**f)) {
                let attached = arg
                    .get(flag.len()..)
                    .map(|v| v.trim_start_matches(['=', ':']))
                    .filter(|v| !v.is_empty());
                if let Some(code) = attached {
                    codes.push(code);
                } else if idx + 1 < args.len() {
                    codes.push(args[idx + 1].as_str());
                    idx += 2;
                    continue;
                }
            }
            idx += 1;
        }
        codes
    }

    fn presence_only(code: &str) -> bool {
        let spans: Vec<(usize, usize)> = SECRET_PRESENCE_RE
            .find_iter(code)
            .map(|m| (m.start(), m.end()))
            .collect();
        SECRET_ENV_ACCESS_RE
            .find_iter(code)
            .all(|m| spans.iter().any(|&(s, e)| s <= m.start() && m.end() <= e))
    }

    fn evaluate_inline(verb: &str, code: &str) -> Option<Verdict> {
        let destructive = if is_python(verb) {
            PYTHON_DESTRUCTIVE_RE.is_match(code)
        } else {
            INLINE_DESTRUCTIVE_RE.is_match(code)
        };
        if mentions_db(code) && destructive {
            return Some(Verdict::deny(
                "Inline script mutating or deleting state.sqlite3 is blocked; use CLI maintenance commands.",
            ));
        }
        if is_python(verb) && ENVIRON_DUMP_RE.is_match(code) {
            return Some(Verdict::deny(
                "Dumping the whole Python environment can expose GP_AUTH_DATA or WEIBO_COOKIE; request a specific variable instead.",
            ));
        }
        // A bare mention (string literal, presence-only check) is not a read;
        // deny only when the code actually reads the secret value or executes.
        let reads_secret = destructive || SECRET_FILE_READ_RE.is_match(code);
        if mentions_secret(code) && (reads_secret || !presence_only(code)) {
            return Some(Verdict::deny(
                "Inline script reading live credentials (.env / GP_AUTH_DATA / WEIBO_COOKIE) is blocked.",
            ));
        }
        None
    }

    fn wipe_verdict(args: &[String]) -> Option<Verdict> {
        let lowered: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
        let wipe = lowered.iter().enumerate().any(|(i, a)| {
            a == "--mode=wipe" || (a == "--mode" && lowered.get(i + 1).is_some_and(|n| n == "wipe"))
        });
        if wipe && !lowered.iter().any(|a| a == "--dry-run") {
            return Some(Verdict::force_ask(
                "Wiping an account removes its local posts and photos from the state database (state.sqlite3). Confirm before running.",
            ));
        }
        None
    }

    fn evaluate_weibo2gphotos(args: &[String]) -> Verdict {
        let mut skip_next = false;
        let mut subcommand = String::new();
        for arg in args {
            if skip_next {
                skip_next = false;
                continue;
            }
            let lowered = arg.to_ascii_lowercase();
            if matches!(lowered.as_str(), "--home" | "--config" | "--db") {
                skip_next = true;
                continue;
            }
            if let Some((flag, _)) = split_flag_value(&lowered)
                && matches!(flag, "--home" | "--config" | "--db")
            {
                continue;
            }
            if lowered == "--minimized" || arg.starts_with('-') {
                continue;
            }
            subcommand = lowered;
            break;
        }
        if subcommand != "reset-account" {
            return Verdict::allow();
        }
        wipe_verdict(args).unwrap_or_else(Verdict::allow)
    }

    fn unwrap_cargo_run(args: &[String]) -> Option<Vec<String>> {
        let mut idx = 0usize;
        let mut skip_next = false;
        while idx < args.len() {
            if skip_next {
                skip_next = false;
                idx += 1;
                continue;
            }
            let arg = &args[idx];
            if idx == 0 && arg.starts_with('+') {
                idx += 1;
                continue;
            }
            if arg == "run" {
                idx += 1;
                break;
            }
            if arg.starts_with('-') {
                if split_flag_value(arg).is_none()
                    && matches!(
                        arg.to_ascii_lowercase().as_str(),
                        "-c" | "--config" | "-z" | "--color"
                    )
                {
                    skip_next = true;
                }
                idx += 1;
                continue;
            }
            return None;
        }
        if idx == 0 || args.get(idx - 1).map(String::as_str) != Some("run") {
            return None;
        }
        let mut target = None;
        let mut disallowed = false;
        let rest = &args[idx..];
        let mut iter = rest.iter().enumerate();
        while let Some((pos, arg)) = iter.next() {
            if arg == "--" {
                if disallowed || target.is_some_and(|t: &str| t != "weibo2gphotos") {
                    return None;
                }
                return Some(rest[pos + 1..].to_vec());
            }
            if let Some((flag, val)) = split_flag_value(arg) {
                match flag.to_ascii_lowercase().as_str() {
                    "-p" | "--package" | "--bin" => target = Some(val),
                    "--example" | "--test" | "--bench" => disallowed = true,
                    _ => {}
                }
                continue;
            }
            if arg.starts_with('-') {
                let lowered = arg.to_ascii_lowercase();
                if matches!(
                    lowered.as_str(),
                    "--example" | "--test" | "--bench" | "--examples" | "--tests" | "--benches"
                ) {
                    disallowed = true;
                }
                if verb_in(CARGO_RUN_VALUE_FLAGS, &lowered) {
                    // Value flags that select a target must name weibo2gphotos.
                    let value = iter.next().map(|(_, v)| v.as_str());
                    if matches!(lowered.as_str(), "-p" | "--package" | "--bin") {
                        target = value;
                    }
                }
            }
        }
        None
    }

    fn copy_destinations(verb: &str, args: &[String]) -> Vec<String> {
        let is_dest = |flag: &str| {
            matches!(
                flag.to_ascii_lowercase().as_str(),
                "-destination"
                    | "--destination"
                    | "-target"
                    | "--target"
                    | "--target-directory"
                    | "-t"
            )
        };
        let mut explicit = Vec::new();
        let mut positional = Vec::new();
        let mut skip_next = false;
        for (idx, arg) in args.iter().enumerate() {
            if skip_next {
                skip_next = false;
                continue;
            }
            if let Some((flag, val)) = split_flag_value(arg) {
                if is_dest(flag) {
                    explicit.push(val.to_owned());
                }
                continue;
            }
            if is_dest(arg) {
                if let Some(next) = args.get(idx + 1) {
                    explicit.push(next.clone());
                    skip_next = true;
                }
                continue;
            }
            if !arg.starts_with('-') {
                positional.push(arg.clone());
            }
        }
        if !explicit.is_empty() {
            return explicit;
        }
        if matches!(verb, "xcopy" | "robocopy") {
            return positional.iter().skip(1).cloned().collect();
        }
        positional.last().cloned().into_iter().collect()
    }

    fn classify_findstr<'a>(
        arg: &'a str,
        explicit: &mut bool,
        flag_paths: &mut Vec<&'a str>,
        pending_path: &mut bool,
        pending_skip: &mut bool,
    ) {
        let (flag, val) = arg.split_once(':').unwrap_or((arg, ""));
        let has_val = arg.contains(':');
        match flag.to_ascii_lowercase().as_str() {
            "/g" => {
                *explicit = true;
                if has_val {
                    flag_paths.push(val);
                } else {
                    *pending_path = true;
                }
            }
            "/f" | "/d" => {
                if has_val {
                    flag_paths.push(val);
                } else {
                    *pending_path = true;
                }
            }
            "/c" => {
                *explicit = true;
                if !has_val {
                    *pending_skip = true;
                }
            }
            _ => {}
        }
    }

    fn classify_cluster<'a>(
        verb: &str,
        arg: &'a str,
        explicit: &mut bool,
        flag_paths: &mut Vec<&'a str>,
        pending_path: &mut bool,
        pending_skip: &mut bool,
    ) {
        let is_nonpath_short = |ch: char| {
            matches!(ch, 'g' | 't' | 'T' | 'A' | 'B' | 'C' | 'm' | 'j' | 'M')
                || (verb == "rg" && ch == 'r')
        };
        let short = arg.strip_prefix('-').unwrap_or(arg);
        for (offset, ch) in short.char_indices() {
            let rest = short.get(offset + ch.len_utf8()..).unwrap_or("");
            if ch == 'e' {
                *explicit = true;
                if rest.is_empty() {
                    *pending_skip = true;
                }
                break;
            }
            if ch == 'f' {
                *explicit = true;
                if rest.is_empty() {
                    *pending_path = true;
                } else {
                    flag_paths.push(rest);
                }
                break;
            }
            if is_nonpath_short(ch) {
                if rest.is_empty() {
                    *pending_skip = true;
                }
                break;
            }
        }
    }

    fn check_secret_search(verb: &str, args: &[String]) -> Option<Verdict> {
        let is_pattern = |arg: &str, lower: &str| {
            arg == "-e" || matches!(lower, "--regexp" | "-pattern" | "--pattern")
        };
        let is_file_flag = |arg: &str, lower: &str| arg == "-f" || lower == "--file";
        let is_path_flag = |lower: &str| {
            matches!(
                lower,
                "-path"
                    | "--path"
                    | "-literalpath"
                    | "--literalpath"
                    | "-lp"
                    | "-pspath"
                    | "--pspath"
            ) || (matches!(verb, "select-string" | "sls")
                && (lower == "-pa"
                    || (lower.len() >= 4 && "-literalpath".starts_with(lower))
                    || (lower.len() >= 4 && "-pspath".starts_with(lower))))
        };
        let is_nonpath_short = |ch: char| {
            matches!(ch, 'g' | 't' | 'T' | 'A' | 'B' | 'C' | 'm' | 'j' | 'M')
                || (verb == "rg" && ch == 'r')
        };
        let is_nonpath_flag = |arg: &str, lower: &str| {
            (arg.starts_with('-') && arg.len() == 2 && is_nonpath_short(arg.as_bytes()[1] as char))
                || verb_in(SEARCH_SKIP_FLAGS, lower)
        };
        let mut positional: Vec<&str> = Vec::new();
        let mut flag_paths: Vec<&str> = Vec::new();
        let mut explicit = false;
        let mut end_of_flags = false;
        let mut pending_path = false;
        let mut pending_skip = false;
        for arg in args {
            if pending_path || pending_skip {
                if pending_path {
                    flag_paths.push(arg.as_str());
                }
                pending_path = false;
                pending_skip = false;
                continue;
            }
            if end_of_flags {
                positional.push(arg.as_str());
                continue;
            }
            if arg == "--" {
                end_of_flags = true;
                continue;
            }
            if verb == "findstr" && arg.starts_with('/') {
                classify_findstr(
                    arg,
                    &mut explicit,
                    &mut flag_paths,
                    &mut pending_path,
                    &mut pending_skip,
                );
                continue;
            }
            if arg.starts_with('-') {
                let lowered = arg.to_ascii_lowercase();
                if let Some((flag, val)) = split_flag_value(arg) {
                    let fl = flag.to_ascii_lowercase();
                    if is_pattern(flag, &fl) {
                        explicit = true;
                    } else if is_file_flag(flag, &fl) {
                        explicit = true;
                        flag_paths.push(val);
                    } else if is_path_flag(&fl) || !is_nonpath_flag(flag, &fl) {
                        flag_paths.push(val);
                    }
                    continue;
                }
                if is_pattern(arg, &lowered) {
                    explicit = true;
                    pending_skip = true;
                } else if is_file_flag(arg, &lowered) {
                    explicit = true;
                    pending_path = true;
                } else if is_path_flag(&lowered) {
                    pending_path = true;
                } else if is_nonpath_flag(arg, &lowered) {
                    pending_skip = true;
                } else if matches!(verb, "rg" | "grep") && !arg.starts_with("--") && arg.len() > 2 {
                    classify_cluster(
                        verb,
                        arg,
                        &mut explicit,
                        &mut flag_paths,
                        &mut pending_path,
                        &mut pending_skip,
                    );
                }
                continue;
            }
            positional.push(arg.as_str());
        }
        let files: &[&str] = if explicit {
            &positional
        } else if positional.len() > 1 {
            &positional[1..]
        } else {
            &[]
        };
        if files
            .iter()
            .chain(flag_paths.iter())
            .any(|t| any_secret_target(t))
        {
            return Some(Verdict::deny("Searching live credential files is blocked."));
        }
        None
    }

    fn has_recursive_flag(args: &[String]) -> bool {
        args.iter().any(|arg| {
            let lowered = arg.to_ascii_lowercase();
            matches!(lowered.as_str(), "-recurse" | "--recursive" | "/s")
                || (lowered.starts_with('-')
                    && !lowered.starts_with("--")
                    && lowered.get(1..).is_some_and(|s| s.contains('r')))
                || (lowered.starts_with('/') && lowered.get(1..).is_some_and(|s| s.contains('s')))
        })
    }

    fn is_env_namespace(raw: &str) -> bool {
        let normalized = raw
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .replace('\\', "/")
            .to_ascii_lowercase();
        normalized.strip_prefix("env:").is_some_and(|rest| {
            rest.is_empty()
                || rest.contains('*')
                || rest.contains("gp_auth_data")
                || rest.contains("weibo_cookie")
        })
    }

    fn check_tar(verb: &str, args: &[String]) -> Option<Verdict> {
        if verb != "tar" {
            return None;
        }
        let has_x = |arg: &str| {
            let l = arg.to_ascii_lowercase();
            l == "-x"
                || l.starts_with("--extract")
                || (l.starts_with('-')
                    && !l.starts_with("--")
                    && l.get(1..).is_some_and(|s| s.contains('x')))
        };
        let old_style = args.first().is_some_and(|a| {
            !a.starts_with('-') && a.bytes().all(|b| b.is_ascii_alphabetic()) && a.contains('x')
        });
        if !(args.iter().any(|a| has_x(a)) || old_style) {
            return None;
        }
        let mut dirs: Vec<&str> = Vec::new();
        for (idx, arg) in args.iter().enumerate() {
            let l = arg.to_ascii_lowercase();
            if (l == "-c" || l == "--directory")
                && let Some(next) = args.get(idx + 1)
            {
                dirs.push(next.as_str());
            } else if l.starts_with("--directory=")
                && let Some((_, v)) = arg.split_once('=')
            {
                dirs.push(v);
            } else if l.starts_with("-c")
                && l.len() > 2
                && !l.contains('f')
                && !l.contains('z')
                && let Some(dir) = arg.get(2..)
            {
                dirs.push(dir);
            }
        }
        let unsafe_dir = |d: &str| {
            let (name, _) = normalize_parts(d);
            matches!(name.as_str(), "" | "." | ".." | "*" | "~" | "$pwd")
                || any_db_target(d)
                || any_secret_target(d)
        };
        if dirs.is_empty() || dirs.iter().any(|d| unsafe_dir(d)) {
            return Some(Verdict::deny(
                "Extracting tar archives can overwrite state.sqlite3 or live credential files; use CLI maintenance commands.",
            ));
        }
        None
    }

    fn check_env_dump(verb: &str, args: &[String]) -> Option<Verdict> {
        let bare_dump =
            matches!(verb, "env" | "printenv" | "set") && args.iter().all(|a| a.starts_with('-'));
        let bare_secret = verb == "set"
            && args.iter().any(|a| {
                !a.contains('=')
                    && (a.eq_ignore_ascii_case("GP_AUTH_DATA")
                        || a.eq_ignore_ascii_case("WEIBO_COOKIE"))
            });
        if bare_dump || bare_secret {
            return Some(Verdict::deny(
                "Dumping or printing the whole environment can expose GP_AUTH_DATA or WEIBO_COOKIE; request a specific variable instead.",
            ));
        }
        if matches!(
            verb,
            "dir" | "ls" | "gci" | "get-childitem" | "get-item" | "gi"
        ) && args.iter().any(|a| is_env_namespace(arg_candidate(a)))
        {
            return Some(Verdict::deny(
                "Listing the environment namespace can expose GP_AUTH_DATA or WEIBO_COOKIE; request a specific variable instead.",
            ));
        }
        if verb_in(PRINT_VERBS, verb) {
            let joined = args.join(" ");
            let named_secret = verb == "printenv"
                && args.iter().any(|a| {
                    a.eq_ignore_ascii_case("GP_AUTH_DATA") || a.eq_ignore_ascii_case("WEIBO_COOKIE")
                });
            if SECRET_ENV_VAR_RE.is_match(&joined) || named_secret {
                return Some(Verdict::deny(
                    "Printing GP_AUTH_DATA or WEIBO_COOKIE is blocked.",
                ));
            }
        }
        None
    }

    fn check_fs_verbs(verb: &str, args: &[String]) -> Option<Verdict> {
        if let Some(v) = check_tar(verb, args) {
            return Some(v);
        }
        if verb_in(DESTRUCTIVE, verb)
            && has_recursive_flag(args)
            && args.iter().map(|a| arg_candidate(a)).any(|p| {
                let (name, _) = normalize_parts(p);
                matches!(name.as_str(), "." | ".." | "*" | "~" | "$pwd")
                    || name.starts_with("state.sqlite3")
            })
        {
            return Some(Verdict::deny(format!(
                "Recursive delete via '{verb}' is blocked; it can remove state.sqlite3 or the whole tree."
            )));
        }
        if verb == "dd" {
            for arg in args {
                if arg.to_ascii_lowercase().starts_with("of=")
                    && let Some(target) = arg.get(3..)
                    && (any_db_target(target) || any_secret_target(target))
                {
                    return Some(Verdict::deny(
                        "Writing state.sqlite3 or live credential files via 'dd of=' is blocked.",
                    ));
                }
            }
        }
        if verb_in(DESTRUCTIVE, verb) {
            if args
                .iter()
                .map(|a| arg_candidate(a))
                .any(|p| !p.is_empty() && any_db_target(p))
            {
                return Some(Verdict::deny(format!(
                    "Command '{verb}' targeting state.sqlite3 is blocked to preserve upload history."
                )));
            }
            if args
                .iter()
                .map(|a| arg_candidate(a))
                .any(|p| !p.is_empty() && any_secret_target(p))
            {
                return Some(Verdict::deny(format!(
                    "Command '{verb}' targeting live credential files (.env / weibo_storage_state / .gphotos_session) is blocked."
                )));
            }
        }
        if verb_in(COPY_VERBS, verb)
            && copy_destinations(verb, args)
                .iter()
                .any(|d| any_db_target(d) || any_secret_target(d))
        {
            return Some(Verdict::deny(
                "Overwriting state.sqlite3 or live credential files via copy is blocked.",
            ));
        }
        if (verb_in(READ_VERBS, verb) || verb_in(COPY_VERBS, verb))
            && args
                .iter()
                .map(|a| arg_candidate(a))
                .any(|p| !p.is_empty() && (any_secret_target(p) || is_env_namespace(p)))
        {
            return Some(Verdict::deny(
                "Reading or copying live credential files (.env / weibo_storage_state / .gphotos_session) is blocked.",
            ));
        }
        if verb_in(SEARCH_VERBS, verb) {
            return check_secret_search(verb, args);
        }
        check_env_dump(verb, args)
    }

    fn is_ps_encoded(lowered: &str) -> bool {
        let normalized = format!("-{}", lowered.trim_start_matches(['-', '/']));
        matches!(normalized.as_str(), "-e" | "-ec") || "-encodedcommand".starts_with(&normalized)
    }

    fn is_ps_command_prefix(lowered: &str) -> bool {
        lowered.len() >= 2 && lowered.starts_with('-') && "-command".starts_with(lowered)
    }

    fn requote(token: &str) -> String {
        if token
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | ';' | '&' | '|' | '<' | '>'))
        {
            format!("\"{}\"", token.replace('"', "\\\""))
        } else {
            token.to_owned()
        }
    }

    fn nested_from(args: &[String], start: usize) -> String {
        if start + 1 == args.len() {
            args[start].clone()
        } else {
            args[start..]
                .iter()
                .map(|a| requote(a))
                .collect::<Vec<_>>()
                .join(" ")
        }
    }

    fn extract_nested(verb: &str, args: &[String]) -> Option<Nested> {
        let is_pwsh = matches!(verb, "pwsh" | "powershell");
        if !(is_pwsh || matches!(verb, "cmd" | "sh" | "bash")) {
            return None;
        }
        let is_cmd = verb == "cmd";
        let attached = |arg: &str, args: &[String], pos: usize| {
            let mut cmd = arg.get(2..).unwrap_or("").to_owned();
            if pos + 1 < args.len() {
                cmd.push(' ');
                cmd.push_str(&nested_from(args, pos + 1));
            }
            cmd
        };
        let mut skip_next = false;
        for (pos, arg) in args.iter().enumerate() {
            if skip_next {
                skip_next = false;
                continue;
            }
            let lowered = arg.to_ascii_lowercase();
            if is_pwsh && is_ps_encoded(&lowered) {
                return Some(Nested::Encoded);
            }
            if is_pwsh && matches!(lowered.as_str(), "-f" | "-file") {
                return None;
            }
            if is_pwsh
                && !is_ps_command_prefix(&lowered)
                && !is_ps_encoded(&lowered)
                && PS_VALUE_FLAGS.iter().any(|f| f.starts_with(&lowered))
            {
                skip_next = true;
                continue;
            }
            if is_pwsh && is_ps_command_prefix(&lowered) && pos + 1 < args.len() {
                return Some(Nested::Command(nested_from(args, pos + 1)));
            }
            if is_cmd && matches!(lowered.as_str(), "/c" | "/k") {
                return (pos + 1 < args.len()).then(|| Nested::Command(nested_from(args, pos + 1)));
            }
            if is_cmd
                && lowered.len() > 2
                && (lowered.starts_with("/c") || lowered.starts_with("/k"))
            {
                return Some(Nested::Command(attached(arg, args, pos)));
            }
            if !is_pwsh && !is_cmd {
                if lowered == "-c" {
                    return (pos + 1 < args.len())
                        .then(|| Nested::Command(nested_from(args, pos + 1)));
                }
                if lowered.len() > 2 && lowered.starts_with("-c") {
                    return Some(Nested::Command(attached(arg, args, pos)));
                }
            }
            if is_pwsh && !arg.starts_with('-') && !arg.starts_with('/') {
                return Some(Nested::Command(nested_from(args, pos)));
            }
        }
        None
    }

    enum Nested {
        Command(String),
        Encoded,
    }

    fn evaluate_segment(segment: &str) -> Verdict {
        let (cleaned, output_redirs, input_redirs) = strip_redirections(segment);
        for target in &output_redirs {
            if is_db_target(target) {
                return Verdict::deny(
                    "Redirecting output over state.sqlite3 or sidecars is blocked.",
                );
            }
            if is_secret_target(target) {
                return Verdict::deny("Redirecting output over live credential files is blocked.");
            }
        }
        if input_redirs.iter().any(|t| is_secret_target(t)) {
            return Verdict::deny(
                "Redirecting input from live credential files (.env / weibo_storage_state / .gphotos_session) is blocked.",
            );
        }
        let unwrapped = unwrap_ps_prefix(&cleaned);
        // Generic .NET static-call guard: `[Type]::Member(...)` touching
        // protected targets or dumping the environment.
        if unwrapped.contains("::") {
            let lowered = unwrapped.to_ascii_lowercase();
            if mentions_db(unwrapped)
                || mentions_secret(unwrapped)
                || lowered.contains("getenvironmentvariables")
            {
                return Verdict::deny(
                    "Invoking .NET APIs on state.sqlite3 or live credentials is blocked.",
                );
            }
        }
        let raw_tokens = tokenize(unwrapped);
        let mut start = 0usize;
        while start < raw_tokens.len() {
            let (tok, quoted) = &raw_tokens[start];
            let is_assign = !quoted
                && tok.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty()
                        && key
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
            if !is_assign {
                break;
            }
            start += 1;
        }
        let tokens = &raw_tokens[start..];
        if tokens.is_empty() {
            return Verdict::allow();
        }
        let mut verb = verb_name(&tokens[0].0);
        let mut args: Vec<String> = tokens[1..].iter().map(|(tok, _)| tok.clone()).collect();
        if verb == "uv" {
            // shortcut: uv retired, deny protected targets only (over-blocks benign
            // `uv run ... stats --db`), restore unwrapping if uv returns.
            let joined = args.join(" ").to_ascii_lowercase();
            if joined.contains("state.sqlite3") || mentions_secret(&joined) {
                return Verdict::deny(
                    "Running protected state or live credential targets via 'uv' is blocked.",
                );
            }
            if let Some(v) = wipe_verdict(&args).filter(|_| joined.contains("reset-account")) {
                return v;
            }
        } else if verb == "cargo"
            && let Some(inner) = unwrap_cargo_run(&args)
        {
            "weibo2gphotos".clone_into(&mut verb);
            args = inner;
        }
        if verb == "git" {
            return evaluate_git(&args);
        }
        if let Some(nested) = extract_nested(&verb, &args) {
            return match nested {
                Nested::Command(inner) => evaluate_command_line(&inner),
                Nested::Encoded => Verdict::deny(
                    "Encoded PowerShell commands are blocked by safety hook; pass plain commands.",
                ),
            };
        }
        if let Some(v) = check_fs_verbs(&verb, &args) {
            return v;
        }
        if verb == "weibo2gphotos" {
            return evaluate_weibo2gphotos(&args);
        }
        if is_python(&verb) || matches!(verb.as_str(), "node" | "nodejs" | "perl" | "ruby") {
            for code in inline_codes(&verb, &args) {
                if let Some(v) = evaluate_inline(&verb, code) {
                    return v;
                }
            }
        }
        Verdict::allow()
    }

    fn check_heredoc(command: &str) -> Option<Verdict> {
        let heredoc = HEREDOC_RE.find(command)?;
        let before = command.get(..heredoc.start())?;
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let header = before.get(line_start..)?.to_ascii_lowercase();
        let has_interp = header.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| {
            t.starts_with("python")
                || matches!(
                    t,
                    "node" | "nodejs" | "perl" | "ruby" | "sh" | "bash" | "pwsh" | "powershell"
                )
        });
        if !has_interp {
            return None;
        }
        let body = command.get(heredoc.end()..)?;
        if mentions_db(body) {
            return Some(Verdict::deny(
                "Heredoc scripts passed to an interpreter that touch state.sqlite3 are blocked; use CLI maintenance commands.",
            ));
        }
        if mentions_secret(body) {
            return Some(Verdict::deny(
                "Heredoc scripts passed to an interpreter that read live credentials are blocked.",
            ));
        }
        None
    }

    /// Evaluate a full shell command line, preferring `deny` over `force_ask` over `allow`.
    #[must_use]
    pub fn evaluate_command_line(command: &str) -> Verdict {
        let normalized = normalize_continuations(command);
        if let Some(v) = check_heredoc(&normalized) {
            return v;
        }
        let mut force_ask: Option<Verdict> = None;
        let mut destructive_sink = false;
        for segment in split_segments(&normalized) {
            let verdict = evaluate_segment(&segment);
            match verdict.decision {
                Decision::Deny => return verdict,
                Decision::ForceAsk if force_ask.is_none() => force_ask = Some(verdict),
                _ => {}
            }
            if !destructive_sink {
                let toks = tokenize(unwrap_ps_prefix(&segment));
                if let Some((first, _)) = toks.first() {
                    let verb = verb_name(first);
                    destructive_sink = verb_in(DESTRUCTIVE, &verb)
                        || verb_in(COPY_VERBS, &verb)
                        || verb_in(PRINT_VERBS, &verb);
                }
            }
        }
        // Piping protected material into a destructive/copy/print sink can
        // overwrite or exfiltrate it even when each segment reads benign.
        let mut piped = false;
        let mut idx = 0usize;
        while idx < normalized.len() {
            if let Some((next, _)) = scan_quoted(&normalized, idx) {
                idx = next;
                continue;
            }
            if normalized.as_bytes()[idx] == b'|' {
                piped = true;
                break;
            }
            idx += normalized
                .get(idx..)
                .and_then(|s| s.chars().next())
                .map_or(1, char::len_utf8);
        }
        if piped && destructive_sink && (mentions_db(&normalized) || mentions_secret(&normalized)) {
            return Verdict::deny(
                "Piping state.sqlite3 or live credential files into another command is blocked.",
            );
        }
        force_ask.unwrap_or_else(Verdict::allow)
    }

    #[derive(Clone, Copy)]
    enum ToolKind {
        Command,
        Patch,
        FileWrite,
        FileRead,
    }

    fn tool_kind(name: &str) -> Option<ToolKind> {
        match name {
            "apply_patch" => Some(ToolKind::Patch),
            "run_command" | "shell" | "bash" | "powershell" | "pwsh" | "execute" => {
                Some(ToolKind::Command)
            }
            "write_file"
            | "edit_file"
            | "write"
            | "edit"
            | "multiedit"
            | "multi_edit"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content" => Some(ToolKind::FileWrite),
            "read_file" | "read" | "view_file" | "grep" | "glob" => Some(ToolKind::FileRead),
            _ => None,
        }
    }

    /// Evaluate a typed `PreToolUse` payload and return its decision verdict.
    #[must_use]
    pub fn evaluate_hook_payload(payload: &HookPayload) -> Verdict {
        let (name, args) = match payload.tool_call.as_ref() {
            Some(call) => (call.name.as_deref(), call.args.as_ref()),
            None => (payload.tool_name.as_deref(), payload.tool_input.as_ref()),
        };
        let Some(name) = name.filter(|name| !name.trim().is_empty()) else {
            return Verdict::force_ask(
                "Hook payload is missing a tool name; confirm before proceeding.",
            );
        };
        let Some(kind) = tool_kind(&name.trim().to_ascii_lowercase()) else {
            return Verdict::force_ask(format!(
                "Unknown tool '{name}' reached the guard hook without a mapped policy; confirm before proceeding."
            ));
        };
        let Some(args) = args else {
            return Verdict::force_ask(format!(
                "Tool '{name}' payload is missing arguments; confirm before proceeding."
            ));
        };
        match kind {
            ToolKind::Command => {
                let command = args.command_line.as_deref().unwrap_or("");
                if command.trim().is_empty() {
                    Verdict::force_ask(format!(
                        "Shell tool '{name}' payload is missing a command; confirm before proceeding."
                    ))
                } else {
                    evaluate_command_line(command)
                }
            }
            ToolKind::Patch => evaluate_patch(args.command_line.as_deref().unwrap_or_default()),
            ToolKind::FileWrite => evaluate_write_path(args.path.as_deref().unwrap_or_default()),
            ToolKind::FileRead => evaluate_read_tool(args),
        }
    }

    /// Evaluate raw JSON string from stdin, defaulting to `allow` on empty JSON.
    #[must_use]
    pub fn evaluate_hook_json_str(raw: &str) -> Verdict {
        if raw.trim().is_empty() {
            return Verdict::allow();
        }
        match serde_json::from_str::<HookPayload>(raw) {
            Ok(payload) => evaluate_hook_payload(&payload),
            Err(_) => Verdict::force_ask("Malformed hook payload JSON; confirm before proceeding."),
        }
    }

    /// Read hook payload JSON from stdin and write the decision JSON to stdout.
    #[must_use]
    #[expect(
        clippy::print_stdout,
        reason = "guard-hook JSON decision stdout output"
    )]
    pub fn run_guard_hook_stdio() -> i32 {
        let mut raw = String::new();
        let _ = io::stdin().read_to_string(&mut raw);
        let verdict = evaluate_hook_json_str(&raw);
        if let Ok(json) = serde_json::to_string(&verdict) {
            println!("{json}");
        }
        0
    }
}
