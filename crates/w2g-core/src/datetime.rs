//! Shared ISO-8601 / SQL timestamp parsing helpers.

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, TimeZone};

use crate::constants::WEIBO_UTC_OFFSET_SECS;

const OFFSET_DATETIME_FORMATS: [&str; 8] = [
    "%Y-%m-%dT%H:%M:%S%.f%:z",
    "%Y-%m-%d %H:%M:%S%.f%:z",
    "%Y-%m-%dT%H:%M:%S%:z",
    "%Y-%m-%d %H:%M:%S%:z",
    "%Y-%m-%d %H:%M:%S %z",
    "%Y-%m-%dT%H:%M:%S%z",
    "%Y-%m-%d %H:%M:%S%z",
    "%Y-%m-%dT%H:%M:%S%.f%z",
];

const ISO_NAIVE_DATETIME_FORMATS: [&str; 4] = [
    "%Y-%m-%dT%H:%M:%S%.f",
    "%Y-%m-%d %H:%M:%S%.f",
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%d %H:%M:%S",
];

/// Parse an offset-aware timestamp from RFC 3339 or common ISO/SQL offset formats.
#[must_use]
pub fn parse_offset_datetime(raw: &str) -> Option<DateTime<FixedOffset>> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
        return Some(dt);
    }
    OFFSET_DATETIME_FORMATS
        .iter()
        .find_map(|fmt| DateTime::parse_from_str(text, fmt).ok())
}

/// Parse a naive timestamp from standard ISO/SQL formats, followed by caller-supplied `extra_formats`.
#[must_use]
pub fn parse_iso_naive_datetime(raw: &str, extra_formats: &[&str]) -> Option<NaiveDateTime> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    ISO_NAIVE_DATETIME_FORMATS
        .iter()
        .chain(extra_formats.iter())
        .find_map(|fmt| NaiveDateTime::parse_from_str(text, fmt).ok())
}

/// Stored timestamps without an explicit offset are UTC, including SQL bookkeeping stamps.
#[must_use]
pub fn parse_stored_datetime(raw: &str) -> Option<DateTime<FixedOffset>> {
    parse_offset_datetime(raw).or_else(|| {
        parse_iso_naive_datetime(raw, &["%Y-%m-%d %H:%M"]).map(|dt| dt.and_utc().fixed_offset())
    })
}

