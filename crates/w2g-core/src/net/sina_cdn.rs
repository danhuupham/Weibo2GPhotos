//! Redirect-safe Sina CDN thumbnail size mapping and pooled blocking HTTPS fetcher across `wx1..wx4`.

use std::io::Read;
use std::sync::Arc;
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
    Preview,
}

impl ThumbSize {
    /// Return the Sina CDN directory name for this thumbnail size.
    #[must_use]
    pub const fn dir(self) -> &'static str {
        match self {
            Self::Small => "thumb300",
            Self::Grid => "orj360",
            Self::Preview => "mw1024",
        }
    }
}

/// Errors produced when fetching thumbnail bytes from Sina CDN.
#[derive(Debug, thiserror::Error)]
pub enum CdnError {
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
) -> Result<String, CdnError> {
    if status != reqwest::StatusCode::OK {
        return Err(CdnError::Fetch(format!("HTTP {}", status.as_u16())));
    }
    if let Some(declared) = content_length
        && declared > CDN_MAX_BYTES as u64
    {
        return Err(CdnError::Oversized(format!(
            "CDN response declares {declared} bytes, exceeds {CDN_MAX_BYTES}-byte cap"
        )));
    }
    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    Ok(content_type)
}

fn validate_image_body(buf: &[u8], content_type: &str) -> Result<(), CdnError> {
    if buf.len() > CDN_MAX_BYTES {
        return Err(CdnError::Oversized(format!(
            "CDN response exceeds {CDN_MAX_BYTES}-byte cap"
        )));
    }
    if buf.is_empty() {
        return Err(CdnError::Fetch("empty CDN image body".to_owned()));
    }
    if !content_type.to_ascii_lowercase().starts_with("image/") {
        return Err(CdnError::Fetch(format!(
            "non-image content-type {content_type:?}"
        )));
    }
    if !crate::media_magic::is_image_bytes(buf) {
        return Err(CdnError::Fetch(
            "CDN response body failed image magic-byte check".to_owned(),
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
    /// Returns [`CdnError::Fetch`] for disallowed non-Weibo hosts, non-200 HTTP statuses, or
    /// invalid image payloads, [`CdnError::Oversized`] if the payload exceeds [`CDN_MAX_BYTES`],
    /// or [`CdnError::Transport`] on network transport failures.
    pub fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        if !crate::sina_cdn::is_weibo_media_url(url) {
            return Err(CdnError::Fetch(format!(
                "disallowed non-Weibo media URL: {url}"
            )));
        }
        let base = next_sina_url(url);
        let mut last_error: Option<CdnError> = None;
        for attempt in 0..CDN_ATTEMPTS {
            let current = rotate_sina_host(&base, attempt);
            match self.fetch_once(&current) {
                Ok(bytes) => return Ok(bytes),
                Err(err @ CdnError::Oversized(_)) => return Err(err),
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error.unwrap_or_else(|| CdnError::Fetch("CDN fetch failed".to_owned())))
    }

    fn fetch_once(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|source| CdnError::Transport {
                context: "CDN request failed",
                source,
            })?;
        let content_type =
            validate_response_head(resp.status(), resp.headers(), resp.content_length())?;

        let initial_cap = resp
            .content_length()
            .and_then(|n| usize::try_from(n).ok())
            .map_or(0, |n| n.min(CDN_MAX_BYTES));
        let mut buf = Vec::with_capacity(initial_cap);
        resp.take((CDN_MAX_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|err| CdnError::Fetch(format!("CDN stream read failed: {err}")))?;
        if buf.len() > CDN_MAX_BYTES {
            return Err(CdnError::Oversized(format!(
                "CDN response exceeds {CDN_MAX_BYTES}-byte cap"
            )));
        }
        validate_image_body(&buf, &content_type)?;
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_image_body_checks_magic_bytes_as_well_as_content_type() {
        let valid_jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF";
        assert!(validate_image_body(valid_jpeg, "image/jpeg").is_ok());

        let html_disguised_as_jpeg = b"<html><body>blocked</body></html>";
        let err = validate_image_body(html_disguised_as_jpeg, "image/jpeg")
            .expect_err("non-image magic bytes must be rejected");
        assert!(matches!(err, CdnError::Fetch(msg) if msg.contains("magic-byte")));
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
            .fetch_once(&format!("http://{addr}/photo.jpg"))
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
