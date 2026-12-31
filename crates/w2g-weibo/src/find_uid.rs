//! Pure Weibo UID lookup and search service (`find-uid`).

use std::collections::HashSet;
use std::time::Duration;

use serde::Serialize;
use w2g_core::config::AlbumUidMap;
use w2g_core::config_profiles::parse_csv_values;

use crate::client::WeiboClient;
use crate::models::{Post, User, VerificationKind, WeiboError};

/// Delay between consecutive Weibo lookup requests.
pub const FIND_UID_PACE: Duration = Duration::from_millis(500);

/// Default maximum number of results returned per find-uid search.
pub const DEFAULT_FIND_UID_LIMIT: usize = 10;

/// Default maximum number of a profile's posts scanned by `--search-posts` per UID.
pub const DEFAULT_POST_SEARCH_LIMIT: usize = 200;

/// Hard cap for `--post-limit` (each scanned post beyond server-side paging costs pacing time).
pub const MAX_POST_SEARCH_LIMIT: usize = 1000;

/// Error emitted when post keywords are given without a `--uid` target.
pub const POST_SEARCH_REQUIRES_UID: &str = "--search-posts requires --uid";

pub(crate) fn call_with_transport_retry<T>(
    sleep: &mut dyn FnMut(Duration),
    mut op: impl FnMut() -> Result<T, WeiboError>,
) -> Result<T, WeiboError> {
    match op() {
        Err(err) if err.is_transport_error() => {
            sleep(FIND_UID_PACE);
            op()
        }
        res => res,
    }
}

// Retry only a failed name search, not any successful results, profile reads or follows.
fn search_with_backoff(
    client: &WeiboClient,
    query: &str,
    org_only: bool,
    sleep: &mut dyn FnMut(Duration),
) -> Result<Vec<User>, WeiboError> {
    let search = || client.search_users(query, org_only);
    for delay in [FIND_UID_PACE, FIND_UID_PACE * 2] {
        match search() {
            Err(err)
                if err.retry_after().is_none()
                    && (err.is_transport_error()
                        || matches!(err.status_code(), Some(500 | 502 | 503 | 504))) =>
            {
                sleep(delay)
            }
            result => return result,
        }
    }
    search()
}

/// Pure request parameters for [`lookup_find_uid`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindUidRequest {
    pub queries: Vec<String>,
    pub uids: Vec<String>,
    pub limit: usize,
    pub org_only: bool,
    pub post_keywords: Vec<String>,
    pub post_limit: usize,
}

impl Default for FindUidRequest {
    fn default() -> Self {
        Self {
            queries: Vec::new(),
            uids: Vec::new(),
            limit: DEFAULT_FIND_UID_LIMIT,
            org_only: false,
            post_keywords: Vec::new(),
            post_limit: DEFAULT_POST_SEARCH_LIMIT,
        }
    }
}

/// Structured JSON representation of a looked-up Weibo user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindUidUserRecord {
    pub uid: String,
    pub screen_name: String,
    pub followers_count: u64,
    pub following: bool,
    pub verification: VerificationKind,
    pub verified_reason: String,
    pub description: String,
    pub album: Option<String>,
}

/// Structured JSON representation of one search query's results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindUidSearchResult {
    pub query: String,
    pub users: Vec<FindUidUserRecord>,
}

/// Structured JSON representation of one own-post matching a `--search-posts` keyword.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindUidPostMatchRecord {
    pub post_id: String,
    pub mid: String,
    pub created_at: Option<String>,
    pub text: String,
    pub url: String,
}

/// Structured JSON representation of one UID's post-search results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindUidPostSearchResult {
    pub uid: String,
    pub keywords: Vec<String>,
    pub matches: Vec<FindUidPostMatchRecord>,
    pub scanned: usize,
}

/// Structured JSON error entry emitted by `find-uid --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindUidErrorRecord {
    pub target: String,
    pub error: String,
}

