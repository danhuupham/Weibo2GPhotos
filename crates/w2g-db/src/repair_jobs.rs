//! Durable album-repair job queue (claim/lease/fencing), repair journal, and tracked
//! physical per-collection item counts used by the shard-repair executor.
//!
//! One job row per album (`album_num` unique). `generation` is bumped on every
//! enqueue: a worker claims a snapshot generation and must re-check it (with its lease
//! owner) before every mutation chunk, so a stalled lease holder can never mutate
//! after another owner takes over. Physical counts live in `meta` keyed by collection
//! album id and bias toward overcounting (increment before an add RPC, decrement only
//! after a confirmed remove); a dirty flag in the same transaction marks counts that
//! must be reconciled by reading the collection before being trusted.

use std::sync::Arc;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::album_shards::{
    replace_album_shards_and_primary_tx, replace_album_shards_keep_primary_tx,
};
use crate::albums::album_num_for_name_tx;
use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::AlbumShardRecord;
use crate::rows::query_one;
use crate::tx_mutations::{get_meta_i64, set_meta_i64};
use crate::values::now_utc_sql;

/// Lease duration for a claimed repair job, in seconds (DB-clock based).
pub const REPAIR_LEASE_SECS: i64 = 900;

const JOB_COLUMNS: &str = "job_id, album_num, album_name, reason, generation, handled_generation, \
     state, lease_owner, lease_expires_at, journal, last_error, created_at, updated_at";

/// One durable album-repair job row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumRepairJob {
    pub job_id: i64,
    pub album_num: u32,
    pub album_name: String,
    pub reason: String,
    pub generation: i64,
    pub handled_generation: i64,
    pub state: String,
    pub lease_owner: String,
    pub lease_expires_at: String,
    /// JSON [`RepairJournal`]; preserved across failures for resume/cleanup.
    pub journal: String,
    pub last_error: String,
    pub created_at: String,
    pub updated_at: String,
}

/// A fully-built shard collection created by an aborted attempt, journaled with
/// its year range so the next pass can verify (reachable + tracked count) and
/// reuse it instead of deleting and re-adding every item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedShardShell {
    pub start_year: i32,
    pub end_year: i32,
    pub album_id: String,
    #[serde(default)]
    pub sort_synced: bool,
}

/// Resume state persisted while a repair runs: collections created by this attempt
/// (fully-built shard shells are verified and reused by the next pass; the rest
/// are deleted on abort before the DB swap) and primary removals still owed after it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairJournal {
    #[serde(default)]
    pub created_shells: Vec<String>,
    /// Fully-built shard shells with ranges (subset of `created_shells` ids);
    /// absent in journals written before range metadata existed.
    #[serde(default)]
    pub created_shard_shells: Vec<CreatedShardShell>,
    /// Dedup keys still to remove from the primary collection post-swap.
    #[serde(default)]
    pub pending_removals: Vec<String>,
    /// Exact primary ID that owned the pending removals when the swap was committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_primary_id: Option<String>,
    /// Superseded shard shells still to delete post-swap.
    #[serde(default)]
    pub superseded_shells: Vec<String>,
    /// True when superseded IDs were taken only from previously owned slots.
    #[serde(default)]
    pub superseded_shells_verified: bool,
    /// DB swap already committed; remaining work is cleanup only.
    #[serde(default)]
    pub swap_done: bool,
}

impl AlbumRepairJob {
    /// Parse the persisted [`RepairJournal`] (empty journal on any parse failure).
    #[must_use]
    pub fn parsed_journal(&self) -> RepairJournal {
        serde_json::from_str(&self.journal).unwrap_or_default()
    }

    /// Whether the job should be (re)run now: pending, a running lease expired, or a
    /// failed job whose backoff window (`retry_after_utc`) has passed.
    #[must_use]
    pub fn is_due(&self, now_utc: &str, retry_after_utc: &str) -> bool {
        self.state == "pending"
            || (self.state == "running"
                && (self.lease_expires_at.is_empty() || self.lease_expires_at.as_str() <= now_utc))
            || (self.state == "failed" && self.updated_at.as_str() <= retry_after_utc)
    }
}

