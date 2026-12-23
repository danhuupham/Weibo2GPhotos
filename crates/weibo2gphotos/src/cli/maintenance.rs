//! Database inspection, status report assembly, and maintenance command handlers.

use std::io::Write;
use std::path::Path;

use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind};
use serde::{Deserialize, Serialize};
use w2g_core::config::resolve_lock_path_with_root;
use w2g_core::config_profiles::parse_csv_values;
use w2g_core::constants::PHOTO_FAILED;
use w2g_core::logging::{DEFAULT_LOG_FILE, tail_log};
use w2g_core::models::RunStatus;
use w2g_core::paths::resolve_path_from_root;
use w2g_db::{
    DbError, DbStats, ReadOnlyDb, ResetAccountOutcome, ResetMode, SyncDatabase, SyncRunRecord,
    TopFailure,
};

use crate::cli::OutputFormat;
use crate::cli::foreground::{ForegroundService, probe_foreground_service};
use crate::desktop::ipc::{app_lock_path_for_db, fetch_app_state, probe_running_app};
use crate::error::AppError;
use crate::platform::lock::{ProcessLock, parse_holder_pid};

/// Recent runs carried in the `status` report (text mode prints only the latest).
const STATUS_RECENT_RUNS_LIMIT: usize = 10;
/// Failure groups listed by `status`; text mode prints one line per group.
const STATUS_TOP_FAILURES_LIMIT: usize = 10;
/// Log lines carried in the `status` report (text mode prints only the last when running).
const STATUS_LOG_TAIL_LINES: usize = 20;
/// Byte window scanned for the log tail.
const STATUS_LOG_TAIL_BYTES: usize = 65_536;

/// Full status payload rendered by `weibo2gphotos status [--json | --toon]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusReport {
    pub running: bool,
    pub pid: Option<u32>,
    pub lock_holder: Option<String>,
    pub lock_path: String,
    pub stop_requested: bool,
    pub db_path: String,
    pub stats: DbStats,
    pub recent_runs: Vec<SyncRunRecord>,
    pub top_failures: Vec<TopFailure>,
    pub log_tail: Vec<String>,
}

/// Assemble a combined live-lock, log-tail, and read-only DB status report.
pub fn collect_status_report(
    db: &ReadOnlyDb,
    lock_path: &Path,
    log_path: &Path,
) -> Result<StatusReport, DbError> {
    let lock = ProcessLock::new(lock_path);
    let running = lock.probe();
    let holder = if running {
        lock.read_holder()
    } else {
        String::new()
    };
    let pid = if running {
        parse_holder_pid(&holder)
    } else {
        None
    };
    let lock_holder = if holder.is_empty() {
        None
    } else {
        Some(holder)
    };
    let stop_requested = false;
    let stats = db.get_stats()?;
    let recent_runs = db.get_recent_runs(STATUS_RECENT_RUNS_LIMIT)?;
    let top_failures = db.get_top_failures(STATUS_TOP_FAILURES_LIMIT)?;
    let log_tail = tail_log(log_path, STATUS_LOG_TAIL_LINES, STATUS_LOG_TAIL_BYTES);

    Ok(StatusReport {
        running,
        pid,
        lock_holder,
        lock_path: lock.path().to_string_lossy().into_owned(),
        stop_requested,
        db_path: db.db_path.to_string_lossy().into_owned(),
        stats,
        recent_runs,
        top_failures,
        log_tail,
    })
}

/// Format [`DbStats`] as plain human-readable text for `weibo2gphotos stats`.
#[must_use]
pub fn format_stats_text(stats: &DbStats) -> String {
    let mut lines = vec![
        format!("Albums: {}", stats.albums_count),
        format!("Users: {}", stats.users_count),
        format!("Posts indexed: {}", stats.posts_synced),
        format!("Photos: {}", stats.total_photos),
        format!("Pending photos: {}", stats.pending_photos),
        format!("Pending posts: {}", stats.pending_posts),
        format!("Discovery failures: {}", stats.discovery_failures),
        format!("Uploaded photos: {}", stats.uploaded_photos),
        format!(
            "Live photos: {} (muxed: {})",
            stats.live_photos, stats.live_embedded
        ),
        format!("Google Photos captions: {}", stats.captions_applied),
        format!("Google Photos favorites: {}", stats.favorites),
        format!("Uploaded bytes: {}", stats.bytes_uploaded),
        format!("Photos with pHash: {}", stats.hashes_count),
        format!("Sync runs: {}", stats.sync_runs_count),
    ];
    for (status, count) in &stats.photos_by_status {
        lines.push(format!("  {status}: {count}"));
    }
    lines.join("\n")
}

