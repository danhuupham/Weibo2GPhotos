//! Pure service to check whether the logged-in Weibo account follows configured UIDs and optionally follow them.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

use rand::RngExt;
use serde::{Deserialize, Serialize};
use w2g_core::config::AlbumUidMap;
use w2g_core::config_profiles::parse_csv_values;

use crate::client::{FOLLOW_LOGIN_REQUIRED_MSG, WeiboClient};
use crate::find_uid::call_with_transport_retry;
use crate::models::WeiboError;

/// Delay between individual profile checks.
pub const FOLLOW_PROFILE_PACE: Duration = Duration::from_secs(2);
/// Minimum jittered delay before each `/ajax/friendships/create` POST.
pub const FOLLOW_PACE_MIN_SECONDS: f64 = 4.0;
/// Maximum jittered delay before each `/ajax/friendships/create` POST.
pub const FOLLOW_PACE_MAX_SECONDS: f64 = 9.0;
/// Hard cap on `/ajax/friendships/create` POSTs per invocation to stay below Weibo's rate limit.
pub const MAX_FOLLOWS_PER_RUN: usize = 9;
/// UID count threshold above which bulk `followContent` prefetching is used.
pub const BULK_UID_THRESHOLD: usize = 5;

/// Follow status for a checked Weibo account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowState {
    Followed,
    NotFollowed,
    Unavailable,
}

impl FollowState {
    /// Return the human-readable status label.
    #[must_use]
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Followed => "followed",
            Self::NotFollowed => "not followed",
            Self::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for FollowState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_label())
    }
}

/// Pure request parameters for [`check_and_follow`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WeiboFollowRequest {
    pub uids: Vec<String>,
    pub albums: Vec<String>,
    pub follow: bool,
    pub limit: Option<usize>,
}

/// JSON entry for a single checked account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckedAccountRecord {
    pub uid: String,
    pub screen_name: Option<String>,
    pub state: FollowState,
    pub album: Option<String>,
}

/// JSON entry for a single follow attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FollowedAccountRecord {
    pub uid: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// JSON error entry emitted by `weibo-follow --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FollowErrorRecord {
    pub uid: String,
    pub error: String,
}

/// Top-level JSON report emitted by `weibo-follow --json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct WeiboFollowReport {
    pub checked: Vec<CheckedAccountRecord>,
    pub followed: Vec<FollowedAccountRecord>,
    pub errors: Vec<FollowErrorRecord>,
    pub follow_attempts: usize,
    pub deferred_follows: usize,
    pub limit_reached: bool,
}

/// Ordered event recorded while checking follow state of each selected UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowCheckEvent {
    Checked(CheckedAccountRecord),
    Error {
        uid: String,
        error: String,
        login_required: bool,
    },
}

/// Reason fetching the desktop `XSRF-TOKEN` failed before following accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsrfFailure {
    /// Warmup succeeded but Weibo did not issue a desktop `XSRF-TOKEN` cookie.
    Missing,
    /// Warmup failed because the Weibo session is expired or unauthenticated.
    LoginRequired(String),
    /// Warmup failed due to a non-auth network or API error.
    RequestFailed(String),
}

/// Full typed outcome returned by [`check_and_follow`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WeiboFollowOutcome {
    pub selected_uids: Vec<String>,
    pub bulk_login_error: Option<String>,
    pub check_events: Vec<FollowCheckEvent>,
    pub unfollowed_count: usize,
    pub csrf_failure: Option<CsrfFailure>,
    pub follow_login_required: bool,
    pub follow_attempts: usize,
    pub deferred_follows: usize,
    pub followed: Vec<FollowedAccountRecord>,
    pub limit_reached: bool,
    pub failed: bool,
}