/// Persistence for [`AlbumRepairJob`] rows and tracked physical collection counts.
#[derive(Debug, Clone)]
pub struct RepairJobsStore {
    handle: Arc<DbHandle>,
}

fn job_from_row(row: &rusqlite::Row<'_>) -> Result<AlbumRepairJob, rusqlite::Error> {
    Ok(AlbumRepairJob {
        job_id: row.get(0)?,
        album_num: row.get(1)?,
        album_name: row.get(2)?,
        reason: row.get(3)?,
        generation: row.get(4)?,
        handled_generation: row.get(5)?,
        state: row.get(6)?,
        lease_owner: row.get(7)?,
        lease_expires_at: row.get(8)?,
        journal: row.get(9)?,
        last_error: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn get_job_by_num_tx(conn: &Connection, album_num: u32) -> Result<Option<AlbumRepairJob>, DbError> {
    let sql = format!("SELECT {JOB_COLUMNS} FROM album_repair_jobs WHERE album_num = ?1");
    query_one(conn, &sql, params![i64::from(album_num)], |row| {
        Ok(job_from_row(row)?)
    })
}

fn get_job_by_id_tx(conn: &Connection, job_id: i64) -> Result<Option<AlbumRepairJob>, DbError> {
    let sql = format!("SELECT {JOB_COLUMNS} FROM album_repair_jobs WHERE job_id = ?1");
    query_one(conn, &sql, params![job_id], |row| Ok(job_from_row(row)?))
}

fn lease_expiry_sql(conn: &Connection) -> Result<String, DbError> {
    let modifier = format!("+{REPAIR_LEASE_SECS} seconds");
    Ok(conn.query_row(
        "SELECT strftime('%Y-%m-%d %H:%M:%S', 'now', ?1)",
        params![modifier],
        |row| row.get::<_, String>(0),
    )?)
}

fn physical_count_key(album_id: &str) -> String {
    format!("collection_physical_count:{album_id}")
}

fn physical_dirty_key(album_id: &str) -> String {
    format!("collection_physical_dirty:{album_id}")
}

impl RepairJobsStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Enqueue (or re-request) a repair for `album_name`. Coalesces onto the single
    /// per-album row: bumps `generation`; a running job stays running and the worker
    /// notices the advanced generation after finishing its current pass.
    pub fn enqueue(&self, album_name: &str, reason: &str) -> Result<AlbumRepairJob, DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let album_num = album_num_for_name_tx(conn, album_name)?.ok_or_else(|| {
                DbError::RecordNotFound(format!("album '{album_name}' not found"))
            })?;
            conn.execute(
                "INSERT INTO album_repair_jobs \
                 (album_num, album_name, reason, generation, handled_generation, state, \
                  lease_owner, lease_expires_at, journal, last_error, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, 1, 0, 'pending', '', '', '', '', ?4, ?4) \
                 ON CONFLICT(album_num) DO UPDATE SET \
                   generation = album_repair_jobs.generation + 1, \
                   album_name = excluded.album_name, \
                   reason = excluded.reason, \
                   state = CASE WHEN album_repair_jobs.state = 'running' \
                                THEN 'running' ELSE 'pending' END, \
                   updated_at = excluded.updated_at",
                params![i64::from(album_num), album_name, reason, now],
            )?;
            get_job_by_num_tx(conn, album_num)?
                .ok_or_else(|| DbError::Runtime("repair job vanished after enqueue".to_owned()))
        })
    }

    /// Return the repair job for `album_name`, if any.
    pub fn get_by_album_name(&self, album_name: &str) -> Result<Option<AlbumRepairJob>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(None);
            };
            get_job_by_num_tx(conn, album_num)
        })
    }

    /// List due jobs (pending, running with an expired lease, or failed past its
    /// backoff window), oldest first.
    pub fn list_due(&self, limit: usize) -> Result<Vec<AlbumRepairJob>, DbError> {
        let now = now_utc_sql();
        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT {JOB_COLUMNS} FROM album_repair_jobs \
                 WHERE state = 'pending' \
                    OR (state = 'running' AND (lease_expires_at = '' OR lease_expires_at <= ?1)) \
                    OR (state = 'failed' AND updated_at <= strftime('%Y-%m-%d %H:%M:%S', 'now', '-300 seconds')) \
                 ORDER BY updated_at, job_id LIMIT ?2"
            );
            let mut stmt = conn.prepare(&sql)?;
            let jobs = stmt
                .query_map(params![now, i64::try_from(limit).unwrap_or(0)], job_from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(jobs)
        })
    }

    /// Claim job `job_id` at `generation` for `owner` when it is currently due.
    /// Returns the claimed row, or `None` when another owner holds it / it moved on.
    pub fn claim(
        &self,
        job_id: i64,
        generation: i64,
        owner: &str,
    ) -> Result<Option<AlbumRepairJob>, DbError> {
        self.handle.with_write(|conn| {
            let Some(job) = get_job_by_id_tx(conn, job_id)? else {
                return Ok(None);
            };
            if job.generation != generation {
                return Ok(None);
            }
            let retry_after: String = conn.query_row(
                "SELECT strftime('%Y-%m-%d %H:%M:%S', 'now', '-300 seconds')",
                [],
                |row| row.get(0),
            )?;
            if !job.is_due(&now_utc_sql(), &retry_after) {
                return Ok(None);
            }
            let expires = lease_expiry_sql(conn)?;
            let now = now_utc_sql();
            // Atomic due-predicate in the UPDATE itself: two workers racing an
            // expired lease cannot both win, regardless of the pre-read above.
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET state = 'running', lease_owner = ?1, \
                 lease_expires_at = ?2, updated_at = ?3 \
                 WHERE job_id = ?4 AND generation = ?5 \
                   AND (state = 'pending' \
                        OR (state = 'running' AND (lease_expires_at = '' \
                             OR lease_expires_at <= strftime('%Y-%m-%d %H:%M:%S', 'now'))) \
                        OR (state = 'failed' \
                             AND updated_at <= strftime('%Y-%m-%d %H:%M:%S', 'now', '-300 seconds')))",
                params![owner, expires, now, job_id, generation],
            )?;
            if updated == 0 {
                return Ok(None);
            }
            get_job_by_id_tx(conn, job_id)
        })
    }

    /// Fencing check before every mutation chunk: the caller still owns the lease
    /// (a newer enqueue only raises `generation`, which the follow-up pass handles)
    /// and the lease has not expired (DB clock). Renews the lease on every check
    /// so one long mutation chunk's retry burst (which holds no fence check)
    /// cannot outlive the lease mid-flight and fence the pass out spuriously.
    pub fn check_fence(&self, job_id: i64, owner: &str, generation: i64) -> Result<bool, DbError> {
        self.handle.with_write(|conn| {
            // Single fenced UPDATE: the unexpired-lease predicate is evaluated
            // atomically with the renewal, so there is no check-then-act race.
            let new_expiry = lease_expiry_sql(conn)?;
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET lease_expires_at = ?1, updated_at = ?2 \
                 WHERE job_id = ?3 AND lease_owner = ?4 AND generation >= ?5 AND state = 'running' \
                   AND lease_expires_at > strftime('%Y-%m-%d %H:%M:%S', 'now')",
                params![new_expiry, now_utc_sql(), job_id, owner, generation],
            )?;
            Ok(updated > 0)
        })
    }

    /// Persist the repair journal under the fence. Returns `false` when fenced out.
    pub fn set_journal(
        &self,
        job_id: i64,
        owner: &str,
        generation: i64,
        journal: &RepairJournal,
    ) -> Result<bool, DbError> {
        let text = serde_json::to_string(journal)
            .map_err(|err| DbError::Runtime(format!("journal serialize failed: {err}")))?;
        self.handle.with_write(|conn| {
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET journal = ?1, updated_at = ?2 \
                 WHERE job_id = ?3 AND lease_owner = ?4 AND generation >= ?5 AND state = 'running' \
                   AND lease_expires_at > strftime('%Y-%m-%d %H:%M:%S', 'now')",
                params![text, now_utc_sql(), job_id, owner, generation],
            )?;
            Ok(updated > 0)
        })
    }

    /// Mark the claimed generation handled. When a newer generation arrived mid-run
    /// the job returns to `pending` for one follow-up pass (coalescing).
    pub fn complete(&self, job_id: i64, owner: &str, generation: i64) -> Result<bool, DbError> {
        self.handle.with_write(|conn| {
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET \
                   state = CASE WHEN generation > ?1 THEN 'pending' ELSE 'done' END, \
                   handled_generation = ?1, \
                   lease_owner = '', lease_expires_at = '', journal = '', updated_at = ?2 \
                 WHERE job_id = ?3 AND lease_owner = ?4 AND generation >= ?5 AND state = 'running' \
                   AND lease_expires_at > strftime('%Y-%m-%d %H:%M:%S', 'now')",
                params![generation, now_utc_sql(), job_id, owner, generation],
            )?;
            Ok(updated > 0)
        })
    }

    /// Record failure under the fence; the journal is preserved for resume/cleanup.
    /// A newer generation enqueued mid-run returns the job to `pending` (mirroring
    /// `complete`) instead of swallowing the follow-up pass into `failed`.
    pub fn fail(
        &self,
        job_id: i64,
        owner: &str,
        generation: i64,
        error: &str,
    ) -> Result<bool, DbError> {
        self.handle.with_write(|conn| {
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET \
                   state = CASE WHEN generation > ?3 THEN 'pending' ELSE 'failed' END, \
                   last_error = ?1, lease_owner = '', lease_expires_at = '', updated_at = ?2 \
                 WHERE job_id = ?4 AND lease_owner = ?5 AND generation >= ?3 AND state = 'running' \
                   AND lease_expires_at > strftime('%Y-%m-%d %H:%M:%S', 'now')",
                params![error, now_utc_sql(), generation, job_id, owner],
            )?;
            Ok(updated > 0)
        })
    }

    /// Atomically publish shard routing and the `swap_done` cleanup journal.
    /// `primary` replaces the album id and sort marker, or keeps both when `None`.
    /// A stale lease or album mismatch returns `false` without changing either record.
    pub fn commit_shard_swap(
        &self,
        job: &AlbumRepairJob,
        album_name: &str,
        shards: &[AlbumShardRecord],
        primary: Option<(&str, bool)>,
        journal: &RepairJournal,
    ) -> Result<bool, DbError> {
        if job.lease_owner.is_empty() {
            return Ok(false);
        }
        if !journal.swap_done {
            return Err(DbError::InvalidInput(
                "shard swap requires a post-swap journal".to_owned(),
            ));
        }
        let text = serde_json::to_string(journal)
            .map_err(|err| DbError::Runtime(format!("journal serialize failed: {err}")))?;
        self.handle.with_write(|conn| {
            if album_num_for_name_tx(conn, album_name)? != Some(job.album_num) {
                return Ok(false);
            }
            // Fence the journal first so an expired worker cannot publish new routing.
            let updated = conn.execute(
                "UPDATE album_repair_jobs SET journal = ?1, updated_at = ?2 \
                 WHERE job_id = ?3 AND album_num = ?4 AND lease_owner = ?5 \
                   AND generation >= ?6 AND state = 'running' \
                   AND lease_expires_at > strftime('%Y-%m-%d %H:%M:%S', 'now')",
                params![
                    text,
                    now_utc_sql(),
                    job.job_id,
                    i64::from(job.album_num),
                    job.lease_owner,
                    job.generation
                ],
            )?;
            if updated == 0 {
                return Ok(false);
            }
            // Same transaction: any routing error rolls the journal back with it.
            match primary {
                Some((primary_id, sort_synced)) => {
                    replace_album_shards_and_primary_tx(
                        conn,
                        album_name,
                        primary_id,
                        sort_synced,
                        shards,
                    )?;
                }
                None => {
                    replace_album_shards_keep_primary_tx(conn, album_name, shards)?;
                }
            }
            Ok(true)
        })
    }

    /// Tracked physical item count + dirty flag for one collection album id.
    /// `None` count means untracked (never reconciled or bumped yet).
    pub fn physical_state(&self, album_id: &str) -> Result<(Option<i64>, bool), DbError> {
        self.handle.with_read(|conn| {
            let count = get_meta_i64(conn, &physical_count_key(album_id))?;
            let dirty = get_meta_i64(conn, &physical_dirty_key(album_id))?.unwrap_or(0) != 0;
            Ok((count, dirty))
        })
    }

    /// Adjust a tracked physical count (clamped at 0). `mark_dirty` records intent
    /// before an add RPC so a crash can never under-count; clear it via
    /// [`Self::set_physical_count`] after reconciling by reading the collection.
    pub fn bump_physical_count(
        &self,
        album_id: &str,
        delta: i64,
        mark_dirty: bool,
    ) -> Result<i64, DbError> {
        self.handle.with_write(|conn| {
            let Some(current) = get_meta_i64(conn, &physical_count_key(album_id))? else {
                // Untracked: a decrement has no base to apply to (stay untracked);
                // an increment starts tracking from the delta, always dirty because
                // the pre-existing base is unknown until reconciliation reads it.
                if delta < 0 {
                    if mark_dirty {
                        set_meta_i64(conn, &physical_dirty_key(album_id), 1)?;
                    }
                    return Ok(0);
                }
                set_meta_i64(conn, &physical_count_key(album_id), delta)?;
                set_meta_i64(conn, &physical_dirty_key(album_id), 1)?;
                return Ok(delta);
            };
            let next = (current + delta).max(0);
            set_meta_i64(conn, &physical_count_key(album_id), next)?;
            if mark_dirty {
                set_meta_i64(conn, &physical_dirty_key(album_id), 1)?;
            }
            Ok(next)
        })
    }

    /// Set a tracked physical count outright (reconciliation after reading the
    /// collection), clearing or setting the dirty flag in the same transaction.
    pub fn set_physical_count(
        &self,
        album_id: &str,
        count: i64,
        dirty: bool,
    ) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            set_meta_i64(conn, &physical_count_key(album_id), count.max(0))?;
            set_meta_i64(conn, &physical_dirty_key(album_id), i64::from(dirty))
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::SyncDatabase;

    fn claimed_repair(primary: &str) -> (TempDir, SyncDatabase, AlbumRepairJob) {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("repair.sqlite3")).unwrap();
        db.albums.set_album_id("Album", primary).unwrap();
        db.albums
            .upsert_album_shard("Album", 2019, 2020, "old", true)
            .unwrap();
        let job = db.repair_jobs.enqueue("Album", "drift").unwrap();
        let claim = db
            .repair_jobs
            .claim(job.job_id, job.generation, "worker-a")
            .unwrap()
            .unwrap();
        (dir, db, claim)
    }

    fn expire(db: &SyncDatabase) {
        Connection::open(&db.db_path)
            .unwrap()
            .execute(
                "UPDATE album_repair_jobs SET lease_expires_at = CURRENT_TIMESTAMP",
                [],
            )
            .unwrap();
    }

    #[test]
    fn expired_lease_cannot_change_journal_or_finish_even_before_takeover() {
        let (_dir, db, claim) = claimed_repair("primary");
        expire(&db);
        let jobs = &db.repair_jobs;
        let id = claim.job_id;
        let generation = claim.generation;
        assert!(
            !jobs
                .set_journal(id, "worker-a", generation, &RepairJournal::default())
                .unwrap()
        );
        assert!(!jobs.complete(id, "worker-a", generation).unwrap());
        assert!(!jobs.fail(id, "worker-a", generation, "stale").unwrap());
        let due = jobs.list_due(1).unwrap();
        assert_eq!(due[0].state, "running");
        assert_eq!(due[0].journal, claim.journal);
    }

    fn replacement() -> AlbumShardRecord {
        AlbumShardRecord {
            start_year: 2019,
            end_year: 2021,
            album_id: "new".to_owned(),
            sort_synced: true,
        }
    }

    fn cleanup() -> RepairJournal {
        RepairJournal {
            created_shells: vec!["new".to_owned()],
            pending_removals: vec!["dedup".to_owned()],
            superseded_shells: vec!["old".to_owned()],
            swap_done: true,
            ..RepairJournal::default()
        }
    }

    #[test]
    fn shard_swap_rejects_future_generation_expiry_and_takeover_without_changes() {
        let (_dir, db, claim) = claimed_repair("primary");
        let jobs = &db.repair_jobs;
        let before = db.albums.get_album_shards("Album").unwrap();
        let try_stale = |job: &AlbumRepairJob| {
            let current = jobs.get_by_album_name("Album").unwrap().unwrap();
            assert!(
                !jobs
                    .commit_shard_swap(
                        job,
                        "Album",
                        &[replacement()],
                        Some(("wrong", true)),
                        &cleanup()
                    )
                    .unwrap()
            );
            assert_eq!(db.albums.get_album_shards("Album").unwrap(), before);
            assert_eq!(
                db.albums.get_album_id("Album").unwrap().as_deref(),
                Some("primary")
            );
            assert_eq!(jobs.get_by_album_name("Album").unwrap().unwrap(), current);
        };
        let mut future = claim.clone();
        future.generation += 1;
        try_stale(&future);
        expire(&db);
        try_stale(&claim);
        let next = jobs
            .claim(claim.job_id, claim.generation, "worker-b")
            .unwrap()
            .unwrap();
        let journal = RepairJournal {
            created_shells: vec!["worker-b-shell".to_owned()],
            ..RepairJournal::default()
        };
        assert!(
            jobs.set_journal(next.job_id, "worker-b", next.generation, &journal)
                .unwrap()
        );
        try_stale(&claim);
    }

    #[test]
    fn shard_swap_commits_routing_and_resumable_cleanup_for_each_primary_mode() {
        for (initial, replacement_primary, expected) in [
            ("primary", None, Some("primary")),
            ("", Some(("created", true)), Some("created")),
            ("", Some(("", false)), None),
        ] {
            let (dir, db, claim) = claimed_repair(initial);
            db.albums.mark_sorted("Album").unwrap();
            let mut journal = cleanup();
            if initial.is_empty() {
                journal.pending_removals.clear();
            }
            let newer = db.repair_jobs.enqueue("Album", "more").unwrap();
            assert!(
                db.repair_jobs
                    .commit_shard_swap(
                        &claim,
                        "Album",
                        &[replacement()],
                        replacement_primary,
                        &journal
                    )
                    .unwrap()
            );
            drop(db);

            // Simulate interruption before the first remote cleanup RPC.
            let db = SyncDatabase::open_existing(dir.path().join("repair.sqlite3")).unwrap();
            assert_eq!(
                db.albums.get_album_shards("Album").unwrap(),
                [replacement()]
            );
            assert_eq!(
                db.albums.get_album_id("Album").unwrap().as_deref(),
                expected
            );
            assert_eq!(db.albums.unsorted_albums().unwrap(), Vec::new());
            expire(&db);
            let resumed = db
                .repair_jobs
                .claim(newer.job_id, newer.generation, "worker-b")
                .unwrap()
                .unwrap();
            assert_eq!(resumed.parsed_journal(), journal);
        }
    }

    #[test]
    fn failed_shard_rewrite_rolls_back_routing_and_journal() {
        let (_dir, db, claim) = claimed_repair("primary");
        let before = db.albums.get_album_shards("Album").unwrap();
        assert!(matches!(
            db.repair_jobs.commit_shard_swap(
                &claim,
                "Album",
                &[replacement()],
                None,
                &RepairJournal::default()
            ),
            Err(DbError::InvalidInput(_))
        ));
        db.handle
            .with_write(|conn| {
                conn.execute_batch(
                    "CREATE TEMP TRIGGER abort_swap AFTER INSERT ON album_shards \
                 BEGIN SELECT RAISE(ABORT, 'interrupted swap'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let err = db
            .repair_jobs
            .commit_shard_swap(&claim, "Album", &[replacement()], None, &cleanup())
            .unwrap_err();
        assert!(err.to_string().contains("interrupted swap"), "{err}");
        assert_eq!(db.albums.get_album_shards("Album").unwrap(), before);
        assert_eq!(
            db.repair_jobs.get_by_album_name("Album").unwrap().unwrap(),
            claim
        );
    }
}
