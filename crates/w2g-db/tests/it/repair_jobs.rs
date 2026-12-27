//! Integration tests for `repair_jobs`.

use crate::support::raw_sqlite;
use rusqlite::Connection as SqliteConnection;
use tempfile::TempDir;
use w2g_db::{DbError, ReadOnlyDb, SyncDatabase};

#[test]
fn repair_jobs_enqueue_coalesce_claim_fence_and_complete() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("RepAlb", "aid_rep").unwrap();

    // Enqueue creates generation 1 pending; a second enqueue coalesces to generation 2.
    let first = db.repair_jobs.enqueue("RepAlb", "shard_full").unwrap();
    assert_eq!(first.generation, 1);
    assert_eq!(first.state, "pending");
    let second = db.repair_jobs.enqueue("RepAlb", "gap_year").unwrap();
    assert_eq!(second.generation, 2);
    assert_eq!(second.job_id, first.job_id);

    // Claim at the current generation succeeds; a second owner cannot claim.
    let claimed = db
        .repair_jobs
        .claim(first.job_id, 2, "worker-a")
        .unwrap()
        .unwrap();
    assert_eq!(claimed.state, "running");
    assert!(
        db.repair_jobs
            .claim(first.job_id, 2, "worker-b")
            .unwrap()
            .is_none()
    );
    assert!(
        db.repair_jobs
            .check_fence(first.job_id, "worker-a", 2)
            .unwrap()
    );
    assert!(
        !db.repair_jobs
            .check_fence(first.job_id, "worker-b", 2)
            .unwrap()
    );
    // An older claimed generation still fences in for the same owner (a newer
    // enqueue only schedules a follow-up pass; it does not steal the lease).
    assert!(
        db.repair_jobs
            .check_fence(first.job_id, "worker-a", 1)
            .unwrap()
    );

    // Enqueue during the run bumps generation but keeps state running.
    let bumped = db.repair_jobs.enqueue("RepAlb", "more").unwrap();
    assert_eq!(bumped.generation, 3);
    assert_eq!(bumped.state, "running");

    // Completing the claimed generation returns the job to pending for a follow-up.
    assert!(
        db.repair_jobs
            .complete(first.job_id, "worker-a", 2)
            .unwrap()
    );
    let after = db.repair_jobs.get_by_album_name("RepAlb").unwrap().unwrap();
    assert_eq!(after.state, "pending");
    assert_eq!(after.handled_generation, 2);

    // Clean completion marks done.
    let claimed2 = db
        .repair_jobs
        .claim(first.job_id, 3, "worker-a")
        .unwrap()
        .unwrap();
    assert_eq!(claimed2.generation, 3);
    assert!(
        db.repair_jobs
            .complete(first.job_id, "worker-a", 3)
            .unwrap()
    );
    let done = db.repair_jobs.get_by_album_name("RepAlb").unwrap().unwrap();
    assert_eq!(done.state, "done");
    assert_eq!(done.handled_generation, 3);

    // Physical counts: bump-before-add marks dirty in the same transaction.
    assert_eq!(
        db.repair_jobs.physical_state("aid_rep").unwrap(),
        (None, false)
    );
    assert_eq!(
        db.repair_jobs
            .bump_physical_count("aid_rep", 50, true)
            .unwrap(),
        50
    );
    assert_eq!(
        db.repair_jobs.physical_state("aid_rep").unwrap(),
        (Some(50), true)
    );
    assert_eq!(
        db.repair_jobs
            .bump_physical_count("aid_rep", -50, false)
            .unwrap(),
        0
    );
    db.repair_jobs
        .set_physical_count("aid_rep", 12, false)
        .unwrap();
    assert_eq!(
        db.repair_jobs.physical_state("aid_rep").unwrap(),
        (Some(12), false)
    );
}

#[test]
fn repair_jobs_lease_renewal_extends_on_every_fence_check() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("LeaseAlb", "aid_lease").unwrap();
    let job = db.repair_jobs.enqueue("LeaseAlb", "shard_full").unwrap();
    let claimed = db
        .repair_jobs
        .claim(job.job_id, job.generation, "worker-a")
        .unwrap()
        .unwrap();
    assert_eq!(claimed.state, "running");

    // Claim grants a REPAIR_LEASE_SECS (900s) lease.
    let conn = SqliteConnection::open(&db_path).unwrap();
    let read_expiry = |conn: &SqliteConnection| -> String {
        conn.query_row(
            "SELECT lease_expires_at FROM album_repair_jobs WHERE job_id = ?1",
            rusqlite::params![job.job_id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let floor: String = conn
        .query_row(
            "SELECT strftime('%Y-%m-%d %H:%M:%S', 'now', '+840 seconds')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        read_expiry(&conn) >= floor,
        "claim lease should be ~now+900s, floor={floor}"
    );

    // Expiry beyond the old 120s renew window: check_fence must still advance
    // it, so one long mutation chunk's retry burst cannot outlive the lease.
    conn.execute(
        "UPDATE album_repair_jobs SET lease_expires_at = \
     strftime('%Y-%m-%d %H:%M:%S', 'now', '+300 seconds') WHERE job_id = ?1",
        rusqlite::params![job.job_id],
    )
    .unwrap();
    let shortened = read_expiry(&conn);
    assert!(
        db.repair_jobs
            .check_fence(job.job_id, "worker-a", job.generation)
            .unwrap()
    );
    let renewed = read_expiry(&conn);
    assert!(
        renewed > shortened && renewed >= floor,
        "check_fence must renew beyond the old 120s window: shortened={shortened} renewed={renewed} floor={floor}"
    );

    // An expired lease fences out.
    conn.execute(
        "UPDATE album_repair_jobs SET lease_expires_at = \
     strftime('%Y-%m-%d %H:%M:%S', 'now', '-1 seconds') WHERE job_id = ?1",
        rusqlite::params![job.job_id],
    )
    .unwrap();
    assert!(
        !db.repair_jobs
            .check_fence(job.job_id, "worker-a", job.generation)
            .unwrap()
    );
}

#[test]
fn missing_repair_jobs_table_is_rejected_without_recreation() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missing_repair_jobs.sqlite3");
    SyncDatabase::open(&db_path).unwrap().close();
    raw_sqlite(&db_path)
        .execute("DROP TABLE album_repair_jobs", [])
        .unwrap();

    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_repair_jobs")
    ));
    assert!(matches!(
        ReadOnlyDb::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_repair_jobs")
    ));
}
