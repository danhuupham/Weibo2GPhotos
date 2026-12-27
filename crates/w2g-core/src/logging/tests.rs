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