/// Top-level JSON payload emitted by `find-uid --json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct FindUidReport {
    pub uids: Vec<FindUidUserRecord>,
    pub searches: Vec<FindUidSearchResult>,
    pub post_searches: Vec<FindUidPostSearchResult>,
    pub errors: Vec<FindUidErrorRecord>,
}

/// Explicit server backoff for one failed lookup. Kept separate from the
/// human-readable error so other surfaces need not parse provider messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindUidBackoff {
    pub http_status: Option<u16>,
    pub retry_after: Option<Duration>,
}

impl FindUidBackoff {
    fn from_error(error: &WeiboError) -> Option<Self> {
        let http_status = error.status_code();
        let retry_after = error
            .retry_after()
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        (matches!(http_status, Some(418 | 429)) || retry_after.is_some()).then_some(Self {
            http_status,
            retry_after,
        })
    }
}

/// Ordered outcome entry for one direct UID lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindUidUidEntry {
    Found(User),
    Error {
        uid: String,
        error: String,
        login_required: bool,
        backoff: Option<FindUidBackoff>,
    },
}

/// Ordered outcome entry for one search query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindUidSearchEntry {
    Results {
        query: String,
        users: Vec<User>,
        total_found: usize,
    },
    Error {
        query: String,
        error: String,
        login_required: bool,
        backoff: Option<FindUidBackoff>,
    },
}

/// Ordered outcome entry for one UID's post search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindUidPostSearchEntry {
    Results {
        uid: String,
        keywords: Vec<String>,
        matches: Vec<Post>,
        scanned: usize,
    },
    Error {
        uid: String,
        error: String,
        login_required: bool,
    },
}

/// Typed outcome returned by [`lookup_find_uid`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FindUidOutcome {
    pub empty_input: bool,
    pub aborted_login: bool,
    pub uid_entries: Vec<FindUidUidEntry>,
    pub search_entries: Vec<FindUidSearchEntry>,
    pub post_search_entries: Vec<FindUidPostSearchEntry>,
}

