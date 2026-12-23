//! Bounded Studio job history in `job_runs`.

use std::sync::Arc;

use rusqlite::{Connection, Row, params};

use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::{JobRunRecord, NewJobRun};

/// Newest job runs kept in `job_runs`; older rows are pruned on insert.
pub const JOB_RUNS_RETENTION: i64 = 500;

/// Full `job_runs` column list in row-mapping order (starts with `job_run_id`).
pub(crate) const JOB_RUN_COLUMNS: &str = "job_run_id, kind, outcome, ok, interrupted, dry_run, \
    started_at, finished_at, summary, error, scope, phase, processed, skipped, failed, matched, remaining";

fn job_run_from_row(row: &Row<'_>) -> rusqlite::Result<JobRunRecord> {
    Ok(JobRunRecord {
        job_run_id: row.get(0)?,
        kind: row.get(1)?,
        outcome: row.get(2)?,
        ok: row.get::<_, i64>(3)? != 0,
        interrupted: row.get::<_, i64>(4)? != 0,
        dry_run: row.get::<_, i64>(5)? != 0,
        started_at: row.get(6)?,
        finished_at: row.get(7)?,
        summary: row.get(8)?,
        error: row.get(9)?,
        scope: row.get(10)?,
        phase: row.get(11)?,
        processed: row.get(12)?,
        skipped: row.get(13)?,
        failed: row.get(14)?,
        matched: row.get(15)?,
        remaining: row.get(16)?,
    })
}

/// Read the newest `limit` rows, newest first.
pub(crate) fn recent_job_runs(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<JobRunRecord>, DbError> {
    let sql = format!("SELECT {JOB_RUN_COLUMNS} FROM job_runs ORDER BY job_run_id DESC LIMIT ?1");
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([limit], job_run_from_row)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Persistence for the bounded `job_runs` history.
#[derive(Debug, Clone)]
pub struct JobRunsStore {
    handle: Arc<DbHandle>,
}

impl JobRunsStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Append one finished job and prune the oldest rows beyond
    /// [`JOB_RUNS_RETENTION`] in the same write transaction.
    pub fn insert(&self, run: &NewJobRun) -> Result<i64, DbError> {
        self.handle.with_write(|conn| {
            conn.execute(
                "INSERT INTO job_runs (kind, outcome, ok, interrupted, dry_run, started_at, \
                 finished_at, summary, error, scope, phase, processed, skipped, failed, matched, \
                 remaining) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    run.kind,
                    run.outcome,
                    i64::from(run.ok),
                    i64::from(run.interrupted),
                    i64::from(run.dry_run),
                    run.started_at,
                    run.finished_at,
                    run.summary,
                    run.error,
                    run.scope,
                    run.phase,
                    run.processed,
                    run.skipped,
                    run.failed,
                    run.matched,
                    run.remaining,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.execute(
                "DELETE FROM job_runs WHERE job_run_id NOT IN \
                 (SELECT job_run_id FROM job_runs ORDER BY job_run_id DESC LIMIT ?1)",
                [JOB_RUNS_RETENTION],
            )?;
            Ok(id)
        })
    }

    /// Most recent rows, newest first.
    pub fn recent(&self, limit: usize) -> Result<Vec<JobRunRecord>, DbError> {
        self.handle.with_read(|conn| recent_job_runs(conn, limit))
    }
}
