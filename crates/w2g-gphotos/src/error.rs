//! Scoped error types for Google Photos first-party RPCs (`RpcError`) and orchestration (`GPhotosError`).

use std::sync::Arc;

pub use w2g_core::constants::GOOGLE_AUTH_STATUSES;
use w2g_core::logging::{compact_error_text, redact_url_query};
use w2g_core::pacing::{RetryErrorInfo, RetryOutcomeError};

const GOOGLE_UNAUTHORIZED_STATUS: u16 = 401;
const GOOGLE_AUTH_ENDPOINT: &str = "android.googleapis.com/auth";
const GOOGLE_AUTH_ERROR_MARKERS: [&str; 8] = [
    "BadAuthentication",
    "NeedsBrowser",
    "InvalidSecondFactor",
    "AccountDisabled",
    "AccountDeleted",
    "ServiceDisabled",
    "UNAUTHENTICATED",
    "CREDENTIALS_MISSING",
];

fn format_http_status(status: u16, url: &str) -> String {
    if url.is_empty() {
        format!("HTTP {status} Error")
    } else {
        format!("HTTP {status} Error for url: {}", redact_url_query(url))
    }
}

fn format_transport_error(message: &str, url: Option<&str>) -> String {
    let message = redact_url_query(message);
    if let Some(u) = url {
        let redacted = redact_url_query(u);
        if !redacted.is_empty() && !message.contains(&redacted) {
            return format!("{message} ({redacted})");
        }
    }
    message
}

/// Errors returned by the Google Photos mobile protobuf/RPC client, uploader, and metadata layer.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RpcError {
    /// Confirmed `GP_AUTH_DATA` credential expiry or refusal.
    #[error("{message}")]
    GoogleAuthExpired {
        message: String,
        status_code: Option<u16>,
    },
    /// Google Photos rejected an upload or returned an empty/invalid upload reply.
    #[error("{0}")]
    UploadRejected(String),
    /// Missing or malformed `GP_AUTH_DATA` configuration.
    #[error("{0}")]
    InvalidAuthData(String),
    /// Non-2xx HTTP response from an RPC or upload endpoint.
    #[error("{}", format_http_status(*.status, .url))]
    HttpStatus {
        status: u16,
        url: String,
        body: String,
        retry_after: Option<f64>,
    },
    /// Network or timeout error from the HTTP transport.
    #[error("{}", format_transport_error(.message, .url.as_deref()))]
    Transport {
        message: String,
        is_timeout: bool,
        url: Option<String>,
    },
    /// Protobuf wire encoding failure.
    #[error("{0}")]
    WireEncode(String),
    /// Protobuf wire decoding or schema type-pinning failure.
    #[error("{0}")]
    WireDecode(String),
    /// A batch commit reply contained a different number of entries than requested; the server may already have committed them.
    #[error("Batch commit returned {actual} item(s) for {expected} upload(s)")]
    BatchCommitCountMismatch { expected: usize, actual: usize },
    /// More than one distinct remote album has the requested exact title.
    #[error(
        "Multiple Google Photos albums have the exact title {title:?}. Rename the other matching albums so only the intended destination has that title, then retry."
    )]
    AmbiguousAlbumTitle { title: String },
    /// The verified destination is missing, inaccessible, changed, or rejected.
    #[error("{0}")]
    AlbumBindingBlocked(String),
    /// Rolling 45-minute search RPC budget exhausted.
    #[error("{0}")]
    SearchBudgetExhausted(String),
    /// Album cover RPC returned an empty or unexpected payload.
    #[error("{0}")]
    CoverNotAccepted(String),
    /// Operation aborted due to shutdown stop signal.
    #[error("{0}")]
    Aborted(String),
    /// Local filesystem I/O failure.
    #[error("RPC I/O error: {0}")]
    Io(#[source] Arc<std::io::Error>),
    /// Generic runtime or store adapter error.
    #[error("{0}")]
    Other(String),
}