/// Format [`StatusReport`] as a concise human-readable terminal summary.
#[must_use]
pub fn format_status_summary(report: &StatusReport) -> String {
    let mut state_label = if report.running {
        match report.pid {
            Some(pid) => format!("running (pid={pid})"),
            None => "running".to_owned(),
        }
    } else {
        "idle".to_owned()
    };
    if report.stop_requested {
        state_label.push_str(" [stop requested]");
    }

    let failed_count = report
        .stats
        .photos_by_status
        .get(PHOTO_FAILED)
        .copied()
        .unwrap_or(0);
    let mut lines = vec![
        format!("Sync status: {state_label}"),
        format!(
            "Library: {} uploaded, {} pending, {} failed, {} albums, {} users",
            report.stats.uploaded_photos,
            report.stats.pending_photos,
            failed_count,
            report.stats.albums_count,
            report.stats.users_count
        ),
    ];

    if let Some(latest) = report.recent_runs.first() {
        let latest_status = latest.status.map_or("in_progress", RunStatus::as_str);
        lines.push(format!(
            "Latest run: #{} {} (uploaded={}, batches={})",
            latest.run_id, latest_status, latest.photos_uploaded, latest.batches_synced
        ));
    }

    if !report.top_failures.is_empty() {
        let total_failing: i64 = report.top_failures.iter().map(|f| f.count).sum();
        lines.push(format!(
            "Top failures ({} group(s), {} in top groups):",
            report.top_failures.len(),
            total_failing
        ));
        for item in &report.top_failures {
            let msg = item.last_error.as_deref().unwrap_or("(no message)");
            lines.push(format!(
                "  {}x (retrying={}, dead={}): {}",
                item.count, item.retrying, item.dead, msg
            ));
        }
    }

    if report.running
        && let Some(last_log) = report.log_tail.last()
    {
        lines.push(format!("Log tail: {last_log}"));
    }

    lines.join("\n")
}

#[derive(Serialize)]
struct StatusCliJson<'a> {
    #[serde(flatten)]
    report: &'a StatusReport,
    desktop_app: Option<&'a AppStateDto>,
    foreground_service: Option<&'a ForegroundService>,
}

#[derive(Serialize)]
struct CheckDbJson<'a> {
    ok: bool,
    db_path: String,
    integrity_ok: bool,
    issues: &'a [String],
}

#[derive(Serialize)]
struct VacuumJson {
    ok: bool,
    db_path: String,
}

#[derive(Serialize)]
struct RebuildIndexesJson {
    ok: bool,
    db_path: String,
    photos_indexed: u64,
}

#[derive(Serialize)]
struct ResetAccountsJson<'a> {
    ok: bool,
    accounts: &'a [ResetAccountOutcome],
}

/// Write database summary statistics in plain text, JSON or TOON (strictly read-only).
pub fn cmd_stats(
    db_path: &Path,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    let stats = db.get_stats()?;
    if let Some(format) = format {
        format.write(out, &stats)?;
    } else {
        writeln!(out, "{}", format_stats_text(&stats))?;
    }
    Ok(0)
}

