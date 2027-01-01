//! Pure Sina CDN URL helpers and desktop user-agent constants shared across crates.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use regex::Regex;
use url::Url;

/// Desktop Referer required by Sina CDN when requests carry a browser `User-Agent`.
pub const SINA_REFERER: &str = "https://weibo.com/";

/// Desktop browser `User-Agent` sent to Weibo endpoints and Sina CDN media transports.
pub const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

static WEIBO_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(
        r"/(?:large|oslarge|mw\d+|orj\d+|bmiddle|small|thumbnail|thumb\d+|square)/",
    )
});

static SINA_HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(
        r"^https?://(?P<prefix>wx|tvax|ww)(?P<idx>[1-4])\.sinaimg\.cn(?P<tail>[/:?#]|$)",
    )
});

static SINA_SHARD_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Strip any `?query` or `#fragment` suffix and `scheme://host` prefix, returning the URL path slice (`""` if none).
#[must_use]
pub fn url_path(url: &str) -> &str {
    let base = url.split(['?', '#']).next().unwrap_or("");
    match base.split_once("://") {
        Some((_, rest)) => rest.find('/').and_then(|idx| rest.get(idx..)).unwrap_or(""),
        None => base,
    }
}

/// Return `true` when `value` is a plain `[A-Za-z0-9_-]+` token safe for URL segments and filenames.
#[must_use]
pub fn is_safe_path_segment(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn strip_legacy_width_suffix(stem: &str) -> &str {
    if let Some((prefix, suffix)) = stem.rsplit_once('&')
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        return prefix;
    }
    stem
}

/// Return the Weibo photo ID (URL path stem) for any CDN size variant.
#[must_use]
pub fn photo_id(url: &str) -> String {
    let path = Url::parse(url).map_or_else(
        |_| url.split(['?', '#']).next().unwrap_or("").to_owned(),
        |u| u.path().to_owned(),
    );
    let file_name = path.rsplit('/').next().unwrap_or("");
    if file_name.is_empty() {
        return String::new();
    }
    let stem = if file_name == "." || file_name == ".." {
        file_name
    } else if let Some((prefix, _)) = file_name.rsplit_once('.')
        && !prefix.is_empty()
    {
        prefix
    } else {
        file_name
    };
    strip_legacy_width_suffix(stem).to_owned()
}

/// Rewrite a Sina CDN image URL to the requested size prefix (e.g. `"large"`, `"mw1024"`).
#[must_use]
pub fn to_weibo_size(url: &str, size: &str) -> String {
    WEIBO_SIZE_RE.replace(url, format!("/{size}/")).into_owned()
}

/// Build the canonical Sina CDN URL (`https://wx1.sinaimg.cn/{size}/{pid}{ext}`).
///
/// Empty or whitespace-only `ext` defaults to `".jpg"`. A non-empty `ext` without a leading
/// `'.'` has one prepended automatically.
#[must_use]
pub fn sina_url(pid: &str, ext: &str, size: &str) -> String {
    let trimmed = ext.trim();
    if trimmed.is_empty() {
        format!("https://wx1.sinaimg.cn/{size}/{pid}.jpg")
    } else if trimmed.starts_with('.') {
        format!("https://wx1.sinaimg.cn/{size}/{pid}{trimmed}")
    } else {
        format!("https://wx1.sinaimg.cn/{size}/{pid}.{trimmed}")
    }
}

fn is_legacy_photo_id(pid: &str) -> bool {
    let bytes = pid.as_bytes();
    // The old extensionless format is distinct from modern wx/ww identifiers.
    // Limit recovery to the observed short ID family, not arbitrary safe tokens.
    bytes.len() == 21
        && bytes[..8].iter().all(u8::is_ascii_hexdigit)
        && bytes.iter().all(u8::is_ascii_alphanumeric)
        && !matches!(bytes[9].to_ascii_lowercase(), b'w' | b'y')
}