impl From<std::io::Error> for RpcError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(Arc::new(err))
    }
}

impl From<RetryOutcomeError<Self>> for RpcError {
    fn from(err: RetryOutcomeError<Self>) -> Self {
        match err {
            RetryOutcomeError::InvalidPolicy(attempts) => Self::Other(format!(
                "RetryPolicy.attempts must be at least 1, got {attempts}"
            )),
            RetryOutcomeError::Aborted(label) => {
                Self::Aborted(format!("Operation aborted due to shutdown signal: {label}"))
            }
            RetryOutcomeError::AbortedDuringBackoff { label, .. } => {
                Self::Aborted(format!("Operation aborted during retry backoff: {label}"))
            }
            RetryOutcomeError::Failed(inner) => inner,
        }
    }
}

impl RetryErrorInfo for RpcError {
    fn retry_after(&self) -> Option<f64> {
        match self {
            Self::HttpStatus {
                retry_after: Some(delay),
                ..
            } if delay.is_finite() && *delay >= 0.0 => Some(*delay),
            _ => None,
        }
    }

    fn http_status(&self) -> Option<u16> {
        google_http_status(self)
    }

    fn err_type(&self) -> &'static str {
        match self {
            Self::GoogleAuthExpired { .. } => "GoogleAuthExpired",
            Self::UploadRejected(_) => "UploadRejected",
            Self::InvalidAuthData(_) => "InvalidAuthData",
            Self::HttpStatus { .. } => "HttpStatus",
            Self::Transport { .. } => "Transport",
            Self::WireEncode(_) => "WireEncode",
            Self::WireDecode(_) => "WireDecode",
            Self::BatchCommitCountMismatch { .. } => "BatchCommitCountMismatch",
            Self::AmbiguousAlbumTitle { .. } => "AmbiguousAlbumTitle",
            Self::AlbumBindingBlocked(_) => "AlbumBindingBlocked",
            Self::SearchBudgetExhausted(_) => "SearchBudgetExhausted",
            Self::CoverNotAccepted(_) => "CoverNotAccepted",
            Self::Aborted(_) => "Aborted",
            Self::Io(_) => "RpcIo",
            Self::Other(_) => "Other",
        }
    }
}

/// Top-level error wrapping [`RpcError`] for orchestration layers.
#[derive(Debug, Clone, thiserror::Error)]
pub enum GPhotosError {
    /// First-party RPC, upload, search, trash, or collection failure.
    #[error("{0}")]
    Rpc(#[from] RpcError),
}

impl GPhotosError {
    /// Return `true` when this error reflects confirmed Google credential expiry.
    #[must_use]
    pub fn is_auth_failure(&self) -> bool {
        matches!(self, Self::Rpc(err) if is_auth_failure(err))
    }
}

/// Return the HTTP status code carried by a mobile Google Photos RPC failure, if any.
#[must_use]
pub const fn google_http_status(err: &RpcError) -> Option<u16> {
    match err {
        RpcError::GoogleAuthExpired { status_code, .. } => *status_code,
        RpcError::HttpStatus { status, .. } => Some(*status),
        _ => None,
    }
}

/// Return `true` when the HTTP error comes from the Google auth endpoint or carries an auth error body.
#[must_use]
pub fn is_auth_endpoint_or_body(url: &str, body: &str) -> bool {
    if url.to_ascii_lowercase().contains(GOOGLE_AUTH_ENDPOINT) {
        return true;
    }
    GOOGLE_AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| body.contains(marker))
}

/// Return `true` when `body` carries a definitive Google credential-refusal
/// marker (as opposed to a transient status with no such body).
#[must_use]
pub fn has_definitive_auth_marker(body: &str) -> bool {
    GOOGLE_AUTH_ERROR_MARKERS
        .iter()
        .any(|marker| body.contains(marker))
}

