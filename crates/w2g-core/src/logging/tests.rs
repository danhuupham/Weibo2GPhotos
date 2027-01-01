use std::fs;

use jiff::Timestamp;

use crate::datetime::local_time_zone;

use tempfile::tempdir;

use super::*;

#[test]
fn rotation_race_preserves_records_written_after_the_rolled_date() {
    let dir = tempdir().unwrap();
    let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, false).unwrap();
    logger.write_record(LogLevel::Info, "test", None, &[], "first record", false);
    let log_path = logger.log_path().to_path_buf();
    let file_name = log_path.file_name().unwrap().to_string_lossy().into_owned();
    let mtime_date = |path: &Path| {
        Timestamp::try_from(fs::metadata(path).unwrap().modified().unwrap())
            .unwrap()
            .to_zoned_datetime(local_time_zone())
            .date()
    };
    let rolled = mtime_date(&log_path).yesterday().unwrap();

    // A concurrent process already produced yesterday's backup.
    let gz = log_path.with_file_name(format!("{file_name}.{}.gz", rolled.strftime("%Y-%m-%d")));
    fs::write(&gz, b"backup").unwrap();

    // The active log was written after the rolled date, so rotation must keep it.
    logger.rotate_for_date(rolled).unwrap();
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("first record"), "{content}");

    logger.write_record(LogLevel::Info, "test", None, &[], "second record", false);
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(
        content.contains("first record") && content.contains("second record"),
        "{content}"
    );

    // A stale active log (mtime on the rolled date) is cleared as before.
    let current = mtime_date(&log_path);
    let gz_today =
        log_path.with_file_name(format!("{file_name}.{}.gz", current.strftime("%Y-%m-%d")));
    fs::write(&gz_today, b"backup").unwrap();
    logger.rotate_for_date(current).unwrap();
    assert_eq!(fs::read_to_string(&log_path).unwrap(), "");
}

#[cfg(windows)]
#[test]
fn rotation_failure_reports_false_and_preserves_plaintext() {
    let dir = tempdir().unwrap();
    let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, false).unwrap();
    logger.write_record(LogLevel::Info, "test", None, &[], "first record", false);
    let log_path = logger.log_path().to_path_buf();
    let rolled = Timestamp::try_from(fs::metadata(&log_path).unwrap().modified().unwrap())
        .unwrap()
        .to_zoned_datetime(local_time_zone())
        .date()
        .yesterday()
        .unwrap();

    // Deny creating new files in the log directory (non-inherited write
    // deny for Everyone) so the compression temp file cannot be created;
    // the existing plaintext stays readable and reopenable.
    let deny_write = std::process::Command::new("icacls")
        .arg(dir.path())
        .arg("/deny")
        .arg("*S-1-1-0:(W)")
        .status()
        .unwrap();
    assert!(deny_write.success());
    let rotated = logger.rotate_for_date(rolled).unwrap();
    let remove_deny = std::process::Command::new("icacls")
        .arg(dir.path())
        .arg("/remove:d")
        .arg("*S-1-1-0")
        .status()
        .unwrap();
    assert!(remove_deny.success());

    assert!(!rotated);
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("first record"), "{content}");
}

#[test]
fn parser_preserves_quoted_metadata_and_message_boundary() {
    let entry = parse_log_line(
        r#"2027-01-01 22:00:00 INFO job=search-and-trash src="quoted source" event=source_result album="Bảo | Lam \"tour\"" path="a\\b" empty="" count=42 | Applied 1 | next"#,
    );
    assert_eq!(entry.target, "quoted source");
    assert_eq!(entry.field("job"), Some("search-and-trash"));
    assert_eq!(entry.field("event"), Some("source_result"));
    assert_eq!(entry.field("album"), Some("Bảo | Lam \"tour\""));
    assert_eq!(entry.field("path"), Some("a\\b"));
    assert_eq!(entry.field("empty"), Some(""));
    assert_eq!(entry.field("count"), Some("42"));
    assert_eq!(entry.message, "Applied 1 | next");

    let structured = parse_log_line(
        r#"2027-01-01 22:00:00 DEBUG run=42 src=sync event=phase detail="one\ntwo\rthree""#,
    );
    assert_eq!(structured.field("run"), Some("42"));
    assert_eq!(structured.field("detail"), Some("one\ntwo\rthree"));
    assert!(structured.message.starts_with("run=42"));
    let legacy = parse_log_line("unstructured diagnostic");
    assert!(legacy.fields.is_empty());
    assert_eq!(legacy.message, "unstructured diagnostic");
}

#[test]
fn logger_redacts_url_fields_and_message_and_reports_real_file_writes() {
    let dir = tempdir().unwrap();
    let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, false).unwrap();
    let line = logger
        .write_record(
            LogLevel::Info,
            "test",
            Some("redaction"),
            &[("url", LogFieldValue::from("HTTPS://example.invalid/file?secret=fixture-token"))],
            "Upload https://photosdata-pa.googleapis.com/123456/789012/path?upload_id=fixture-token",
            false,
        )
        .unwrap();
    assert!(!line.contains("fixture-token"));
    assert_eq!(
        parse_log_line(&line).field("url"),
        Some("HTTPS://example.invalid/file")
    );
    assert!(line.contains("https://photosdata-pa.googleapis.com/<session>/path"));
    assert_eq!(
        fs::read_to_string(logger.log_path()).unwrap(),
        format!("{line}\n")
    );

    // Simulate a file write error without a full disk or OS-specific ACL.
    let path = logger.log_path().to_owned();
    logger.file = Some(fs::File::open(&path).unwrap());
    assert!(
        logger
            .write_record(LogLevel::Info, "test", None, &[], "not persisted", false)
            .is_none()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), format!("{line}\n"));
}

#[test]
fn full_url_queries_are_redacted_in_both_log_outputs() {
    let dir = tempdir().unwrap();
    let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, true).unwrap();
    for query in [
        "size=small;token=fixture-secret",
        "size=[small]&token=fixture-secret",
        "size=(small)&token=fixture-secret",
        "size=small'quote&token=fixture-secret",
        "size=small&token=fixture-secret",
    ] {
        let url = format!("https://example.invalid/file?{query}");
        let message = format!("Read ({url}) next");
        let (written, stderr) = logger.write_file_and_format_stderr(
            LogLevel::Info,
            "test",
            Some("query_redaction"),
            &[("url", LogFieldValue::from(url))],
            &message,
            false,
        );
        let written = written.unwrap();
        let stderr = stderr.unwrap();
        assert!(!written.contains("fixture-secret"), "{written}");
        assert!(!stderr.contains("fixture-secret"), "{stderr}");
        assert!(stderr.ends_with("Read (https://example.invalid/file) next"));
        let entry = parse_log_line(&written);
        assert_eq!(entry.field("url"), Some("https://example.invalid/file"));
        assert_eq!(entry.message, "Read (https://example.invalid/file) next");
    }
    let contents = fs::read_to_string(logger.log_path()).unwrap();
    assert!(!contents.contains("fixture-secret"));
    assert_eq!(
        redact_url_query(r#"Read "https://example.invalid/file?one=1;token=fixture-secret" next"#),
        r#"Read "https://example.invalid/file" next"#
    );
    assert_eq!(
        redact_url_query("session ?upload_id=fixture-secret[opaque];suffix&other=1"),
        "session ?upload_id=<redacted>&other=1"
    );
}
