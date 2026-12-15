//! Sina CDN HTTP media transport with shard rotation, size caps, Live Photo pacing, and magic validation.

#![expect(
    clippy::self_named_module_files,
    reason = "cdn.rs is the documented public module path; submodules live in cdn/ per the module split"
)]

mod fetch;
mod transport;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use w2g_core::media_magic::{format_photo_filename, has_iso_bmff_header};
use w2g_core::pacing::RetryErrorInfo;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::url_path;

use fetch::read_capped_checked;

pub use crate::live_clip_gate::{
    LIVE_CLIP_COOLDOWN_BASE_SECS, LIVE_CLIP_COOLDOWN_MAX_SECS, LIVE_CLIP_MAX_IN_FLIGHT,
    LIVE_CLIP_MIN_INTERVAL, LIVE_CLIP_STOP_POLL_INTERVAL, LiveClipGate, LiveClipPermit,
};
pub use fetch::{fetch_image_bytes, fetch_preview_bytes, fetch_thumbnail_bytes};
pub use transport::{ReqwestStreamResponse, ReqwestTransport};

pub const PREVIEW_TIMEOUT_SECS: u64 = 20;
pub const IMAGE_TIMEOUT_SECS: u64 = 45;
pub const LIVE_CLIP_TIMEOUT_SECS: u64 = 25;
pub const THUMBNAIL_TIMEOUT_SECS: u64 = 15;

const THROTTLE_BACKOFF_BASE_SECS: f64 = 5.0;

pub const PREVIEW_MAX_BYTES: usize = 25 * 1024 * 1024;
pub const IMAGE_MAX_BYTES: usize = 100 * 1024 * 1024;
pub const LIVE_CLIP_MAX_BYTES: usize = 100 * 1024 * 1024;
pub const THUMBNAIL_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const VIDEO_MIN_HEADER_BYTES: usize = 512;

/// Errors raised during Sina CDN media fetching.
#[derive(Debug, Error)]
pub enum MediaFetchError {
    #[error("refusing to download media from disallowed host: {0}")]
    DisallowedHost(String),

    #[error("live photo clip is permanently gone: {0}")]
    LiveClipGone(String),

    #[error("live photo clip exceeds size cap: {0}")]
    LiveClipTooLarge(String),

    #[error("CDN response exceeds size cap: {0}")]
    ResponseTooLarge(String),

    #[error("preview response is a GIF payload: {0}")]
    GifPayload(String),

    #[error("network error: {message}")]
    Network {
        message: String,
        status_code: Option<u16>,
        retry_after_secs: Option<f64>,
        #[source]
        source: Option<Arc<dyn std::error::Error + Send + Sync>>,
    },

    #[error("invalid retry policy: {0}")]
    InvalidPolicy(String),

    #[error("operation aborted due to shutdown signal")]
    Aborted,
}

impl MediaFetchError {
    /// Return `true` when this image fetch error is permanently unrecoverable on retries.
    #[must_use]
    pub const fn is_permanent_image_error(&self) -> bool {
        matches!(
            self,
            Self::DisallowedHost(_)
                | Self::ResponseTooLarge(_)
                | Self::GifPayload(_)
                | Self::Network {
                    status_code: Some(404 | 410),
                    ..
                }
        )
    }
}

/// Outcome of fetching a preview image with optional early GIF abort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewFetch {
    Bytes(Vec<u8>),
    Gif,
    Unavailable,
}

impl RetryErrorInfo for MediaFetchError {
    fn retry_after(&self) -> Option<f64> {
        match self {
            Self::Network {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }

    fn http_status(&self) -> Option<u16> {
        match self {
            Self::Network { status_code, .. } => *status_code,
            _ => None,
        }
    }

    fn err_type(&self) -> &'static str {
        match self {
            Self::DisallowedHost(_) => "DisallowedHost",
            Self::LiveClipGone(_) => "LiveClipGone",
            Self::LiveClipTooLarge(_) => "LiveClipTooLarge",
            Self::ResponseTooLarge(_) => "ResponseTooLarge",
            Self::GifPayload(_) => "GifPayload",
            Self::Network { .. } => "Network",
            Self::InvalidPolicy(_) => "InvalidPolicy",
            Self::Aborted => "Aborted",
        }
    }
}

/// Abstract streamed HTTP response so tests can supply mock responses without network calls.
pub trait HttpResponseStream {
    fn status_code(&self) -> u16;
    fn content_length(&self) -> Option<u64>;
    fn retry_after(&self) -> Option<&str>;
    fn read_chunk(&mut self, buf: &mut [u8]) -> io::Result<usize>;

    fn content_type(&self) -> Option<&str> {
        None
    }

    fn location(&self) -> Option<&str> {
        None
    }

    fn read_all_capped(
        &mut self,
        max_bytes: usize,
        reject_gif: bool,
        stop_event: Option<&StopEvent>,
    ) -> Result<Vec<u8>, MediaFetchError>
    where
        Self: Sized,
    {
        read_capped_checked(self, max_bytes, reject_gif, stop_event)
    }
}

/// Transport abstraction for `GET` requests with desktop Referer and timeout.
pub trait MediaTransport {
    type Response: HttpResponseStream;
    fn get_stream(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError>;

    fn get_stream_no_redirect(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError> {
        self.get_stream(url, referer, user_agent, timeout)
    }
}

/// Return the URL path extension (with leading dot, lowercase), defaulting to `".jpg"`.
#[must_use]
pub fn photo_ext(url: &str) -> String {
    let file_name = url_path(url).rsplit('/').next().unwrap_or("");
    if let Some((stem, ext)) = file_name.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
    {
        return format!(".{}", ext.to_ascii_lowercase());
    }
    ".jpg".to_owned()
}

/// Build the canonical uploaded photo filename `u{uid}-p{post_id}-i{idx:02}{ext}`.
#[must_use]
pub fn generate_photo_filename(
    uid: &str,
    post_id: &str,
    pic_idx: usize,
    large_url: &str,
) -> String {
    format_photo_filename(uid, post_id, pic_idx, &photo_ext(large_url))
}

/// Return `true` when `content` opens with a valid ISO-BMFF or `QuickTime` atom and exceeds 512 bytes.
#[must_use]
pub fn is_video_payload(content: &[u8]) -> bool {
    content.len() > VIDEO_MIN_HEADER_BYTES && has_iso_bmff_header(content)
}

#[cfg(test)]
mod tests;
