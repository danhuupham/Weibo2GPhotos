//! Redirect-safe Sina CDN thumbnail size mapping and pooled blocking HTTPS fetcher across `wx1..wx4`.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub use crate::sina_cdn::{
    DESKTOP_USER_AGENT, SINA_REFERER, is_safe_path_segment, next_sina_url, rotate_sina_host,
    sina_url,
};
use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};

use super::dns::FastestIpResolver;

/// Default request timeout for Sina CDN thumbnail fetches.
pub const CDN_TIMEOUT_SECONDS: u64 = 15;

/// Number of `wx1..wx4` host rotation attempts per thumbnail fetch.
pub const CDN_ATTEMPTS: usize = 4;

/// Maximum thumbnail body size accepted by [`CdnClient`] (2 MiB).
pub const CDN_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Compressed-byte limit for an explicitly opened still preview, never a speculative read.
pub const SELECTED_PREVIEW_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Compressed-byte limit for the original of an explicitly opened GIF.
pub const GIF_PREVIEW_MAX_BYTES: usize = 12 * 1024 * 1024;
const GIF_PREVIEW_FALLBACK_BYTES: [usize; 2] = [8 * 1024 * 1024, 4 * 1024 * 1024];

/// A canonical, validated GIF rendition URL and its cumulative response-body cap.
pub struct SelectedGifSource {
    url: String,
    max_bytes: usize,
}

impl SelectedGifSource {
    /// Some GIFs retain a JPEG suffix; use screening evidence or the Sina media tag as well.
    #[must_use]
    pub fn from_record(pid: &str, ext: &str, status: &str) -> Option<Self> {
        let ext = ext.trim();
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        if !is_safe_path_segment(pid)
            || !(ext.eq_ignore_ascii_case("gif")
                || ((status == crate::models::PhotoStatus::Gif.as_str()
                    || crate::sina_cdn::is_sina_gif_pid(pid))
                    && ["jpg", "jpeg", "png", "webp"]
                        .iter()
                        .any(|s| ext.eq_ignore_ascii_case(s))))
        {
            return None;
        }
        Some(Self {
            url: sina_url(pid, &ext.to_ascii_lowercase(), "large"),
            max_bytes: GIF_PREVIEW_MAX_BYTES,
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// The original and two proportional routes together permit at most
    /// 24 MiB of response bodies, plus one oversize-detection byte per route.
    /// Each route's body allowance is shared by its existing shard retries.
    #[must_use]
    pub fn renditions(&self) -> [Self; 3] {
        [
            ("large", GIF_PREVIEW_MAX_BYTES),
            (ThumbSize::Preview.dir(), GIF_PREVIEW_FALLBACK_BYTES[0]),
            (ThumbSize::Medium.dir(), GIF_PREVIEW_FALLBACK_BYTES[1]),
        ]
        .map(|(size, max_bytes)| Self {
            url: crate::sina_cdn::to_weibo_size(&self.url, size),
            max_bytes,
        })
    }
}

/// Maximum number of HTTP redirects followed on Sina CDN requests.
pub const CDN_MAX_REDIRECTS: usize = 5;

/// Decide whether a Sina CDN redirect target may be followed.
///
/// `redirects_so_far` mirrors `reqwest`'s `Attempt::previous().len()`, which counts the initial
/// URL too (so the first redirect arrives with `1`); five redirects are followed and the sixth is
/// rejected, and every hop must stay on a Weibo media host.
#[must_use]
pub fn is_sina_redirect_allowed(target: &str, redirects_so_far: usize) -> bool {
    redirects_so_far <= CDN_MAX_REDIRECTS && crate::sina_cdn::is_weibo_media_url(target)
}

/// Build the shared `reqwest` redirect policy restricting redirects to Weibo media hosts within
/// [`CDN_MAX_REDIRECTS`].
#[must_use]
pub fn sina_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if is_sina_redirect_allowed(attempt.url().as_str(), attempt.previous().len()) {
            attempt.follow()
        } else {
            attempt.error("disallowed CDN redirect")
        }
    })
}

