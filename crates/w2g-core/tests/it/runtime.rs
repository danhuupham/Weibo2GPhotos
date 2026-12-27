use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

struct LoggingTestGuard {
    _guard: MutexGuard<'static, ()>,
}

impl LoggingTestGuard {
    fn acquire() -> Self {
        Self {
            _guard: w2g_core::lock_mutex(&LOG_TEST_LOCK),
        }
    }
}

impl Drop for LoggingTestGuard {
    fn drop(&mut self) {
        shutdown_logging();
        set_log_run_id(None);
        set_log_job(None);
    }
}

use jiff::{SignedDuration, Timestamp, civil::Date, tz::TimeZone};
use tempfile::TempDir;
use w2g_core::logging::{
    FileLogger, LogFieldValue, LogLevel, LogSeverity, LoggerInitOptions, ParsedLogEntry,
    compact_error_text, format_structured_line, log_debug, log_error, log_info, parse_log_line,
    read_parsed_log_entries, redact_url_query, set_log_job, set_log_listener, set_log_run_id,
    set_singleton_threads, setup_logging, shutdown_logging, tail_log, with_log_context,
};
use w2g_core::pacing::{
    AdaptivePacer, MAX_RETRY_AFTER_SECONDS, RETRY_COVER, RETRY_LIVE_CLIP_PACED, RETRY_MEDIA,
    RETRY_MUTATION, RETRY_PREVIEW, RETRY_SEARCH, RETRY_UPLOAD, RETRY_WEIBO_POST, RETRY_WEIBO_WALL,
    RetryErrorInfo, RetryOutcomeError, RetryPolicy, parse_retry_after, parse_retry_after_at, retry,
    retry_with_sleeper, sleep_with_stop,
};
use w2g_core::paths::{
    resolve_app_home, resolve_app_home_with, write_bytes_atomic, write_json_atomic,
    write_json_compact_atomic,
};
use w2g_core::shutdown::{GracefulShutdown, SignalStage, StopEvent};

#[test]
fn test_graceful_shutdown_two_stage() {
    let shutdown = Arc::new(GracefulShutdown::new());
    assert!(!shutdown.is_stopping());
    assert_eq!(
        shutdown.record_signal("SIGINT / Ctrl+C"),
        SignalStage::Graceful
    );
    assert!(shutdown.is_stopping());
    assert!(!shutdown.force_event.is_set());

    assert_eq!(
        shutdown.record_signal("SIGINT / Ctrl+C"),
        SignalStage::Force
    );
    assert!(shutdown.force_event.is_set());

    let s2 = Arc::new(GracefulShutdown::new());
    s2.request_stop("Desktop UI");
    assert!(s2.is_stopping());
    assert!(!s2.force_event.is_set());
    s2.request_force_stop("Desktop UI");
    assert!(s2.force_event.is_set());
}

#[test]
fn test_stop_event_set_once_reports_transition() {
    let event = StopEvent::new();
    assert!(event.set_once());
    assert!(event.is_set());
    assert!(!event.set_once());

    let shutdown = GracefulShutdown::new();
    shutdown.request_stop_quiet();
    assert!(shutdown.is_stopping());
    assert!(!shutdown.force_event.is_set());
}

#[derive(Debug)]
struct TestNetErr {
    msg: &'static str,
    retry_after: Option<f64>,
    status: Option<u16>,
    fatal: bool,
}

impl std::fmt::Display for TestNetErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.msg)
    }
}

impl RetryErrorInfo for TestNetErr {
    fn retry_after(&self) -> Option<f64> {
        self.retry_after
    }
    fn http_status(&self) -> Option<u16> {
        self.status
    }
    fn err_type(&self) -> &'static str {
        "TestNetErr"
    }
}

