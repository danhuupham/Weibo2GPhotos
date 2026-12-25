//! Shared archive timestamp boundaries and calendar helpers.

use jiff::{
    SignedDuration, Timestamp, ZonedDateTime,
    civil::DateTime,
    fmt::strtime,
    tz::{Offset, TimeZone},
};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::constants::WEIBO_UTC_OFFSET_SECS;

const NANOS_PER_SECOND: u32 = 1_000_000_000;
// The previous archive parser supported these years. A Gregorian 400-year
// cycle lets Jiff validate/project the same calendar without a second calendar.
const ARCHIVE_MIN_YEAR: i32 = -262_143;
const ARCHIVE_MAX_YEAR: i32 = 262_142;
const CYCLE_SECONDS: i64 = 146_097 * 86_400;
const YEAR_2000_SECONDS: i64 = 946_684_800;
const ARCHIVE_MIN_SECOND: i64 = -8_334_601_228_800;
const ARCHIVE_MAX_SECOND: i64 = 8_210_266_876_799;

const OFFSET_DATETIME_FORMATS: [&str; 2] = ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z"];

const NAIVE_DATETIME_FORMATS: [&str; 2] = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"];

// Lexical guards for the two legacy wire grammars. Jiff still validates the
// actual calendar, clock, offset and weekday; only the accepted spellings differ.
static SERDE_DATETIME: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(concat!(
        r"\A\s*([+-][0-9]+|[0-9]{1,4})\s*-\s*([0-9]{1,2})\s*-\s*([0-9]{1,2})[Tt ]",
        r"\s*([0-9]{1,2})\s*:\s*([0-9]{1,2})\s*:\s*([0-9]{1,2})(\.[0-9]+)?\s*",
        r"((?i:Z|UTC)|[+−-][0-9]{2}[:\s]*[0-9]{2})\s*\z",
    ))
});
static RFC2822_DATETIME: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(concat!(
        r"\A\s*(?:[A-Za-z]{3},\s*)?[0-9]{1,2}\s+[A-Za-z]{3}\s+([0-9]{2,})\s+",
        r"[0-9]{2}\s*:\s*[0-9]{2}(?:\s*:[0-9]{2})?\s+([A-Za-z]+|[+-][0-9]{4})\z",
    ))
});

/// The user's local system zone. Windows has historically used the OS zone,
/// rather than a process-level `TZ` override. Unix retains that override.
#[must_use]
pub fn local_time_zone() -> TimeZone {
    #[cfg(windows)]
    {
        let info = w2g_native_time::WindowsZoneInfo::system();
        let fixed = info.as_ref().and_then(windows_fixed_offset);
        let disabled = info.is_some_and(|info| info.daylight_disabled);
        let mapped = TimeZone::try_system_with_tz_env(None).ok();
        windows_zone_selection(mapped, fixed, disabled, Timestamp::now())
    }
    #[cfg(not(windows))]
    {
        TimeZone::try_system()
            .or_else(|_| TimeZone::try_system_with_tz_env(None))
            .unwrap_or(TimeZone::UTC)
    }
}

// Windows expresses local offsets as minutes to *add to local time* to get
// UTC. When automatic DST is disabled, or the zone has no transitions, an
// IANA lookup alone would incorrectly apply daylight rules in the summer.
#[cfg(any(windows, test))]
fn windows_standard_offset(
    bias: i32,
    standard_bias: i32,
    standard_month: u16,
    daylight_month: u16,
    daylight_disabled: bool,
) -> Option<Offset> {
    if !daylight_disabled && (standard_month != 0 || daylight_month != 0) {
        return None;
    }
    let seconds = bias.checked_add(standard_bias)?.checked_mul(-60)?;
    if seconds.unsigned_abs() >= 86_400 {
        return None;
    }
    Offset::from_seconds(seconds).ok()
}

#[cfg(any(windows, test))]
fn windows_zone_selection(
    mapped: Option<TimeZone>,
    fixed: Option<Offset>,
    disabled: bool,
    now: Timestamp,
) -> TimeZone {
    match (mapped, fixed) {
        // No transitions today does not imply no historical changes. Retain
        // the mapped zone if its current offset agrees with the native rules.
        (Some(zone), Some(offset)) if !disabled && zone.to_offset(now) == offset => zone,
        (_, Some(offset)) => TimeZone::fixed(offset),
        (Some(zone), None) => zone,
        (None, None) => TimeZone::UTC,
    }
}

#[cfg(windows)]
fn windows_fixed_offset(info: &w2g_native_time::WindowsZoneInfo) -> Option<Offset> {
    windows_standard_offset(
        info.bias_minutes,
        info.standard_bias_minutes,
        info.standard_month,
        info.daylight_month,
        info.daylight_disabled,
    )
}

/// Current instant in the user's local system zone.
#[must_use]
pub fn local_now() -> ZonedDateTime {
    Timestamp::now().to_zoned_datetime(local_time_zone())
}

/// Current time as whole Unix epoch seconds. A pre-epoch clock reads as 0;
/// values above `i64::MAX` saturate.
#[must_use]
pub fn now_unix_seconds() -> i64 {
    unix_seconds_i64(SystemTime::now())
}

/// Current time as fractional Unix epoch seconds. A pre-epoch clock reads as 0.0.
#[must_use]
pub fn now_unix_seconds_f64() -> f64 {
    unix_seconds_f64(SystemTime::now())
}

