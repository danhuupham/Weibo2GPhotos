//! CLI presentation, CJK column alignment, and stdio runners for `find-uid` and `weibo-follow`.

use std::io::Write;
use std::time::Duration;

use unicode_width::UnicodeWidthStr;
use w2g_core::config::AlbumUidMap;
use w2g_core::config_profiles::parse_csv_values;
use w2g_weibo::client::WeiboClient;
use w2g_weibo::find_uid::{
    DEFAULT_FIND_UID_LIMIT, DEFAULT_POST_SEARCH_LIMIT, FindUidErrorRecord, FindUidPostSearchEntry,
    FindUidReport, FindUidRequest, FindUidSearchEntry, FindUidUidEntry, MAX_POST_SEARCH_LIMIT,
    lookup_find_uid, normalize_queries, post_match_record, single_line,
};
use w2g_weibo::models::{User, VerificationKind, WeiboError};
use w2g_weibo::weibo_follow::{
    CsrfFailure, FollowCheckEvent, FollowErrorRecord, MAX_FOLLOWS_PER_RUN, WeiboFollowOutcome,
    WeiboFollowReport, WeiboFollowRequest, check_and_follow, select_uids,
};

use crate::formatting::format_u64;

const NAME_COLUMN_WIDTH: usize = 24;
const DESCRIPTION_MAX_LEN: usize = 60;
const POST_MATCH_PREVIEW_CHARS: usize = 200;
const WEIBO_LOGIN_HINT: &str = "Configure WEIBO_COOKIE in Settings -> Connections, run 'weibo2gphotos auth set weibo-cookie', or set the WEIBO_COOKIE environment variable.";

/// CLI options for `find-uid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindUidCliOptions {
    pub queries: Vec<String>,
    pub uids: Vec<String>,
    pub limit: usize,
    pub org_only: bool,
    pub post_keywords: Vec<String>,
    pub post_limit: usize,
    pub as_json: bool,
}

impl Default for FindUidCliOptions {
    fn default() -> Self {
        Self {
            queries: Vec::new(),
            uids: Vec::new(),
            limit: DEFAULT_FIND_UID_LIMIT,
            org_only: false,
            post_keywords: Vec::new(),
            post_limit: DEFAULT_POST_SEARCH_LIMIT,
            as_json: false,
        }
    }
}

/// Resolve the `--post-limit` option to its effective scan cap (default 200, clamped 1..=1000).
#[must_use]
pub fn resolve_post_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_POST_SEARCH_LIMIT)
        .clamp(1, MAX_POST_SEARCH_LIMIT)
}

impl FindUidCliOptions {
    /// Convert CLI options into a headless [`FindUidRequest`].
    #[must_use]
    pub fn to_request(&self) -> FindUidRequest {
        FindUidRequest {
            queries: self.queries.clone(),
            uids: self.uids.clone(),
            limit: self.limit,
            org_only: self.org_only,
            post_keywords: self.post_keywords.clone(),
            post_limit: self.post_limit.clamp(1, MAX_POST_SEARCH_LIMIT),
        }
    }
}

/// CLI options for `weibo-follow`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WeiboFollowCliOptions {
    pub uids: Vec<String>,
    pub albums: Vec<String>,
    pub follow: bool,
    pub limit: Option<usize>,
    pub as_json: bool,
}

/// Return the terminal column width of `text`, treating CJK characters as width 2
/// and skipping zero-width formatting/variation characters.
#[must_use]
pub fn display_width(text: &str) -> usize {
    text.width()
}

/// Pad `text` on the right with spaces to reach at least `width` display columns.
#[must_use]
pub fn pad_display(text: &str, width: usize) -> String {
    let padding = width.saturating_sub(display_width(text));
    format!("{text}{}", " ".repeat(padding))
}

/// Format one Weibo account as a single CJK-aligned terminal line.
#[must_use]
pub fn format_user(user: &User, albums: &AlbumUidMap) -> String {
    let screen_name = pad_display(&single_line(&user.screen_name), NAME_COLUMN_WIDTH);
    let followers = format!("{:>10} followers", format_u64(user.followers_count));
    let mut parts = vec![format!("{:>12}", user.id), screen_name, followers];

    let verified_reason = single_line(&user.verified_reason);
    match (user.verification, verified_reason.is_empty()) {
        (VerificationKind::None, false) => parts.push(verified_reason),
        (VerificationKind::None, true) => {}
        (kind, false) => parts.push(format!("[{kind}] {verified_reason}")),
        (kind, true) => parts.push(format!("[{kind}]")),
    }

    let description = single_line(&user.description);
    if !description.is_empty() {
        let truncated: String = description.chars().take(DESCRIPTION_MAX_LEN).collect();
        parts.push(truncated);
    }
    if let Some(album) = albums.get(&user.id) {
        parts.push(format!("[album: {album}]"));
    }
    parts.join("  ")
}

