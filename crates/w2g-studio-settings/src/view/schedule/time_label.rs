//! Compact labels for operational timestamps in Settings, not historical logs.

use jiff::ZonedDateTime;
use w2g_core::datetime::schedule_stamp_parts;
use w2g_desktop::types::interpolate_message;
use w2g_studio_core::preferences::Language;

pub(crate) fn relative_stamp(raw: &str, now: &ZonedDateTime, language: Language) -> String {
    let Some((date, clock)) = schedule_stamp_parts(raw, || now.time_zone().clone()) else {
        return raw.to_owned();
    };
    // Calendar days in the same local zone, not 24-hour duration blocks.
    let days = (date - now.date()).get_days();
    let label = match days {
        0 => language.translate("Today").to_owned(),
        1 => language.translate("Tomorrow").to_owned(),
        -1 => language.translate("Yesterday").to_owned(),
        d if d > 0 => interpolate_message(language.translate("In {} days"), &[&d]),
        d => interpolate_message(language.translate("{} days ago"), &[&d.abs()]),
    };
    interpolate_message(language.translate("{} at {}"), &[&label, &clock])
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::{Timestamp, tz::TimeZone};

    #[test]
    fn labels_distinguish_same_wall_time_on_different_days_in_both_languages() {
        let zone = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let now = "2027-01-01T16:59:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(zone);
        for (raw, en, vi) in [
            (
                "2026-12-25 09:30",
                "7 days ago at 09:30",
                "7 ngày trước lúc 09:30",
            ),
            (
                "2026-12-31 09:30",
                "Yesterday at 09:30",
                "Hôm qua lúc 09:30",
            ),
            ("2027-01-01 09:30:59", "Today at 09:30", "Hôm nay lúc 09:30"),
            (
                "2027-01-01T17:30:00Z",
                "Tomorrow at 00:30",
                "Ngày mai lúc 00:30",
            ),
            (
                "2027-01-03 09:30",
                "In 2 days at 09:30",
                "Sau 2 ngày lúc 09:30",
            ),
            (
                "2027-01-08 09:30",
                "In 7 days at 09:30",
                "Sau 7 ngày lúc 09:30",
            ),
            (
                "2027-01-31 09:30",
                "In 30 days at 09:30",
                "Sau 30 ngày lúc 09:30",
            ),
            (
                "schedule status not yet available",
                "schedule status not yet available",
                "schedule status not yet available",
            ),
            (
                "2027-01-31 unknown",
                "2027-01-31 unknown",
                "2027-01-31 unknown",
            ),
        ] {
            assert_eq!(relative_stamp(raw, &now, Language::En), en);
            assert_eq!(relative_stamp(raw, &now, Language::Vi), vi);
        }
    }

    #[test]
    fn the_same_saved_slot_rolls_over_at_local_midnight() {
        let zone = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let stamp = |raw: &str| {
            raw.parse::<Timestamp>()
                .unwrap()
                .to_zoned_datetime(zone.clone())
        };
        let saved = "2027-01-02 09:30";
        assert_eq!(
            relative_stamp(saved, &stamp("2027-01-01T16:59:59Z"), Language::En),
            "Tomorrow at 09:30"
        );
        assert_eq!(
            relative_stamp(saved, &stamp("2027-01-01T17:00:00Z"), Language::En),
            "Today at 09:30"
        );
    }

    #[test]
    fn folded_minutes_keep_their_distinct_offsets_and_civil_dates() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let spring = "2027-03-14T05:10:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(zone.clone());
        assert_eq!(
            relative_stamp("2027-03-15T04:15:00Z", &spring, Language::En),
            "Tomorrow at 00:15"
        );
        let autumn = "2027-11-06T17:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(zone);
        for (stamp, label) in [
            ("2027-11-07T05:30:00Z", "Tomorrow at 01:30 -04:00"),
            ("2027-11-07T06:30:00Z", "Tomorrow at 01:30 -05:00"),
            ("2027-11-07 01:30 -04:00", "Tomorrow at 01:30 -04:00"),
            ("2027-11-07 01:30 -05:00", "Tomorrow at 01:30 -05:00"),
            // A legacy/daily civil minute is not a known instant.
            ("2027-11-07 01:30", "Tomorrow at 01:30"),
        ] {
            assert_eq!(relative_stamp(stamp, &autumn, Language::En), label);
        }
    }
}