impl FindUidOutcome {
    /// Return `true` when no input was supplied or any lookup/search failed.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.empty_input
            || self
                .uid_entries
                .iter()
                .any(|e| matches!(e, FindUidUidEntry::Error { .. }))
            || self
                .search_entries
                .iter()
                .any(|e| matches!(e, FindUidSearchEntry::Error { .. }))
            || self
                .post_search_entries
                .iter()
                .any(|e| matches!(e, FindUidPostSearchEntry::Error { .. }))
    }

    /// Explicit server backoff from a failed UID lookup or name search.
    #[must_use]
    pub fn backoff(&self) -> Option<&FindUidBackoff> {
        self.uid_entries
            .iter()
            .find_map(|entry| match entry {
                FindUidUidEntry::Error { backoff, .. } => backoff.as_ref(),
                _ => None,
            })
            .or_else(|| {
                self.search_entries.iter().find_map(|entry| match entry {
                    FindUidSearchEntry::Error { backoff, .. } => backoff.as_ref(),
                    _ => None,
                })
            })
    }

    /// Project this outcome into the structured [`FindUidReport`] payload.
    #[must_use]
    pub fn to_report(&self, albums: &AlbumUidMap) -> FindUidReport {
        let mut uids = Vec::new();
        let mut searches = Vec::new();
        let mut errors = Vec::new();

        for entry in &self.uid_entries {
            match entry {
                FindUidUidEntry::Found(user) => uids.push(user_to_record(user, albums)),
                FindUidUidEntry::Error { uid, error, .. } => errors.push(FindUidErrorRecord {
                    target: uid.clone(),
                    error: error.clone(),
                }),
            }
        }
        for entry in &self.search_entries {
            match entry {
                FindUidSearchEntry::Results { query, users, .. } => {
                    searches.push(FindUidSearchResult {
                        query: query.clone(),
                        users: users.iter().map(|u| user_to_record(u, albums)).collect(),
                    });
                }
                FindUidSearchEntry::Error { query, error, .. } => {
                    errors.push(FindUidErrorRecord {
                        target: query.clone(),
                        error: error.clone(),
                    });
                }
            }
        }

        let mut post_searches = Vec::new();
        for entry in &self.post_search_entries {
            match entry {
                FindUidPostSearchEntry::Results {
                    uid,
                    keywords,
                    matches,
                    scanned,
                } => post_searches.push(FindUidPostSearchResult {
                    uid: uid.clone(),
                    keywords: keywords.clone(),
                    matches: matches.iter().map(|p| post_match_record(uid, p)).collect(),
                    scanned: *scanned,
                }),
                FindUidPostSearchEntry::Error { uid, error, .. } => {
                    errors.push(FindUidErrorRecord {
                        target: if uid.is_empty() {
                            "--search-posts".to_owned()
                        } else {
                            uid.clone()
                        },
                        error: error.clone(),
                    });
                }
            }
        }

        FindUidReport {
            uids,
            searches,
            post_searches,
            errors,
        }
    }

    /// Flatten unique matched users across UID lookups and searches alongside errors.
    #[must_use]
    pub fn flat_unique_users(
        &self,
        albums: &AlbumUidMap,
    ) -> (Vec<FindUidUserRecord>, Vec<FindUidErrorRecord>) {
        let mut users = Vec::new();
        let mut errors = Vec::new();
        let mut seen = HashSet::new();

        for entry in &self.uid_entries {
            match entry {
                FindUidUidEntry::Found(user) => {
                    if seen.insert(user.id.clone()) {
                        users.push(user_to_record(user, albums));
                    }
                }
                FindUidUidEntry::Error { uid, error, .. } => errors.push(FindUidErrorRecord {
                    target: uid.clone(),
                    error: error.clone(),
                }),
            }
        }
        for entry in &self.search_entries {
            match entry {
                FindUidSearchEntry::Results {
                    users: found_users, ..
                } => {
                    for user in found_users {
                        if seen.insert(user.id.clone()) {
                            users.push(user_to_record(user, albums));
                        }
                    }
                }
                FindUidSearchEntry::Error { query, error, .. } => {
                    errors.push(FindUidErrorRecord {
                        target: query.clone(),
                        error: error.clone(),
                    });
                }
            }
        }

        (users, errors)
    }
}

/// Collapse embedded newlines and repeated whitespace into single spaces.
#[must_use]
pub fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Convert a [`User`] into an untruncated JSON record.
#[must_use]
pub fn user_to_record(user: &User, albums: &AlbumUidMap) -> FindUidUserRecord {
    FindUidUserRecord {
        uid: user.id.clone(),
        screen_name: single_line(&user.screen_name),
        followers_count: user.followers_count,
        following: user.following,
        verification: user.verification,
        verified_reason: single_line(&user.verified_reason),
        description: single_line(&user.description),
        album: albums.get(&user.id).cloned(),
    }
}

/// Convert a matched [`Post`] into its JSON record for `uid`.
#[must_use]
pub fn post_match_record(uid: &str, post: &Post) -> FindUidPostMatchRecord {
    let post_id = if post.bid.is_empty() {
        post.id.clone()
    } else {
        post.bid.clone()
    };
    FindUidPostMatchRecord {
        url: format!("https://weibo.com/{uid}/{post_id}"),
        post_id,
        mid: post.id.clone(),
        created_at: post
            .created_at
            .map(w2g_core::datetime::ArchiveTimestamp::to_rfc3339),
        text: single_line(&post.text),
    }
}

