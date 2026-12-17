//! Live Photo companion clips: downloading and muxing into Motion Photos in memory.

use w2g_core::logging::{log_debug, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_motion_photo::{MuxError, is_motion_photo, mux_jpeg};
use w2g_weibo::cdn::MediaFetchError;

use crate::models::Candidate;
use crate::ports::MediaDownloader;

/// Outcome of embedding a Live Photo companion clip into its still image.
#[derive(Debug, Clone)]
pub struct LiveMuxResult {
    pub data: Vec<u8>,
    pub embedded: bool,
    pub video_size_bytes: Option<u64>,
    pub fetch_failed: bool,
    pub fetch_error: Option<String>,
}

impl LiveMuxResult {
    const fn unchanged(data: Vec<u8>, embedded: bool) -> Self {
        Self {
            data,
            embedded,
            video_size_bytes: None,
            fetch_failed: false,
            fetch_error: None,
        }
    }

    fn failed(data: Vec<u8>, reason: &str) -> Self {
        Self {
            data,
            embedded: false,
            video_size_bytes: None,
            fetch_failed: true,
            fetch_error: Some(reason.to_owned()),
        }
    }
}

fn handle_live_fetch_error(
    jpg_bytes: Vec<u8>,
    filename: &str,
    pid: &str,
    err: MediaFetchError,
) -> LiveMuxResult {
    match err {
        MediaFetchError::LiveClipGone(_) => {
            log_warn(
                "screen.live",
                None,
                &[],
                &format!(
                    "Live Photo clip for {pid} no longer exists on Weibo; uploading the still without its motion part."
                ),
            );
            LiveMuxResult::unchanged(jpg_bytes, false)
        }
        MediaFetchError::LiveClipTooLarge(msg) => {
            log_warn(
                "screen.live",
                None,
                &[],
                &format!(
                    "Live Photo clip for {pid} exceeds the size cap ({msg}); uploading the still without its motion part."
                ),
            );
            LiveMuxResult::unchanged(jpg_bytes, false)
        }
        MediaFetchError::Aborted => {
            LiveMuxResult::failed(jpg_bytes, "Download aborted by shutdown")
        }
        MediaFetchError::Network { message, .. } => {
            log_warn(
                "screen.live",
                Some("live_clip_retry"),
                &[("pid", pid.into()), ("err", message.as_str().into())],
                &format!(
                    "Live Photo clip for {pid} is unavailable ({message}); keeping the photo pending to retry on a later run."
                ),
            );
            LiveMuxResult::failed(jpg_bytes, "live photo video unavailable")
        }
        other => {
            log_warn(
                "screen.live",
                None,
                &[],
                &format!("Failed to mux motion photo for {filename}: {other}"),
            );
            LiveMuxResult::unchanged(jpg_bytes, false)
        }
    }
}

/// Download the companion Live Photo video (or use a prefetched result) and embed it as Motion Photo.
pub fn mux_live_photo_with_prefetched(
    jpg_bytes: Vec<u8>,
    filename: &str,
    cand: &Candidate,
    prefetched: Option<Result<Option<Vec<u8>>, MediaFetchError>>,
    media: &dyn MediaDownloader,
    stop_event: Option<&StopEvent>,
) -> LiveMuxResult {
    let Some(ref live_url) = cand.live_video_url else {
        return LiveMuxResult::unchanged(jpg_bytes, false);
    };
    if is_motion_photo(&jpg_bytes) {
        return LiveMuxResult::unchanged(jpg_bytes, true);
    }

    let fetch_result =
        prefetched.unwrap_or_else(|| media.fetch_live_video_bytes(live_url, stop_event));
    match fetch_result {
        Ok(Some(video_bytes)) => {
            let muxed = match mux_jpeg(&jpg_bytes, &video_bytes) {
                Ok(muxed) => muxed,
                Err(MuxError::AlreadyMotionPhoto) => {
                    return LiveMuxResult::unchanged(jpg_bytes, true);
                }
                Err(error) => {
                    log_warn(
                        "screen.live",
                        None,
                        &[],
                        &format!(
                            "Could not embed Live Photo motion clip into {filename}: {error}; uploading the original still."
                        ),
                    );
                    return LiveMuxResult::unchanged(jpg_bytes, false);
                }
            };
            log_debug(
                "screen.live",
                None,
                &[],
                &format!(
                    "Embedded Live Photo motion clip ({} KB) into {filename}",
                    video_bytes.len() / 1024
                ),
            );
            LiveMuxResult {
                data: muxed,
                embedded: true,
                video_size_bytes: Some(video_bytes.len() as u64),
                fetch_failed: false,
                fetch_error: None,
            }
        }
        Ok(None) => {
            log_warn(
                "screen.live",
                Some("live_clip_retry"),
                &[("pid", cand.pid.as_str().into())],
                &format!(
                    "Live Photo clip for {} is unavailable; keeping the photo pending to retry on a later run.",
                    cand.pid
                ),
            );
            LiveMuxResult::failed(jpg_bytes, "live photo video unavailable")
        }
        Err(err) => handle_live_fetch_error(jpg_bytes, filename, &cand.pid, err),
    }
}

/// Download the companion Live Photo video and embed it into JPEG bytes as Motion Photo.
pub fn mux_live_photo(
    jpg_bytes: Vec<u8>,
    filename: &str,
    cand: &Candidate,
    media: &dyn MediaDownloader,
    stop_event: Option<&StopEvent>,
) -> LiveMuxResult {
    mux_live_photo_with_prefetched(jpg_bytes, filename, cand, None, media, stop_event)
}
