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
    let info =
        w2g_native_time::WindowsZoneInfo::system().expect("native Windows time zone information");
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
    let extra = parse_naive_datetime("2026-11-28 12:34", Offset::UTC, &["%Y-%m-%d %H:%M"]).unwrap();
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
#[test]
fn schedule_display_distinguishes_civil_values_from_absolute_instants() {
    let vietnam = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
    let format = |raw| format_schedule_stamp(raw, || vietnam.clone());
    // A local civil value is not UTC, including seconds from Live Feed Watch.
    for (raw, expected) in [
        ("2027-01-01 23:04:48", "2027-01-01 23:04"),
        ("2027-01-02 13:05", "2027-01-02 13:05"),
        ("2027-01-01 23:59 +07:00", "2027-01-01 23:59"),
        ("2027-01-01 16:59 +00:00", "2027-01-01 23:59"),
        ("2027-01-01T16:59:30Z", "2027-01-01 23:59"),
        ("2027-02-29 00:00", "2027-02-29 00:00"),
        (
            "2027-01-01 23:04:48 trailing label",
            "2027-01-01 23:04:48 trailing label",
        ),
        (
            "Unrecognized time from a newer runtime",
            "Unrecognized time from a newer runtime",
        ),
    ] {
        assert_eq!(format(raw), expected, "{raw}");
    }
}

#[test]
fn schedule_display_retains_known_fold_offsets_without_inventing_them() {
    let eastern = TimeZone::get("America/New_York").unwrap();
    let format = |raw| format_schedule_stamp(raw, || eastern.clone());
    for (raw, expected) in [
        ("2027-11-07 01:15 -04:00", "2027-11-07 01:15 -04:00"),
        ("2027-11-07 01:15 -05:00", "2027-11-07 01:15 -05:00"),
        ("2027-11-07 06:15 +00:00", "2027-11-07 01:15 -05:00"),
        ("2027-11-07 01:15", "2027-11-07 01:15"),
        ("2027-03-14 02:15", "2027-03-14 02:15"),
        ("2027-03-14 07:15 +00:00", "2027-03-14 03:15"),
    ] {
        assert_eq!(format(raw), expected, "{raw}");
    }
}
