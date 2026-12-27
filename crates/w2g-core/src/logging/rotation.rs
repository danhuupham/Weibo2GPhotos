use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use jiff::Timestamp;
use jiff::civil::Date;

use super::{FileLogger, LogFieldValue, LogLevel, format_structured_line};
use crate::datetime::{local_now, local_time_zone};

pub(super) const LOG_BACKUP_COUNT: usize = 14;

/// Return true when the active log has no records newer than `rolled_date`.
///
/// Unreadable mtime counts as not stale so a concurrent writer's records are never discarded.
fn log_is_stale_for_date(path: &Path, rolled_date: Date) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|mtime| Timestamp::try_from(mtime).ok())
        .is_some_and(|stamp| stamp.to_zoned_datetime(local_time_zone()).date() <= rolled_date)
}

impl FileLogger {
    /// Rotate if local date changed, or rotate explicitly against `rolled_date`.
    pub fn rotate_if_needed(&mut self, today: Date) -> io::Result<()> {
        if today <= self.active_date {
            return Ok(());
        }
        let rolled_date = self.active_date;
        let rotated = self.rotate_for_date(rolled_date)?;
        self.active_date = today;
        if !rotated {
            self.warn_rotation_failed(rolled_date);
        }
        Ok(())
    }

    /// Record a failed rotation in the fresh log file (date still advances so
    /// every later line does not retry the same failing compression).
    fn warn_rotation_failed(&mut self, rolled_date: Date) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let stamp = local_now().strftime("%Y-%m-%d %H:%M:%S").to_string();
        let line = format_structured_line(
            &stamp,
            LogLevel::Warning,
            "logging",
            Some("log_rotation_failed"),
            &[("rolled_date", LogFieldValue::from(rolled_date.to_string()))],
            "previous log rotation failed; plaintext log was not compressed or cleared",
            false,
        );
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }

    /// Compress the active log to `weibo2gphotos.log.<YYYY-MM-DD>.gz` and enforce retention.
    /// Returns whether rotation fully succeeded (compressed or handled by
    /// another process); `false` means compression/clearing failed and the
    /// plaintext file was left in place.
    pub fn rotate_for_date(&mut self, rolled_date: Date) -> io::Result<bool> {
        // Close our active handle before compressing/unlinking on Windows.
        self.file.take();

        let date_suffix = rolled_date.strftime("%Y-%m-%d");
        let file_name = self.log_path.file_name().map_or_else(
            || "weibo2gphotos.log".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let gz_name = format!("{file_name}.{date_suffix}.gz");
        let dest_path = self.log_path.with_file_name(&gz_name);
        let mut rotation_ok = true;

        if self.log_path.exists() {
            let should_clear = if dest_path.exists() {
                // Another process already rotated this log. Only discard the active file when it
                // still holds records from the rolled date; a newer mtime means records written
                // after the rotation must be preserved.
                log_is_stale_for_date(&self.log_path, rolled_date)
            } else {
                let compress_res = (|| -> io::Result<bool> {
                    let parent = dest_path
                        .parent()
                        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
                    let tmp = tempfile::Builder::new()
                        .prefix(&format!("{gz_name}."))
                        .suffix(".tmp")
                        .tempfile_in(&parent)?;
                    let mut src = File::open(&self.log_path)?;
                    let mut encoder = GzEncoder::new(tmp, Compression::new(6));
                    io::copy(&mut src, &mut encoder)?;
                    let tmp = encoder.finish()?;
                    drop(src);
                    match tmp.persist_noclobber(&dest_path) {
                        Ok(_) => Ok(true),
                        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                        Err(err) => Err(err.error),
                    }
                })();
                let compress_failed = compress_res.is_err();
                let won = compress_res.unwrap_or(false);
                if won {
                    self.prune_old_backups(&file_name);
                    true
                } else if dest_path.exists() && log_is_stale_for_date(&self.log_path, rolled_date) {
                    true
                } else {
                    // Only real IO failures count; a lost rename race against a
                    // newer dest is handled by preserving the active file.
                    rotation_ok = !compress_failed;
                    false
                }
            };
            if should_clear {
                match fs::remove_file(&self.log_path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                        let truncated = OpenOptions::new()
                            .read(true)
                            .write(true)
                            .open(&self.log_path)
                            .and_then(|handle| handle.set_len(0));
                        if truncated.is_err() {
                            rotation_ok = false;
                        }
                    }
                    Err(_) => rotation_ok = false,
                }
            }
        }

        self.file = Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)?,
        );
        Ok(rotation_ok)
    }

    fn prune_old_backups(&self, base_name: &str) {
        let Some(parent) = self.log_path.parent() else {
            return;
        };
        let prefix = format!("{base_name}.");
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        let mut backups: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
                    && p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"))
            })
            .collect();
        backups.sort();
        if backups.len() > self.backup_count {
            let remove_count = backups.len() - self.backup_count;
            for old in backups.into_iter().take(remove_count) {
                let _ = fs::remove_file(old);
            }
        }
    }
}