fn i64_from_duration(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

fn unix_seconds_i64(now: SystemTime) -> i64 {
    i64_from_duration(now.duration_since(UNIX_EPOCH).unwrap_or_default())
}

fn unix_seconds_f64(now: SystemTime) -> f64 {
    now.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Offset-only timestamp as previously persisted by the archive. In a leap
/// second, the epoch second is the preceding second and nanos include the
/// inserted second. Jiff's ordinary timestamps cannot represent that pair.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveTimestamp {
    seconds: i64,
    nanos: u32,
    offset: Offset,
}

impl PartialEq for ArchiveTimestamp {
    fn eq(&self, other: &Self) -> bool {
        (self.seconds, self.nanos) == (other.seconds, other.nanos)
    }
}

impl Eq for ArchiveTimestamp {}

impl Serialize for ArchiveTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.rfc3339(true))
    }
}

impl<'de> Deserialize<'de> for ArchiveTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        parse_serde_datetime(&raw)
            .ok_or_else(|| serde::de::Error::custom("invalid offset timestamp"))
    }
}

impl ArchiveTimestamp {
    fn from_parts(seconds: i64, nanos: u32, offset: Offset) -> Option<Self> {
        ((ARCHIVE_MIN_SECOND..=ARCHIVE_MAX_SECOND).contains(&seconds)
            && nanos < 2 * NANOS_PER_SECOND
            && offset.seconds().unsigned_abs() < 86_400)
            .then_some(Self {
                seconds,
                nanos,
                offset,
            })
    }

    /// Construct an ordinary UTC archive stamp from Unix seconds.
    #[must_use]
    pub fn from_unix_seconds(seconds: i64) -> Option<Self> {
        Self::from_parts(seconds, 0, Offset::UTC)
    }

    /// Convert an ordinary Jiff timestamp and preserve its fixed offset.
    #[must_use]
    fn from_zoned(zoned: &ZonedDateTime) -> Self {
        Self {
            offset: zoned.offset(),
            ..Self::from_timestamp(zoned.timestamp())
        }
    }

    /// Convert an ordinary UTC timestamp without losing negative fractions.
    #[must_use]
    pub fn from_timestamp(stamp: Timestamp) -> Self {
        let nanos = stamp.subsec_nanosecond();
        Self {
            seconds: stamp.as_second() - i64::from(nanos < 0),
            nanos: nanos.rem_euclid(1_000_000_000).cast_unsigned(),
            offset: Offset::UTC,
        }
    }

    /// Base Unix second, including the preceding second for a leap timestamp.
    #[must_use]
    pub const fn timestamp(self) -> i64 {
        self.seconds
    }

    /// Archived nanoseconds, including the inserted second when present.
    #[must_use]
    pub const fn timestamp_subsec_nanos(self) -> u32 {
        self.nanos
    }

    /// Historical archive millisecond key (floor of negative epoch fractions).
    #[must_use]
    pub fn timestamp_millis(self) -> i64 {
        self.seconds * 1000 + i64::from(self.nanos / 1_000_000)
    }

    /// Preserve the exact float conversion used by stored photo/post indexes.
    #[must_use]
    pub fn timestamp_f64(self) -> f64 {
        self.seconds as f64 + f64::from(self.nanos) / 1e9
    }

    /// Advance the synthetic intra-post picture order by whole seconds.
    #[must_use]
    pub fn add_photo_seconds(self, seconds: usize) -> Option<Self> {
        let nanos = if seconds == 0 {
            self.nanos
        } else {
            self.nanos % NANOS_PER_SECOND
        };
        Self::from_parts(
            self.seconds.checked_add(i64::try_from(seconds).ok()?)?,
            nanos,
            self.offset,
        )
    }

