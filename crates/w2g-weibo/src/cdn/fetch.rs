//! Capped body readers, retry drivers, and image, preview, thumbnail, and Live Photo fetchers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use url::Url;
use w2g_core::constants::DESKTOP_USER_AGENT;
use w2g_core::media_magic::{GIF_MAGIC_HEADERS, is_image_bytes};
use w2g_core::pacing::{
    MAX_RETRY_AFTER_SECONDS, RETRY_MEDIA, RETRY_PREVIEW, RetryOutcomeError, RetryPolicy,
    parse_retry_after, retry, retry_with_sleeper,
};
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::{
    SINA_REFERER, extract_sina_shard, is_weibo_media_url, next_sina_url, rewrite_to_sina_shard,
    rotate_sina_host,
};

use super::{
    HttpResponseStream, IMAGE_TIMEOUT_SECS, LIVE_CLIP_TIMEOUT_SECS, MediaFetchError,
    MediaTransport, PREVIEW_MAX_BYTES, PREVIEW_TIMEOUT_SECS, PreviewFetch,
    THROTTLE_BACKOFF_BASE_SECS, THUMBNAIL_MAX_BYTES, THUMBNAIL_TIMEOUT_SECS, is_video_payload,
};
use crate::live_clip_gate::LiveClipGate;
use crate::shard_selector::{ShardFailureKind, SinaShardSelector};

const STREAM_CHUNK_SIZE: usize = 65_536;

pub(super) const GIF_MAGIC_LEN: usize = 6;

pub(super) fn is_gif_content_type(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("image/gif"))
}

pub(super) fn starts_with_gif_magic(data: &[u8]) -> bool {
    GIF_MAGIC_HEADERS.iter().any(|hdr| data.starts_with(hdr))
}

pub(super) fn initial_capped_capacity(
    content_length: Option<u64>,
    max_bytes: usize,
) -> Result<usize, MediaFetchError> {
    if let Some(declared) = content_length {
        if declared > max_bytes as u64 {
            return Err(MediaFetchError::ResponseTooLarge(format!(
                "CDN response declares {declared} bytes, exceeds {max_bytes}-byte cap"
            )));
        }
        Ok(usize::try_from(declared)
            .unwrap_or(max_bytes)
            .min(max_bytes))
    } else {
        Ok(0)
    }
}

pub(super) fn read_capped_checked<R: HttpResponseStream>(
    resp: &mut R,
    max_bytes: usize,
    reject_gif: bool,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<u8>, MediaFetchError> {
    if reject_gif && is_gif_content_type(resp.content_type()) {
        return Err(MediaFetchError::GifPayload(
            "CDN response Content-Type is image/gif".to_owned(),
        ));
    }
    let initial_cap = initial_capped_capacity(resp.content_length(), max_bytes)?;
    let mut buf = Vec::with_capacity(initial_cap);
    let mut chunk = vec![0u8; STREAM_CHUNK_SIZE];
    let mut gif_magic_checked = false;
    loop {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(MediaFetchError::Aborted);
        }
        let n = resp
            .read_chunk(&mut chunk)
            .map_err(|err| MediaFetchError::Network {
                message: err.to_string(),
                status_code: None,
                retry_after_secs: None,
                source: Some(Arc::new(err)),
            })?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > max_bytes {
            return Err(MediaFetchError::ResponseTooLarge(format!(
                "CDN response exceeds {max_bytes}-byte cap"
            )));
        }
        if reject_gif && !gif_magic_checked && buf.len() >= GIF_MAGIC_LEN {
            gif_magic_checked = true;
            if starts_with_gif_magic(&buf) {
                return Err(MediaFetchError::GifPayload(
                    "CDN response body starts with GIF header".to_owned(),
                ));
            }
        }
    }
    Ok(buf)
}