/// Dashboard thumbnail size variants mapped to Sina CDN path prefixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThumbSize {
    #[default]
    Small,
    Grid,
    Medium,
    Preview,
    Loupe,
}

impl ThumbSize {
    /// Return the Sina CDN directory name for this thumbnail size.
    #[must_use]
    pub const fn dir(self) -> &'static str {
        match self {
            Self::Small => "thumb300",
            Self::Grid => "orj360",
            Self::Medium => "mw690",
            Self::Preview => "mw1024",
            Self::Loupe => "mw2000",
        }
    }
}

/// Errors produced when fetching thumbnail bytes from Sina CDN.
#[derive(Debug, thiserror::Error)]
pub enum CdnError {
    #[error("HTTP {0}")]
    Http(u16),
    #[error("{0}")]
    InvalidImage(&'static str),
    #[error("{0}")]
    UnexpectedContent(String),
    #[error("{0}")]
    Oversized(String),
    #[error("{0}")]
    Fetch(String),
    #[error("{context}: {source}")]
    Transport {
        context: &'static str,
        #[source]
        source: reqwest::Error,
    },
}

impl CdnError {
    /// A missing or unusable rendition can fall back; connection, service and permission failures cannot.
    #[must_use]
    pub fn permits_smaller_rendition(&self) -> bool {
        matches!(
            self,
            Self::Oversized(_) | Self::InvalidImage(_) | Self::Http(404 | 410)
        )
    }
}

fn default_cdn_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(REFERER, HeaderValue::from_static(SINA_REFERER));
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT));
    headers
}

fn validate_response_head(
    status: reqwest::StatusCode,
    headers: &HeaderMap,
    content_length: Option<u64>,
    limit: usize,
) -> Result<String, CdnError> {
    if status != reqwest::StatusCode::OK {
        return Err(CdnError::Http(status.as_u16()));
    }
    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !content_type.to_ascii_lowercase().starts_with("image/") {
        return Err(CdnError::UnexpectedContent(format!(
            "non-image content-type {content_type:?}"
        )));
    }
    if let Some(declared) = content_length
        && declared > limit as u64
    {
        return Err(CdnError::Oversized(format!(
            "CDN response declares {declared} bytes, exceeds {limit}-byte cap"
        )));
    }
    Ok(content_type)
}

fn validate_image_body(buf: &[u8], content_type: &str, limit: usize) -> Result<(), CdnError> {
    if buf.len() > limit {
        return Err(CdnError::Oversized(format!(
            "CDN response exceeds {limit}-byte cap"
        )));
    }
    if !content_type.to_ascii_lowercase().starts_with("image/") {
        return Err(CdnError::UnexpectedContent(format!(
            "non-image content-type {content_type:?}"
        )));
    }
    if buf.is_empty() {
        return Err(CdnError::InvalidImage("empty CDN image body"));
    }
    if !crate::media_magic::is_image_bytes(buf) {
        let start = buf.trim_ascii_start();
        // Some blocked requests return a text document with status 200 and an image MIME.
        if std::str::from_utf8(buf).is_ok()
            || start.starts_with(b"\xef\xbb\xbf")
            || start.starts_with(b"\xff\xfe")
            || start.starts_with(b"\xfe\xff")
            || start.starts_with(b"\x00\x00\xfe\xff")
            || matches!(start.first(), Some(b'<' | b'{' | b'['))
        {
            return Err(CdnError::UnexpectedContent(
                "CDN returned text instead of an image".into(),
            ));
        }
        return Err(CdnError::InvalidImage(
            "CDN response body failed image magic-byte check",
        ));
    }
    Ok(())
}

/// Pooled blocking HTTPS client for fetching Sina thumbnails across `wx1..wx4`.
#[derive(Debug, Clone)]
pub struct CdnClient {
    client: reqwest::blocking::Client,
}