/// Strip whitespace and deduplicate search queries while preserving order.
#[must_use]
pub fn normalize_queries(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Page through server-side post search for one UID, collecting own posts that
/// match any keyword. Returns entries (partial results first on error) plus
/// whether all remaining work must abort (login failure or shutdown).
fn collect_post_search(
    client: &WeiboClient,
    uid: &str,
    keywords: &[String],
    limit: usize,
    sleep: &mut dyn FnMut(Duration),
    requests_made: &mut usize,
) -> (Vec<FindUidPostSearchEntry>, bool) {
    let mut entries = Vec::new();
    let mut matches: Vec<Post> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scanned = 0_usize;

    let push_partial =
        |entries: &mut Vec<FindUidPostSearchEntry>, matches: &mut Vec<Post>, scanned: usize| {
            if scanned > 0 {
                entries.push(FindUidPostSearchEntry::Results {
                    uid: uid.to_owned(),
                    keywords: keywords.to_vec(),
                    matches: std::mem::take(matches),
                    scanned,
                });
            }
        };

    'keywords: for keyword in keywords {
        let mut page = 1_usize;
        let mut fetched = 0_usize;
        loop {
            if scanned >= limit {
                break 'keywords;
            }
            if *requests_made > 0 {
                sleep(FIND_UID_PACE);
            }
            *requests_made += 1;
            let result = call_with_transport_retry(sleep, || {
                client.search_user_posts_page(uid, keyword, page)
            });
            match result {
                Ok((posts, total)) => {
                    if posts.is_empty() {
                        break;
                    }
                    fetched += posts.len();
                    let mut new_in_page = 0_usize;
                    for post in posts {
                        let key = if post.bid.is_empty() {
                            post.id.clone()
                        } else {
                            post.bid.clone()
                        };
                        if !seen.insert(key) {
                            continue;
                        }
                        scanned += 1;
                        new_in_page += 1;
                        // Server-side search is authoritative (its matching is
                        // fuzzy: it returns e.g. posts whose text lacks the
                        // literal keyword), so every returned post is a match.
                        matches.push(post);
                        if scanned >= limit {
                            break;
                        }
                    }
                    if new_in_page == 0 {
                        // Server is repeating a page we already scanned.
                        break;
                    }
                    if fetched >= total || scanned >= limit {
                        break;
                    }
                    page += 1;
                }
                Err(exc @ WeiboError::LoginRequired { .. }) => {
                    push_partial(&mut entries, &mut matches, scanned);
                    entries.push(FindUidPostSearchEntry::Error {
                        uid: uid.to_owned(),
                        error: exc.to_string(),
                        login_required: true,
                    });
                    return (entries, true);
                }
                Err(WeiboError::Aborted { .. }) => {
                    push_partial(&mut entries, &mut matches, scanned);
                    return (entries, true);
                }
                Err(exc @ WeiboError::VisitorRestricted { .. }) => {
                    push_partial(&mut entries, &mut matches, scanned);
                    entries.push(FindUidPostSearchEntry::Error {
                        uid: uid.to_owned(),
                        error: exc.to_string(),
                        login_required: true,
                    });
                    return (entries, false);
                }
                Err(exc) => {
                    push_partial(&mut entries, &mut matches, scanned);
                    entries.push(FindUidPostSearchEntry::Error {
                        uid: uid.to_owned(),
                        error: exc.to_string(),
                        login_required: false,
                    });
                    return (entries, false);
                }
            }
        }
    }

    entries.push(FindUidPostSearchEntry::Results {
        uid: uid.to_owned(),
        keywords: keywords.to_vec(),
        matches,
        scanned,
    });
    (entries, false)
}