#[cfg(test)]
pub(super) fn read_capped<R: HttpResponseStream>(
    resp: &mut R,
    max_bytes: usize,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<u8>, MediaFetchError> {
    read_capped_checked(resp, max_bytes, false, stop_event)
}

const fn is_fatal_media_error(err: &MediaFetchError) -> bool {
    matches!(
        err,
        MediaFetchError::ResponseTooLarge(_)
            | MediaFetchError::GifPayload(_)
            | MediaFetchError::LiveClipGone(_)
            | MediaFetchError::LiveClipTooLarge(_)
            | MediaFetchError::DisallowedHost(_)
            | MediaFetchError::InvalidPolicy(_)
            | MediaFetchError::Aborted
    )
}

fn map_retry_outcome<T>(
    outcome: Result<T, RetryOutcomeError<MediaFetchError>>,
) -> Result<T, MediaFetchError> {
    match outcome {
        Ok(val) => Ok(val),
        Err(RetryOutcomeError::Aborted(_) | RetryOutcomeError::AbortedDuringBackoff { .. }) => {
            Err(MediaFetchError::Aborted)
        }
        Err(RetryOutcomeError::InvalidPolicy(attempts)) => Err(MediaFetchError::InvalidPolicy(
            format!("RetryPolicy.attempts must be at least 1, got {attempts}"),
        )),
        Err(RetryOutcomeError::Failed(err)) => Err(err),
    }
}

pub(super) fn run_media_retry<T>(
    policy: RetryPolicy,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
    mut op: impl FnMut(usize) -> Result<T, MediaFetchError>,
) -> Result<T, MediaFetchError> {
    let mut attempt_idx = 0usize;
    let mut step = || {
        let idx = attempt_idx;
        attempt_idx += 1;
        op(idx)
    };
    let outcome = if let Some(custom_sleep) = sleeper {
        retry_with_sleeper(
            &mut step,
            policy,
            is_fatal_media_error,
            "sina_cdn",
            stop_event,
            false,
            |secs, stop| {
                if stop.is_some_and(StopEvent::is_set) {
                    return true;
                }
                if secs > 0.0 {
                    custom_sleep(Duration::from_secs_f64(secs));
                }
                stop.is_some_and(StopEvent::is_set)
            },
        )
    } else {
        retry(
            &mut step,
            policy,
            is_fatal_media_error,
            "sina_cdn",
            stop_event,
            false,
        )
    };
    map_retry_outcome(outcome)
}

fn parse_response_retry_after<R: HttpResponseStream>(resp: &R) -> Option<f64> {
    resp.retry_after()
        .and_then(|v| parse_retry_after(v, MAX_RETRY_AFTER_SECONDS))
}

const fn should_penalize_shard_for_status(status: u16) -> bool {
    !matches!(status, 400 | 404 | 410)
}

/// Shared request parameters for the shard-routed image fetchers.
#[derive(Clone, Copy)]
pub(super) struct ImageFetchRequest<'a> {
    pub(super) url: &'a str,
    pub(super) timeout: Duration,
    pub(super) max_bytes: usize,
    pub(super) reject_gif: bool,
    pub(super) policy: RetryPolicy,
    pub(super) selector: Option<&'a SinaShardSelector>,
    pub(super) stop_event: Option<&'a StopEvent>,
    pub(super) sleeper: Option<&'a dyn Fn(Duration)>,
}

pub(super) fn fetch_sina_image_bytes_with_selector<T: MediaTransport>(
    transport: &T,
    request: ImageFetchRequest<'_>,
) -> Result<Vec<u8>, MediaFetchError> {
    let ImageFetchRequest {
        url,
        timeout,
        max_bytes,
        reject_gif,
        policy,
        selector,
        stop_event,
        sleeper,
    } = request;
    let shard_order = selector.map(SinaShardSelector::pick_order);
    let base_url = if shard_order.is_some() {
        String::new()
    } else {
        next_sina_url(url)
    };
    run_media_retry(policy, stop_event, sleeper, |attempt_idx| {
        let target_url = if let Some(order) = shard_order {
            rewrite_to_sina_shard(url, order[attempt_idx % order.len()])
        } else if attempt_idx == 0 {
            base_url.clone()
        } else {
            rotate_sina_host(&base_url, attempt_idx)
        };
        let shard_idx = extract_sina_shard(&target_url);
        let started = Instant::now();
        let mut resp =
            match transport.get_stream(&target_url, SINA_REFERER, DESKTOP_USER_AGENT, timeout) {
                Ok(resp) => resp,
                Err(err) => {
                    if let (Some(sel), Some(idx)) = (selector, shard_idx)
                        && !is_fatal_media_error(&err)
                    {
                        sel.record_failure(idx, ShardFailureKind::Transport);
                    }
                    return Err(err);
                }
            };
        // Measure TTFB rather than total transfer duration so large originals do not skew EWMA.
        let ttfb = started.elapsed();
        let status = resp.status_code();
        if status != 200 {
            let is_throttle = status == 418 || status == 429;
            let retry_after_secs = parse_response_retry_after(&resp).or_else(|| {
                is_throttle.then(|| THROTTLE_BACKOFF_BASE_SECS * (attempt_idx + 1) as f64)
            });
            if let (Some(sel), Some(idx)) = (selector, shard_idx)
                && should_penalize_shard_for_status(status)
            {
                let kind = if is_throttle {
                    ShardFailureKind::Throttle
                } else {
                    ShardFailureKind::Transport
                };
                sel.record_failure(idx, kind);
            }
            return Err(MediaFetchError::Network {
                message: format!("HTTP {status} for {target_url}"),
                status_code: Some(status),
                retry_after_secs,
                source: None,
            });
        }
        let data = match resp.read_all_capped(max_bytes, reject_gif, stop_event) {
            Ok(data) => data,
            Err(err) => {
                if let (Some(sel), Some(idx)) = (selector, shard_idx)
                    && !is_fatal_media_error(&err)
                {
                    sel.record_failure(idx, ShardFailureKind::Transport);
                }
                return Err(err);
            }
        };
        if !is_image_bytes(&data) {
            if let (Some(sel), Some(idx)) = (selector, shard_idx) {
                sel.record_failure(idx, ShardFailureKind::Transport);
            }
            return Err(MediaFetchError::Network {
                message: format!("Non-image payload ({} bytes) for {target_url}", data.len()),
                status_code: None,
                retry_after_secs: None,
                source: None,
            });
        }
        if let (Some(sel), Some(idx)) = (selector, shard_idx) {
            sel.record_success(idx, ttfb);
        }
        Ok(data)
    })
}