impl WeiboFollowOutcome {
    /// Build the structured JSON [`WeiboFollowReport`] from this outcome.
    #[must_use]
    pub fn to_report(&self) -> WeiboFollowReport {
        let mut checked = Vec::new();
        let mut errors = Vec::new();

        if let Some(ref bulk_err) = self.bulk_login_error {
            errors.push(FollowErrorRecord {
                uid: String::new(),
                error: bulk_err.clone(),
            });
        }
        for ev in &self.check_events {
            match ev {
                FollowCheckEvent::Checked(rec) => checked.push(rec.clone()),
                FollowCheckEvent::Error { uid, error, .. } => errors.push(FollowErrorRecord {
                    uid: uid.clone(),
                    error: error.clone(),
                }),
            }
        }
        match &self.csrf_failure {
            Some(CsrfFailure::Missing) => errors.push(FollowErrorRecord {
                uid: String::new(),
                error: "Could not fetch desktop CSRF token from Weibo.".to_owned(),
            }),
            Some(CsrfFailure::LoginRequired(msg) | CsrfFailure::RequestFailed(msg)) => {
                errors.push(FollowErrorRecord {
                    uid: String::new(),
                    error: msg.clone(),
                });
            }
            None => {}
        }

        WeiboFollowReport {
            checked,
            followed: self.followed.clone(),
            errors,
            follow_attempts: self.follow_attempts,
            deferred_follows: self.deferred_follows,
            limit_reached: self.limit_reached,
        }
    }
}

/// Sample a jittered follow pacing delay in `[4.0, 9.0]` seconds.
#[must_use]
pub fn jittered_follow_delay() -> Duration {
    let secs = rand::rng().random_range(FOLLOW_PACE_MIN_SECONDS..=FOLLOW_PACE_MAX_SECONDS);
    Duration::from_secs_f64(secs)
}

/// Resolve the list of UIDs selected by `--uid`, `--album`, or all configured albums.
#[must_use]
pub fn select_uids(req: &WeiboFollowRequest, albums: &AlbumUidMap) -> Vec<String> {
    if !req.uids.is_empty() {
        return parse_csv_values(&req.uids);
    }
    if !req.albums.is_empty() {
        let wanted: HashSet<String> = parse_csv_values(&req.albums).into_iter().collect();
        return albums
            .iter()
            .filter(|(_, album)| wanted.contains(*album))
            .map(|(uid, _)| uid.clone())
            .collect();
    }
    albums.keys().cloned().collect()
}

/// Check follow status for selected UIDs and optionally follow unfollowed accounts.
pub fn check_and_follow(
    client: &WeiboClient,
    req: &WeiboFollowRequest,
    albums: &AlbumUidMap,
    sleep: &mut dyn FnMut(Duration),
) -> WeiboFollowOutcome {
    let uids = select_uids(req, albums);
    if uids.is_empty() {
        return WeiboFollowOutcome {
            failed: true,
            ..Default::default()
        };
    }

    let mut outcome = WeiboFollowOutcome {
        selected_uids: uids.clone(),
        ..Default::default()
    };

    if client.is_visitor_mode() {
        outcome.bulk_login_error = Some(FOLLOW_LOGIN_REQUIRED_MSG.to_owned());
        outcome.failed = true;
        return outcome;
    }

    let wanted: HashSet<String> = uids.iter().cloned().collect();
    let followed_bulk = if uids.len() > BULK_UID_THRESHOLD {
        match client.fetch_followed_accounts(Some(&wanted), sleep) {
            Ok(map) => map,
            Err(exc @ WeiboError::LoginRequired { .. }) => {
                outcome.bulk_login_error = Some(exc.to_string());
                outcome.failed = true;
                return outcome;
            }
            Err(_) => HashMap::new(),
        }
    } else {
        HashMap::new()
    };

    let unfollowed = inspect_uid_follow_states(
        client,
        &uids,
        albums,
        &followed_bulk,
        req.limit,
        &mut outcome,
        sleep,
    );
    outcome.unfollowed_count = unfollowed.len();

    if req.follow && !unfollowed.is_empty() {
        let attempts = unfollowed.len().min(MAX_FOLLOWS_PER_RUN);
        follow_unfollowed_accounts(client, &unfollowed[..attempts], &mut outcome, sleep);
        outcome.follow_attempts = outcome.followed.len();
        outcome.deferred_follows = unfollowed.len() - outcome.followed.len();
    }

    outcome
}