    /// Offset-only durable text, with the established 0/3/6/9 fractional digits.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        self.rfc3339(false)
    }

    fn fractional_precision(self) -> usize {
        let nanos = self.nanos % NANOS_PER_SECOND;
        if nanos == 0 {
            0
        } else if nanos.is_multiple_of(1_000_000) {
            3
        } else if nanos.is_multiple_of(1_000) {
            6
        } else {
            9
        }
    }

    fn jiff_timestamp(self) -> Option<Timestamp> {
        Timestamp::from_nanosecond(
            i128::from(self.seconds) * i128::from(NANOS_PER_SECOND)
                + i128::from(self.nanos % NANOS_PER_SECOND),
        )
        .ok()
    }

    fn rfc3339(self, zulu: bool) -> String {
        if self.nanos < NANOS_PER_SECOND
            && let Some(stamp) = self.jiff_timestamp()
            && (0..=9999).contains(&self.offset.to_datetime(stamp).year())
            && self.offset.seconds().rem_euclid(60) == 0
        {
            let precision = self.fractional_precision();
            return if zulu && self.offset == Offset::UTC {
                format!("{stamp:.precision$}")
            } else {
                format!("{:.precision$}", stamp.display_with_offset(self.offset))
            };
        }
        let (year, civil) = self.civil_parts();
        let time = self.clock(civil, 'T');
        let offset = if zulu && self.offset == Offset::UTC {
            "Z".to_owned()
        } else {
            offset_text(self.offset)
        };
        format!("{}{time}{offset}", year_text(year))
    }

    fn civil_parts(self) -> (i64, DateTime) {
        // Shift only instants outside Jiff's supported range into a Gregorian
        // cycle whose weekday/leap-day/calendar fields are identical.
        let nanos = self.nanos % NANOS_PER_SECOND;
        if let Some(timestamp) = self.jiff_timestamp() {
            let civil = self.offset.to_datetime(timestamp);
            return (i64::from(civil.year()), civil);
        }
        let cycles = (self.seconds - YEAR_2000_SECONDS).div_euclid(CYCLE_SECONDS);
        let shifted = self.seconds - cycles * CYCLE_SECONDS;
        let timestamp = Timestamp::UNIX_EPOCH
            + SignedDuration::from_secs(shifted)
            + SignedDuration::from_nanos(i64::from(nanos));
        let civil = self.offset.to_datetime(timestamp);
        (i64::from(civil.year()) + cycles * 400, civil)
    }

    fn clock(self, civil: DateTime, separator: char) -> String {
        let second = civil.second() + i8::from(self.nanos >= NANOS_PER_SECOND);
        let nanos = self.nanos % NANOS_PER_SECOND;
        let fraction = match self.fractional_precision() {
            0 => String::new(),
            3 => format!(".{:03}", nanos / 1_000_000),
            6 => format!(".{:06}", nanos / 1_000),
            _ => format!(".{nanos:09}"),
        };
        format!(
            "-{:02}-{:02}{separator}{:02}:{:02}:{second:02}{fraction}",
            civil.month(),
            civil.day(),
            civil.hour(),
            civil.minute()
        )
    }

    /// Preserve the represented UTC instant when displaying an archive stamp
    /// in the system time zone. Outside Jiff's zone range callers keep raw text.
    #[must_use]
    pub fn in_local_zone(self) -> Option<Self> {
        let stamp = self.jiff_timestamp()?;
        Self::from_parts(self.seconds, self.nanos, local_time_zone().to_offset(stamp))
    }

    /// Date and minute label in the selected fixed offset.
    #[must_use]
    pub fn minute_label(self) -> String {
        let (year, civil) = self.civil_parts();
        format!("{}{}", year_text(year), civil.strftime("-%m-%d %H:%M"))
    }

    /// Date and precise local tooltip, preserving a literal leap second.
    #[must_use]
    pub fn date_and_tooltip(self) -> (String, String) {
        let (year, civil) = self.civil_parts();
        let year = year_text(year);
        (
            format!("{year}{}", civil.strftime("-%m-%d")),
            format!(
                "{year}{} {}",
                self.clock(civil, ' '),
                offset_text(self.offset)
            ),
        )
    }

    /// Duration between archived instants, including the old endpoint leap
    /// second convention rather than silently normalizing a stored leap stamp.
    #[must_use]
    pub fn duration_since(self, other: Self) -> SignedDuration {
        let correction = match self
            .seconds
            .rem_euclid(86_400)
            .cmp(&other.seconds.rem_euclid(86_400))
        {
            Ordering::Greater if other.nanos >= NANOS_PER_SECOND => 1,
            Ordering::Less if self.nanos >= NANOS_PER_SECOND => -1,
            _ => 0,
        };
        SignedDuration::from_nanos_i128(
            i128::from(self.seconds - other.seconds + correction) * i128::from(NANOS_PER_SECOND)
                + i128::from(self.nanos)
                - i128::from(other.nanos),
        )
    }
}

fn offset_text(offset: Offset) -> String {
    // The old display rounded historical second-resolution zone offsets to
    // the nearest minute when formatting an RFC3339-style offset.
    let seconds = offset.seconds();
    let minutes = (seconds.unsigned_abs() + 30) / 60;
    let sign = if seconds < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

fn year_text(year: i64) -> String {
    if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+05}")
    }
}

fn has_leap_second(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once(':') else {
        return false;
    };
    let Some((minutes, rest)) = rest.split_once(':') else {
        return false;
    };
    minutes.trim().bytes().all(|b| b.is_ascii_digit())
        && rest
            .trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()
            == Some("60")
}

fn truncate_fraction(raw: &str) -> Cow<'_, str> {
    let Some((prefix, suffix)) = raw.split_once('.') else {
        return Cow::Borrowed(raw);
    };
    let digits = suffix.bytes().take_while(u8::is_ascii_digit).count();
    if digits <= 9 {
        return Cow::Borrowed(raw);
    }
    let (fraction, _) = suffix.split_at(9);
    let (_, tail) = suffix.split_at(digits);
    Cow::Owned(format!("{prefix}.{fraction}{tail}"))
}

// Only legacy years outside Jiff's calendar need the surrogate; ordinary
// dates stay on Jiff's parsing path, including actual weekday validation.
fn shift_extended_year<'a>(raw: &'a str, format: &str) -> Option<(Cow<'a, str>, i32)> {
    let (start, end) = if format.starts_with("%Y") {
        let sign = usize::from(raw.starts_with(['+', '-']));
        let digits = raw
            .get(sign..)?
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        (0, sign + digits)
    } else if format.ends_with("%Y") {
        let year = raw.split_whitespace().next_back()?;
        (raw.len() - year.len(), raw.len())
    } else {
        return Some((Cow::Borrowed(raw), 0));
    };
    let year: i32 = raw.get(start..end)?.parse().ok()?;
    if !(ARCHIVE_MIN_YEAR..=ARCHIVE_MAX_YEAR).contains(&year) {
        return None;
    }
    if (-9999..=9999).contains(&year) {
        let token = raw.get(start..end)?;
        if token.starts_with(['+', '-']) && token.len() > 5 {
            return Some((
                Cow::Owned(format!(
                    "{}{}{}",
                    raw.get(..start)?,
                    year_text(i64::from(year)),
                    raw.get(end..)?
                )),
                0,
            ));
        }
        return Some((Cow::Borrowed(raw), 0));
    }
    if !raw.get(start..end)?.starts_with(['+', '-']) {
        return None;
    }
    let surrogate = 2000 + year.rem_euclid(400);
    Some((
        Cow::Owned(format!(
            "{}{surrogate}{}",
            raw.get(..start)?,
            raw.get(end..)?
        )),
        year - surrogate,
    ))
}

