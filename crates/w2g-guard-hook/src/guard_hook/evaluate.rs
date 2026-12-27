use super::path_rules::{
    check_fs_verbs, evaluate_patch, evaluate_read_tool, evaluate_write_path, is_db_target,
    is_secret_target, mentions_db, mentions_secret,
};
use super::shell_rules::{
    COPY_VERBS, DESTRUCTIVE, HEREDOC_RE, Nested, PRINT_VERBS, evaluate_git, evaluate_inline,
    evaluate_weibo2gphotos, extract_nested, inline_codes, is_python, normalize_continuations,
    scan_quoted, split_segments, strip_redirections, tokenize, unwrap_cargo_run, unwrap_ps_prefix,
    verb_in, verb_name, wipe_verdict,
};
use super::{Decision, HookPayload, Verdict};

fn evaluate_segment(segment: &str) -> Verdict {
    let (cleaned, output_redirs, input_redirs) = strip_redirections(segment);
    for target in &output_redirs {
        if is_db_target(target) {
            return Verdict::deny("Redirecting output over state.sqlite3 or sidecars is blocked.");
        }
        if is_secret_target(target) {
            return Verdict::deny("Redirecting output over live credential files is blocked.");
        }
    }
    if input_redirs.iter().any(|t| is_secret_target(t)) {
        return Verdict::deny("Redirecting input from live credential files is blocked.");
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