/// Write live sync lock status, Desktop App IPC state, DB counters, recent runs, and logs.
pub fn cmd_status(
    db_path: &Path,
    app_home: &Path,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    let lock_path = resolve_lock_path_with_root(db_path, app_home);
    let log_path = resolve_path_from_root(app_home, Path::new(DEFAULT_LOG_FILE));
    let mut report = collect_status_report(&db, &lock_path, &log_path)?;

    let app_lock_path = app_lock_path_for_db(db_path);
    let desktop_endpoint = probe_running_app(&app_lock_path);
    let foreground_service = if desktop_endpoint.is_none() {
        probe_foreground_service(&app_lock_path)
    } else {
        None
    };
    let desktop_app = desktop_endpoint.and_then(|ep| fetch_app_state(&ep).ok());
    if let Some(ref app) = desktop_app
        && app
            .active_job
            .as_ref()
            .is_some_and(|job| job.kind == JobKind::Sync && job.stop_requested)
    {
        report.stop_requested = true;
    }

    if let Some(format) = format {
        let payload = StatusCliJson {
            report: &report,
            desktop_app: desktop_app.as_ref(),
            foreground_service: foreground_service.as_ref(),
        };
        format.write(out, &payload)?;
    } else {
        writeln!(out, "{}", format_status_summary(&report))?;
        if let Some(ref app) = desktop_app {
            let fmt_job = |j: &ActiveJobDto| {
                if j.stop_requested {
                    format!("{:?} (stopping)", j.kind)
                } else {
                    format!("{:?} ({})", j.kind, j.progress.phase)
                }
            };
            let mut active_parts = Vec::with_capacity(2);
            if let Some(ref j) = app.active_job {
                active_parts.push(fmt_job(j));
            }
            if let Some(ref m) = app.maintenance_job
                && app.active_job.as_ref().is_none_or(|j| j.id != m.id)
            {
                active_parts.push(fmt_job(m));
            }
            let job_desc = if active_parts.is_empty() {
                "idle".to_owned()
            } else {
                active_parts.join(", ")
            };
            writeln!(out, "Desktop App: running ({job_desc})")?;
        } else if let Some(service) = foreground_service {
            writeln!(
                out,
                "{}: running (pid={})",
                service.mode.label(),
                service.pid
            )?;
        } else {
            writeln!(out, "Desktop App: not running")?;
        }
    }
    Ok(0)
}

/// Run `state.sqlite3` integrity and cross-table invariant checks (read-only).
pub fn cmd_check_db(
    db_path: &Path,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    let integrity_ok = db.check_integrity()?;
    let issues = db.check_consistency()?;
    let ok = integrity_ok && issues.is_empty();
    if let Some(format) = format {
        let payload = CheckDbJson {
            ok,
            db_path: db_path.display().to_string(),
            integrity_ok,
            issues: &issues,
        };
        format.write(out, &payload)?;
        return Ok(i32::from(!ok));
    }
    if ok {
        writeln!(
            out,
            "Database integrity and consistency checks passed ({}).",
            db_path.display()
        )?;
        return Ok(0);
    }
    if !integrity_ok {
        writeln!(
            err,
            "Database integrity check FAILED for {}.",
            db_path.display()
        )?;
    }
    for issue in &issues {
        writeln!(err, "Consistency issue: {issue}")?;
    }
    Ok(1)
}

/// Compact `state.sqlite3` and reclaim trailing free space on disk.
pub fn cmd_vacuum(
    db_path: &Path,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    if !db_path.is_file() {
        return Err(AppError::Db(DbError::NotFound(
            db_path.display().to_string(),
        )));
    }
    let db = SyncDatabase::open(db_path)?;
    db.vacuum()?;
    if let Some(format) = format {
        let payload = VacuumJson {
            ok: true,
            db_path: db_path.display().to_string(),
        };
        format.write(out, &payload)?;
    } else {
        writeln!(out, "Vacuumed and optimized {}.", db_path.display())?;
    }
    Ok(0)
}

/// Rebuild all Photos-tab secondary indexes in place from existing records.
pub fn cmd_rebuild_indexes(
    db_path: &Path,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    if !db_path.is_file() {
        return Err(AppError::Db(DbError::NotFound(
            db_path.display().to_string(),
        )));
    }
    let photos_indexed = SyncDatabase::rebuild_photos_indexes_at(db_path)?;
    if let Some(format) = format {
        let payload = RebuildIndexesJson {
            ok: true,
            db_path: db_path.display().to_string(),
            photos_indexed,
        };
        format.write(out, &payload)?;
    } else {
        writeln!(
            out,
            "Rebuilt Photos indexes for {} photo(s) in {}.",
            photos_indexed,
            db_path.display()
        )?;
    }
    Ok(0)
}