/// Return `true` when `opts` contains neither a search query, a `--uid` target,
/// nor `--search-posts` keywords (keywords without `--uid` are a dedicated
/// error from `lookup_find_uid`, not empty input).
#[must_use]
pub fn has_empty_find_uid_input(opts: &FindUidCliOptions) -> bool {
    normalize_queries(&opts.queries).is_empty()
        && parse_csv_values(&opts.uids).is_empty()
        && parse_csv_values(&opts.post_keywords).is_empty()
}

/// Write the empty-input diagnostic for `find-uid` and return exit code `1`.
pub fn write_empty_find_uid_input(as_json: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let msg = "Give a name to search for, or a --uid to look up.";
    if as_json {
        let _ = writeln!(err, "{msg}");
        let report = FindUidReport {
            uids: Vec::new(),
            searches: Vec::new(),
            post_searches: Vec::new(),
            errors: vec![FindUidErrorRecord {
                target: String::new(),
                error: msg.to_owned(),
            }],
        };
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
    } else {
        let _ = writeln!(out, "{msg}");
    }
    1
}

fn write_empty_weibo_follow_selection(
    as_json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let msg = "No UIDs selected.";
    if as_json {
        let _ = writeln!(err, "{msg}");
        let report = WeiboFollowReport {
            checked: Vec::new(),
            followed: Vec::new(),
            errors: vec![FollowErrorRecord {
                uid: String::new(),
                error: msg.to_owned(),
            }],
            follow_attempts: 0,
            deferred_follows: 0,
            limit_reached: false,
        };
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
    } else {
        let _ = writeln!(out, "{msg}");
    }
    1
}

/// Render a `WeiboClient::build()` initialization error for `find-uid` (preserving `--json` stdout).
pub fn render_find_uid_init_error(
    opts: &FindUidCliOptions,
    init_err: &WeiboError,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if has_empty_find_uid_input(opts) {
        return write_empty_find_uid_input(opts.as_json, out, err);
    }
    if opts.as_json {
        let _ = writeln!(err, "{init_err}");
        if init_err.is_login_required() {
            let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
        }
        let report = FindUidReport {
            uids: Vec::new(),
            searches: Vec::new(),
            post_searches: Vec::new(),
            errors: vec![FindUidErrorRecord {
                target: String::new(),
                error: init_err.to_string(),
            }],
        };
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
    } else {
        let _ = writeln!(err, "Error: {init_err}");
        if init_err.is_login_required() {
            let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
        }
    }
    1
}

/// Render a `WeiboClient::build()` initialization error for `weibo-follow` (preserving `--json` stdout).
pub fn render_weibo_follow_init_error(
    opts: &WeiboFollowCliOptions,
    albums: &AlbumUidMap,
    init_err: &WeiboError,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let req = WeiboFollowRequest {
        uids: opts.uids.clone(),
        albums: opts.albums.clone(),
        follow: opts.follow,
        limit: opts
            .limit
            .or_else(|| opts.follow.then_some(MAX_FOLLOWS_PER_RUN)),
    };
    if select_uids(&req, albums).is_empty() {
        return write_empty_weibo_follow_selection(opts.as_json, out, err);
    }
    if opts.as_json {
        let _ = writeln!(err, "followContent: {init_err}");
        if init_err.is_login_required() {
            let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
        }
        let report = WeiboFollowReport {
            checked: Vec::new(),
            followed: Vec::new(),
            errors: vec![FollowErrorRecord {
                uid: String::new(),
                error: init_err.to_string(),
            }],
            follow_attempts: 0,
            deferred_follows: 0,
            limit_reached: false,
        };
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
    } else {
        let _ = writeln!(err, "Error: {init_err}");
        if init_err.is_login_required() {
            let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
        }
    }
    1
}