fn archive_from_civil(
    civil: DateTime,
    offset: Offset,
    year_shift: i32,
    leap: bool,
) -> Option<ArchiveTimestamp> {
    // Jiff's conservative timestamp range also excludes a few hours at the
    // edges of its civil calendar. Place just those values into the same cycle.
    let (stamp, shift) = if let Ok(stamp) = offset.to_timestamp(civil) {
        (stamp, year_shift)
    } else {
        let year = civil.year();
        let surrogate = 2000 + year.rem_euclid(400);
        let shifted = civil.with().year(surrogate).build().ok()?;
        (
            offset.to_timestamp(shifted).ok()?,
            year_shift + i32::from(year - surrogate),
        )
    };
    let stamp = ArchiveTimestamp::from_timestamp(stamp);
    let seconds = stamp.seconds + i64::from(shift / 400) * CYCLE_SECONDS;
    let nanos = stamp.nanos + u32::from(leap) * NANOS_PER_SECOND;
    ArchiveTimestamp::from_parts(seconds, nanos, offset)
}

// The legacy explicit offset formats accepted compact or colon/space
// separators, including Unicode minus, but not offset seconds (even zero).
fn normalize_numeric_offset<'a>(raw: &'a str, format: &str) -> Option<Cow<'a, str>> {
    if !format.contains("%z") && !format.contains("%:z") {
        return Some(Cow::Borrowed(raw));
    }
    let (_, clock) = raw.split_once(':')?;
    let start = raw.len() - clock.len() + clock.find(['+', '-', '−'])?;
    let rest = raw.get(start..)?;
    let sign = rest.chars().next()?;
    let rest = rest.get(sign.len_utf8()..)?;
    let hours = rest.get(..2)?;
    let rest = rest
        .get(2..)?
        .trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let minutes = rest.get(..2)?;
    if !hours
        .bytes()
        .chain(minutes.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let end = rest.get(2..)?;
    if end.starts_with(':') || end.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let sign = if sign == '−' { '-' } else { sign };
    let separator = if format.contains("%:z") { ":" } else { "" };
    let prefix = raw.get(..start)?;
    let prefix = if format.starts_with("%Y") {
        prefix.trim_end()
    } else {
        prefix
    };
    let lexical = raw.get(start..raw.len() - end.len())?;
    let canonical = prefix.len() == start
        && lexical.is_ascii()
        && lexical.len() == 5 + separator.len()
        && (separator.is_empty() || lexical.as_bytes().get(3) == Some(&b':'));
    if canonical {
        return Some(Cow::Borrowed(raw));
    }
    Some(Cow::Owned(format!(
        "{prefix}{sign}{hours}{separator}{minutes}{end}"
    )))
}

fn parse_format(raw: &str, format: &str, fallback: Option<Offset>) -> Option<ArchiveTimestamp> {
    let (shifted, shift) = shift_extended_year(raw, format)?;
    let offset_normalized = normalize_numeric_offset(&shifted, format)?;
    let raw = truncate_fraction(&offset_normalized);
    let parsed = strtime::parse(format, raw.as_ref()).ok()?;
    let civil = parsed.to_datetime().ok()?;
    let offset = parsed.offset().or(fallback)?;
    // The former fixed-offset parser did not accept second-resolution offsets.
    if offset.seconds() % 60 != 0 {
        return None;
    }
    archive_from_civil(civil, offset, shift, has_leap_second(&raw))
}

fn parse_serde_datetime(raw: &str) -> Option<ArchiveTimestamp> {
    let captures = SERDE_DATETIME.captures(raw)?;
    let field = |index| captures.get(index).map(|field| field.as_str());
    let year: i64 = field(1)?.parse().ok()?;
    let zone = field(8)?;
    let zulu = zone.eq_ignore_ascii_case("Z") || zone.eq_ignore_ascii_case("UTC");
    let text = format!(
        "{}-{}-{}T{}:{}:{}{}{}",
        year_text(year),
        field(2)?,
        field(3)?,
        field(4)?,
        field(5)?,
        field(6)?,
        field(7).unwrap_or_default(),
        if zulu { "Z" } else { zone },
    );
    if zulu {
        parse_format(&text, "%Y-%m-%dT%H:%M:%S%.fZ", Some(Offset::UTC))
    } else {
        parse_format(&text, OFFSET_DATETIME_FORMATS[0], None)
    }
}

fn has_full_rfc3339_clock(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        && bytes.get(13) == Some(&b':')
        && bytes.get(16) == Some(&b':')
        && [0..4, 5..7, 8..10, 11..13, 14..16, 17..19]
            .iter()
            .all(|range| {
                bytes
                    .get(range.clone())
                    .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
            })
}