impl CdnClient {
    /// Construct a pooled blocking HTTP client configured with Sina desktop headers and
    /// [`sina_redirect_policy`].
    ///
    /// # Errors
    /// Returns [`CdnError::Transport`] if the TLS/HTTP client cannot be initialized.
    pub fn try_new() -> Result<Self, CdnError> {
        let client = reqwest::blocking::Client::builder()
            .dns_resolver(Arc::new(FastestIpResolver::for_sina_cdn()))
            .default_headers(default_cdn_headers())
            .redirect(sina_redirect_policy())
            .timeout(Duration::from_secs(CDN_TIMEOUT_SECONDS))
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .build()
            .map_err(|source| CdnError::Transport {
                context: "failed to build CDN HTTP client",
                source,
            })?;
        Ok(Self { client })
    }

    /// Fetch image bytes from Sina CDN with `Referer: https://weibo.com/`,
    /// capping response size at [`CDN_MAX_BYTES`] and rotating across `wx1..wx4`.
    ///
    /// # Errors
    /// Reports disallowed URLs, oversized or invalid payloads, HTTP and transport errors.
    pub fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        self.fetch_bounded(url, CDN_MAX_BYTES, None)
    }

    /// Load a selected Loupe preview with the same host and response checks as thumbnails.
    pub fn fetch_selected_preview(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        self.fetch_bounded(url, SELECTED_PREVIEW_MAX_BYTES, None)
    }

    /// Load a bounded rendition of an explicitly opened GIF; never accept a caller-provided URL.
    pub fn fetch_selected_gif(
        &self,
        source: &SelectedGifSource,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, CdnError> {
        fetch_gif_from_shards(source, cancelled, |url, limit, bytes_read| {
            self.fetch_once_measured(url, limit, bytes_read)
        })
    }

    fn fetch_bounded(
        &self,
        url: &str,
        limit: usize,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, CdnError> {
        fetch_from_shards(url, cancelled, |url| self.fetch_once(url, limit))
    }

    fn fetch_once(&self, url: &str, limit: usize) -> Result<Vec<u8>, CdnError> {
        self.fetch_once_measured(url, limit, &mut 0)
    }

    fn fetch_once_measured(
        &self,
        url: &str,
        limit: usize,
        bytes_read: &mut usize,
    ) -> Result<Vec<u8>, CdnError> {
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|source| CdnError::Transport {
                context: "CDN request failed",
                source,
            })?;
        let content_type =
            validate_response_head(resp.status(), resp.headers(), resp.content_length(), limit)?;

        let initial_cap = resp
            .content_length()
            .and_then(|n| usize::try_from(n).ok())
            .map_or(0, |n| n.min(limit));
        let mut buf = Vec::with_capacity(initial_cap);
        let read = resp.take((limit + 1) as u64).read_to_end(&mut buf);
        // Account even for a response stream that failed after reading some bytes.
        *bytes_read = buf.len();
        read.map_err(|err| CdnError::Fetch(format!("CDN stream read failed: {err}")))?;
        if buf.len() > limit {
            return Err(CdnError::Oversized(format!(
                "CDN response exceeds {limit}-byte cap"
            )));
        }
        validate_image_body(&buf, &content_type, limit)?;
        Ok(buf)
    }
}

fn fetch_gif_from_shards(
    source: &SelectedGifSource,
    cancelled: &AtomicBool,
    mut fetch_once: impl FnMut(&str, usize, &mut usize) -> Result<Vec<u8>, CdnError>,
) -> Result<Vec<u8>, CdnError> {
    let allowance = source.max_bytes();
    let mut remaining = allowance;
    fetch_from_shards(source.url(), Some(cancelled), |url| {
        if remaining == 0 {
            return Err(CdnError::Fetch("GIF response budget exhausted".to_owned()));
        }
        let mut bytes_read = 0;
        let limit = remaining;
        let result = fetch_once(url, limit, &mut bytes_read);
        remaining = remaining.saturating_sub(bytes_read);
        if limit < allowance && matches!(result, Err(CdnError::Oversized(_))) {
            // An interrupted previous stream reduced this retry's allowance.
            // Do not misclassify that transport failure as an unavailable size.
            Err(CdnError::Fetch(
                "GIF response budget exhausted after an interrupted read".into(),
            ))
        } else {
            result
        }
    })
}