fn inspect_uid_follow_states(
    client: &WeiboClient,
    uids: &[String],
    albums: &AlbumUidMap,
    followed_bulk: &HashMap<String, String>,
    limit: Option<usize>,
    outcome: &mut WeiboFollowOutcome,
    sleep: &mut dyn FnMut(Duration),
) -> Vec<String> {
    let mut unfollowed = Vec::new();
    let mut remote_checks = 0_usize;

    for (index, uid) in uids.iter().enumerate() {
        let album = albums.get(uid).cloned();
        if let Some(screen_name) = followed_bulk.get(uid) {
            outcome
                .check_events
                .push(FollowCheckEvent::Checked(CheckedAccountRecord {
                    uid: uid.clone(),
                    screen_name: Some(screen_name.clone()),
                    state: FollowState::Followed,
                    album,
                }));
            continue;
        }

        if remote_checks > 0 {
            sleep(FOLLOW_PROFILE_PACE);
        }
        remote_checks += 1;

        match call_with_transport_retry(sleep, || client.get_user_by_uid(uid)) {
            Ok(user) if user.screen_name.is_empty() => {
                outcome
                    .check_events
                    .push(FollowCheckEvent::Checked(CheckedAccountRecord {
                        uid: uid.clone(),
                        screen_name: None,
                        state: FollowState::Unavailable,
                        album,
                    }));
                outcome.failed = true;
            }
            Ok(user) => {
                let state = if user.following {
                    FollowState::Followed
                } else {
                    FollowState::NotFollowed
                };
                outcome
                    .check_events
                    .push(FollowCheckEvent::Checked(CheckedAccountRecord {
                        uid: uid.clone(),
                        screen_name: Some(user.screen_name),
                        state,
                        album,
                    }));
                if !user.following {
                    unfollowed.push(uid.clone());
                }
            }
            Err(WeiboError::UserNotFound { .. }) => {
                outcome
                    .check_events
                    .push(FollowCheckEvent::Checked(CheckedAccountRecord {
                        uid: uid.clone(),
                        screen_name: None,
                        state: FollowState::Unavailable,
                        album,
                    }));
                outcome.failed = true;
            }
            Err(exc @ WeiboError::LoginRequired { .. }) => {
                outcome.check_events.push(FollowCheckEvent::Error {
                    uid: uid.clone(),
                    error: exc.to_string(),
                    login_required: true,
                });
                outcome.failed = true;
                unfollowed.clear();
                break;
            }
            Err(exc) => {
                outcome.check_events.push(FollowCheckEvent::Error {
                    uid: uid.clone(),
                    error: exc.to_string(),
                    login_required: false,
                });
                outcome.failed = true;
            }
        }

        if let Some(cap) = limit
            && unfollowed.len() >= cap
        {
            if index + 1 < uids.len() {
                outcome.limit_reached = true;
            }
            break;
        }
    }

    unfollowed
}

fn follow_unfollowed_accounts(
    client: &WeiboClient,
    unfollowed: &[String],
    outcome: &mut WeiboFollowOutcome,
    sleep: &mut dyn FnMut(Duration),
) {
    let mut xsrf_token = match client.fetch_csrf_token() {
        Ok(Some(token)) => token,
        Ok(None) => {
            outcome.csrf_failure = Some(CsrfFailure::Missing);
            outcome.failed = true;
            return;
        }
        Err(exc) => {
            outcome.csrf_failure = Some(if exc.is_login_required() {
                CsrfFailure::LoginRequired(exc.to_string())
            } else {
                CsrfFailure::RequestFailed(exc.to_string())
            });
            outcome.failed = true;
            return;
        }
    };

    for uid in unfollowed {
        sleep(jittered_follow_delay());
        if let Some(rotated) = client.desktop_xsrf_token() {
            xsrf_token = rotated;
        }
        match client.follow_uid(uid, &xsrf_token) {
            Ok(true) => outcome.followed.push(FollowedAccountRecord {
                uid: uid.clone(),
                ok: true,
                error: None,
            }),
            Ok(false) => {
                outcome.failed = true;
                outcome.followed.push(FollowedAccountRecord {
                    uid: uid.clone(),
                    ok: false,
                    error: Some("follow rejected".to_owned()),
                });
                break;
            }
            Err(exc) => {
                outcome.failed = true;
                if exc.is_login_required() {
                    outcome.follow_login_required = true;
                }
                outcome.followed.push(FollowedAccountRecord {
                    uid: uid.clone(),
                    ok: false,
                    error: Some(exc.to_string()),
                });
                break;
            }
        }
    }
}
