//! Integration tests for desktop schedule clock helpers and Sino-Vietnamese lookup formatting.

use jiff::civil::Date;
use serde_json::json;
use w2g_desktop::scheduler::{
    due_schedule_slot, next_combined_run, next_interval_run, next_scheduled_run,
};
use w2g_desktop::services::sino_vietnamese::{
    HanMode, SinoLookupRespDto, TOKEN_MATCHED, build_han_result_from_payload,
    build_reverse_result_from_payload, format_han_result, format_reverse_result,
};
use w2g_platform::desktop_config::{MAX_INTERVAL_HOURS, validate_hhmm, validate_interval_hours};

#[test]
fn test_sino_vietnamese_parsing_and_formatting() {
    assert_eq!("trad".parse::<HanMode>().unwrap(), HanMode::Trad);
    assert_eq!(HanMode::Simp.to_string(), "simp");
    assert!("bad".parse::<HanMode>().is_err());

    let payload = json!({
        "message": "OK",
        "result": [
            {"t": TOKEN_MATCHED, "i": "王", "o": ["Vương"]},
            {"t": TOKEN_MATCHED, "i": "五", "o": {"by_views": ["Ngũ"]}},
            {"t": 1, "i": "?", "o": []}
        ]
    })
    .to_string();
    let han = build_han_result_from_payload("王五?", &payload).unwrap();
    assert_eq!(han.text, "Vương Ngũ");
    assert_eq!(han.unmatched, vec!["?"]);
    let formatted = format_han_result(&han);
    assert!(formatted.contains("Vương Ngũ"));
    assert!(formatted.contains("unmatched: ?"));

    let rev_payload = json!({
        "message": "OK",
        "result": [
            {"t": TOKEN_MATCHED, "i": "ngũ", "o": ["五", "伍"]}
        ]
    })
    .to_string();
    let rev = build_reverse_result_from_payload("ngũ", HanMode::Simp, &rev_payload).unwrap();
    assert_eq!(rev.hanmode, HanMode::Simp);
    assert_eq!(format_reverse_result(&rev), "  ngũ: 五, 伍");

    let dto = SinoLookupRespDto::Forward(han);
    let roundtrip: SinoLookupRespDto =
        serde_json::from_str(&serde_json::to_string(&dto).unwrap()).unwrap();
    assert_eq!(roundtrip, dto);
}

#[test]
fn test_desktop_config_persistence_and_clock_helpers() {
    assert_eq!(validate_hhmm("00:00").unwrap(), "00:00");
    assert_eq!(validate_hhmm(" 09:05 ").unwrap(), "09:05");
    assert_eq!(validate_hhmm("23:59").unwrap(), "23:59");
    for bad in ["9:05", "24:00", "12:60", "9am", "-1:00", "12:34:56", ""] {
        assert!(validate_hhmm(bad).is_err(), "expected error for {bad:?}");
    }

    let now = Date::new(2026, 5, 1).unwrap().at(16, 35, 0, 0);
    let times = vec!["16:35".to_owned(), "23:05".to_owned(), "bad".to_owned()];
    assert_eq!(
        next_scheduled_run(&times, now),
        Some(Date::new(2026, 5, 1).unwrap().at(23, 5, 0, 0))
    );
    let late = Date::new(2026, 5, 1).unwrap().at(23, 5, 30, 0);
    assert_eq!(
        next_scheduled_run(&times, late),
        Some(Date::new(2026, 5, 2).unwrap().at(16, 35, 0, 0))
    );
    assert_eq!(next_scheduled_run(&["bad".to_owned()], now), None);
    assert_eq!(next_scheduled_run(&[], now), None);

    let at_1635 = Date::new(2026, 5, 1).unwrap().at(16, 35, 42, 0);
    assert_eq!(
        due_schedule_slot(&times, at_1635, None).as_deref(),
        Some("2026-05-01 16:35")
    );
    assert_eq!(
        due_schedule_slot(&times, at_1635, Some("2026-05-01 16:35")),
        None
    );

    assert_eq!(validate_interval_hours(0).unwrap(), 0);
    assert_eq!(
        validate_interval_hours(MAX_INTERVAL_HOURS).unwrap(),
        MAX_INTERVAL_HOURS
    );
    assert!(validate_interval_hours(MAX_INTERVAL_HOURS + 1).is_err());

    let anchor = Date::new(2026, 5, 1).unwrap().at(12, 0, 0, 0);
    assert_eq!(
        next_interval_run(6, Some(anchor), now),
        Some(Date::new(2026, 5, 1).unwrap().at(18, 0, 0, 0))
    );
    assert_eq!(next_interval_run(4, Some(anchor), now), Some(now));
    assert_eq!(
        next_combined_run(&times, 6, Some(anchor), now),
        Some(Date::new(2026, 5, 1).unwrap().at(18, 0, 0, 0))
    );
    assert_eq!(next_combined_run(&[], 0, None, now), None);
}
