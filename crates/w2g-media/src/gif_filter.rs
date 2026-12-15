//! GIF image detection and filtering.

use crate::media_magic::GIF_MAGIC_HEADERS;
use w2g_core::sina_cdn::url_path;

/// Return `true` if the URL path ends with `.gif` (case-insensitive).
#[must_use]
pub fn is_gif_url(url: &str) -> bool {
    let bytes = url_path(url).as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".gif")
}

/// Return `true` if `data` starts with `GIF87a` or `GIF89a`.
#[must_use]
pub fn is_gif_bytes(data: &[u8]) -> bool {
    GIF_MAGIC_HEADERS.iter().any(|hdr| data.starts_with(hdr))
}

/// Configurable filter that detects and rejects GIF images.
#[derive(Debug, Clone, Copy)]
pub struct GifFilter {
    pub enabled: bool,
}

impl Default for GifFilter {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl GifFilter {
    /// Create a GIF filter with the given enabled flag.
    #[must_use]
    pub const fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    /// Return `true` when enabled and `url` targets a `.gif` resource.
    #[must_use]
    pub fn is_gif_url(&self, url: &str) -> bool {
        self.enabled && is_gif_url(url)
    }

    /// Return `true` when enabled and `data` begins with a GIF header.
    #[must_use]
    pub fn is_gif_bytes(&self, data: &[u8]) -> bool {
        self.enabled && is_gif_bytes(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gif_url_and_bytes() {
        assert!(is_gif_url("https://wx1.sinaimg.cn/large/abc.GIF?foo=1"));
        assert!(is_gif_url("/large/anim.gif#frag"));
        assert!(!is_gif_url("https://wx1.sinaimg.cn/large/abc.jpg"));
        assert!(!is_gif_url("https://example.gif"));
        assert!(!is_gif_url(""));

        assert!(is_gif_bytes(b"GIF87a..."));
        assert!(is_gif_bytes(b"GIF89a..."));
        assert!(!is_gif_bytes(b"\xff\xd8\xff"));
    }

    #[test]
    fn test_gif_filter_toggle() {
        let filter = GifFilter::new(true);
        assert!(filter.is_gif_url("https://wx1.sinaimg.cn/large/abc.gif"));
        assert!(filter.is_gif_bytes(b"GIF89a\x01\x00\x01\x00"));

        let disabled = GifFilter::new(false);
        assert!(!disabled.is_gif_url("https://wx1.sinaimg.cn/large/abc.gif"));
        assert!(!disabled.is_gif_bytes(b"GIF89a"));
    }
}