#[test]
fn test_pacing_and_retry_policies() {
    let stop = StopEvent::new();
    let mut pacer = AdaptivePacer::new(10.0, Some(stop.clone()));
    assert_eq!(pacer.wait("first"), 0.0);
    assert!(pacer.last_request_time.is_some());
    stop.set();
    let t0 = Instant::now();
    assert_eq!(pacer.wait("stopped"), 0.0);
    assert!(t0.elapsed() < Duration::from_millis(100));

    let p = RetryPolicy {
        attempts: 5,
        base_delay: 2.0,
        backoff: 3.0,
        max_delay: 10.0,
        jitter: 0.0,
    };
    assert_eq!(p.delay_for(1), 2.0);
    assert_eq!(p.delay_for(2), 6.0);
    assert_eq!(p.delay_for(3), 10.0);
    assert_eq!(p.delay_for(4), 10.0);

    assert_eq!(RETRY_WEIBO_WALL.attempts, 3);
    assert_eq!(RETRY_WEIBO_POST.backoff.to_bits(), 1.5_f64.to_bits());
    assert_eq!(RETRY_MEDIA.attempts, 3);
    assert_eq!(RETRY_MEDIA.base_delay.to_bits(), 0.5_f64.to_bits());
    assert_eq!(RETRY_MEDIA.max_delay.to_bits(), 4.0_f64.to_bits());
    assert_eq!(RETRY_LIVE_CLIP_PACED.attempts, 3);
    assert_eq!(
        RETRY_LIVE_CLIP_PACED.base_delay.to_bits(),
        4.0_f64.to_bits()
    );
    assert_eq!(RETRY_LIVE_CLIP_PACED.jitter.to_bits(), 0.25_f64.to_bits());
    assert_eq!(RETRY_PREVIEW.attempts, 3);
    assert_eq!(RETRY_PREVIEW.base_delay.to_bits(), 0.4_f64.to_bits());
    assert_eq!(RETRY_PREVIEW.max_delay.to_bits(), 3.0_f64.to_bits());
    assert_eq!(RETRY_UPLOAD.attempts, 2);
    assert_eq!(RETRY_MUTATION.max_delay.to_bits(), 8.0_f64.to_bits());
    assert_eq!(RETRY_SEARCH.attempts, 3);
    assert_eq!(RETRY_SEARCH.max_delay.to_bits(), 120.0_f64.to_bits());
    assert_eq!(RETRY_COVER.attempts, 3);
    assert_eq!(RETRY_COVER.base_delay.to_bits(), 15.0_f64.to_bits());
}

