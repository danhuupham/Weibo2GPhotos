use super::library::Library;
use super::path_rules::{
    check_fs_verbs, evaluate_patch, evaluate_read_tool, evaluate_write_path, mentions_secret,
};
use super::shell_rules::{
    COPY_VERBS, HEREDOC_RE, Nested, PRINT_VERBS, REMOVE_OR_MOVE, WRITE_VERBS, evaluate_git,
    evaluate_inline, evaluate_weibo2gphotos, extract_nested, inline_codes, is_python,
    normalize_continuations, split_segments, strip_redirections, tokenize, unwrap_cargo_run,
    unwrap_ps_prefix, verb_in, verb_name, wipe_verdict,
};
use super::{Decision, HookPayload, Verdict};

fn evaluate_segment(lib: &mut Library, segment: &str) -> Verdict {
    let (cleaned, output_redirs, input_redirs) = strip_redirections(segment);
    let unwrapped = unwrap_ps_prefix(&cleaned);
    // Generic .NET static-call guard: `[Type]::Member(...)` touching
    // protected targets or dumping the environment.
    if unwrapped.contains("::") {
        let lowered = unwrapped.to_ascii_lowercase();
        if lib.mentions(unwrapped, false)
            || mentions_secret(lib, unwrapped)
            || lowered.contains("getenvironmentvariables")
        {
            return Verdict::deny(
                "Invoking .NET APIs on live library files or credentials is blocked.",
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
    let mut verb = tokens
        .first()
        .map_or_else(String::new, |(v, _)| verb_name(v));
    let mut args: Vec<String> = tokens.iter().skip(1).map(|(tok, _)| tok.clone()).collect();
    if verb == "cargo"
        && let Some(inner) = unwrap_cargo_run(&args)
    {
        "weibo2gphotos".clone_into(&mut verb);
        args = inner;
    }
    let is_app = matches!(verb.as_str(), "weibo2gphotos" | "weibo2gphotos-studio");
    if is_app {
        lib.add_cli_paths(&args);
    }
    if output_redirs.iter().any(|target| lib.protected(target)) {
        return Verdict::deny("Redirecting output over live library files is blocked.");
    }
    if input_redirs.iter().any(|t| lib.secret(t)) {
        return Verdict::deny("Redirecting input from live credential files is blocked.");
    }
    if verb == "uv" {
        // shortcut: uv retired, deny protected targets only (over-blocks benign
        // `uv run ... stats --db`), restore unwrapping if uv returns.
        let joined = args.join(" ");
        if lib.mentions(&joined, false) || mentions_secret(lib, &joined) {
            return Verdict::deny(
                "Running protected state or live credential targets via 'uv' is blocked.",
            );
        }
        if let Some(v) =
            wipe_verdict(&args).filter(|_| joined.to_ascii_lowercase().contains("reset-account"))
        {
            return v;
        }
    }
    if verb == "git" {
        return evaluate_git(lib, &args);
    }
    if let Some(nested) = extract_nested(&verb, &args) {
        return match nested {
            Nested::Command(inner) => evaluate_shell(&mut lib.clone(), &inner),
            Nested::Encoded => Verdict::deny(
                "Encoded PowerShell commands are blocked by safety hook; pass plain commands.",
            ),
        };
    }
    if let Some(v) = check_fs_verbs(lib, &verb, &args) {
        return v;
    }
    if matches!(verb.as_str(), "cd" | "chdir" | "set-location")
        && let Some(dir) = args.iter().find(|a| !a.starts_with('-'))
    {
        lib.change_dir(dir);
    }
    if is_app {
        return evaluate_weibo2gphotos(&args);
    }
    if is_python(&verb) || matches!(verb.as_str(), "node" | "nodejs" | "perl" | "ruby") {
        for code in inline_codes(&verb, &args) {
            if let Some(v) = evaluate_inline(lib, &verb, code) {
                return v;
            }
        }
    }
    Verdict::allow()
}

fn check_heredoc(lib: &Library, command: &str) -> Option<Verdict> {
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
    if lib.mentions(body, false) {
        return Some(Verdict::deny(
            "Heredoc scripts passed to an interpreter that touch live library files are blocked; use CLI maintenance commands.",
        ));
    }
    if mentions_secret(lib, body) {
        return Some(Verdict::deny(
            "Heredoc scripts passed to an interpreter that read live credentials are blocked.",
        ));
    }
    None
}

/// Evaluate a full shell command line, preferring `deny` over `force_ask` over `allow`.
#[must_use]
pub fn evaluate_command_line(command: &str) -> Verdict {
    evaluate_shell(&mut Library::new(None), command)
}

fn evaluate_shell(lib: &mut Library, command: &str) -> Verdict {
    let normalized = normalize_continuations(command);
    if let Some(v) = check_heredoc(lib, &normalized) {
        return v;
    }
    let mut force_ask: Option<Verdict> = None;
    let mut protected_input = false;
    for (segment, pipe) in split_segments(&normalized) {
        let verdict = evaluate_segment(lib, &segment);
        match verdict.decision {
            Decision::Deny => return verdict,
            Decision::ForceAsk if force_ask.is_none() => force_ask = Some(verdict),
            _ => {}
        }
        if protected_input && let Some((first, _)) = tokenize(unwrap_ps_prefix(&segment)).first() {
            let verb = verb_name(first);
            if verb_in(REMOVE_OR_MOVE, &verb)
                || verb_in(WRITE_VERBS, &verb)
                || verb_in(COPY_VERBS, &verb)
                || verb_in(PRINT_VERBS, &verb)
            {
                return Verdict::deny(
                    "Piping live library files into a modifying or printing command is blocked.",
                );
            }
        }
        protected_input = pipe
            && (protected_input || lib.mentions(&segment, false) || mentions_secret(lib, &segment));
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
    let mut lib = Library::new(args.cwd.as_deref().or(payload.cwd.as_deref()));
    match kind {
        ToolKind::Command => {
            let command = args.command_line.as_deref().unwrap_or("");
            if command.trim().is_empty() {
                Verdict::force_ask(format!(
                    "Shell tool '{name}' payload is missing a command; confirm before proceeding."
                ))
            } else {
                evaluate_shell(&mut lib, command)
            }
        }
        ToolKind::Patch => evaluate_patch(&lib, args.command_line.as_deref().unwrap_or_default()),
        ToolKind::FileWrite => evaluate_write_path(&lib, args.path.as_deref().unwrap_or_default()),
        ToolKind::FileRead => evaluate_read_tool(&lib, args),
    }
}

#[cfg(test)]
mod location_tests {
    use super::*;
    use crate::guard_hook::library::LocationEnv;

    #[test]
    fn changes_of_directory_keep_both_selected_library_targets() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        for dir in [&first, &second] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("config.toml"), "").unwrap();
        }
        let mut lib = Library::with_env(&first, LocationEnv::default());
        assert_eq!(
            evaluate_segment(&mut lib, "cd ../second").decision,
            Decision::Allow
        );
        assert!(lib.protected("state.sqlite3"));
        assert!(lib.protected("../first/state.sqlite3"));
        assert!(!lib.protected("../unselected/state.sqlite3"));
    }

    #[cfg(unix)]
    #[test]
    fn default_config_symlink_registers_its_resolved_lock() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let target = temp.path().join("settings.toml");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, home.join("config.toml")).unwrap();
        let lib = Library::with_env(&home, LocationEnv::default());
        assert!(lib.protected("../settings.toml"));
        assert!(lib.protected("../.settings.toml.lock"));
        assert!(!lib.protected("unrelated/.settings.toml.lock"));
    }

    #[test]
    fn custom_config_registers_its_own_sibling_lock() {
        let temp = tempfile::tempdir().unwrap();
        let mut lib = Library::with_env(temp.path(), LocationEnv::default());
        lib.add_cli_paths(&["--config".into(), "nested/.custom.toml".into()]);
        assert!(lib.protected("nested/.custom.toml"));
        assert!(lib.protected("nested/.custom.toml.lock"));
        assert!(!lib.protected("elsewhere/.custom.toml.lock"));
    }
}
