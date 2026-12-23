//! Sync-run audit rows and aggregate statistics reporting over SQLite.

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::params;
use w2g_core::constants::PHOTO_PENDING;
use w2g_core::models::{PhotoStatus, PostStatus, RunStatus};

use crate::core::{DbHandle, scalar};
use crate::error::DbError;
use crate::queries::rollups::group_photo_failures;
use crate::records::{DbStats, SyncRunRecord, TopFailure};
use crate::rows::{RUN_COLUMNS, StoredSyncRun, get_run, insert_run, run_from_row};
use crate::tx_mutations::allocate_run_id;
use crate::values::now_utc_sql;

/// Parameters for [`RunsStore::update_sync_run_progress`].
#[derive(Debug, Clone, Default)]
pub struct UpdateSyncRunProgressParams {
    pub run_id: i64,
    pub duration_sec: f64,
    pub batches_synced: i64,
    pub wall_pages: i64,
    pub photos_discovered: i64,
    pub photos_matched: i64,
    pub photos_uploaded: i64,
    pub photos_rejected: i64,
    pub photos_failed: i64,
    pub bytes_downloaded: i64,
}

/// Parameters for [`RunsStore::finish_sync_run`].
#[derive(Debug, Clone)]
pub struct FinishSyncRunParams {
    pub run_id: i64,
    pub status: RunStatus,
    pub duration_sec: Option<f64>,
    pub batches_synced: i64,
    pub photos_matched: i64,
    pub photos_uploaded: i64,
    pub photos_rejected: i64,
    pub photos_failed: i64,
    pub wall_pages: i64,
    pub photos_discovered: i64,
    pub bytes_downloaded: i64,
    pub error_message: Option<String>,
}

impl FinishSyncRunParams {
    #[must_use]
    pub const fn completed(run_id: i64) -> Self {
        Self {
            run_id,
            status: RunStatus::Completed,
            duration_sec: None,
            batches_synced: 0,
            photos_matched: 0,
            photos_uploaded: 0,
            photos_rejected: 0,
            photos_failed: 0,
            wall_pages: 0,
            photos_discovered: 0,
            bytes_downloaded: 0,
            error_message: None,
        }
    }
}

/// Persistence for `sync_runs` audit rows and summary statistics.
#[derive(Debug, Clone)]
pub struct RunsStore {
    handle: Arc<DbHandle>,
}