#[test]
fn test_retry_after_and_retry_execution() {
    assert_eq!(parse_retry_after("0", MAX_RETRY_AFTER_SECONDS), Some(0.0));
    assert_eq!(parse_retry_after("30", MAX_RETRY_AFTER_SECONDS), Some(30.0));
    assert_eq!(
        parse_retry_after("999", MAX_RETRY_AFTER_SECONDS),
        Some(120.0)
    );
    assert_eq!(parse_retry_after("-5", MAX_RETRY_AFTER_SECONDS), None);
    assert_eq!(parse_retry_after("garbage", MAX_RETRY_AFTER_SECONDS), None);
    let now = "2026-05-01T12:00:00Z".parse::<Timestamp>().unwrap();
    let future = (now + SignedDuration::from_secs(35))
        .to_zoned_datetime(TimeZone::UTC)
        .strftime("%a, %d %b %Y %H:%M:%S %z")
        .to_string();
    assert_eq!(
        parse_retry_after_at(&future, MAX_RETRY_AFTER_SECONDS, now),
        Some(35.0)
    );

    let calls = AtomicUsize::new(0);
    let res = retry(
        || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(TestNetErr {
                msg: "fatal",
                retry_after: None,
                status: Some(401),
                fatal: true,
            })
        },
        RetryPolicy {
            attempts: 4,
            base_delay: 0.0,
            ..Default::default()
        },
        |e| e.fatal,
        "fatal-op",
        None,
        false,
    );
    assert!(matches!(res, Err(RetryOutcomeError::Failed(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let sleeps = AtomicUsize::new(0);
    let mut attempt_idx = 0usize;
    let recovered = retry_with_sleeper(
        || {
            attempt_idx += 1;
            if attempt_idx < 3 {
                Err(TestNetErr {
                    msg: "transient",
                    retry_after: Some(2.0),
                    status: Some(429),
                    fatal: false,
                })
            } else {
                Ok("ok")
            }
        },
        RetryPolicy::new(3, 1.0, 2.0, 5.0, 0.0),
        |e| e.fatal,
        "sleeper-op",
        None,
        true,
        |_, _| {
            sleeps.fetch_add(1, Ordering::SeqCst);
            false
        },
    )
    .unwrap();
    assert_eq!(recovered, "ok");
    assert_eq!(sleeps.load(Ordering::SeqCst), 2);

    let stop2 = StopEvent::new();
    stop2.set();
    let ok = retry(
        || Ok::<_, TestNetErr>("committed"),
        RetryPolicy {
            attempts: 1,
            base_delay: 0.0,
            ..Default::default()
        },
        |_| false,
        "commit",
        Some(&stop2),
        true,
    )
    .unwrap();
    assert_eq!(ok, "committed");
}

#[test]
fn retry_exhaustion_preserves_budget_and_honors_capped_server_delays() {
    let mut hints = [None, Some(999.0), Some(1.0), Some(10.0), None].into_iter();
    let mut delays = Vec::new();
    let result = retry_with_sleeper(
        || {
            Err::<(), _>(TestNetErr {
                msg: "still unavailable",
                retry_after: hints.next().expect("retried after exhausting the budget"),
                status: Some(503),
                fatal: false,
            })
        },
        RetryPolicy::new(5, 2.0, 2.0, 5.0, 0.0),
        |e| e.fatal,
        "",
        None,
        false,
        |delay, _| {
            delays.push(delay);
            false
        },
    );
    assert!(matches!(result, Err(RetryOutcomeError::Failed(_))));
    assert_eq!(hints.len(), 0);
    assert_eq!(delays, [2.0, MAX_RETRY_AFTER_SECONDS, 5.0, 10.0]);
}

#[test]
fn mandatory_first_attempt_does_not_override_stop_on_retry() {
    let stop = StopEvent::new();
    stop.set();
    assert!(sleep_with_stop(0.0, Some(&stop)));

    let mut calls = 0;
    let result = retry_with_sleeper(
        || {
            calls += 1;
            assert_eq!(calls, 1, "retry ran after shutdown");
            Err::<(), _>(TestNetErr {
                msg: "unavailable",
                retry_after: None,
                status: None,
                fatal: false,
            })
        },
        RetryPolicy::new(2, 0.0, 1.0, 0.0, 0.0),
        |e| e.fatal,
        "upload",
        Some(&stop),
        true,
        |_, _| false,
    );
    assert!(matches!(result, Err(RetryOutcomeError::Aborted(label)) if label == "upload"));
    assert_eq!(calls, 1);
}

#[test]
fn jitter_keeps_delay_within_fraction_of_capped_backoff() {
    let policy = RetryPolicy::new(3, 1.0, 4.0, 2.0, 0.125);
    assert!((1.75..=2.25).contains(&policy.delay_for(2)));
}

#[test]
fn pacer_waits_only_for_remaining_interval() {
    let start = Instant::now();
    let mut pacer = AdaptivePacer::new(0.001, None);
    pacer.last_request_time = Some(start);
    let now = start + Duration::from_micros(200);
    assert_eq!(pacer.wait_with_target("", 0.0004, now), 0.0002);

    pacer.last_request_time = Some(start);
    let later = start + Duration::from_millis(2);
    assert_eq!(pacer.wait_with_target("", 0.001, later), 0.0);
    assert_eq!(pacer.last_request_time, Some(later));
}

#[test]
fn test_logging_format_redaction_context_and_parser() {
    let _log_guard = LoggingTestGuard::acquire();
    assert_eq!("warn".parse::<LogLevel>().unwrap(), LogLevel::Warning);
    assert_eq!(LogLevel::Warning.to_string(), "WARNING");
    assert!("critical".parse::<LogLevel>().is_err());

    assert_eq!(
        redact_url_query("https://wx1.sinaimg.cn/large/abc.jpg?Expires=123&ssig=xyz"),
        "https://wx1.sinaimg.cn/large/abc.jpg"
    );
    assert_eq!(
        redact_url_query("https://photosdata-pa.googleapis.com/123456/789012/upload"),
        "https://photosdata-pa.googleapis.com/<session>/upload"
    );
    assert_eq!(compact_error_text("line1\n  line2"), "line1 line2");

    set_log_run_id(Some(42));
    let line = with_log_context(
        &[
            ("uid", LogFieldValue::from("u1")),
            ("album", LogFieldValue::from("My Album")),
        ],
        || {
            format_structured_line(
                "2026-11-25 12:00:00",
                LogLevel::Info,
                "weibo2gphotos.sync_run",
                Some("batch_commit"),
                &[("uploaded", LogFieldValue::from(5_i64))],
                "Committed batch",
                false,
            )
        },
    );
    assert!(line.starts_with("2026-11-25 12:00:00 INFO run=42 src=sync_run"));
    assert!(line.contains("event=batch_commit"));
    assert!(line.contains("uid=u1"));
    assert!(line.contains("album=\"My Album\""));
    assert!(line.contains("uploaded=5"));
    assert!(line.ends_with("| Committed batch"));

    let parsed = parse_log_line(&line);
    assert_eq!(parsed.timestamp, "2026-11-25 12:00:00");
    assert_eq!(parsed.level, LogSeverity::Info);
    assert_eq!(parsed.target, "sync_run");
    assert_eq!(parsed.message, "Committed batch");

    // Configurable singleton threads omit `thread=` only for registered names.
    set_singleton_threads(["main", "custom-singleton"]);
    let suppressed = std::thread::Builder::new()
        .name("custom-singleton".to_owned())
        .spawn(|| {
            format_structured_line(
                "2026-11-25 12:00:00",
                LogLevel::Info,
                "cli",
                None,
                &[],
                "msg",
                false,
            )
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(!suppressed.contains("thread="));

    set_log_run_id(None);
    set_log_job(Some("search_and_trash"));
    let job_line = format_structured_line(
        "2026-11-25 12:00:00",
        LogLevel::Info,
        "weibo2gphotos.cli",
        None,
        &[],
        "ok",
        true,
    );
    assert!(job_line.contains("job=search_and_trash src=cli"));
    assert!(!job_line.contains('|'));
}

#[test]
fn test_logging_rotation_tail_and_setup() {
    let _log_guard = LoggingTestGuard::acquire();
    let dir = TempDir::new().unwrap();
    let mut logger = FileLogger::open(dir.path(), LogLevel::Info, false).unwrap();
    logger.write_record(
        LogLevel::Info,
        "cli",
        Some("run_start"),
        &[],
        "hello",
        false,
    );
    for day in 1..=16 {
        let d = Date::new(2026, 1, day).unwrap();
        fs::write(logger.log_path(), format!("day {day}\n")).unwrap();
        logger.rotate_for_date(d).unwrap();
    }
    let gz_count = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"))
        })
        .count();
    assert_eq!(gz_count, 14);

    let tail_path = dir.path().join("tail.log");
    fs::write(
        &tail_path,
        "2026-11-25 12:00:00 DEBUG src=disc | noise\n\
         2026-11-25 12:00:01 INFO run=1 src=cli | Ready\n\
         2026-11-25 12:00:02 WARNING src=pacing | Slow\n",
    )
    .unwrap();
    assert_eq!(
        tail_log(&tail_path, 5, 65_536),
        vec![
            "2026-11-25 12:00:01 INFO run=1 src=cli | Ready",
            "2026-11-25 12:00:02 WARNING src=pacing | Slow",
        ]
    );
    let parsed_tail = read_parsed_log_entries(&tail_path, 10, Some(LogSeverity::Warn));
    assert_eq!(parsed_tail.total, 1);
    assert_eq!(parsed_tail.entries[0].level, LogSeverity::Warn);
    assert_eq!(parsed_tail.entries[0].target, "pacing");

    let env_dir = TempDir::new().unwrap();
    let log_dir = env_dir.path().join("logs");
    let log_file = setup_logging(&LoggerInitOptions {
        log_dir: Some(&log_dir),
        job: Some("setup_job"),
        enable_stderr: false,
        singleton_threads: Some(&["main"]),
    })
    .unwrap();
    let _ = setup_logging(&LoggerInitOptions {
        log_dir: Some(&log_dir),
        job: Some("setup_job"),
        enable_stderr: false,
        singleton_threads: None,
    })
    .unwrap();
    let captured: Arc<Mutex<Vec<ParsedLogEntry>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_cb = Arc::clone(&captured);
    set_log_listener(Some(Arc::new(move |entry| {
        captured_cb.lock().unwrap().push(entry);
    })));
    log_debug("test.setup", Some("dbg"), &[], "debug-from-setup");
    log_info("test.setup", Some("inf"), &[], "info-from-setup");
    log_error("test.setup", Some("err"), &[], "error-from-setup");
    shutdown_logging();
    log_info("test.setup", Some("after"), &[], "after-shutdown");

    let live_entries = captured.lock().unwrap().clone();
    assert!(
        live_entries
            .iter()
            .any(|e| e.level == LogSeverity::Info && e.message == "info-from-setup")
    );
    assert!(
        live_entries
            .iter()
            .any(|e| e.level == LogSeverity::Error && e.message == "error-from-setup")
    );
    assert!(!live_entries.iter().any(|e| e.message == "after-shutdown"));

    let contents = fs::read_to_string(&log_file).unwrap();
    assert!(contents.contains("info-from-setup"), "contents={contents}");
}

#[test]
fn test_resolve_app_home() {
    let tmp = TempDir::new().unwrap();
    let explicit_dir = tmp.path().join("explicit");
    let env_dir = tmp.path().join("env_home");
    let cwd_marked = tmp.path().join("cwd_marked");
    let cwd_plain = tmp.path().join("cwd_plain");
    fs::create_dir_all(&cwd_marked).unwrap();
    fs::create_dir_all(&cwd_plain).unwrap();
    fs::write(cwd_marked.join("config.toml"), "").unwrap();

    let exe_anc_1 = tmp.path().join("a1");
    let exe_anc_2 = exe_anc_1.join("a2");
    let exe_anc_3 = exe_anc_2.join("a3");
    let exe_anc_4 = exe_anc_3.join("a4");
    fs::create_dir_all(&exe_anc_4).unwrap();
    let fake_exe = exe_anc_4.join("weibo2gphotos.exe");
    let lad_dir = tmp.path().join("localappdata");

    assert_eq!(resolve_app_home(Some(&explicit_dir)), explicit_dir);
    assert_eq!(
        resolve_app_home_with(
            Some(&explicit_dir),
            Some(env_dir.to_str().unwrap()),
            Some(&cwd_marked),
            Some(&fake_exe),
            Some(lad_dir.to_str().unwrap()),
        ),
        explicit_dir
    );
    assert_eq!(
        resolve_app_home_with(
            None,
            Some(env_dir.to_str().unwrap()),
            Some(&cwd_marked),
            Some(&fake_exe),
            Some(lad_dir.to_str().unwrap()),
        ),
        env_dir
    );
    assert_eq!(
        resolve_app_home_with(
            None,
            Some("   "),
            Some(&cwd_marked),
            Some(&fake_exe),
            Some(lad_dir.to_str().unwrap()),
        ),
        cwd_marked
    );

    fs::write(exe_anc_1.join("state.sqlite3"), "").unwrap();
    assert_eq!(
        resolve_app_home_with(
            None,
            None,
            Some(&cwd_plain),
            Some(&fake_exe),
            Some(lad_dir.to_str().unwrap()),
        ),
        lad_dir.join("Weibo2GPhotos")
    );
    fs::write(exe_anc_2.join("state.sqlite3"), "").unwrap();
    assert_eq!(
        resolve_app_home_with(
            None,
            None,
            Some(&cwd_plain),
            Some(&fake_exe),
            Some(lad_dir.to_str().unwrap()),
        ),
        exe_anc_2
    );
    assert_eq!(
        resolve_app_home_with(
            None,
            None,
            Some(&cwd_plain),
            None,
            Some(lad_dir.to_str().unwrap())
        ),
        lad_dir.join("Weibo2GPhotos")
    );
    assert_eq!(
        resolve_app_home_with(None, None, Some(&cwd_plain), None, None),
        cwd_plain
    );
}

#[test]
fn test_parse_retry_after_http_dates() {
    let now = "2026-05-01T12:00:00Z".parse::<Timestamp>().unwrap();
    // IMF-fixdate, RFC 850, ANSI C asctime (via httpdate), and non-GMT RFC 2822 offset fallback.
    assert_eq!(
        parse_retry_after_at(
            "Fri, 01 May 2026 12:00:35 GMT",
            MAX_RETRY_AFTER_SECONDS,
            now
        ),
        Some(35.0)
    );
    assert_eq!(
        parse_retry_after_at(
            "Friday, 01-May-26 12:00:35 GMT",
            MAX_RETRY_AFTER_SECONDS,
            now
        ),
        Some(35.0)
    );
    assert_eq!(
        parse_retry_after_at("Fri May  1 12:00:35 2026", MAX_RETRY_AFTER_SECONDS, now),
        Some(35.0)
    );
    assert_eq!(
        parse_retry_after_at(
            "Fri, 1 May 2026 20:00:35 +0800",
            MAX_RETRY_AFTER_SECONDS,
            now
        ),
        Some(35.0)
    );
    assert_eq!(
        parse_retry_after_at(
            "Fri, 01 May 2026 11:59:00 GMT",
            MAX_RETRY_AFTER_SECONDS,
            now
        ),
        Some(0.0)
    );
    assert_eq!(
        parse_retry_after_at(
            "Fri, 01 May 2026 12:10:00 GMT",
            MAX_RETRY_AFTER_SECONDS,
            now
        ),
        Some(MAX_RETRY_AFTER_SECONDS)
    );
}

#[test]
fn retry_after_duration_truncates_fractional_milliseconds() {
    let now = "2026-05-01T12:00:00Z".parse::<Timestamp>().unwrap()
        + SignedDuration::from_nanos(999_000_001);
    assert_eq!(
        parse_retry_after_at("Fri, 01 May 2026 12:00:01 GMT", 120.0, now),
        Some(0.0)
    );
    let now = now - SignedDuration::from_nanos(1);
    assert_eq!(
        parse_retry_after_at("Fri, 01 May 2026 12:00:01 GMT", 120.0, now),
        Some(0.001)
    );
    for raw in ["", "invalid", "-1", "NaN", "inf", "-inf"] {
        assert_eq!(parse_retry_after_at(raw, 120.0, now), None, "{raw}");
    }
    assert_eq!(parse_retry_after_at(" 1.25 ", 120.0, now), Some(1.25));
    assert_eq!(parse_retry_after_at("121", 120.0, now), Some(120.0));
}

#[test]
fn test_atomic_file_write_helpers() {
    #[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
    struct SamplePayload {
        name: String,
        count: u32,
    }

    let tmp = TempDir::new().unwrap();
    let nested_dir = tmp.path().join("deep").join("dir");
    let raw_path = nested_dir.join("data.bin");

    // Empty, filename-less, and directory targets are rejected immediately without retry loops.
    let empty_err = write_bytes_atomic(std::path::Path::new(""), b"x").unwrap_err();
    assert_eq!(empty_err.kind(), std::io::ErrorKind::InvalidInput);
    let dot_err = write_bytes_atomic(std::path::Path::new("."), b"x").unwrap_err();
    assert_eq!(dot_err.kind(), std::io::ErrorKind::InvalidInput);

    let start = Instant::now();
    let dir_err = write_bytes_atomic(tmp.path(), b"x").unwrap_err();
    assert_eq!(dir_err.kind(), std::io::ErrorKind::IsADirectory);
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "directory target should fail fast without persist retries: {:?}",
        start.elapsed()
    );

    // Creates missing parent directories, writes bytes, and leaves no stray temp files.
    write_bytes_atomic(&raw_path, b"first-bytes").unwrap();
    assert_eq!(fs::read(&raw_path).unwrap(), b"first-bytes");
    write_bytes_atomic(&raw_path, b"updated-bytes").unwrap();
    assert_eq!(fs::read(&raw_path).unwrap(), b"updated-bytes");

    let payload = SamplePayload {
        name: "album".to_owned(),
        count: 7,
    };

    // Pretty JSON ends with a single trailing Unix LF and parses back cleanly.
    let pretty_path = nested_dir.join("pretty.json");
    write_json_atomic(&pretty_path, &payload).unwrap();
    let pretty_text = fs::read_to_string(&pretty_path).unwrap();
    assert!(pretty_text.contains('\n'));
    assert!(pretty_text.ends_with('\n'));
    assert!(!pretty_text.ends_with("\r\n"));
    assert_eq!(
        serde_json::from_str::<SamplePayload>(&pretty_text).unwrap(),
        payload
    );

    // Compact JSON is single-line without trailing newline.
    let compact_path = nested_dir.join("compact.json");
    write_json_compact_atomic(&compact_path, &payload).unwrap();
    let compact_text = fs::read_to_string(&compact_path).unwrap();
    assert!(!compact_text.contains('\n'));
    assert_eq!(
        serde_json::from_str::<SamplePayload>(&compact_text).unwrap(),
        payload
    );

    // Slice (?Sized) works directly with JSON helpers.
    let slice_path = nested_dir.join("slice.json");
    let nums: &[u32] = &[1, 2, 3];
    write_json_compact_atomic(&slice_path, nums).unwrap();
    assert_eq!(fs::read_to_string(&slice_path).unwrap(), "[1,2,3]");

    // Verify zero lingering `.tmp` files inside nested_dir.
    let mut entries: Vec<String> = fs::read_dir(&nested_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        vec!["compact.json", "data.bin", "pretty.json", "slice.json"]
    );
}

#[test]
fn test_log_record_stderr_does_not_deadlock_with_held_stderr_lock() {
    let _guard = LoggingTestGuard::acquire();
    let tmp = TempDir::new().unwrap();
    let log_path = setup_logging(&LoggerInitOptions {
        log_dir: Some(tmp.path()),
        job: Some("deadlock-test"),
        enable_stderr: true,
        singleton_threads: None,
    })
    .unwrap();

    // Hold process stderr lock on the main thread while a background thread emits an INFO log
    // (mirroring the AB-BA deadlock when stderr is locked outside GLOBAL_LOGGER).
    let stderr_guard = std::io::stderr().lock();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let bg = std::thread::spawn(move || {
        log_info("test.bg", Some("bg_event"), &[], "from background");
        let _ = done_tx.send(());
    });

    // Wait until the background thread has written the log file and released GLOBAL_LOGGER
    // (before blocking on stderr_guard).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let content = fs::read_to_string(&log_path).unwrap_or_default();
        if content.contains("from background") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "background logger never wrote to log file while stderr lock was held"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // Main thread must be able to acquire GLOBAL_LOGGER and finish logging without deadlocking.
    log_info("test.fg", Some("fg_event"), &[], "from foreground");
    drop(stderr_guard);

    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("background thread should complete once stderr lock is released");
    bg.join().unwrap();

    let final_log = fs::read_to_string(&log_path).unwrap();
    assert!(final_log.contains("from background"));
    assert!(final_log.contains("from foreground"));
}