/// Execute UID lookups and user searches against `client` with pacing between requests.
pub fn lookup_find_uid(
    client: &WeiboClient,
    req: &FindUidRequest,
    sleep: &mut dyn FnMut(Duration),
) -> FindUidOutcome {
    let queries = normalize_queries(&req.queries);
    let uids = parse_csv_values(&req.uids);
    let post_keywords = parse_csv_values(&req.post_keywords);

    if !post_keywords.is_empty() && uids.is_empty() {
        return FindUidOutcome {
            post_search_entries: vec![FindUidPostSearchEntry::Error {
                uid: String::new(),
                error: POST_SEARCH_REQUIRES_UID.to_owned(),
                login_required: false,
            }],
            ..Default::default()
        };
    }

    if queries.is_empty() && uids.is_empty() {
        return FindUidOutcome {
            empty_input: true,
            ..Default::default()
        };
    }

    let mut outcome = FindUidOutcome::default();
    let mut requests_made = 0_usize;

    for uid in &uids {
        if requests_made > 0 {
            sleep(FIND_UID_PACE);
        }
        requests_made += 1;
        match call_with_transport_retry(sleep, || client.get_user_by_uid(uid)) {
            Ok(user) => outcome.uid_entries.push(FindUidUidEntry::Found(user)),
            Err(exc @ WeiboError::LoginRequired { .. }) => {
                outcome.aborted_login = true;
                outcome.uid_entries.push(FindUidUidEntry::Error {
                    uid: uid.clone(),
                    error: exc.to_string(),
                    login_required: true,
                    backoff: None,
                });
                break;
            }
            Err(exc @ WeiboError::VisitorRestricted { .. }) => {
                outcome.uid_entries.push(FindUidUidEntry::Error {
                    uid: uid.clone(),
                    error: exc.to_string(),
                    login_required: true,
                    backoff: None,
                });
            }
            Err(WeiboError::Aborted { .. }) => break,
            Err(exc) => outcome.uid_entries.push(FindUidUidEntry::Error {
                uid: uid.clone(),
                error: exc.to_string(),
                login_required: false,
                backoff: FindUidBackoff::from_error(&exc),
            }),
        }
    }

    if !outcome.aborted_login {
        for query in &queries {
            if requests_made > 0 {
                sleep(FIND_UID_PACE);
            }
            requests_made += 1;
            match search_with_backoff(client, query, req.org_only, sleep) {
                Ok(mut users) => {
                    // The API and HTML results are merged in provider order. Promote exact
                    // names before truncation, keeping that order within each group.
                    users.sort_by_key(|user| user.screen_name != *query);
                    let total_found = users.len();
                    let ranked: Vec<User> = users.into_iter().take(req.limit).collect();
                    outcome.search_entries.push(FindUidSearchEntry::Results {
                        query: query.clone(),
                        users: ranked,
                        total_found,
                    });
                }
                Err(exc @ WeiboError::LoginRequired { .. }) => {
                    outcome.aborted_login = true;
                    outcome.search_entries.push(FindUidSearchEntry::Error {
                        query: query.clone(),
                        error: exc.to_string(),
                        login_required: true,
                        backoff: None,
                    });
                    break;
                }
                Err(exc @ WeiboError::VisitorRestricted { .. }) => {
                    outcome.search_entries.push(FindUidSearchEntry::Error {
                        query: query.clone(),
                        error: exc.to_string(),
                        login_required: true,
                        backoff: None,
                    });
                }
                Err(WeiboError::Aborted { .. }) => break,
                Err(exc) => outcome.search_entries.push(FindUidSearchEntry::Error {
                    query: query.clone(),
                    error: match exc.retry_after() {
                        Some(seconds) => format!("{exc} (Retry-After: {seconds}s)"),
                        None => exc.to_string(),
                    },
                    login_required: false,
                    backoff: FindUidBackoff::from_error(&exc),
                }),
            }
        }
    }

    if !outcome.aborted_login && !post_keywords.is_empty() {
        let post_limit = req.post_limit.clamp(1, MAX_POST_SEARCH_LIMIT);
        for uid in &uids {
            let (mut entries, aborted) = collect_post_search(
                client,
                uid,
                &post_keywords,
                post_limit,
                sleep,
                &mut requests_made,
            );
            outcome.post_search_entries.append(&mut entries);
            if aborted {
                outcome.aborted_login = aborted;
                break;
            }
        }
    }

    outcome
}
