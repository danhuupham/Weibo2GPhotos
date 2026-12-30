//! First-party Weibo QR code sign-in (`passport.weibo.com/sso/v2/qrcode/image` and
//! `/sso/v2/qrcode/check`) creating an isolated personal session in [`WeiboCookieJar`].

mod handoff;
mod polling;
#[cfg(test)]
mod tests;
mod url_validation;

pub(crate) use handoff::{
    extract_balanced_json_object, extract_crossdomain_urls, extract_html_redirect_url,
};
pub(crate) use url_validation::{validate_common_handoff_url, validate_production_handoff_url};

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::HeaderValue;
use w2g_core::shutdown::StopEvent;

use crate::models::WeiboError;
use crate::session::WeiboCookieJar;

/// Default Weibo passport base URL used for QR code sign-in.
pub const DEFAULT_PASSPORT_BASE_URL: &str = "https://passport.weibo.com";

/// Default interval between QR scan status polls.
pub const DEFAULT_QR_POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Default maximum wait duration for a CLI QR sign-in session.
pub const DEFAULT_QR_TIMEOUT: Duration = Duration::from_secs(180);
const QR_RETCODE_SUCCESS: i64 = 20_000_000;
const HTML_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

const JSON_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("application/json, text/plain, */*");

const XHR_HEADER_VALUE: HeaderValue = HeaderValue::from_static("XMLHttpRequest");

/// Verified personal Weibo session ready to persist into the OS keyring.
#[derive(Clone, PartialEq, Eq)]
pub struct QrLoginResult {
    serialized: String,
    kept_names: Vec<String>,
}

impl QrLoginResult {
    /// Create a verified QR login result from serialized essential cookies and their names.
    ///
    /// Used by tests and internal handoff completion.
    #[must_use]
    pub fn from_parts(serialized: String, kept_names: Vec<String>) -> Self {
        Self {
            serialized,
            kept_names,
        }
    }

    /// Serialized JSON cookie array compatible with [`crate::session::personal_cookies`].
    #[must_use]
    pub fn serialized(&self) -> &str {
        &self.serialized
    }

    /// Essential Weibo cookie names captured during sign-in (e.g. `SUB`, `SUBP`, `XSRF-TOKEN`).
    #[must_use]
    pub fn kept_names(&self) -> &[String] {
        &self.kept_names
    }
}

impl fmt::Debug for QrLoginResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrLoginResult")
            .field("kept_names", &self.kept_names)
            .field("bytes", &self.serialized.len())
            .finish()
    }
}

/// Outcome of polling an active [`WeiboQrSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrPollOutcome {
    /// Waiting for the user to scan the QR code with the Weibo mobile app.
    Waiting,
    /// Scanned on mobile; waiting for the user to confirm sign-in on the phone.
    Scanned,
    /// QR code expired or was canceled; caller should start a fresh session.
    Expired,
    /// Sign-in completed and verified against `weibo.com`.
    Confirmed(QrLoginResult),
}

/// Active first-party Weibo QR code sign-in session backed by an isolated cookie jar.
pub struct WeiboQrSession {
    http: Client,
    jar: Arc<WeiboCookieJar>,
    qrid: String,
    qr_image_bytes: Vec<u8>,
    passport_base_url: String,
    weibo_base_url: String,
    signin_referer: String,
    #[cfg(test)]
    allow_loopback: bool,
}

impl fmt::Debug for WeiboQrSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeiboQrSession")
            .field("qr_image_bytes", &self.qr_image_bytes.len())
            .field("passport_base_url", &self.passport_base_url)
            .finish_non_exhaustive()
    }
}

fn check_not_stopped(stop_event: Option<&StopEvent>) -> Result<(), WeiboError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted("Weibo QR sign-in canceled"));
    }
    Ok(())
}