/// Run `find-uid` via [`lookup_find_uid`] and format text or JSON output to `out`/`err`.
///
/// Returns CLI exit code (`0` on success, `1` if any lookup/search failed or no input was given).
pub fn run_find_uid_cli(
    client: &WeiboClient,
    opts: &FindUidCliOptions,
    albums: &AlbumUidMap,
    out: &mut dyn Write,
    err: &mut dyn Write,
    sleep: &mut dyn FnMut(Duration),
) -> i32 {
    let req = opts.to_request();
    let outcome = lookup_find_uid(client, &req, sleep);

    if outcome.empty_input {
        return write_empty_find_uid_input(opts.as_json, out, err);
    }

    if opts.as_json {
        for entry in &outcome.uid_entries {
            if let FindUidUidEntry::Error {
                uid,
                error,
                login_required: true,
            } = entry
            {
                let _ = writeln!(err, "{uid}: {error}");
                let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
            }
        }
        for entry in &outcome.search_entries {
            if let FindUidSearchEntry::Error {
                error,
                login_required: true,
                ..
            } = entry
            {
                let _ = writeln!(err, "The search failed: {error}");
                let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
            }
        }
        for entry in &outcome.post_search_entries {
            if let FindUidPostSearchEntry::Error {
                uid,
                error,
                login_required: true,
            } = entry
            {
                let _ = writeln!(err, "{uid}: {error}");
                let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
            }
        }
        let report = outcome.to_report(albums);
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
        return i32::from(outcome.has_failures());
    }

    for entry in &outcome.uid_entries {
        match entry {
            FindUidUidEntry::Found(user) => {
                let _ = writeln!(out, "{}", format_user(user, albums));
            }
            FindUidUidEntry::Error {
                uid,
                error,
                login_required,
            } => {
                let _ = writeln!(out, "{uid}: {error}");
                if *login_required {
                    let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
                }
            }
        }
    }

    for entry in &outcome.search_entries {
        match entry {
            FindUidSearchEntry::Results {
                query,
                users,
                total_found,
            } => {
                if opts.org_only {
                    let _ = writeln!(out, "Search (org): {query}");
                } else {
                    let _ = writeln!(out, "Search: {query}");
                }
                for user in users {
                    let _ = writeln!(out, "{}", format_user(user, albums));
                }
                if *total_found == 0 {
                    let _ = writeln!(out, "No account found. Try the pinyin of the name.");
                }
            }
            FindUidSearchEntry::Error {
                query,
                error,
                login_required,
            } => {
                if opts.org_only {
                    let _ = writeln!(out, "Search (org): {query}");
                } else {
                    let _ = writeln!(out, "Search: {query}");
                }
                let _ = writeln!(out, "The search failed: {error}");
                if *login_required {
                    let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
                }
            }
        }
    }

    render_post_search_text(&outcome.post_search_entries, out);

    i32::from(outcome.has_failures())
}

/// Render `find-uid` post-search entries as text lines on `out`.
fn render_post_search_text(entries: &[FindUidPostSearchEntry], out: &mut dyn Write) {
    for entry in entries {
        match entry {
            FindUidPostSearchEntry::Results {
                uid,
                keywords,
                matches,
                scanned,
            } => {
                let _ = writeln!(out, "Posts (uid={uid}, keywords={}):", keywords.join(", "));
                if matches.is_empty() {
                    let _ = writeln!(out, "No matching posts ({scanned} scanned).");
                }
                for post in matches {
                    let record = post_match_record(uid, post);
                    let text: String = record.text.chars().take(POST_MATCH_PREVIEW_CHARS).collect();
                    let _ = writeln!(out, "{}  {text}", record.url);
                }
            }
            FindUidPostSearchEntry::Error {
                uid,
                error,
                login_required,
            } => {
                if uid.is_empty() {
                    let _ = writeln!(out, "{error}");
                } else {
                    let _ = writeln!(out, "{uid}: {error}");
                }
                if *login_required {
                    let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
                }
            }
        }
    }
}

fn write_weibo_follow_json_stderr(outcome: &WeiboFollowOutcome, err: &mut dyn Write) {
    let mut hinted = false;
    let mut emit_hint = |err: &mut dyn Write| {
        if !hinted {
            let _ = writeln!(err, "{WEIBO_LOGIN_HINT}");
            hinted = true;
        }
    };
    if let Some(ref bulk_err) = outcome.bulk_login_error {
        let _ = writeln!(err, "followContent: {bulk_err}");
        emit_hint(err);
    }
    for event in &outcome.check_events {
        if let FollowCheckEvent::Error {
            uid,
            error,
            login_required: true,
        } = event
        {
            let _ = writeln!(err, "{uid}: {error}");
            emit_hint(err);
        }
    }
    match &outcome.csrf_failure {
        Some(CsrfFailure::Missing) => {
            let _ = writeln!(err, "Could not fetch desktop CSRF token from Weibo.");
        }
        Some(CsrfFailure::LoginRequired(csrf_err)) => {
            let _ = writeln!(err, "followContent: {csrf_err}");
            emit_hint(err);
        }
        Some(CsrfFailure::RequestFailed(csrf_err)) => {
            let _ = writeln!(err, "followContent: {csrf_err}");
        }
        None => {}
    }
    if outcome.follow_login_required {
        emit_hint(err);
    }
}

