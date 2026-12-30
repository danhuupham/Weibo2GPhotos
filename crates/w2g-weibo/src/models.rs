//! Data models and error hierarchy for the Weibo client and parsers.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use w2g_core::datetime::ArchiveTimestamp;
use w2g_core::pacing::RetryErrorInfo;

/// Test whether a value is a nonzero decimal Weibo UID without parsing or normalizing it.
///
/// Callers can separately bound the input length. Leading zeroes are preserved as part of the
/// exact string identity; "0", empty, whitespace and non-ASCII digits are not valid.
#[must_use]
pub fn is_positive_decimal_uid(uid: &str) -> bool {
    !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()) && uid.bytes().any(|b| b != b'0')
}

/// Return the first string value matching any key in `keys` on `obj`.
pub(crate) fn first_json_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
}

/// Errors returned by the Weibo session manager, HTTP client, and parsers.
#[derive(Debug, Clone, thiserror::Error)]
pub enum WeiboError {
    /// HTTP, transport, authentication, or malformed image-wall payload error.
    #[error("{message}")]
    Network {
        message: String,
        retry_after: Option<f64>,
        status_code: Option<u16>,
        #[source]
        source: Option<Arc<dyn std::error::Error + Send + Sync>>,
    },
    /// Weibo rejected the configured `WEIBO_COOKIE` or requires a personal account session.
    #[error("{message}")]
    LoginRequired { message: String, expired: bool },
    /// Specific post or account requires a logged-in Weibo session even after refreshing Visitor cookies.
    #[error("{message}")]
    VisitorRestricted { message: String },
    /// Post payload is missing, deleted, or cannot be parsed.
    #[error("{message}")]
    Parse { message: String },
    /// Requested Weibo UID does not resolve to an active account.
    #[error("{message}")]
    UserNotFound { message: String },
    /// Operation aborted due to a shutdown stop signal.
    #[error("{message}")]
    Aborted { message: String },
    /// Local visitor-cache filesystem I/O failure.
    #[error("Weibo I/O error: {0}")]
    Io(#[source] Arc<std::io::Error>),
    /// Visitor-cache or payload JSON serialization failure.
    #[error("Weibo JSON error: {0}")]
    Json(#[source] Arc<serde_json::Error>),
}

impl From<std::io::Error> for WeiboError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(Arc::new(err))
    }
}

impl From<serde_json::Error> for WeiboError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(Arc::new(err))
    }
}

impl WeiboError {
    /// Construct a network error without `Retry-After`, HTTP status, or source metadata.
    #[must_use]
    pub fn network(message: impl Into<String>) -> Self {
        Self::Network {
            message: message.into(),
            retry_after: None,
            status_code: None,
            source: None,
        }
    }

    /// Construct a network error with optional `Retry-After` seconds and HTTP status.
    #[must_use]
    pub fn network_with(
        message: impl Into<String>,
        retry_after: Option<f64>,
        status_code: Option<u16>,
    ) -> Self {
        Self::Network {
            message: message.into(),
            retry_after,
            status_code,
            source: None,
        }
    }

    /// Construct a transport-layer network error preserving its underlying `source`.
    #[must_use]
    pub fn transport<E>(message: impl Into<String>, source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::Network {
            message: message.into(),
            retry_after: None,
            status_code: None,
            source: Some(Arc::new(source)),
        }
    }

    /// Return `true` when this error is a transient transport failure (connect, timeout,
    /// request send, or response body read) before a complete HTTP response was received.
    #[must_use]
    pub fn is_transport_error(&self) -> bool {
        match self {
            Self::Network {
                status_code: None,
                source: Some(src),
                ..
            } => src
                .downcast_ref::<reqwest::Error>()
                .is_none_or(|e| !e.is_builder() && !e.is_redirect() && !e.is_status()),
            _ => false,
        }
    }

    /// Construct a `LoginRequired` error.
    #[must_use]
    pub fn login_required(message: impl Into<String>) -> Self {
        Self::LoginRequired {
            message: message.into(),
            expired: false,
        }
    }

    /// Construct a `Parse` error.
    #[must_use]
    pub fn parse(message: impl Into<String>) -> Self {
        Self::Parse {
            message: message.into(),
        }
    }

    /// Construct a `UserNotFound` error.
    #[must_use]
    pub fn user_not_found(message: impl Into<String>) -> Self {
        Self::UserNotFound {
            message: message.into(),
        }
    }

    /// Construct a `VisitorRestricted` error when an item requires login in visitor mode.
    #[must_use]
    pub fn visitor_restricted(message: impl Into<String>) -> Self {
        Self::VisitorRestricted {
            message: message.into(),
        }
    }

    /// Construct an `Aborted` error when a request is cancelled by a shutdown stop signal.
    #[must_use]
    pub fn aborted(message: impl Into<String>) -> Self {
        Self::Aborted {
            message: message.into(),
        }
    }