fn fetch_from_shards(
    url: &str,
    cancelled: Option<&AtomicBool>,
    mut fetch_once: impl FnMut(&str) -> Result<Vec<u8>, CdnError>,
) -> Result<Vec<u8>, CdnError> {
    if !crate::sina_cdn::is_weibo_media_url(url) {
        return Err(CdnError::Fetch(format!(
            "disallowed non-Weibo media URL: {url}"
        )));
    }
    let base = next_sina_url(url);
    let attempts = if crate::sina_cdn::is_legacy_sina_preview_url(url) {
        // The explicit bounded legacy route has no known interchangeable shards.
        1
    } else {
        CDN_ATTEMPTS
    };
    let mut last_error: Option<CdnError> = None;
    for attempt in 0..attempts {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(CdnError::Fetch("preview dismissed".to_owned()));
        }
        let current = rotate_sina_host(&base, attempt);
        match fetch_once(&current) {
            Ok(bytes) => return Ok(bytes),
            Err(
                err @ (CdnError::Oversized(_)
                | CdnError::InvalidImage(_)
                | CdnError::UnexpectedContent(_)
                | CdnError::Http(401 | 403 | 418 | 429)),
            ) => return Err(err),
            // A missing last shard cannot erase a transport/server failure on an earlier one.
            Err(CdnError::Http(404 | 410))
                if !matches!(last_error, None | Some(CdnError::Http(404 | 410))) => {}
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| CdnError::Fetch("CDN fetch failed".to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_preview_is_one_request_even_when_missing_or_unavailable() {
        for url in [
            "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&690",
            "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690",
        ] {
            for code in [401, 403, 404, 410, 418, 429, 503] {
                let mut requests = Vec::new();
                let result = fetch_from_shards(url, None, |target| {
                    requests.push(target.to_owned());
                    Err(CdnError::Http(code))
                });
                assert!(matches!(result, Err(CdnError::Http(actual)) if actual == code));
                assert_eq!(requests, [url]);
            }
        }
    }

    #[test]
    fn missing_canonical_shards_do_not_hide_a_transport_failure() {
        let mut count = 0;
        let result = fetch_from_shards(
            "https://wx1.sinaimg.cn/mw1024/0123abcdg7Synthetic01.jpg",
            None,
            |_| {
                count += 1;
                if count == 1 {
                    let source = reqwest::blocking::Client::new()
                        .get("not a URL")
                        .build()
                        .unwrap_err();
                    return Err(CdnError::Transport {
                        context: "synthetic response transport",
                        source,
                    });
                }
                Err(CdnError::Http(404))
            },
        );
        assert_eq!(count, CDN_ATTEMPTS);
        assert!(matches!(result, Err(CdnError::Transport { .. })));
    }

    #[test]
    fn gif_rendition_body_allowance_includes_interrupted_shard_reads() {
        let source = SelectedGifSource::from_record("fixture", ".gif", "gif").unwrap();
        let mut limits = Vec::new();
        let result = fetch_gif_from_shards(&source, &AtomicBool::new(false), |_, limit, read| {
            limits.push(limit);
            if limits.len() == 1 {
                *read = limit - 8;
                return Err(CdnError::Fetch("interrupted body".into()));
            }
            *read = limit;
            Err(CdnError::Fetch("second interrupted body".into()))
        });
        assert!(matches!(result, Err(CdnError::Fetch(_))));
        assert_eq!(limits, [GIF_PREVIEW_MAX_BYTES, 8]);
        assert_eq!(
            source.renditions().map(|candidate| candidate.max_bytes()),
            [12 * 1024 * 1024, 8 * 1024 * 1024, 4 * 1024 * 1024]
        );
    }

    #[test]
    fn originals_are_confined_to_opened_gif_identities_and_have_separate_transport_limits() {
        let tagged = "001SyntheticPidExamplg20u01hcq00";
        for (pid, ext, status) in [
            ("singer", ".GIF", "uploaded"),
            (tagged, ".jpg", "uploaded"),
            ("scanned", "png", "gif"),
        ] {
            let source = SelectedGifSource::from_record(pid, ext, status).unwrap();
            for (rendition, directory) in
                source.renditions().iter().zip(["large", "mw1024", "mw690"])
            {
                assert_eq!(
                    rendition.url(),
                    format!(
                        "https://wx1.sinaimg.cn/{directory}/{pid}.{}",
                        ext.trim_start_matches('.').to_lowercase()
                    )
                );
            }
        }
        for (pid, ext, status) in [
            ("../escape", "gif", "gif"),
            ("plain", "jpg", "uploaded"),
            ("plain", "../gif", "gif"),
            ("plain", "svg", "gif"),
        ] {
            assert!(SelectedGifSource::from_record(pid, ext, status).is_none());
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("image/gif"),
        );
        let status = reqwest::StatusCode::OK;
        assert!(
            validate_response_head(
                status,
                &headers,
                Some(CDN_MAX_BYTES as u64 + 1),
                CDN_MAX_BYTES
            )
            .is_err()
        );
        assert!(
            validate_response_head(
                status,
                &headers,
                Some(CDN_MAX_BYTES as u64 + 1),
                GIF_PREVIEW_MAX_BYTES
            )
            .is_ok()
        );
        assert!(
            validate_response_head(
                status,
                &headers,
                Some(GIF_PREVIEW_MAX_BYTES as u64 + 1),
                GIF_PREVIEW_MAX_BYTES
            )
            .is_err()
        );
        assert!(matches!(
            validate_image_body(b"GIF89a", "image/gif", 5),
            Err(CdnError::Oversized(_))
        ));
    }

    #[test]
    fn selected_stills_have_a_separate_bounded_budget() {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("image/jpeg"),
        );
        let accepts = |len, limit| {
            validate_response_head(reqwest::StatusCode::OK, &headers, Some(len), limit).is_ok()
        };
        let mib = 1024 * 1024;
        assert!(!accepts(2 * mib + 1, CDN_MAX_BYTES));
        assert!(accepts(8 * mib, SELECTED_PREVIEW_MAX_BYTES));
        assert!(!accepts(8 * mib + 1, SELECTED_PREVIEW_MAX_BYTES));
    }

    #[test]
    fn validate_image_body_checks_magic_bytes_as_well_as_content_type() {
        let valid_jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF";
        assert!(validate_image_body(valid_jpeg, "image/jpeg", CDN_MAX_BYTES).is_ok());

        let url = "https://wx1.sinaimg.cn/mw1024/fixture.jpg";
        for (mime, body, smaller) in [
            ("image/jpeg", &b"<html>blocked</html>"[..], false),
            ("image/jpeg", b"\xef\xbb\xbf<html>blocked</html>", false),
            ("image/jpeg", br#" {"error":"rate limit"}"#, false),
            ("image/jpeg", b"service unavailable", false),
            ("image/jpeg", b"\xff\xfe<\0h\0", false),
            ("text/html", b"", false),
            ("image/jpeg", b"", true),
            ("image/jpeg", b"\xf4\x01\x05\x80", true),
        ] {
            let mut attempts = 0;
            let error = fetch_from_shards(url, None, |_| {
                attempts += 1;
                validate_image_body(body, mime, CDN_MAX_BYTES)?;
                Ok(body.to_vec())
            })
            .unwrap_err();
            assert_eq!(attempts, 1);
            assert_eq!(error.permits_smaller_rendition(), smaller, "{error}");
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("text/html"),
        );
        assert!(
            !validate_response_head(
                reqwest::StatusCode::OK,
                &headers,
                Some(u64::MAX),
                CDN_MAX_BYTES
            )
            .unwrap_err()
            .permits_smaller_rendition()
        );
    }

    #[test]
    fn bounded_shard_failover_stops_on_denial_and_throttling() {
        let url = "https://wx1.sinaimg.cn/mw1024/fixture.jpg";
        for (code, count) in [
            (401, 1),
            (403, 1),
            (418, 1),
            (429, 1),
            (404, CDN_ATTEMPTS),
            (410, CDN_ATTEMPTS),
            (503, CDN_ATTEMPTS),
        ] {
            let mut attempts = 0;
            let err = fetch_from_shards(url, None, |_| {
                attempts += 1;
                validate_response_head(
                    reqwest::StatusCode::from_u16(code).unwrap(),
                    &HeaderMap::new(),
                    None,
                    CDN_MAX_BYTES,
                )?;
                unreachable!()
            })
            .unwrap_err();
            assert!(matches!(err,CdnError::Http(actual) if actual==code));
            assert_eq!(attempts, count);
        }
        let mut attempts = 0;
        let err = fetch_from_shards(url, None, |_| {
            attempts += 1;
            Err(CdnError::Http(if attempts == 1 { 503 } else { 404 }))
        })
        .unwrap_err();
        assert_eq!(attempts, CDN_ATTEMPTS);
        assert!(matches!(err, CdnError::Http(503)));
        assert!(!err.permits_smaller_rendition());
    }

    #[test]
    fn fetch_bytes_rejects_disallowed_non_weibo_hosts_without_network() {
        let client = CdnClient::try_new().expect("build CDN client");
        let err = client
            .fetch_bytes("https://evil.example/photo.jpg")
            .expect_err("non-Weibo host must be rejected");
        assert!(matches!(err, CdnError::Fetch(msg) if msg.contains("disallowed")));
    }

    #[test]
    fn redirect_policy_requires_weibo_media_targets_within_hop_cap() {
        let weibo = "https://wx2.sinaimg.cn/thumb300/abc.jpg";
        for hops in 1..=CDN_MAX_REDIRECTS {
            assert!(
                is_sina_redirect_allowed(weibo, hops),
                "hop {hops} must be allowed"
            );
        }
        assert!(!is_sina_redirect_allowed(weibo, CDN_MAX_REDIRECTS + 1));
        assert!(!is_sina_redirect_allowed("https://evil.example/abc.jpg", 1));
        assert!(!is_sina_redirect_allowed(
            "http://127.0.0.1:8080/abc.jpg",
            1
        ));
    }

    #[test]
    fn fetch_once_rejects_redirects_to_non_weibo_hosts() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind redirect server");
        let addr = listener.local_addr().expect("redirect server addr");
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut buf = [0_u8; 1024];
            let _ = sock.read(&mut buf).expect("read request");
            sock.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: https://evil.example/photo.jpg\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .expect("write redirect");
        });

        let client = CdnClient::try_new().expect("build CDN client");
        let err = client
            .fetch_once(&format!("http://{addr}/photo.jpg"), CDN_MAX_BYTES)
            .expect_err("redirect to a non-Weibo host must be rejected");
        let mut chain = Vec::new();
        let mut source = std::error::Error::source(&err);
        while let Some(current) = source {
            chain.push(current.to_string());
            source = current.source();
        }
        assert!(
            chain
                .iter()
                .any(|msg| msg.contains("disallowed CDN redirect")),
            "redirect policy must be the cause, got {chain:?}"
        );
        server.join().expect("redirect server");
    }
}