/// Run `weibo-follow` via [`check_and_follow`] and render TSV or JSON output to `out`/`err`.
///
/// Returns CLI exit code (`0` on success, `1` on errors or empty UID selection).
pub fn run_weibo_follow_cli(
    client: &WeiboClient,
    opts: &WeiboFollowCliOptions,
    albums: &AlbumUidMap,
    out: &mut dyn Write,
    err: &mut dyn Write,
    sleep: &mut dyn FnMut(Duration),
) -> i32 {
    let req = WeiboFollowRequest {
        uids: opts.uids.clone(),
        albums: opts.albums.clone(),
        follow: opts.follow,
        limit: opts
            .limit
            .or_else(|| opts.follow.then_some(MAX_FOLLOWS_PER_RUN)),
    };
    let outcome = check_and_follow(client, &req, albums, sleep);

    if outcome.selected_uids.is_empty() {
        return write_empty_weibo_follow_selection(opts.as_json, out, err);
    }

    if opts.as_json {
        write_weibo_follow_json_stderr(&outcome, err);
        let report = outcome.to_report();
        if let Ok(json_str) = serde_json::to_string_pretty(&report) {
            let _ = writeln!(out, "{json_str}");
        }
        return i32::from(outcome.failed);
    }

    let _ = writeln!(out, "Checking {} UID(s)...", outcome.selected_uids.len());

    if let Some(ref bulk_err) = outcome.bulk_login_error {
        let _ = writeln!(out, "followContent: {bulk_err}");
        let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
        return 1;
    }

    for event in &outcome.check_events {
        match event {
            FollowCheckEvent::Checked(rec) => {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}\t{}",
                    rec.uid,
                    rec.screen_name.as_deref().unwrap_or("-"),
                    rec.state,
                    rec.album.as_deref().unwrap_or("-")
                );
            }
            FollowCheckEvent::Error {
                uid,
                error,
                login_required,
            } => {
                let _ = writeln!(out, "{uid}: {error}");
                if *login_required {
                    let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
                }
            }
        }
    }

    if outcome.limit_reached {
        let limit = opts.limit.unwrap_or(MAX_FOLLOWS_PER_RUN);
        let _ = writeln!(
            out,
            "Reached limit {limit} unfollowed account(s); stopping check early."
        );
    }

    if opts.follow && outcome.unfollowed_count > 0 {
        let scheduled = outcome.unfollowed_count.min(MAX_FOLLOWS_PER_RUN);
        let _ = writeln!(out, "\nFollowing {scheduled} account(s)...");
        let csrf_summary = format!(
            "Followed 0/0 attempted; {} not attempted (max {MAX_FOLLOWS_PER_RUN} per run; re-run to continue).",
            outcome.deferred_follows
        );
        match &outcome.csrf_failure {
            Some(CsrfFailure::Missing) => {
                let _ = writeln!(out, "Could not fetch desktop CSRF token from Weibo.");
                let _ = writeln!(out, "{csrf_summary}");
                return 1;
            }
            Some(CsrfFailure::LoginRequired(csrf_err)) => {
                let _ = writeln!(out, "followContent: {csrf_err}");
                let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
                let _ = writeln!(out, "{csrf_summary}");
                return 1;
            }
            Some(CsrfFailure::RequestFailed(csrf_err)) => {
                let _ = writeln!(out, "followContent: {csrf_err}");
                let _ = writeln!(out, "{csrf_summary}");
                return 1;
            }
            None => {}
        }
        for rec in &outcome.followed {
            if rec.ok {
                let _ = writeln!(out, "{}\tfollowed", rec.uid);
            } else if let Some(ref reason) = rec.error
                && reason != "follow rejected"
            {
                let _ = writeln!(out, "{}\tFAILED ({reason})", rec.uid);
            } else {
                let _ = writeln!(out, "{}\tFAILED", rec.uid);
            }
        }
        let ok_count = outcome.followed.iter().filter(|rec| rec.ok).count();
        let _ = writeln!(
            out,
            "Followed {ok_count}/{} attempted; {} not attempted (max {MAX_FOLLOWS_PER_RUN} per run; re-run to continue).",
            outcome.follow_attempts, outcome.deferred_follows
        );
        if outcome.follow_login_required {
            let _ = writeln!(out, "{WEIBO_LOGIN_HINT}");
        }
    }

    i32::from(outcome.failed)
}