/// Return the HTTP status when Google confirmed credential expiry, else `None`.
///
/// HTTP 401 always signals rejected or expired credentials. HTTP 400 and 403 are
/// classified as expired credentials only when they come from `android.googleapis.com/auth`
/// or carry a Google auth error body such as `BadAuthentication` or `NeedsBrowser`.
#[must_use]
pub fn google_auth_status(err: &RpcError) -> Option<u16> {
    if let RpcError::GoogleAuthExpired { status_code, .. } = err {
        return Some(status_code.unwrap_or(GOOGLE_UNAUTHORIZED_STATUS));
    }
    let status = google_http_status(err)?;
    if status == GOOGLE_UNAUTHORIZED_STATUS {
        return Some(status);
    }
    if GOOGLE_AUTH_STATUSES.contains(&status)
        && let RpcError::HttpStatus { url, body, .. } = err
        && is_auth_endpoint_or_body(url, body)
    {
        return Some(status);
    }
    None
}

/// Return `true` when Google confirmed that the credentials are expired or refused.
#[must_use]
pub fn is_auth_failure(err: &RpcError) -> bool {
    matches!(err, RpcError::GoogleAuthExpired { .. }) || google_auth_status(err).is_some()
}

/// Wrap a confirmed credential failure in [`RpcError::GoogleAuthExpired`].
#[must_use]
pub fn as_auth_expired_error(err: RpcError) -> RpcError {
    if matches!(err, RpcError::GoogleAuthExpired { .. }) {
        return err;
    }
    let status = google_auth_status(&err);
    let detail = err.to_string();
    let body = match &err {
        RpcError::HttpStatus { body, .. } => body.as_str(),
        _ => "",
    };
    let marker = GOOGLE_AUTH_ERROR_MARKERS
        .iter()
        .copied()
        .find(|m| body.contains(m) || detail.contains(m));
    let message = match (status, marker) {
        (Some(code), Some(m)) => {
            format!("Google Photos rejected GP_AUTH_DATA credentials with HTTP {code} ({m})")
        }
        (Some(code), None) => {
            format!("Google Photos rejected GP_AUTH_DATA credentials with HTTP {code}")
        }
        (None, _) => format!("Google Photos rejected GP_AUTH_DATA credentials: {detail}"),
    };
    RpcError::GoogleAuthExpired {
        message,
        status_code: status,
    }
}

/// Wrap `err` in [`RpcError::GoogleAuthExpired`] when it reflects confirmed credential expiry.
#[must_use]
pub fn normalize_auth_error(err: RpcError) -> RpcError {
    if is_auth_failure(&err) {
        as_auth_expired_error(err)
    } else {
        err
    }
}

/// Retry predicate: client/auth errors, ambiguous titles, and exhausted search budgets never succeed by waiting.
#[must_use]
pub fn is_fatal_google_error(err: &RpcError) -> bool {
    if matches!(
        err,
        RpcError::GoogleAuthExpired { .. }
            | RpcError::AmbiguousAlbumTitle { .. }
            | RpcError::AlbumBindingBlocked(_)
            | RpcError::SearchBudgetExhausted(_)
    ) {
        return true;
    }
    google_http_status(err).is_some_and(|s| GOOGLE_AUTH_STATUSES.contains(&s))
}

/// Redact URL query strings and Scotty session paths on `err` in place.
pub fn redact_error_urls(err: &mut RpcError) {
    match err {
        RpcError::HttpStatus { url, .. } => {
            *url = redact_url_query(url);
        }
        RpcError::Transport { message, url, .. } => {
            *message = redact_url_query(message);
            if let Some(u) = url {
                *u = redact_url_query(u);
            }
        }
        RpcError::GoogleAuthExpired { message, .. }
        | RpcError::UploadRejected(message)
        | RpcError::InvalidAuthData(message)
        | RpcError::Other(message) => {
            *message = redact_url_query(message);
        }
        _ => {}
    }
}

/// Format a concise single-line error description with URLs redacted.
#[must_use]
pub fn compact_error(err: &RpcError) -> String {
    compact_error_text(&err.to_string())
}