impl RunsStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Record the start of a sync run and mark any prior unfinished runs `interrupted`.
    pub fn start_sync_run(&self, mode: Option<&str>) -> Result<i64, DbError> {
        self.handle.with_write(|conn| {
            conn.execute(
                "UPDATE sync_runs SET status = 'interrupted' \
                 WHERE completed_at IS NULL AND status IS NULL",
                [],
            )?;
            let run_id = allocate_run_id(conn)?;
            let new_run = StoredSyncRun {
                started_at: now_utc_sql(),
                completed_at: None,
                duration_sec: None,
                mode: mode.map(ToOwned::to_owned),
                status: None,
                batches_synced: 0,
                wall_pages: 0,
                photos_discovered: 0,
                photos_matched: 0,
                photos_uploaded: 0,
                photos_rejected: 0,
                photos_failed: 0,
                bytes_downloaded: 0,
                error_message: None,
            };
            insert_run(conn, run_id, &new_run)?;
            Ok(run_id)
        })
    }

    /// Persist intermediate progress counters for an active (uncompleted) sync run.
    pub fn update_sync_run_progress(
        &self,
        params: &UpdateSyncRunProgressParams,
    ) -> Result<(), DbError> {
        if params.run_id <= 0 {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            let Some(mut run) = get_run(conn, params.run_id)? else {
                return Ok(());
            };
            if run.completed_at.is_some() || run.status.is_some() {
                return Ok(());
            }
            run.duration_sec = Some(params.duration_sec);
            run.batches_synced = params.batches_synced;
            run.wall_pages = params.wall_pages;
            run.photos_discovered = params.photos_discovered;
            run.photos_matched = params.photos_matched;
            run.photos_uploaded = params.photos_uploaded;
            run.photos_rejected = params.photos_rejected;
            run.photos_failed = params.photos_failed;
            run.bytes_downloaded = params.bytes_downloaded;
            insert_run(conn, params.run_id, &run)
        })
    }

    /// Record the completion of a synchronization run in the audit log.
    pub fn finish_sync_run(&self, params: &FinishSyncRunParams) -> Result<(), DbError> {
        if params.run_id <= 0 {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            let Some(mut run) = get_run(conn, params.run_id)? else {
                return Ok(());
            };
            run.completed_at = Some(now_utc_sql());
            run.status = Some(params.status);
            run.duration_sec = params.duration_sec;
            run.batches_synced = params.batches_synced;
            run.wall_pages = params.wall_pages;
            run.photos_discovered = params.photos_discovered;
            run.photos_matched = params.photos_matched;
            run.photos_uploaded = params.photos_uploaded;
            run.photos_rejected = params.photos_rejected;
            run.photos_failed = params.photos_failed;
            run.bytes_downloaded = params.bytes_downloaded;
            run.error_message.clone_from(&params.error_message);
            insert_run(conn, params.run_id, &run)
        })
    }

    /// Highest recorded sync-run id, or 0 when no run has been recorded.
    pub fn latest_run_id(&self) -> Result<i64, DbError> {
        self.handle
            .with_read(|conn| scalar(conn, "SELECT COALESCE(MAX(run_id), 0) FROM sync_runs"))
    }

    /// Return summary statistics of synchronized entities.
    pub fn get_stats(&self) -> Result<DbStats, DbError> {
        self.handle.with_read(|conn| {
            let mut photos_by_status = BTreeMap::new();
            let mut total_photos = 0_i64;
            {
                let mut stmt =
                    conn.prepare("SELECT status, COUNT(*) FROM photos GROUP BY status")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let status: String = row.get(0)?;
                    let count: i64 = row.get(1)?;
                    if count > 0 {
                        photos_by_status.insert(status, count);
                    }
                    total_photos += count;
                }
            }
            let mut posts_synced = 0_i64;
            let mut pending_posts = 0_i64;
            let mut discovery_failures = 0_i64;
            {
                let mut stmt =
                    conn.prepare("SELECT status, COUNT(*) FROM posts GROUP BY status")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let status: String = row.get(0)?;
                    let count: i64 = row.get(1)?;
                    posts_synced += count;
                    match status.parse::<PostStatus>() {
                        Ok(PostStatus::Pending) => pending_posts = count,
                        Ok(PostStatus::Failed) => discovery_failures = count,
                        _ => {}
                    }
                }
            }
            let pending_photos = *photos_by_status.get(PHOTO_PENDING).unwrap_or(&0);
            let uploaded_photos = *photos_by_status
                .get(PhotoStatus::Uploaded.as_str())
                .unwrap_or(&0);
            Ok(DbStats {
                posts_synced,
                photos_by_status,
                total_photos,
                pending_photos,
                pending_posts,
                discovery_failures,
                uploaded_photos,
                live_photos: scalar(
                    conn,
                    "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_live_url \
                     WHERE live_video_url IS NOT NULL",
                )?,
                live_embedded: scalar(
                    conn,
                    "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                     WHERE status = 'uploaded' AND live_embedded = 1",
                )?,
                captions_applied: scalar(
                    conn,
                    "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                     WHERE status = 'uploaded' AND caption_status = 'applied'",
                )?,
                favorites: scalar(
                    conn,
                    "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                     WHERE status = 'uploaded' AND is_favorite = 1",
                )?,
                bytes_uploaded: scalar(
                    conn,
                    "SELECT COALESCE(SUM(final_bytes), 0) FROM photos \
                     INDEXED BY idx_photos_uploaded_cover WHERE status = 'uploaded'",
                )?,
                hashes_count: scalar(
                    conn,
                    "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_phash \
                     WHERE phash IS NOT NULL",
                )?,
                albums_count: scalar(conn, "SELECT COUNT(*) FROM albums WHERE configured = 1")?,
                users_count: scalar(conn, "SELECT COUNT(*) FROM users")?,
                sync_runs_count: scalar(conn, "SELECT COUNT(*) FROM sync_runs")?,
            })
        })
    }

    /// Return the most recent `sync_runs` audit rows, newest first.
    pub fn get_recent_runs(&self, limit: usize) -> Result<Vec<SyncRunRecord>, DbError> {
        let capped = limit.max(1);
        self.handle.with_read(|conn| {
            let sql = format!("SELECT {RUN_COLUMNS} FROM sync_runs ORDER BY run_id DESC LIMIT ?1");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params![i64::try_from(capped).unwrap_or(i64::MAX)])?;
            let mut out = Vec::with_capacity(capped.min(16));
            while let Some(row) = rows.next()? {
                let run_id: i64 = row.get(0)?;
                out.push(run_from_row(row)?.to_record(run_id));
            }
            Ok(out)
        })
    }

    /// Return the most frequent retrying and terminal photo failures.
    pub fn get_top_failures(&self, limit: usize) -> Result<Vec<TopFailure>, DbError> {
        let capped = limit.max(1);
        self.handle.with_read(|conn| {
            let groups =
                group_photo_failures(conn, |ph| ph.last_error.clone(), |_, _, _, (): &mut ()| {})?;
            let mut list: Vec<TopFailure> = groups
                .into_iter()
                .map(|(last_error, (stats, ()))| TopFailure {
                    last_error,
                    count: stats.count,
                    retrying: stats.retrying,
                    dead: stats.dead,
                    worst_attempts: stats.worst_attempts,
                    last_seen: stats.last_seen,
                })
                .collect();
            list.sort_by(|a, b| {
                b.count
                    .cmp(&a.count)
                    .then_with(|| b.last_seen.cmp(&a.last_seen))
                    .then_with(|| a.last_error.cmp(&b.last_error))
            });
            list.truncate(capped);
            Ok(list)
        })
    }
}