/// Format a stored post or photo timestamp as `YYYY-MM-DD HH:MM` in Weibo time.
#[must_use]
pub fn format_weibo_datetime(raw: &str) -> Option<String> {
    let offset = FixedOffset::east_opt(WEIBO_UTC_OFFSET_SECS)?;
    let dt = parse_stored_datetime(raw)?;
    Some(
        dt.with_timezone(&offset)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

/// Convert Unix seconds to the photo's Weibo calendar year.
#[must_use]
pub fn display_year_from_unix_secs(secs: i64) -> Option<i32> {
    let offset = FixedOffset::east_opt(WEIBO_UTC_OFFSET_SECS)?;
    let dt = DateTime::from_timestamp(secs, 0)?;
    Some(dt.with_timezone(&offset).year())
}

/// Return Unix seconds for the start of the given year in Weibo time.
#[must_use]
pub fn display_year_start_unix_secs(year: i32) -> Option<i64> {
    let offset = FixedOffset::east_opt(WEIBO_UTC_OFFSET_SECS)?;
    let date = NaiveDate::from_ymd_opt(year, 1, 1)?;
    let naive = date.and_hms_opt(0, 0, 0)?;
    let dt = offset.from_local_datetime(&naive).single()?;
    Some(dt.timestamp())
}

/// Format an overflow album shard title (`<Name> <Start>–<End>` or `<Name> <Year>`).
#[must_use]
pub fn format_album_shard_title(album_name: &str, start_year: i32, end_year: i32) -> String {
    let trimmed = album_name.trim();
    if start_year >= end_year {
        format!("{trimmed} {start_year}")
    } else {
        format!("{trimmed} {start_year}\u{2013}{end_year}")
    }
}

/// Split a canonical overflow album shard title into its album name and year range.
///
/// The inverse of [`format_album_shard_title`]: only titles that round-trip exactly are accepted,
/// so an album that merely ends in a number is not mistaken for a shard.
#[must_use]
pub fn parse_album_shard_title(title: &str) -> Option<(&str, (i32, i32))> {
    let (parent, suffix) = title.rsplit_once(' ')?;
    let parent = parent.trim_end();
    if parent.is_empty() {
        return None;
    }
    let parse_year = |text: &str| -> Option<i32> {
        (text.len() == 4 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let years = if let Some((start, end)) = suffix.split_once('\u{2013}') {
        (parse_year(start)?, parse_year(end)?)
    } else {
        let year = parse_year(suffix)?;
        (year, year)
    };
    if years.0 > years.1 {
        return None;
    }
    (format_album_shard_title(parent, years.0, years.1) == title).then_some((parent, years))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::{WEIBO_EXIF_OFFSET, WEIBO_EXIF_OFFSET_NUL};

    #[test]
    fn weibo_offset_and_exif_bytes_agree() {
        let tz = FixedOffset::east_opt(WEIBO_UTC_OFFSET_SECS).unwrap();
        assert_eq!(tz.to_string(), "+08:00");
        assert_eq!(WEIBO_EXIF_OFFSET, tz.to_string().as_bytes());
        assert_eq!(WEIBO_EXIF_OFFSET_NUL, b"+08:00\x00");
    }

    #[test]
    fn formats_stored_instants_in_weibo_time() {
        for raw in [
            "2026-12-31T23:30:00+07:00",
            "2026-12-31T16:30:00Z",
            "2026-12-31 16:30",
        ] {
            assert_eq!(
                format_weibo_datetime(raw).as_deref(),
                Some("2027-01-01 00:30")
            );
        }
        assert_eq!(format_weibo_datetime("invalid"), None);
    }

    #[test]
    fn parses_offset_datetimes() {
        assert_eq!(parse_offset_datetime(""), None);
        assert_eq!(parse_offset_datetime("   \t\n "), None);
        assert_eq!(parse_offset_datetime("2026-11-28 12:34:56"), None);

        let expected = FixedOffset::east_opt(8 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 11, 28, 12, 34, 56)
            .unwrap();
        for sample in [
            " 2026-11-28T12:34:56+08:00 ",
            "2026-11-28 12:34:56+08:00",
            "2026-11-28 12:34:56 +0800",
            "2026-11-28T12:34:56+0800",
            "2026-11-28 12:34:56+0800",
        ] {
            assert_eq!(
                parse_offset_datetime(sample),
                Some(expected),
                "sample={sample}"
            );
        }

        let frac_utc = parse_offset_datetime("2026-11-28 12:34:56.125+00:00").unwrap();
        assert_eq!(frac_utc.timestamp(), expected.timestamp() + 8 * 3600);
        assert_eq!(frac_utc.timestamp_subsec_millis(), 125);

        let frac_compact = parse_offset_datetime("2026-11-28T12:34:56.250+0800").unwrap();
        assert_eq!(frac_compact.timestamp(), expected.timestamp());
        assert_eq!(frac_compact.timestamp_subsec_millis(), 250);
    }

    #[test]
    fn parses_iso_naive_datetimes_with_extras() {
        assert_eq!(parse_iso_naive_datetime("", &[]), None);
        assert_eq!(parse_iso_naive_datetime("   ", &["%Y-%m-%d %H:%M"]), None);

        let base =
            NaiveDateTime::parse_from_str("2026-11-28 12:34:56", "%Y-%m-%d %H:%M:%S").unwrap();
        for sample in [
            "2026-11-28T12:34:56",
            " 2026-11-28 12:34:56 ",
            "2026-11-28T12:34:56.000",
            "2026-11-28 12:34:56.000",
        ] {
            assert_eq!(parse_iso_naive_datetime(sample, &[]), Some(base));
        }

        assert_eq!(parse_iso_naive_datetime("2026-11-28 12:34", &[]), None);
        let extra = parse_iso_naive_datetime("2026-11-28 12:34", &["%Y-%m-%d %H:%M"]).unwrap();
        assert_eq!(
            extra,
            NaiveDateTime::parse_from_str("2026-11-28 12:34:00", "%Y-%m-%d %H:%M:%S").unwrap()
        );
    }

    #[test]
    fn display_year_starts_at_midnight_in_weibo_time() {
        let start_2023 = display_year_start_unix_secs(2023).unwrap();
        let expected_utc = NaiveDate::from_ymd_opt(2022, 12, 31)
            .unwrap()
            .and_hms_opt(16, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(start_2023, expected_utc);
        assert_eq!(display_year_from_unix_secs(start_2023 - 1), Some(2022));
        assert_eq!(display_year_from_unix_secs(start_2023), Some(2023));
    }

    #[test]
    fn formats_single_and_multi_year_shard_titles() {
        assert_eq!(
            format_album_shard_title("Album Mẫu", 2015, 2022),
            "Album Mẫu 2015\u{2013}2022"
        );
        assert_eq!(
            format_album_shard_title("Album Mẫu", 2022, 2022),
            "Album Mẫu 2022"
        );
    }

    #[test]
    fn parses_only_canonical_shard_titles() {
        assert_eq!(
            parse_album_shard_title("Album Mẫu 2015\u{2013}2022"),
            Some(("Album Mẫu", (2015, 2022)))
        );
        assert_eq!(
            parse_album_shard_title("Album Mẫu 2022"),
            Some(("Album Mẫu", (2022, 2022)))
        );
        for rejected in [
            "Album Mẫu Studio",
            "Album Mẫu 2",
            "Album Mẫu 2022\u{2013}2015",
            "Album Mẫu2015",
            "Album Mẫu 20x2",
            " 2022",
        ] {
            assert_eq!(parse_album_shard_title(rejected), None, "{rejected}");
        }
        // The parent is whatever remains before the last space; callers must verify it.
        assert_eq!(
            parse_album_shard_title("Album Mẫu 2015 \u{2013} 2022"),
            Some(("Album Mẫu 2015 \u{2013}", (2022, 2022)))
        );
    }
}