pub(super) fn fetch_image_bytes_inner<T: MediaTransport>(
    transport: &T,
    url: &str,
    max_bytes: usize,
    selector: Option<&SinaShardSelector>,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Result<Option<Vec<u8>>, MediaFetchError> {
    if !is_weibo_media_url(url) {
        return Err(MediaFetchError::DisallowedHost(url.to_owned()));
    }
    match fetch_sina_image_bytes_with_selector(
        transport,
        ImageFetchRequest {
            url,
            timeout: Duration::from_secs(IMAGE_TIMEOUT_SECS),
            max_bytes,
            reject_gif: false,
            policy: RETRY_MEDIA,
            selector,
            stop_event,
            sleeper,
        },
    ) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(MediaFetchError::ResponseTooLarge(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

pub(super) fn fetch_preview_bytes_checked_inner<T: MediaTransport>(
    transport: &T,
    url: &str,
    reject_gif: bool,
    selector: Option<&SinaShardSelector>,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> PreviewFetch {
    if !is_weibo_media_url(url) {
        return PreviewFetch::Unavailable;
    }
    match fetch_sina_image_bytes_with_selector(
        transport,
        ImageFetchRequest {
            url,
            timeout: Duration::from_secs(PREVIEW_TIMEOUT_SECS),
            max_bytes: PREVIEW_MAX_BYTES,
            reject_gif,
            policy: RETRY_PREVIEW,
            selector,
            stop_event,
            sleeper,
        },
    ) {
        Ok(bytes) => PreviewFetch::Bytes(bytes),
        Err(MediaFetchError::GifPayload(_)) => PreviewFetch::Gif,
        Err(_) => PreviewFetch::Unavailable,
    }
}

pub(super) fn fetch_preview_bytes_inner<T: MediaTransport>(
    transport: &T,
    url: &str,
    selector: Option<&SinaShardSelector>,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Option<Vec<u8>> {
    match fetch_preview_bytes_checked_inner(transport, url, false, selector, stop_event, sleeper) {
        PreviewFetch::Bytes(bytes) => Some(bytes),
        PreviewFetch::Gif | PreviewFetch::Unavailable => None,
    }
}

pub(super) fn fetch_thumbnail_bytes_inner<T: MediaTransport>(
    transport: &T,
    url: &str,
    selector: Option<&SinaShardSelector>,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Result<Vec<u8>, MediaFetchError> {
    if !is_weibo_media_url(url) {
        return Err(MediaFetchError::DisallowedHost(url.to_owned()));
    }
    fetch_sina_image_bytes_with_selector(
        transport,
        ImageFetchRequest {
            url,
            timeout: Duration::from_secs(THUMBNAIL_TIMEOUT_SECS),
            max_bytes: THUMBNAIL_MAX_BYTES,
            reject_gif: false,
            policy: RETRY_PREVIEW,
            selector,
            stop_event,
            sleeper,
        },
    )
}

/// Fetch an original `/large` image into memory with shard rotation, size cap, and magic verification.
///
/// Returns `Ok(None)` when the response exceeds `max_bytes`.
///
/// # Errors
/// Returns [`MediaFetchError`] on disallowed host, exhausted retries, or shutdown abort.
pub fn fetch_image_bytes<T: MediaTransport>(
    transport: &T,
    url: &str,
    max_bytes: usize,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Result<Option<Vec<u8>>, MediaFetchError> {
    fetch_image_bytes_inner(transport, url, max_bytes, None, stop_event, sleeper)
}

/// Fetch a preview image (`mw1024`) into memory for screening.
///
/// Returns `None` on disallowed host, oversized payload, or exhausted retries.
pub fn fetch_preview_bytes<T: MediaTransport>(
    transport: &T,
    url: &str,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Option<Vec<u8>> {
    fetch_preview_bytes_inner(transport, url, None, stop_event, sleeper)
}

/// Fetch a Sina CDN thumbnail (capped at [`THUMBNAIL_MAX_BYTES`]) with shard rotation and magic check.
///
/// # Errors
/// Returns [`MediaFetchError`] on disallowed host, oversized payload, exhausted retries,
/// or shutdown abort.
pub fn fetch_thumbnail_bytes<T: MediaTransport>(
    transport: &T,
    url: &str,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Result<Vec<u8>, MediaFetchError> {
    fetch_thumbnail_bytes_inner(transport, url, None, stop_event, sleeper)
}

fn is_video_weibo_signing_url(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .host_str()
                .map(|host| host.eq_ignore_ascii_case("video.weibo.com"))
        })
        .unwrap_or(false)
}

fn resolve_live_redirect_target(
    base_url: &str,
    location: Option<&str>,
) -> Result<String, MediaFetchError> {
    let raw_location = location
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MediaFetchError::Network {
            message: format!("Live video redirect missing Location header for {base_url}"),
            status_code: None,
            retry_after_secs: None,
            source: None,
        })?;
    let resolved = Url::parse(base_url)
        .and_then(|base| base.join(raw_location))
        .map_err(|err| MediaFetchError::Network {
            message: format!("Invalid live video redirect Location {raw_location:?}: {err}"),
            status_code: None,
            retry_after_secs: None,
            source: None,
        })?;
    let target = resolved.to_string();
    if !is_weibo_media_url(&target) {
        return Err(MediaFetchError::DisallowedHost(target));
    }
    Ok(target)
}

fn read_live_video_body<R: HttpResponseStream>(
    resp: &mut R,
    url: &str,
    max_bytes: usize,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<u8>, MediaFetchError> {
    let status = resp.status_code();
    if status == 404 || status == 410 {
        return Err(MediaFetchError::LiveClipGone(format!(
            "HTTP {status} for {url}"
        )));
    }
    if status == 200 {
        let data = resp
            .read_all_capped(max_bytes, false, stop_event)
            .map_err(|e| match e {
                MediaFetchError::ResponseTooLarge(msg) => MediaFetchError::LiveClipTooLarge(msg),
                other => other,
            })?;
        if is_video_payload(&data) {
            return Ok(data);
        }
        return Err(MediaFetchError::LiveClipGone(format!(
            "CDN served a {}-byte non-video body for {url}",
            data.len()
        )));
    }
    let retry_after_secs = parse_response_retry_after(resp);
    Err(MediaFetchError::Network {
        message: format!("Invalid live video response (HTTP {status}) for {url}"),
        status_code: Some(status),
        retry_after_secs,
        source: None,
    })
}

pub(super) fn fetch_live_video_inner<T: MediaTransport>(
    transport: &T,
    url: &str,
    max_bytes: usize,
    policy: RetryPolicy,
    gate: Option<&LiveClipGate>,
    stop_event: Option<&StopEvent>,
    sleeper: Option<&dyn Fn(Duration)>,
) -> Result<Vec<u8>, MediaFetchError> {
    if !is_weibo_media_url(url) {
        return Err(MediaFetchError::DisallowedHost(url.to_owned()));
    }
    let timeout = Duration::from_secs(LIVE_CLIP_TIMEOUT_SECS);
    run_media_retry(policy, stop_event, sleeper, |_| {
        let permit = match gate {
            Some(g) => Some(g.acquire(stop_event)?),
            None => None,
        };
        let is_signing = is_video_weibo_signing_url(url);
        let mut resp = if is_signing {
            transport.get_stream_no_redirect(url, SINA_REFERER, DESKTOP_USER_AGENT, timeout)?
        } else {
            transport.get_stream(url, SINA_REFERER, DESKTOP_USER_AGENT, timeout)?
        };
        let status = resp.status_code();
        if is_signing && matches!(status, 301 | 302 | 303 | 307 | 308) {
            let redirect_url = resolve_live_redirect_target(url, resp.location())?;
            if let Some(g) = gate {
                g.record_success();
            }
            drop(permit);
            drop(resp);
            let mut cdn_resp =
                transport.get_stream(&redirect_url, SINA_REFERER, DESKTOP_USER_AGENT, timeout)?;
            return read_live_video_body(&mut cdn_resp, &redirect_url, max_bytes, stop_event);
        }
        let body_res = read_live_video_body(&mut resp, url, max_bytes, stop_event);
        match &body_res {
            Ok(_) => {
                if let Some(g) = gate {
                    g.record_success();
                }
            }
            Err(MediaFetchError::Network {
                status_code: Some(418 | 429),
                retry_after_secs,
                ..
            }) => {
                if let Some(g) = gate {
                    g.record_throttle(*retry_after_secs);
                }
            }
            Err(_) => {}
        }
        body_res
    })
}