    /// Return `true` when this error represents a graceful shutdown cancellation.
    #[must_use]
    pub const fn is_aborted(&self) -> bool {
        matches!(self, Self::Aborted { .. })
    }

    /// Return `true` when this error indicates fatal session loss, invalid `WEIBO_COOKIE`, or missing login.
    #[must_use]
    pub const fn is_login_required(&self) -> bool {
        matches!(self, Self::LoginRequired { .. })
    }

    /// Return `true` when a specific post or account is gated behind login in visitor mode.
    #[must_use]
    pub const fn is_visitor_restricted(&self) -> bool {
        matches!(self, Self::VisitorRestricted { .. })
    }

    /// Return `true` when a wall-page error is permanent for the current session and should not be retried.
    #[must_use]
    pub const fn is_permanent_wall_error(&self) -> bool {
        self.is_login_required() || self.is_visitor_restricted() || self.is_aborted()
    }

    /// Return `true` when a post-detail error is permanent and should not be retried.
    #[must_use]
    pub const fn is_permanent_post_error(&self) -> bool {
        if self.is_login_required()
            || self.is_visitor_restricted()
            || self.is_aborted()
            || matches!(self, Self::Parse { .. })
        {
            return true;
        }
        matches!(
            self,
            Self::Network {
                status_code: Some(404 | 410),
                ..
            }
        )
    }

    /// Return the clamped `Retry-After` delay in seconds if present.
    #[must_use]
    pub const fn retry_after(&self) -> Option<f64> {
        match self {
            Self::Network { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Return the HTTP status code associated with this error if known.
    #[must_use]
    pub const fn status_code(&self) -> Option<u16> {
        match self {
            Self::Network { status_code, .. } => *status_code,
            _ => None,
        }
    }
}

impl RetryErrorInfo for WeiboError {
    fn retry_after(&self) -> Option<f64> {
        self.retry_after()
    }

    fn http_status(&self) -> Option<u16> {
        self.status_code()
    }

    fn err_type(&self) -> &'static str {
        match self {
            Self::Network { .. } => "WeiboNetworkError",
            Self::LoginRequired { .. } => "WeiboLoginRequired",
            Self::VisitorRestricted { .. } => "WeiboVisitorRestricted",
            Self::Parse { .. } => "WeiboParseError",
            Self::UserNotFound { .. } => "WeiboUserNotFound",
            Self::Aborted { .. } => "WeiboAborted",
            Self::Io(_) => "WeiboIoError",
            Self::Json(_) => "WeiboJsonError",
        }
    }
}

/// Account verification badge type returned by Weibo profile and search endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VerificationKind {
    #[default]
    #[serde(rename = "")]
    None,
    #[serde(rename = "personal")]
    Personal,
    #[serde(rename = "org")]
    Org,
}

impl VerificationKind {
    /// Return the canonical string representation (`""`, `"personal"`, or `"org"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Personal => "personal",
            Self::Org => "org",
        }
    }
}

impl fmt::Display for VerificationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata of a Weibo account returned by profile or search lookups.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub screen_name: String,
    pub followers_count: u64,
    pub following: bool,
    pub verification: VerificationKind,
    pub verified_reason: String,
    pub description: String,
}

/// Single item extracted from a Weibo desktop image-wall page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageWallItem {
    pub post_id: String,
    pub pid_hint: Option<String>,
}

/// Typed page returned by `ajax/profile/getImageWall`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageWallPage {
    pub items: Vec<ImageWallItem>,
    pub next_cursor: Option<String>,
}

/// Feed group metadata returned by `ajax/feed/allGroups`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FeedGroup {
    pub gid: String,
    pub list_id: String,
    pub title: String,
    pub uid: Option<String>,
}

/// Lightweight status summary parsed from `ajax/feed/friendstimeline` or `groupstimeline`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FeedPostSummary {
    pub post_id: String,
    pub numeric_id: Option<i64>,
    pub uid: String,
    pub created_ts: Option<i64>,
    pub is_original: bool,
    pub has_photos: bool,
    pub is_pinned_or_promoted: bool,
}

/// Typed page returned by `ajax/feed/friendstimeline` or `groupstimeline`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedTimelinePage {
    pub items: Vec<FeedPostSummary>,
    pub next_max_id: Option<String>,
}

/// Parsed metadata and media URLs of a single Weibo post.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Post {
    pub id: String,
    pub bid: String,
    pub user_id: String,
    pub text: String,
    pub created_at: Option<ArchiveTimestamp>,
    pub source: String,
    pub is_original: bool,
    pub is_long_text: bool,
    pub pic_urls: Vec<String>,
    pub live_photo_urls: BTreeMap<String, String>,
}
