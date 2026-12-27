//! Shared value and URL formatting helpers used by CLI output and Desktop Studio.

use w2g_db::queries::PhotoDetail;

/// Format a `u64` with US-English comma grouping.
#[must_use]
pub fn format_u64(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Format the canonical Weibo post URL for a photo detail record.
#[must_use]
pub fn format_weibo_url(detail: &PhotoDetail) -> String {
    detail.bid.as_deref().filter(|b| !b.is_empty()).map_or_else(
        || format!("https://m.weibo.cn/detail/{}", detail.item.post_id),
        |bid| format!("https://weibo.com/{}/{bid}", detail.item.uid),
    )
}
