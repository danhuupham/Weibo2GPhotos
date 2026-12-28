use std::sync::LazyLock;

use regex::Regex;

use super::Verdict;
use super::library::Library;
use super::path_rules::mentions_secret;

macro_rules! lazy_re {
    ($pat:literal) => {
        LazyLock::new(|| w2g_core::compile_regex($pat))
    };
}

static PYTHON_DESTRUCTIVE_RE: LazyLock<Regex> = lazy_re!(
    r#"(?i)(?:\.(?:unlink|rmtree|rename|truncate|write_bytes|write_text)\s*\(|\bos\.(?:remove|unlink|rename|replace|truncate|system|popen)\b|\bsubprocess\.\w+|\bshutil\.(?:rmtree|move)\b|\bPath\([^)]*\)\.replace\s*\(|\bPath\([^)]*\)\.open\s*\(\s*(?:[^)]*,\s*mode\s*=\s*|mode\s*=\s*)?['"][rwxabt+u]*[wax+][rwxabt+u]*['"]|\bopen\s*\([^),]*,\s*(?:[^)]*,\s*mode\s*=\s*|mode\s*=\s*)?['"][rwxabt+u]*[wax+][rwxabt+u]*['"]|\bopen\s*\([^)]*mode\s*=\s*['"][rwxabt+u]*[wax+][rwxabt+u]*['"][^)]*)"#
);

static INLINE_DESTRUCTIVE_RE: LazyLock<Regex> = lazy_re!(
    r#"(?i)(?:unlink(?:sync)?|rm(?:sync|dir(?:sync)?)|writefile(?:sync)?|appendfile(?:sync)?|truncate(?:sync)?|rename(?:sync)?|copyfile(?:sync)?|createwritestream|file\.(?:delete|write|open|rename)|io\.write|open\s*\([^)]*['"][wa]|system\s*\(|exec(?:sync|file)?\s*\(|spawn(?:sync)?\s*\(|popen)"#
);