/// Parse an offset-aware timestamp from RFC3339 or common ISO/SQL formats.
#[must_use]
pub fn parse_offset_datetime(raw: &str) -> Option<ArchiveTimestamp> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    // RFC3339 allows lower-case T and Z only with a full clock and date.
    if text.ends_with(['Z', 'z']) {
        if !has_full_rfc3339_clock(text) {
            return None;
        }
        let text = text.to_ascii_uppercase();
        return ["%Y-%m-%dT%H:%M:%S%.fZ", "%Y-%m-%d %H:%M:%S%.fZ"]
            .iter()
            .find_map(|fmt| parse_format(&text, fmt, Some(Offset::UTC)));
    }
    if text.as_bytes().get(10) == Some(&b't') {
        // Only the strict RFC3339 branch accepted a lower-case separator with
        // a numeric offset (not the relaxed compact/space alternatives).
        let (_, zone) = text.get(19..)?.rsplit_once(['+', '-', '−'])?;
        if !has_full_rfc3339_clock(text) || zone.len() != 5 || zone.as_bytes().get(2) != Some(&b':')
        {
            return None;
        }
        return parse_format(text, "%Y-%m-%dt%H:%M:%S%.f%:z", None);
    }
    OFFSET_DATETIME_FORMATS
        .iter()
        .find_map(|fmt| parse_format(text, fmt, None))
}

/// Parse the provider's fixed-offset date layout.
#[must_use]
pub fn parse_weibo_offset_datetime(raw: &str) -> Option<ArchiveTimestamp> {
    parse_format(raw.trim(), "%a %b %d %H:%M:%S %z %Y", None)
}

// RFC2822 permits multiple trailing comments, including nesting and escapes.
// Jiff parses only one; validate and remove comments before its calendar parser.
fn rfc2822_without_comments(raw: &str) -> Option<&str> {
    let Some(index) = raw.find('(') else {
        return Some(raw);
    };
    let (text, comments) = raw.split_at(index);
    let mut depth = 0_usize;
    let mut escaped = false;
    for ch in comments.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            '\\' if depth > 0 => escaped = true,
            _ if depth == 0 && !ch.is_whitespace() => return None,
            _ => {}
        }
    }
    (depth == 0 && !escaped).then_some(text.trim_end())
}

/// Parse an RFC2822 datetime, retaining leap seconds and the source offset.
#[must_use]
pub fn parse_rfc2822_datetime(raw: &str) -> Option<ArchiveTimestamp> {
    let text = rfc2822_without_comments(raw)?;
    // Chrono accepted Unicode whitespace; Jiff's RFC2822 parser accepts ASCII.
    let text = if text.chars().any(|ch| ch.is_whitespace() && !ch.is_ascii()) {
        Cow::Owned(
            text.chars()
                .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
                .collect::<String>(),
        )
    } else {
        Cow::Borrowed(text)
    };
    let captures = RFC2822_DATETIME.captures(&text)?;
    let year_token = captures.get(1)?;
    let zone = captures.get(2)?.as_str();
    // Jiff interprets arbitrary obsolete alphabetic zone names as UTC.
    // Preserve the previously accepted RFC2822 zone set instead.
    let upper = zone.to_ascii_uppercase();
    let numeric = zone.starts_with(['+', '-']);
    let obsolete = matches!(
        upper.as_str(),
        "UT" | "GMT" | "EST" | "EDT" | "CST" | "CDT" | "MST" | "MDT" | "PST" | "PDT" | "Z"
    ) || matches!(upper.as_bytes(), [b'A'..=b'I' | b'K'..=b'Y']);
    if !numeric && !obsolete {
        return None;
    }
    let parser = jiff::fmt::rfc2822::DateTimeParser::new();
    let (zoned, shift) = if let Ok(zoned) = parser.parse_zoned_datetime(text.as_ref()) {
        (zoned, 0_i32)
    } else {
        // RFC2822's unsigned year token may exceed Jiff's range, unlike the
        // signed extended ISO form. The same Gregorian cycle preserves
        // the day and weekday, including dates near Jiff's range limits.
        if year_token.as_str().len() < 4 {
            return None;
        }
        let year: i32 = year_token.as_str().parse().ok()?;
        if !(0..=ARCHIVE_MAX_YEAR).contains(&year) {
            return None;
        }
        let surrogate = 2000 + year.rem_euclid(400);
        let shifted = format!(
            "{}{surrogate}{}",
            text.get(..year_token.start())?,
            text.get(year_token.end()..)?
        );
        (
            parser.parse_zoned_datetime(shifted.as_str()).ok()?,
            year - surrogate,
        )
    };
    let mut stamp = ArchiveTimestamp::from_zoned(&zoned);
    stamp.nanos += u32::from(has_leap_second(&text)) * NANOS_PER_SECOND;
    stamp.seconds += i64::from(shift / 400) * CYCLE_SECONDS;
    ArchiveTimestamp::from_parts(stamp.seconds, stamp.nanos, stamp.offset)
}

/// Parse a naive archive stamp in a caller-selected fixed offset, with
/// explicit optional extra formats (including date-only where appropriate).
#[must_use]
pub fn parse_naive_datetime(
    raw: &str,
    offset: Offset,
    extra_formats: &[&str],
) -> Option<ArchiveTimestamp> {
    let text = raw.trim();
    NAIVE_DATETIME_FORMATS
        .iter()
        .chain(extra_formats.iter())
        .find_map(|fmt| parse_format(text, fmt, Some(offset)))
}

/// Stored timestamps without an explicit offset are UTC, including SQL bookkeeping stamps.
#[must_use]
pub fn parse_stored_datetime(raw: &str) -> Option<ArchiveTimestamp> {
    parse_offset_datetime(raw)
        .or_else(|| parse_naive_datetime(raw, Offset::UTC, &["%Y-%m-%d %H:%M"]))
}

