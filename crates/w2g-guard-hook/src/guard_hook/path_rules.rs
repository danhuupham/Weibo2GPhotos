use super::library::Library;
use super::shell_rules::{
    COPY_VERBS, PRINT_VERBS, READ_VERBS, REMOVE_OR_MOVE, SEARCH_SKIP_FLAGS, SEARCH_VERBS,
    SECRET_ENV_VAR_RE, WRITE_VERBS, arg_candidate, split_flag_value, verb_in,
};
use super::{Decision, HookToolArgs, Verdict};

pub(super) fn mentions_secret(lib: &Library, text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    lowered.contains("gp_auth_data") || lowered.contains("weibo_cookie") || lib.mentions(text, true)
}

pub(super) fn evaluate_write_path(lib: &Library, raw_path: &str) -> Verdict {
    if raw_path.trim().is_empty() {
        return Verdict::force_ask(
            "File tool payload is missing a path; confirm before proceeding.",
        );
    }
    if lib.protected(raw_path) {
        return Verdict::deny(
            "Direct edits to live library files are blocked. Use the app or CLI.",
        );
    }
    Verdict::allow()
}

// Only headers name targets. A documentation edit can mention protected paths in its body.
pub(super) fn evaluate_patch(lib: &Library, patch: &str) -> Verdict {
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
        let verdict = evaluate_write_path(lib, target.trim());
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

pub(super) fn evaluate_read_tool(lib: &Library, args: &HookToolArgs) -> Verdict {
    let raw_path = args.path.as_deref().unwrap_or("");
    let pattern = args.pattern.as_deref().unwrap_or("");
    if !pattern.is_empty() && lib.protected(raw_path) {
        return Verdict::deny(
            "Searching live credential files or the state database for secret values is blocked; scope searches to source or docs paths.",
        );
    }
    if raw_path.trim().is_empty() {
        return if pattern.is_empty() {
            Verdict::force_ask("Read tool payload is missing a path; confirm before proceeding.")
        } else {
            Verdict::allow()
        };
    }
    if lib.secret(raw_path) {
        return Verdict::deny("Reading live credential files is blocked.");
    }
    Verdict::allow()
}

fn copy_destinations(verb: &str, args: &[String]) -> Vec<String> {
    let is_dest = |flag: &str| {
        matches!(
            flag.to_ascii_lowercase().as_str(),
            "-destination" | "--destination" | "-target" | "--target" | "--target-directory" | "-t"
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

fn targets(raw: &str) -> impl Iterator<Item = &str> {
    // PowerShell accepts both a comma-separated list and a quoted filename with commas.
    std::iter::once(raw).chain(raw.split(',').filter(move |part| *part != raw))
}

fn check_secret_search(lib: &Library, verb: &str, args: &[String]) -> Option<Verdict> {
    let is_pattern = |arg: &str, lower: &str| {
        arg == "-e" || matches!(lower, "--regexp" | "-pattern" | "--pattern")
    };
    let is_file_flag = |arg: &str, lower: &str| arg == "-f" || lower == "--file";
    let is_path_flag = |lower: &str| {
        matches!(
            lower,
            "-path" | "--path" | "-literalpath" | "--literalpath" | "-lp" | "-pspath" | "--pspath"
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
        .any(|t| targets(t).any(|p| lib.secret(p)))
    {
        return Some(Verdict::deny("Searching live credential files is blocked."));
    }
    None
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

fn check_tar(lib: &Library, verb: &str, args: &[String]) -> Option<Verdict> {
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
    if (dirs.is_empty() && lib.contains_data(".")) || dirs.iter().any(|d| lib.contains_data(d)) {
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

pub(super) fn check_fs_verbs(lib: &Library, verb: &str, args: &[String]) -> Option<Verdict> {
    if let Some(v) = check_tar(lib, verb, args) {
        return Some(v);
    }
    if verb == "dd" {
        for arg in args {
            if arg.to_ascii_lowercase().starts_with("of=")
                && let Some(target) = arg.get(3..)
                && lib.protected(target)
            {
                return Some(Verdict::deny(
                    "Writing state.sqlite3 or live credential files via 'dd of=' is blocked.",
                ));
            }
        }
    }
    let paths = || {
        args.iter()
            .flat_map(|a| targets(arg_candidate(a)))
            .filter(|p| !p.is_empty())
    };
    if verb == "sqlite3"
        && !args
            .iter()
            .any(|a| matches!(a.as_str(), "-readonly" | "--readonly"))
        && paths().any(|p| lib.protected(p))
    {
        return Some(Verdict::deny(
            "Use sqlite3 -readonly for live library queries.",
        ));
    }
    if (verb_in(REMOVE_OR_MOVE, verb) && paths().any(|p| lib.contains_data(p)))
        || (verb_in(WRITE_VERBS, verb) && paths().any(|p| lib.protected(p)))
    {
        return Some(Verdict::deny(format!(
            "Command '{verb}' could modify live library files."
        )));
    }
    if verb_in(COPY_VERBS, verb)
        && copy_destinations(verb, args).iter().any(|dest| {
            // A directory destination keeps the source filename.
            lib.protected(dest)
                || (lib.path(dest).is_dir()
                    && paths().any(|src| {
                        let name = src.rsplit(['/', '\\']).next().unwrap_or(src);
                        lib.protected(&format!("{dest}/{name}"))
                    }))
        })
    {
        return Some(Verdict::deny(
            "Overwriting live library files via copy is blocked.",
        ));
    }
    if (verb_in(READ_VERBS, verb) || verb_in(COPY_VERBS, verb))
        && paths().any(|p| lib.secret(p) || is_env_namespace(p))
    {
        return Some(Verdict::deny(
            "Reading or copying live credential files is blocked.",
        ));
    }
    if verb_in(SEARCH_VERBS, verb) {
        return check_secret_search(lib, verb, args);
    }
    check_env_dump(verb, args)
}