fn is_legacy_jpeg(pid: &str, ext: &str) -> bool {
    let ext = ext.strip_prefix('.').unwrap_or(ext);
    is_legacy_photo_id(pid) && (ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"))
}

const WIDTH_PREVIEW_PREFIX: &str = "https://ss12.sinaimg.cn/mw690/";

/// Old libraries can retain the extensionless width suffix as part of the key.
/// Validate the stem separately; never treat arbitrary ampersands as safe paths.
#[must_use]
pub fn stored_width_preview_url(pid: &str, ext: &str) -> Option<String> {
    is_legacy_jpeg(pid.strip_suffix("&690")?, ext).then(|| format!("{WIDTH_PREVIEW_PREFIX}{pid}"))
}

/// One bounded proportional preview route for old, extensionless Sina JPEG IDs.
/// Use only after the canonical rendition is confirmed missing. The legacy host
/// and width suffix do not change the photo ID or stored file extension.
#[must_use]
pub fn legacy_sina_preview_url(pid: &str, ext: &str) -> Option<String> {
    is_legacy_jpeg(pid, ext).then(|| format!("https://ss1.sinaimg.cn/bmiddle/{pid}&690"))
}

/// Both fixed legacy routes are single requests, not interchangeable shards.
#[must_use]
pub fn is_legacy_sina_preview_url(url: &str) -> bool {
    url.strip_prefix("https://ss1.sinaimg.cn/bmiddle/")
        .or_else(|| url.strip_prefix(WIDTH_PREVIEW_PREFIX))
        .and_then(|tail| tail.strip_suffix("&690"))
        .is_some_and(is_legacy_photo_id)
}

fn rewrite_sina_shard(url: &str, choose_shard: impl FnOnce(usize) -> usize) -> String {
    let Some(caps) = SINA_HOST_RE.captures(url) else {
        return url.to_owned();
    };
    let current_idx: usize = caps["idx"].parse().unwrap_or(1);
    let new_idx = choose_shard(current_idx);
    let old_host = format!("{}{current_idx}.sinaimg.cn", &caps["prefix"]);
    let new_host = format!("wx{new_idx}.sinaimg.cn");
    url.replacen(&format!("://{old_host}"), &format!("://{new_host}"), 1)
}

fn next_sina_url_with(counter: &AtomicUsize, url: &str) -> String {
    rewrite_sina_shard(url, |_| (counter.fetch_add(1, Ordering::Relaxed) % 4) + 1)
}

/// Rewrite a Sina image URL onto the next `wx1`..`wx4` shard (round-robin).
///
/// `tvax` and `ww` prefixes are folded into `wx`. Foreign or look-alike hosts are returned unchanged.
#[must_use]
pub fn next_sina_url(url: &str) -> String {
    next_sina_url_with(&SINA_SHARD_COUNTER, url)
}

/// Rotate a Sina CDN URL to another `wx` shard (`1..=4`) by `offset` on retries.
///
/// `tvax` and `ww` inputs are folded into `wx`. Foreign or look-alike hosts are returned unchanged.
#[must_use]
pub fn rotate_sina_host(url: &str, offset: usize) -> String {
    rewrite_sina_shard(url, |current_idx| ((current_idx - 1 + offset) % 4) + 1)
}

/// Extract the current Sina shard index (`1..=4`) from `wx`/`tvax`/`ww` hosts.
#[must_use]
pub fn extract_sina_shard(url: &str) -> Option<usize> {
    let caps = SINA_HOST_RE.captures(url)?;
    caps["idx"].parse::<usize>().ok()
}

/// Rewrite a Sina image URL onto an explicit `wx{1..=4}` shard.
///
/// `tvax` and `ww` inputs are folded into `wx`. Foreign or look-alike hosts are returned unchanged.
#[must_use]
pub fn rewrite_to_sina_shard(url: &str, shard_idx: usize) -> String {
    let normalized = ((shard_idx.saturating_sub(1)) % 4) + 1;
    rewrite_sina_shard(url, |_| normalized)
}

/// Parse embedded `(width, height)` from a Sina `j2`/`j3` (32-char) or `j6` (34-char) base-36 PID
/// without network I/O.
///
/// Format: 21-char prefix + `j2`/`j3`/`j6` + 3-char base-36 width + 3-char base-36 height + 3/5-char suffix.
/// Returns `None` for legacy PIDs, GIFs (`g2`/`g3`/`g6`), or dimensions outside `1..=46_655`
/// (the 3-character base-36 maximum; real long-strip PIDs reach 37,616px tall).
#[must_use]
pub fn parse_sina_pid_dimensions(pid: &str) -> Option<(u32, u32)> {
    const MAX_SINA_PID_DIM: u32 = 46_655;
    let bytes = pid.as_bytes();
    if !bytes.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    let valid_tag = bytes.get(21).is_some_and(|b| b.eq_ignore_ascii_case(&b'j'))
        && match bytes.len() {
            32 => matches!(bytes.get(22), Some(b'2' | b'3')),
            34 => matches!(bytes.get(22), Some(b'6')),
            _ => false,
        };
    if !valid_tag {
        return None;
    }
    let w = u32::from_str_radix(pid.get(23..26)?, 36).ok()?;
    let h = u32::from_str_radix(pid.get(26..29)?, 36).ok()?;
    ((1..=MAX_SINA_PID_DIM).contains(&w) && (1..=MAX_SINA_PID_DIM).contains(&h)).then_some((w, h))
}

/// Return `true` when `pid` is a 32-char (`g2`/`g3`) or 34-char (`g6`) Sina GIF photo ID.
///
/// Weibo often serves multi-megabyte animated GIFs under `.jpg` URLs whose embedded tag at
/// `pid[21..23]` is `g2`, `g3`, or `g6`.
#[must_use]
pub fn is_sina_gif_pid(pid: &str) -> bool {
    let bytes = pid.as_bytes();
    if !bytes.iter().all(u8::is_ascii_alphanumeric) {
        return false;
    }
    bytes.get(21).is_some_and(|b| b.eq_ignore_ascii_case(&b'g'))
        && match bytes.len() {
            32 => matches!(bytes.get(22), Some(b'2' | b'3')),
            34 => matches!(bytes.get(22), Some(b'6')),
            _ => false,
        }
}

/// Return `true` when `url` is an `http`/`https` URL on `*.sinaimg.cn`, `sinaimg.cn`, or `video.weibo.com`.
#[must_use]
pub fn is_weibo_media_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    host_lower == "video.weibo.com"
        || host_lower == "sinaimg.cn"
        || host_lower
            .strip_suffix(".sinaimg.cn")
            .is_some_and(|sub| !sub.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_weibo_size_and_photo_id() {
        let url = "https://wx1.sinaimg.cn/mw2000/001SyntheticPidExamplj31sb2d9q00.jpg";
        assert_eq!(
            to_weibo_size(url, "large"),
            "https://wx1.sinaimg.cn/large/001SyntheticPidExamplj31sb2d9q00.jpg"
        );
        assert_eq!(
            to_weibo_size(url, "mw1024"),
            "https://wx1.sinaimg.cn/mw1024/001SyntheticPidExamplj31sb2d9q00.jpg"
        );
        assert_eq!(photo_id(url), "001SyntheticPidExamplj31sb2d9q00");

        let legacy = "https://ss5.sinaimg.cn/large/001SyntheticPid000001&690";
        assert_eq!(photo_id(legacy), "001SyntheticPid000001");

        let query = "https://wx1.sinaimg.cn/orj1080/testpid12345.jpg?some=param";
        assert_eq!(photo_id(query), "testpid12345");
    }

    #[test]
    fn test_photo_id_edge_cases() {
        assert_eq!(photo_id(""), "");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/"), "");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/."), "");
        assert_eq!(photo_id("."), ".");
        assert_eq!(photo_id(".."), "..");
        assert_eq!(photo_id("/large/."), ".");
        assert_eq!(photo_id("/large/.."), "..");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/.hidden"), ".hidden");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/abc&123.jpg"), "abc");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/abc&"), "abc&");
        assert_eq!(photo_id("https://wx1.sinaimg.cn/large/a.b.c.png"), "a.b.c");
        assert_eq!(photo_id("/large/local_pid.webp"), "local_pid");
    }

    #[test]
    fn test_rotate_and_next_sina_url() {
        let url = "https://wx2.sinaimg.cn/mw1024/abc.jpg";
        assert_eq!(
            rotate_sina_host(url, 1),
            "https://wx3.sinaimg.cn/mw1024/abc.jpg"
        );
        assert_eq!(
            rotate_sina_host(url, 2),
            "https://wx4.sinaimg.cn/mw1024/abc.jpg"
        );
        assert_eq!(
            rotate_sina_host(url, 3),
            "https://wx1.sinaimg.cn/mw1024/abc.jpg"
        );
        assert_eq!(
            rotate_sina_host(url, 4),
            "https://wx2.sinaimg.cn/mw1024/abc.jpg"
        );

        assert_eq!(
            rotate_sina_host("https://tvax2.sinaimg.cn/mw1024/x.jpg", 1),
            "https://wx3.sinaimg.cn/mw1024/x.jpg"
        );
        assert_eq!(
            rotate_sina_host("https://ww4.sinaimg.cn/mw1024/x.jpg", 1),
            "https://wx1.sinaimg.cn/mw1024/x.jpg"
        );

        let look_alike = "https://wx1.sinaimg.cn.example.com/mw1024/x.jpg";
        assert_eq!(rotate_sina_host(look_alike, 1), look_alike);
        assert_eq!(next_sina_url(look_alike), look_alike);

        let public_next = next_sina_url("https://tvax2.sinaimg.cn/large/x.jpg");
        assert!(
            matches!(
                public_next.as_str(),
                "https://wx1.sinaimg.cn/large/x.jpg"
                    | "https://wx2.sinaimg.cn/large/x.jpg"
                    | "https://wx3.sinaimg.cn/large/x.jpg"
                    | "https://wx4.sinaimg.cn/large/x.jpg"
            ),
            "unexpected shard url: {public_next}"
        );

        let local_counter = AtomicUsize::new(0);
        let mut hosts = Vec::new();
        for _ in 0..4 {
            let next = next_sina_url_with(&local_counter, "https://tvax2.sinaimg.cn/large/x.jpg");
            hosts.push(next);
        }
        assert_eq!(
            hosts,
            vec![
                "https://wx1.sinaimg.cn/large/x.jpg",
                "https://wx2.sinaimg.cn/large/x.jpg",
                "https://wx3.sinaimg.cn/large/x.jpg",
                "https://wx4.sinaimg.cn/large/x.jpg",
            ]
        );
    }

    #[test]
    fn test_is_weibo_media_url() {
        assert!(is_weibo_media_url("https://wx1.sinaimg.cn/large/x.jpg"));
        assert!(is_weibo_media_url("https://tva3.sinaimg.cn/large/x.jpg"));
        assert!(is_weibo_media_url("https://sinaimg.cn/large/x.jpg"));
        assert!(is_weibo_media_url("https://us.sinaimg.cn/clip.mov"));
        assert!(is_weibo_media_url("http://WX2.SINAIMG.CN/large/x.jpg"));
        assert!(is_weibo_media_url(
            "https://video.weibo.com/media/play?livephoto=x"
        ));

        assert!(!is_weibo_media_url(
            "https://wx1.sinaimg.cn.example.com/large/x.jpg"
        ));
        assert!(!is_weibo_media_url("https://evil-sinaimg.cn/large/x.jpg"));
        assert!(!is_weibo_media_url("https://evil.example.com/x.jpg"));
        assert!(!is_weibo_media_url("file:///etc/passwd"));
        assert!(!is_weibo_media_url("ftp://wx1.sinaimg.cn/large/x.jpg"));
    }

    #[test]
    fn test_sina_url_and_safe_segment() {
        assert_eq!(
            sina_url("pid1", "", "large"),
            "https://wx1.sinaimg.cn/large/pid1.jpg"
        );
        assert_eq!(
            sina_url("pid1", "   ", "large"),
            "https://wx1.sinaimg.cn/large/pid1.jpg"
        );
        assert_eq!(
            sina_url("pid1", ".png", "mw1024"),
            "https://wx1.sinaimg.cn/mw1024/pid1.png"
        );
        assert_eq!(
            sina_url("pid1", "png", "mw1024"),
            "https://wx1.sinaimg.cn/mw1024/pid1.png"
        );
        assert!(is_safe_path_segment("abc_123-XYZ"));
        assert!(!is_safe_path_segment(""));
        assert!(!is_safe_path_segment("../bad"));
        assert!(!is_safe_path_segment("a.jpg"));
    }

    #[test]
    fn legacy_preview_recovery_keeps_identity_and_rejects_unproven_routes() {
        let pid = "0123abcdg7Synthetic01";
        let expected = "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&690";
        for ext in [".jpg", "jpeg", ".JPG"] {
            assert_eq!(legacy_sina_preview_url(pid, ext).as_deref(), Some(expected));
        }
        let stored = "0123abcdg7Synthetic01&690";
        let direct = "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690";
        assert_eq!(
            stored_width_preview_url(stored, ".jpg").as_deref(),
            Some(direct)
        );
        assert!(is_legacy_sina_preview_url(direct));
        assert!(is_weibo_media_url(direct));
        assert!(!is_safe_path_segment(stored));
        assert!(stored_width_preview_url(pid, ".jpg").is_none());
        assert_eq!(photo_id(expected), pid);
        assert!(is_weibo_media_url(expected));
        assert!(is_legacy_sina_preview_url(expected));
        for ext in [".gif", ".png", ".webp", "", "..jpg"] {
            assert!(legacy_sina_preview_url(pid, ext).is_none());
        }
        for other in [
            "0123abcdgwSynthetic01",
            "0123abcdgySynthetic01",
            "001SyntheticPidExamplj31sb2d9q00",
            "0123abcdg7Synthetic0",
            "nothex00g7Synthetic01",
            "0123abcdg7/Synthetic1",
            "0123abcdg7Synthetic01&690",
            "0123abcdg7Synthetic01.jpg",
        ] {
            assert!(legacy_sina_preview_url(other, ".jpg").is_none(), "{other}");
        }
        for other in [
            "https://ss1.sinaimg.cn.evil.example/bmiddle/0123abcdg7Synthetic01&690",
            "https://ss1.sinaimg.cn@evil.example/bmiddle/0123abcdg7Synthetic01&690",
            "https://ss1.sinaimg.cn/large/0123abcdg7Synthetic01&690",
            "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&690?x=1",
            "https://ss1.sinaimg.cn/bmiddle/0123abcdg7Synthetic01&691",
            "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690?x=1",
            "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690.jpg",
            "https://ss12.sinaimg.cn/mw690/0123abcdg7Synthetic01&690&690",
        ] {
            assert!(!is_legacy_sina_preview_url(other), "{other}");
        }
    }

    #[test]
    fn test_url_path() {
        assert_eq!(url_path(""), "");
        assert_eq!(
            url_path("https://wx1.sinaimg.cn/large/abc.GIF?foo=1#frag"),
            "/large/abc.GIF"
        );
        assert_eq!(url_path("https://example.gif"), "");
        assert_eq!(url_path("https://example.com?foo=1"), "");
        assert_eq!(url_path("https://example.com/"), "/");
        assert_eq!(url_path("/large/anim.gif#frag"), "/large/anim.gif");
        assert_eq!(url_path("?only_query=1"), "");
    }

    #[test]
    fn test_extract_and_rewrite_sina_shard() {
        assert_eq!(
            extract_sina_shard("https://wx3.sinaimg.cn/large/abc.jpg"),
            Some(3)
        );
        assert_eq!(
            extract_sina_shard("https://tvax2.sinaimg.cn/mw1024/abc.jpg"),
            Some(2)
        );
        assert_eq!(
            extract_sina_shard("https://wx1.sinaimg.cn.example.com/large/abc.jpg"),
            None
        );

        assert_eq!(
            rewrite_to_sina_shard("https://tvax2.sinaimg.cn/large/abc.jpg", 4),
            "https://wx4.sinaimg.cn/large/abc.jpg"
        );
        assert_eq!(
            rewrite_to_sina_shard("https://wx1.sinaimg.cn/large/abc.jpg", 0),
            "https://wx1.sinaimg.cn/large/abc.jpg"
        );
        assert_eq!(
            rewrite_to_sina_shard("https://wx1.sinaimg.cn/large/abc.jpg", 6),
            "https://wx2.sinaimg.cn/large/abc.jpg"
        );
        let foreign = "https://example.com/large/abc.jpg";
        assert_eq!(rewrite_to_sina_shard(foreign, 2), foreign);
    }

    #[test]
    fn test_parse_sina_pid_dimensions() {
        // Synthetic j3 PID: 1sb = 2315, 2d9 = 3069
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj31sb2d9q00"),
            Some((2315, 3069))
        );
        // Valid j2 PID: 0u0 = 1080, 1hc = 1920
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj20u01hcq00"),
            Some((1080, 1920))
        );
        // Valid 34-char j6 PID: 418 = 5228, 61u = 7842
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj641861uq00xx"),
            Some((5228, 7842))
        );
        // Length/tag mismatches rejected (34-char j3 and 32-char j6)
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj341861uq00xx"),
            None
        );
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj60u01hcq00"),
            None
        );
        // GIF g2 and non-j2/j3 tags are rejected
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplg20u01hcq00"),
            None
        );
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj10u01hcq00"),
            None
        );
        // Short / legacy PIDs rejected
        assert_eq!(parse_sina_pid_dimensions("001SyntheticPid000001"), None);
        assert_eq!(parse_sina_pid_dimensions(""), None);
        // Zero rejected; the base-36 maximum (zzz = 46655) is accepted so
        // long-strip heights such as 36492 parse instead of returning None.
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj30001hcq00"),
            None
        );
        assert_eq!(
            parse_sina_pid_dimensions("001SyntheticPidExamplj3zzz1hcq00"),
            Some((46_655, 1920))
        );
    }

    #[test]
    fn test_is_sina_gif_pid() {
        // 32-char g2 / g3 and case-insensitivity
        assert!(is_sina_gif_pid("001SyntheticPidExamplg20u01hcq00"));
        assert!(is_sina_gif_pid("001SyntheticPidExamplg30k00k0q00"));
        assert!(is_sina_gif_pid("001SyntheticPidExamplG30k00k0q00"));
        // 34-char g6
        assert!(is_sina_gif_pid("001SyntheticPidExamplg641861uq00xx"));
        // Non-GIF j2/j3/j6 and mismatched length/tag combos
        assert!(!is_sina_gif_pid("001SyntheticPidExamplj20u01hcq00"));
        assert!(!is_sina_gif_pid("001SyntheticPidExamplj31sb2d9q00"));
        assert!(!is_sina_gif_pid("001SyntheticPidExamplj641861uq00xx"));
        assert!(!is_sina_gif_pid("001SyntheticPidExamplg60u01hcq00"));
        assert!(!is_sina_gif_pid("001SyntheticPidExamplg341861uq00xx"));
        // Legacy / empty / malformed
        assert!(!is_sina_gif_pid("001SyntheticPid000001"));
        assert!(!is_sina_gif_pid(""));
        assert!(!is_sina_gif_pid("001SyntheticPidExampl!30k00k0b2b"));
    }
}