/// Format a stored post or photo timestamp as `YYYY-MM-DD HH:MM` in Weibo time.
#[must_use]
pub fn format_weibo_datetime(raw: &str) -> Option<String> {
    let stamp = parse_stored_datetime(raw)?;
    let offset = Offset::from_seconds(WEIBO_UTC_OFFSET_SECS).ok()?;
    Some(ArchiveTimestamp { offset, ..stamp }.minute_label())
}

/// Convert Unix seconds to the photo's Weibo calendar year.
#[must_use]
pub fn display_year_from_unix_secs(secs: i64) -> Option<i32> {
    let stamp = ArchiveTimestamp::from_unix_seconds(secs)?;
    let offset = Offset::from_seconds(WEIBO_UTC_OFFSET_SECS).ok()?;
    i32::try_from(ArchiveTimestamp { offset, ..stamp }.civil_parts().0).ok()
}

/// Return Unix seconds for the start of the given year in Weibo time.
#[must_use]
pub fn display_year_start_unix_secs(year: i32) -> Option<i64> {
    let offset = Offset::from_seconds(WEIBO_UTC_OFFSET_SECS).ok()?;
    parse_naive_datetime(
        &format!("{}-01-01", year_text(i64::from(year))),
        offset,
        &["%Y-%m-%d"],
    )
    .map(ArchiveTimestamp::timestamp)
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
    fn epoch_now_pre_epoch_reads_zero() {
        let before = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(unix_seconds_i64(before), 0);
        assert_eq!(unix_seconds_f64(before), 0.0);
    }

    #[test]
    fn epoch_now_fractional_and_whole_seconds() {
        let t = UNIX_EPOCH + Duration::from_millis(1500);
        assert_eq!(unix_seconds_i64(t), 1);
        assert_eq!(unix_seconds_f64(t), 1.5);
    }

    #[test]
    fn epoch_now_i64_saturates() {
        assert_eq!(i64_from_duration(Duration::from_secs(u64::MAX)), i64::MAX);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_process_tz_falls_back_to_unix_system_zone() {
        const CHILD: &str = "W2G_TEST_INVALID_TZ_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let missing_zone = dir.path().join("missing.tzif");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "datetime::tests::invalid_process_tz_falls_back_to_unix_system_zone",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", missing_zone)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        assert!(TimeZone::try_system().is_err());
        let expected = TimeZone::try_system_with_tz_env(None).expect("native Unix system zone");
        assert_eq!(local_time_zone(), expected);
    }

    #[test]
    fn windows_disabled_daylight_rules_keep_the_native_standard_offset() {
        let summer: Timestamp = "2024-07-01T12:00:00Z".parse().unwrap();
        let eastern = TimeZone::get("America/New_York").unwrap();
        assert_eq!(eastern.to_offset(summer).seconds(), -4 * 3600);
        let fixed = windows_standard_offset(300, 0, 11, 3, true).unwrap();
        assert_eq!(
            TimeZone::fixed(fixed).to_offset(summer).seconds(),
            -5 * 3600
        );
        assert_eq!(windows_standard_offset(300, 0, 11, 3, false), None);
        assert_eq!(
            windows_standard_offset(-420, 0, 0, 0, false)
                .unwrap()
                .seconds(),
            7 * 3600
        );
        assert_eq!(
            windows_standard_offset(-330, 15, 0, 0, false)
                .unwrap()
                .seconds(),
            315 * 60
        );
        assert_eq!(windows_standard_offset(300, 0, 0, 3, false), None);
        assert_eq!(windows_standard_offset(i32::MAX, 1, 0, 0, false), None);
        assert_eq!(windows_standard_offset(i32::MIN, 0, 0, 0, false), None);
        assert_eq!(windows_standard_offset(1440, 0, 0, 0, false), None);
    }

    #[test]
    fn windows_current_no_transitions_preserves_named_zone_history() {
        let historical: Timestamp = "2013-07-01T12:00:00Z".parse().unwrap();
        let now: Timestamp = "2026-07-01T12:00:00Z".parse().unwrap();
        let moscow = TimeZone::get("Europe/Moscow").unwrap();
        let standard = windows_standard_offset(-180, 0, 0, 0, false).unwrap();
        assert_eq!(moscow.to_offset(now), standard);
        assert_eq!(moscow.to_offset(historical).seconds(), 4 * 3600);
        let chosen = windows_zone_selection(Some(moscow), Some(standard), false, now);
        assert_eq!(chosen.to_offset(now), standard);
        assert_eq!(chosen.to_offset(historical).seconds(), 4 * 3600);

        let eastern = TimeZone::get("America/New_York").unwrap();
        let standard = windows_standard_offset(300, 0, 11, 3, true).unwrap();
        let chosen = windows_zone_selection(Some(eastern), Some(standard), true, now);
        assert_eq!(chosen.to_offset(now).seconds(), -5 * 3600);
        assert_eq!(chosen.to_offset(historical).seconds(), -5 * 3600);

        let fixed = Offset::from_seconds(7 * 3600).unwrap();
        let unmapped = windows_zone_selection(None, Some(fixed), false, now);
        assert_eq!(unmapped.to_offset(now), fixed);
        let mismatched = windows_zone_selection(Some(TimeZone::UTC), Some(fixed), false, now);
        assert_eq!(mismatched.to_offset(now), fixed);
        let unknown = windows_zone_selection(None, None, false, now);
        assert_eq!(unknown, TimeZone::UTC);
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_info_selects_only_disabled_or_fixed_zone_rules() {
        let mut info = w2g_native_time::WindowsZoneInfo {
            bias_minutes: 300,
            standard_bias_minutes: 0,
            standard_month: 11,
            daylight_month: 3,
            daylight_disabled: false,
        };
        assert_eq!(windows_fixed_offset(&info), None);
        info.daylight_disabled = true;
        assert_eq!(windows_fixed_offset(&info).unwrap().seconds(), -5 * 3600);
        info.daylight_disabled = false;
        info.standard_month = 0;
        info.daylight_month = 0;
        info.bias_minutes = -420;
        assert_eq!(windows_fixed_offset(&info).unwrap().seconds(), 7 * 3600);
    }

    #[cfg(windows)]
    #[test]
    fn local_zone_uses_windows_os_not_process_tz_override() {
        const CHILD: &str = "W2G_TEST_WINDOWS_OS_ZONE_CHILD";
        let instant = Timestamp::UNIX_EPOCH;
        let info = w2g_native_time::WindowsZoneInfo::system()
            .expect("native Windows time zone information");
        let mapped = TimeZone::try_system_with_tz_env(None).expect("standard Windows system zone");
        let os_offset = windows_zone_selection(
            Some(mapped),
            windows_fixed_offset(&info),
            info.daylight_disabled,
            Timestamp::now(),
        )
        .to_offset(instant);
        if std::env::var_os(CHILD).is_none() {
            let override_tz = if os_offset == Offset::UTC {
                "EST5"
            } else {
                "UTC0"
            };
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "datetime::tests::local_zone_uses_windows_os_not_process_tz_override",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", override_tz)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        assert_ne!(TimeZone::system().to_offset(instant), os_offset);
        assert_eq!(local_time_zone().to_offset(instant), os_offset);
    }

    #[test]
    fn weibo_offset_and_exif_bytes_agree() {
        let tz = Offset::from_seconds(WEIBO_UTC_OFFSET_SECS).unwrap();
        assert_eq!(offset_text(tz), "+08:00");
        assert_eq!(WEIBO_EXIF_OFFSET, offset_text(tz).as_bytes());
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
    fn offset_timestamp_archive_grammar_and_precision() {
        for (raw, expected, seconds, nanos) in [
            (
                "1969-12-31T23:59:59.999999999Z",
                "1969-12-31T23:59:59.999999999+00:00",
                -1,
                999_999_999,
            ),
            (
                "1969-12-31T23:59:59.123456789Z",
                "1969-12-31T23:59:59.123456789+00:00",
                -1,
                123_456_789,
            ),
            (
                "1970-01-01T08:00:00.1+0800",
                "1970-01-01T08:00:00.100+08:00",
                0,
                100_000_000,
            ),
            (
                "1969-12-31 18:30:00 -0530",
                "1969-12-31T18:30:00-05:30",
                0,
                0,
            ),
            (
                "1970-01-01 00:00:00.1234+00:00",
                "1970-01-01T00:00:00.123400+00:00",
                0,
                123_400_000,
            ),
            (
                "1970-01-01T00:00:00.000Z",
                "1970-01-01T00:00:00+00:00",
                0,
                0,
            ),
        ] {
            let actual = parse_offset_datetime(raw).unwrap();
            assert_eq!(actual.to_rfc3339(), expected, "{raw}");
            assert_eq!(actual.timestamp(), seconds, "{raw}");
            assert_eq!(actual.timestamp_subsec_nanos(), nanos, "{raw}");
        }
        for raw in [
            "1970-01-01",
            "1970-01-01T00:00:00",
            "1970-01-01T00:00:00+24:00",
            "1970-02-30T00:00:00Z",
            "1970-01-01T00:00:61Z",
            "1970-01-01T00:00:00Z[UTC]",
        ] {
            assert_eq!(parse_offset_datetime(raw), None, "{raw}");
        }
        assert_eq!(
            parse_stored_datetime("1970-01-01 00:00")
                .unwrap()
                .to_rfc3339(),
            "1970-01-01T00:00:00+00:00",
        );
        assert_eq!(parse_stored_datetime("1970-01-01"), None);
        assert_eq!(
            parse_naive_datetime("1970-01-01 00:00", Offset::UTC, &[]),
            None
        );
    }

    #[test]
    fn offset_timestamp_leap_second_and_extended_year_baseline() {
        // Chrono's leap-second representation uses the preceding epoch second
        // and an out-of-band nanosecond count. Keep this observable in migration.
        let leap = parse_offset_datetime("2016-12-31T23:59:60.123Z").unwrap();
        assert_eq!(leap.to_rfc3339(), "2016-12-31T23:59:60.123+00:00");
        assert_eq!(leap.timestamp(), 1_483_228_799);
        assert_eq!(leap.timestamp_subsec_nanos(), 1_123_000_000);
        assert_eq!(leap.timestamp_millis(), 1_483_228_800_123);
        assert_eq!(
            parse_offset_datetime("2016-12-31T23:59:60Z")
                .unwrap()
                .to_rfc3339(),
            "2016-12-31T23:59:60+00:00"
        );
        assert_eq!(display_year_from_unix_secs(253_402_271_999), Some(9999));
        assert_eq!(display_year_from_unix_secs(253_402_272_000), Some(10000));
        let extended = parse_offset_datetime("+10000-01-01T00:00:00+00:00").unwrap();
        assert_eq!(extended.civil_parts().0, 10_000);
        assert_eq!(extended.timestamp(), 253_402_300_800);
        let serialized = serde_json::to_string(&extended).unwrap();
        assert_eq!(serialized, r#""+10000-01-01T00:00:00Z""#);
        assert_eq!(
            serde_json::from_str::<ArchiveTimestamp>(&serialized).unwrap(),
            extended
        );
        assert_eq!(extended.to_rfc3339(), "+10000-01-01T00:00:00+00:00");
        assert_eq!(
            leap.add_photo_seconds(1).unwrap().to_rfc3339(),
            "2017-01-01T00:00:00.123+00:00"
        );
        assert_eq!(leap.add_photo_seconds(0), Some(leap));
        let plain = parse_offset_datetime("1970-01-01T00:00:00.123456789123Z").unwrap();
        assert_eq!(plain.to_rfc3339(), "1970-01-01T00:00:00.123456789+00:00");
        assert_eq!(parse_offset_datetime("1970-01-01T00:00:00+00:00:00"), None);
        assert_eq!(parse_offset_datetime("10000-01-01T00:00:00+00:00"), None);
        assert_eq!(parse_offset_datetime("1970-01-01T00:00:00+000000"), None);
        assert_eq!(
            parse_offset_datetime("1970-01-01T00:00:00−05:30")
                .unwrap()
                .to_rfc3339(),
            "1970-01-01T00:00:00-05:30"
        );
    }

    #[test]
    fn archive_leap_endpoint_duration_contract() {
        for (start, end, millis) in [
            ("2016-12-31T23:59:60.123Z", "2017-01-01T00:00:00Z", -123),
            ("2020-01-01T12:34:60.123Z", "2020-01-01T12:35:00Z", 877),
        ] {
            let start = parse_offset_datetime(start).unwrap();
            let end = parse_offset_datetime(end).unwrap();
            assert_eq!(end.duration_since(start).as_millis(), millis);
        }
    }

    #[test]
    fn archive_representation_retains_values_plain_jiff_cannot_represent() {
        let raw = "2016-12-31T23:59:60.123Z";
        let ordinary = raw.parse::<Timestamp>().unwrap();
        assert_eq!(ordinary.to_string(), "2016-12-31T23:59:59.123Z");
        assert_eq!(
            parse_offset_datetime(raw).unwrap().to_rfc3339(),
            "2016-12-31T23:59:60.123+00:00"
        );
        assert!("+10000-01-01T00:00:00Z".parse::<Timestamp>().is_err());
        let extended = parse_offset_datetime("+10000-01-01T00:00:00+00:00").unwrap();
        assert_eq!(extended.timestamp(), 253_402_300_800);
    }

    #[test]
    fn parses_offset_datetimes() {
        assert_eq!(parse_offset_datetime(""), None);
        assert_eq!(parse_offset_datetime("   \t\n "), None);
        assert_eq!(parse_offset_datetime("2026-11-28 12:34:56"), None);

        let expected = ArchiveTimestamp::from_timestamp("2026-11-28T04:34:56Z".parse().unwrap());
        for sample in [
            " 2026-11-28T12:34:56+08:00 ",
            "2026-11-28 12:34:56+08:00",
            "2026-11-28 12:34:56 +0800",
            "2026-11-28T12:34:56+0800",
            "2026-11-28 12:34:56+0800",
            "2026-11-28T12:34:56+08::00",
            "2026-11-28 12:34:56+08 00",
        ] {
            assert_eq!(
                parse_offset_datetime(sample),
                Some(expected),
                "sample={sample}"
            );
        }

        let frac_utc = parse_offset_datetime("2026-11-28 12:34:56.125+00:00").unwrap();
        assert_eq!(frac_utc.timestamp(), expected.timestamp() + 8 * 3600);
        assert_eq!(frac_utc.timestamp_subsec_nanos() / 1_000_000, 125);

        let frac_compact = parse_offset_datetime("2026-11-28T12:34:56.250+0800").unwrap();
        assert_eq!(frac_compact.timestamp(), expected.timestamp());
        assert_eq!(frac_compact.timestamp_subsec_nanos() / 1_000_000, 250);
    }

    #[test]
    fn parses_iso_naive_datetimes_with_extras() {
        assert_eq!(parse_naive_datetime("", Offset::UTC, &[]), None);
        assert_eq!(
            parse_naive_datetime("   ", Offset::UTC, &["%Y-%m-%d %H:%M"]),
            None
        );

        let base = ArchiveTimestamp::from_timestamp("2026-11-28T12:34:56Z".parse().unwrap());
        for sample in [
            "2026-11-28T12:34:56",
            " 2026-11-28 12:34:56 ",
            "2026-11-28T12:34:56.000",
            "2026-11-28 12:34:56.000",
        ] {
            assert_eq!(parse_naive_datetime(sample, Offset::UTC, &[]), Some(base));
        }

        assert_eq!(
            parse_naive_datetime("2026-11-28 12:34", Offset::UTC, &[]),
            None
        );
        let extra =
            parse_naive_datetime("2026-11-28 12:34", Offset::UTC, &["%Y-%m-%d %H:%M"]).unwrap();
        assert_eq!(
            extra,
            ArchiveTimestamp::from_timestamp("2026-11-28T12:34:00Z".parse().unwrap())
        );
    }

    #[test]
    fn display_year_starts_at_midnight_in_weibo_time() {
        let start_2023 = display_year_start_unix_secs(2023).unwrap();
        let expected_utc = "2022-12-31T16:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_second();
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
