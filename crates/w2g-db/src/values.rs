//! Value normalizers, sortable float keys, timestamp parsers, and compact status tags.

use chrono::{DateTime, Local, NaiveDate, Utc};
use w2g_core::constants::MAX_ERROR_TEXT;
use w2g_core::datetime::{parse_iso_naive_datetime, parse_offset_datetime};
use w2g_core::models::normalize_cursor_str;

/// Format current UTC timestamp as `YYYY-MM-DD HH:MM:SS`.
#[must_use]
pub(crate) fn now_utc_sql() -> String {
    Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Format current local RFC-3339 timestamp matching `upsert_photos` (`YYYY-MM-DDTHH:MM:SS+HH:MM`).
#[must_use]
pub(crate) fn now_local_rfc3339() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Parse an ISO-8601 or `YYYY-MM-DD HH:MM:SS` UTC timestamp into `DateTime<Utc>`.
#[must_use]
pub(crate) fn parse_utc_datetime(value: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(dt) = parse_offset_datetime(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Some(naive) = parse_iso_naive_datetime(raw, &[]) {
        return Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }
    let date = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    let naive = date.and_hms_opt(0, 0, 0)?;
    Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
}

/// Convert an ISO-8601 or `YYYY-MM-DD HH:MM:SS` timestamp to UTC epoch milliseconds.
#[must_use]
pub(crate) fn iso_to_epoch_ms(value: Option<&str>) -> Option<i64> {
    parse_utc_datetime(value).map(|dt| dt.timestamp_millis())
}

/// Convert an ISO-8601 timestamp to epoch seconds, tolerating bad or naive input.
#[must_use]
pub(crate) fn iso_to_ts(value: Option<&str>) -> Option<f64> {
    let dt = parse_utc_datetime(value)?;
    Some(dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9)
}

/// Return the epoch timestamp, deriving it from the ISO string when `ts` is `None`.
#[must_use]
pub(crate) fn resolve_ts(ts: Option<f64>, iso: Option<&str>) -> Option<f64> {
    ts.or_else(|| iso_to_ts(iso))
}

/// Map `Option<f64>` monotonically to `u64` (`None` -> `0`, `Some(v)` -> `1..=u64::MAX`).
#[must_use]
pub(crate) fn f64_to_sortable_u64(value: Option<f64>) -> u64 {
    let Some(v) = value else {
        return 0;
    };
    if v.is_nan() {
        return 0;
    }
    let bits = if v == 0.0 { 0_u64 } else { v.to_bits() };
    if (bits >> 63) != 0 {
        (!bits).max(1)
    } else {
        bits | 0x8000_0000_0000_0000
    }
}

/// Invert `f64_to_sortable_u64` so ascending `u64` order sorts descending with `None` last.
#[must_use]
pub(crate) fn rev_f64_bits(value: Option<f64>) -> u64 {
    !f64_to_sortable_u64(value)
}

/// Recover the timestamp previously encoded with [`rev_f64_bits`] (`None` for `u64::MAX`).
#[must_use]
pub(crate) fn f64_from_rev_bits(rev: u64) -> Option<f64> {
    if rev == u64::MAX {
        return None;
    }
    let sortable = !rev;
    let bits = if sortable & (1_u64 << 63) != 0 {
        sortable & !(1_u64 << 63)
    } else {
        !sortable
    };
    Some(f64::from_bits(bits))
}

/// Invert UTC epoch milliseconds into an ascending `u64` key so forward scans yield `ms DESC`.
#[must_use]
pub(crate) const fn rev_epoch_ms_u64(ms: i64) -> u64 {
    u64::MAX - (ms.cast_unsigned() ^ (1_u64 << 63))
}

/// Recover UTC epoch milliseconds previously encoded with [`rev_epoch_ms_u64`].
#[must_use]
pub(crate) const fn rev_epoch_ms_to_i64(rev: u64) -> i64 {
    ((u64::MAX - rev) ^ (1_u64 << 63)).cast_signed()
}

/// Return the lowercase dotted file extension of a media file (default `.jpg`).
#[must_use]
pub(crate) fn normalize_ext(value: Option<&str>) -> String {
    let trimmed = value.unwrap_or(".jpg").trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        ".jpg".to_owned()
    } else if trimmed.starts_with('.') {
        trimmed
    } else {
        format!(".{trimmed}")
    }
}

/// Truncate error text to `MAX_ERROR_TEXT` characters for `last_error` columns.
#[must_use]
pub(crate) fn truncate_error(text: &str) -> String {
    text.chars().take(MAX_ERROR_TEXT).collect()
}

/// Normalize terminal wall cursors (`None`, `""`, `"0"`) to `None`.
#[must_use]
pub(crate) fn normalize_cursor(cursor: Option<&str>) -> Option<String> {
    normalize_cursor_str(cursor)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn parses_utc_datetimes_and_normalizes_cursors() {
        let expected = Utc.with_ymd_and_hms(2026, 11, 28, 4, 34, 56).unwrap();
        assert_eq!(
            parse_utc_datetime(Some("2026-11-28T12:34:56+08:00")),
            Some(expected)
        );
        assert_eq!(
            parse_utc_datetime(Some("2026-11-28 04:34:56")),
            Some(expected)
        );
        assert_eq!(
            parse_utc_datetime(Some("2026-11-28")),
            Some(Utc.with_ymd_and_hms(2026, 11, 28, 0, 0, 0).unwrap())
        );
        assert_eq!(parse_utc_datetime(Some("   ")), None);
        assert_eq!(parse_utc_datetime(None), None);

        assert_eq!(normalize_cursor(None), None);
        assert_eq!(normalize_cursor(Some(" 0 ")), None);
        assert_eq!(normalize_cursor(Some(" abc ")), Some("abc".to_owned()));
    }
}