static SECRET_FILE_READ_RE: LazyLock<Regex> = lazy_re!(
    r"(?i)(\bopen\s*\(|\bread_text\b|\bread_bytes\b|readFile|createReadStream|openSync|readSync|copyfile|shutil\s*\.\s*copy\w*|File\s*\.\s*(?:read|open|new)\b|IO\s*\.\s*read\b|\breadlines?\b|\bslurp\b|\.\s*read\s*\()"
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

pub(super) static SECRET_ENV_VAR_RE: LazyLock<Regex> = lazy_re!(
    r"(?i)(?:\$env:(?:GP_AUTH_DATA|WEIBO_COOKIE)|\$(?:GP_AUTH_DATA|WEIBO_COOKIE)|\$\{(?:GP_AUTH_DATA|WEIBO_COOKIE)\}|%(?:GP_AUTH_DATA|WEIBO_COOKIE)%)"
);

pub(super) static HEREDOC_RE: LazyLock<Regex> =
    lazy_re!(r#"<<-?\s*['"]?[A-Za-z_][A-Za-z0-9_]*['"]?\s*(?:\r?\n|$)"#);

static REDIRECTION_RE: LazyLock<Regex> =
    lazy_re!(r#"^(?:(\d*>>?)|(<))\s*("[^"]+"|'[^']+'|[^\s;&|<)]+)"#);

static PS_ASSIGN_RE: LazyLock<Regex> =
    lazy_re!(r"^(?:\$(?:[A-Za-z_][A-Za-z0-9_]*:)?[A-Za-z_][A-Za-z0-9_]*)\s*=\s*");

pub(super) const REMOVE_OR_MOVE: &str =
    "rm rmdir del erase ri remove-item mv move mi move-item ren rename rename-item rni rd unlink";
pub(super) const WRITE_VERBS: &str = "add-content ac clear-content clc clear-item ci set-content sc set-item si out-file tee tee-object new-item ni tar truncate shred";
pub(super) const COPY_VERBS: &str = "cp copy copy-item cpi xcopy robocopy";
pub(super) const READ_VERBS: &str = "cat gc get-content type more less head tail bat clip sed awk get-item gi get-childitem gci dir ls";
pub(super) const SEARCH_VERBS: &str = "rg grep findstr select-string sls";
pub(super) const PRINT_VERBS: &str = "echo write-output write-host printenv print";
pub(super) const SEARCH_SKIP_FLAGS: &str = "--glob --iglob --type --type-not --after-context --before-context --context -context --max-count --max-depth --max-columns --max-filesize --threads --color --colors --engine --pre --pre-glob --encoding -encoding --exclude -exclude --exclude-dir --include -include --sort --sortr --field-match-separator --path-separator --replace --label";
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

pub(super) fn verb_in(list: &str, verb: &str) -> bool {
    list.split_whitespace().any(|word| word == verb)
}

pub(super) fn verb_name(token: &str) -> String {
    let name = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .trim_matches(['"', '\''])
        .replace('`', "")
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

pub(super) fn split_flag_value(arg: &str) -> Option<(&str, &str)> {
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

pub(super) fn arg_candidate(arg: &str) -> &str {
    if !arg.starts_with('-') {
        return arg;
    }
    split_flag_value(arg).map_or("", |(_, val)| val)
}

pub(super) fn scan_quoted(text: &str, index: usize) -> Option<(usize, String)> {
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
                Some(rel) => Some((body_start + rel + close.len(), tail.get(..rel)?.to_owned())),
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

pub(super) fn normalize_continuations(command: &str) -> String {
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

pub(super) fn split_segments(command: &str) -> Vec<(String, bool)> {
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
                    segments.push((trimmed.to_owned(), false));
                }
                current.clear();
                index += 1;
            }
            b'|' => {
                let pipe = bytes.get(index + 1) != Some(&b'|');
                if !pipe {
                    index += 1;
                }
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    segments.push((trimmed.to_owned(), pipe));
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
        segments.push((trimmed.to_owned(), false));
    }
    segments
}

pub(super) fn tokenize(segment: &str) -> Vec<(String, bool)> {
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

pub(super) fn strip_redirections(segment: &str) -> (String, Vec<String>, Vec<String>) {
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

pub(super) fn unwrap_ps_prefix(mut segment: &str) -> &str {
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

pub(super) fn evaluate_git(lib: &Library, args: &[String]) -> Verdict {
    let mut git = lib.clone();
    let mut iter = args.iter();
    let mut subcommand = String::new();
    while let Some(arg) = iter.next() {
        if matches!(arg.as_str(), "-C" | "--work-tree") {
            if let Some(dir) = iter.next() {
                git.cwd = git.path(dir);
            }
        } else if matches!(arg.as_str(), "-c" | "--git-dir") {
            iter.next();
        } else if !arg.starts_with('-') {
            subcommand = arg.to_ascii_lowercase();
            break;
        }
    }
    let rest: Vec<&str> = iter.map(String::as_str).collect();
    let short_f = |a: &&str| {
        a.starts_with('-') && !a.starts_with("--") && a.get(1..).is_some_and(|s| s.contains('f'))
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
        let targets = rest
            .iter()
            .filter(|a| !a.starts_with('-'))
            .collect::<Vec<_>>();
        if targets.is_empty() || targets.iter().any(|p| git.contains_data(p)) {
            return Verdict::deny(
                "Unscoped git clean or removal of live library files is blocked.",
            );
        }
    }
    if matches!(subcommand.as_str(), "rm" | "checkout" | "restore" | "mv")
        && rest
            .iter()
            .any(|a| !a.starts_with('-') && git.contains_data(a))
    {
        return Verdict::deny(format!(
            "'git {subcommand}' overwriting or removing live library files is blocked."
        ));
    }
    Verdict::allow()
}

pub(super) fn is_python(verb: &str) -> bool {
    matches!(verb, "python" | "python3" | "pythonw" | "py") || verb.starts_with("python3.")
}

pub(super) fn inline_codes<'a>(verb: &str, args: &'a [String]) -> Vec<&'a str> {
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

pub(super) fn evaluate_inline(lib: &Library, verb: &str, code: &str) -> Option<Verdict> {
    let destructive = if is_python(verb) {
        PYTHON_DESTRUCTIVE_RE.is_match(code)
    } else {
        INLINE_DESTRUCTIVE_RE.is_match(code)
    };
    if destructive && lib.mentions(code, false) {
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
    if mentions_secret(lib, code) && (reads_secret || !presence_only(code)) {
        return Some(Verdict::deny(
            "Inline script reading live credentials (GP_AUTH_DATA / WEIBO_COOKIE) is blocked.",
        ));
    }
    None
}

pub(super) fn wipe_verdict(args: &[String]) -> Option<Verdict> {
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

pub(super) fn evaluate_weibo2gphotos(args: &[String]) -> Verdict {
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

pub(super) fn unwrap_cargo_run(args: &[String]) -> Option<Vec<String>> {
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

pub(super) fn extract_nested(verb: &str, args: &[String]) -> Option<Nested> {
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
        if is_cmd && lowered.len() > 2 && (lowered.starts_with("/c") || lowered.starts_with("/k")) {
            return Some(Nested::Command(attached(arg, args, pos)));
        }
        if !is_pwsh && !is_cmd {
            if lowered == "-c" {
                return (pos + 1 < args.len()).then(|| Nested::Command(nested_from(args, pos + 1)));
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

pub(super) enum Nested {
    Command(String),
    Encoded,
}