/// Reset discovery cursors or wipe local posts/photos for one or more UIDs.
pub fn cmd_reset_account(
    db_path: &Path,
    raw_uids: &[String],
    mode: ResetMode,
    dry_run: bool,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let uids = parse_csv_values(raw_uids);
    if uids.is_empty() {
        return Err(AppError::Sync(w2g_sync::SyncError::InvalidInput(
            "--uid requires at least one UID.".to_owned(),
        )));
    }
    if !db_path.is_file() {
        return Err(AppError::Db(DbError::NotFound(
            db_path.display().to_string(),
        )));
    }
    let outcomes = if dry_run {
        // Read-only previews must never open the DB read-write or run a write transaction.
        let ro = ReadOnlyDb::open(db_path)?;
        let mut previews = Vec::with_capacity(uids.len());
        for uid in &uids {
            previews.push(ro.preview_reset_account(uid, mode)?);
        }
        previews
    } else {
        let db = SyncDatabase::open_existing(db_path)?;
        // Validates every UID up front and commits all resets in one transaction.
        db.reset_accounts(&uids, mode, false)?
    };
    if let Some(format) = format {
        let payload = ResetAccountsJson {
            ok: true,
            accounts: &outcomes,
        };
        format.write(out, &payload)?;
    } else {
        for o in &outcomes {
            let action = if o.dry_run { "Would reset" } else { "Reset" };
            writeln!(
                out,
                "{action} account {} ({}) [mode={:?}]: {} post(s), {} photo(s)",
                o.uid, o.summary.screen_name, o.mode, o.summary.posts_count, o.summary.photos_count
            )?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use w2g_core::models::PhotoStatus;
    use w2g_db::photos::PhotoFailureParams;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_db::runs::FinishSyncRunParams;
    use w2g_db::{ReadOnlyDb, SyncDatabase};

    use super::{collect_status_report, format_stats_text, format_status_summary};

    #[test]
    fn status_report_collection_and_formatting_work_with_readonly_db() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let lock_path = dir.path().join("sync.lock");
        let log_path = dir.path().join("sync.log");
        fs::write(&log_path, "line 1\nline 2\n").unwrap();

        let db = SyncDatabase::open(&db_path).unwrap();
        db.discovery.set_user_screen_name("u1", "Alice").unwrap();
        db.albums.set_album_id("Alb", "aid1").unwrap();
        let mut p = PhotoRecord::new("p1", "post1", PhotoStatus::Uploaded);
        p.media_key = Some("mk1".to_owned());
        p.dedup_key = Some("dk1".to_owned());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post1".to_owned()],
                &[p],
                Some("Alb"),
                &[PostRecord::new("post1")],
            )
            .unwrap();
        db.photos
            .record_photo_failure(&PhotoFailureParams {
                uid: "u1",
                pid: "p2",
                post_id: "post1",
                error: "HTTP 503",
                pic_idx: 2,
                total_pics: 2,
                ext: "jpg",
                taken_at: None,
                taken_ts: None,
                live_video_url: None,
            })
            .unwrap();
        let run_id = db.runs.start_sync_run(Some("test")).unwrap();
        let mut finish = FinishSyncRunParams::completed(run_id);
        finish.batches_synced = 1;
        finish.photos_uploaded = 1;
        db.runs.finish_sync_run(&finish).unwrap();
        drop(db);

        let ro = ReadOnlyDb::open(&db_path).unwrap();
        let report = collect_status_report(&ro, &lock_path, &log_path).unwrap();
        assert!(!report.running);
        assert_eq!(report.stats.uploaded_photos, 1);
        assert_eq!(report.recent_runs.len(), 1);
        assert_eq!(report.top_failures.len(), 1);
        assert_eq!(report.log_tail.len(), 2);

        let stats_text = format_stats_text(&report.stats);
        assert!(stats_text.contains("Uploaded photos: 1"));
        assert!(stats_text.contains("Sync runs: 1"));

        let summary = format_status_summary(&report);
        assert!(summary.contains("Sync status: idle"));
        assert!(summary.contains("Latest run: #1 completed"));
        assert!(summary.contains("Top failures"));

        let json_str = serde_json::to_string_pretty(&report).unwrap();
        assert!(json_str.contains("\"uploaded_photos\": 1"));
    }
}
