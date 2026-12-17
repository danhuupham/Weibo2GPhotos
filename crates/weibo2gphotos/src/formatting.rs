//! Shared value formatting helpers used by CLI output and Desktop Studio UI.

/// Format a `u64` with US-English comma grouping.
#[must_use]
#[cfg_attr(
    not(windows),
    expect(unreachable_pub, reason = "Windows Studio re-exports this formatter")
)]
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
