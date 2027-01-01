//! Integration tests for `runs`.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::Connection as SqliteConnection;
use tempfile::TempDir;
use w2g_core::config_profiles::{AlbumEntry, AlbumOverrides};
use w2g_core::models::{PhotoStatus, RunStatus};
use w2g_db::core::ResetMode;
use w2g_db::queries::{PhotoFilterParams, PhotoSortOrder};
use w2g_db::runs::{FinishSyncRunParams, UpdateSyncRunProgressParams};
use w2g_db::{
    DbError, JOB_RUNS_RETENTION, PendingPhoto, PhotoRecord, PostRecord, ReadOnlyDb, ReadOnlyPool,
    SyncDatabase, db_version_token,
};

use crate::support::{raw_sqlite, sample_job_run, seed_uploaded_album_photo};

#[test]
fn test_job_runs_history_is_bounded() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    // Seed just below the limit in one commit, then exercise real inserts at and above it.
    let seeded = JOB_RUNS_RETENTION - 1;
    let inserted = raw_sqlite(&db.db_path)
        .execute(
            "WITH RECURSIVE runs(n) AS (VALUES (0) UNION ALL SELECT n + 1 FROM runs WHERE n + 1 < ?1)
             INSERT INTO job_runs (kind, outcome, ok, started_at, finished_at, summary)
             SELECT 'search_and_trash', 'completed', 1, '2026-12-23 10:00:00', '2026-12-23 10:01:00',
                    'run ' || n FROM runs ORDER BY n",
            [seeded],
        )
        .unwrap();
    assert_eq!(i64::try_from(inserted).unwrap(), seeded);
    for oldest in 0..=2 {
        let newest = format!("run {}", seeded + oldest);
        db.job_runs.insert(&sample_job_run(&newest)).unwrap();
        let rows = db.job_runs.recent(usize::MAX).unwrap();
        assert_eq!(i64::try_from(rows.len()).unwrap(), JOB_RUNS_RETENTION);
        assert_eq!(rows[0].summary, newest);
        assert_eq!(rows.last().unwrap().summary, format!("run {oldest}"));
    }
}

#[test]
fn test_runs_consistency_reset_vacuum_and_structural_parity() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_uploaded_album_photo(&db).unwrap();

    let ver_initial = db_version_token(&db_path);
    let run1 = db.runs.start_sync_run(Some("sync")).unwrap();
    let run2 = db.runs.start_sync_run(Some("sync")).unwrap();
    let mut fin = FinishSyncRunParams::completed(run2);
    fin.photos_uploaded = 3;
    db.runs.finish_sync_run(&fin).unwrap();
    let ver_after_commit = db_version_token(&db_path);
    assert_ne!(ver_initial, ver_after_commit);

    let recent = db.runs.get_recent_runs(5).unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].run_id, run2);
    assert_eq!(recent[0].status, Some(RunStatus::Completed));
    assert_eq!(recent[1].run_id, run1);
    assert_eq!(recent[1].status, Some(RunStatus::Interrupted));

    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
    let dry = db.reset_account("u1", ResetMode::Wipe, true).unwrap();
    assert!(dry.dry_run);
    let wiped = db.reset_account("u1", ResetMode::Wipe, false).unwrap();
    assert_eq!(wiped.wiped.unwrap().posts_deleted, 2);
    assert_eq!(
        db.albums.get_album_id("A").unwrap().as_deref(),
        Some("aid_2")
    );

    let stats_unconfigured = db.get_stats().unwrap();
    assert_eq!(stats_unconfigured.albums_count, 0);
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry {
                name: "A".to_owned(),
                han: None,
                uids: vec!["u1".to_owned()],
                overrides: AlbumOverrides::default(),
            },
        )
        .unwrap();
    let stats = db.get_stats().unwrap();
    assert_eq!(stats.albums_count, 1);
    db.vacuum().unwrap();
    db.close();

    let ro_db = ReadOnlyDb::open(&db_path).unwrap();
    assert!(ro_db.check_integrity().unwrap());
    assert_eq!(ro_db.check_consistency().unwrap(), Vec::<String>::new());
    assert_eq!(ro_db.get_stats().unwrap().albums_count, 1);
    assert_eq!(ro_db.count_photos_needing_caption().unwrap(), 0);
    assert_eq!(
        HashSet::<String>::from_iter(ro_db.list_albums_with_uploaded_photos().unwrap()),
        HashSet::new()
    );
    drop(ro_db);

    // An orphan shard row (missing album) breaks structural parity and is caught by check_integrity.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "INSERT INTO album_shards (album_num, start_year, end_year, album_id, sort_synced, \
         created_at, updated_at) VALUES (99999, 2000, 2001, 'ga-ghost', 0, '', '')",
        [],
    )
    .unwrap();
    drop(raw);

    let db_desync = SyncDatabase::open(&db_path).unwrap();
    assert!(!db_desync.check_integrity().unwrap());
    let ro_desync = ReadOnlyDb::open(&db_path).unwrap();
    assert!(!ro_desync.check_integrity().unwrap());
}

#[test]
fn test_consistency_reports_two_post_anomalies() {
    let dir = TempDir::new().unwrap();
    let anom_path = dir.path().join("anom.sqlite3");
    let db = SyncDatabase::open(&anom_path).unwrap();

    // 1) Post with a pending photo that we subsequently corrupt to `Done`, plus
    // 2) Post with no pending photo that we subsequently corrupt to `Pending`.
    db.discovery
        .add_pending(
            "u1",
            &["orphan_pending", "done_with_pending"],
            &[PendingPhoto::new(
                "pend_pid",
                "done_with_pending",
                None,
                1,
                1,
            )],
            &[],
        )
        .unwrap();
    db.close();

    // Force `orphan_pending` Skipped -> Pending and `done_with_pending` Pending -> Done.
    let raw = raw_sqlite(&anom_path);
    raw.execute(
        "UPDATE posts SET status = 'pending' WHERE uid = 'u1' AND post_id = 'orphan_pending'",
        [],
    )
    .unwrap();
    raw.execute(
        "UPDATE posts SET status = 'done' WHERE uid = 'u1' AND post_id = 'done_with_pending'",
        [],
    )
    .unwrap();
    drop(raw);

    let db = SyncDatabase::open(&anom_path).unwrap();
    assert_eq!(
        db.check_consistency().unwrap(),
        vec![
            "1 pending post(s) have no pending photo",
            "1 done post(s) still own pending photos",
        ]
    );
}

#[test]
fn test_update_sync_run_progress_active_and_completed_noop() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("progress.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
    db.runs
        .update_sync_run_progress(&UpdateSyncRunProgressParams {
            run_id,
            duration_sec: 12.5,
            batches_synced: 2,
            wall_pages: 4,
            photos_discovered: 100,
            photos_matched: 45,
            photos_uploaded: 40,
            photos_rejected: 55,
            photos_failed: 2,
            bytes_downloaded: 9_876_543,
        })
        .unwrap();

    let recent = db.runs.get_recent_runs(5).unwrap();
    assert_eq!(recent.len(), 1);
    let r = &recent[0];
    assert_eq!(
        (
            r.run_id,
            r.completed_at.as_deref(),
            r.status,
            r.duration_sec,
            r.batches_synced,
            r.wall_pages,
            r.photos_discovered,
            r.photos_matched,
            r.photos_uploaded,
            r.photos_rejected,
            r.photos_failed,
        ),
        (run_id, None, None, Some(12.5), 2, 4, 100, 45, 40, 55, 2)
    );

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let overview = ro.query_overview_summary().unwrap();
    assert_eq!(overview.recent_runs.len(), 1);
    assert_eq!(overview.recent_runs[0].photos_uploaded, 40);
    assert_eq!(overview.recent_runs[0].bytes_downloaded, 9_876_543);
    assert_eq!(overview.recent_runs[0].duration_sec, Some(12.5));
    drop(ro);

    let mut fin = FinishSyncRunParams::completed(run_id);
    fin.duration_sec = Some(25.0);
    fin.batches_synced = 3;
    fin.photos_uploaded = 50;
    fin.bytes_downloaded = 12_345_678;
    db.runs.finish_sync_run(&fin).unwrap();

    db.runs
        .update_sync_run_progress(&UpdateSyncRunProgressParams {
            run_id,
            duration_sec: 999.0,
            batches_synced: 99,
            wall_pages: 99,
            photos_discovered: 999,
            photos_matched: 999,
            photos_uploaded: 999,
            photos_rejected: 999,
            photos_failed: 999,
            bytes_downloaded: 999,
        })
        .unwrap();

    let finished = db.runs.get_recent_runs(5).unwrap();
    assert_eq!(finished[0].status, Some(RunStatus::Completed));
    assert!(finished[0].completed_at.is_some());
    assert_eq!(finished[0].duration_sec, Some(25.0));
    assert_eq!(finished[0].batches_synced, 3);
    assert_eq!(finished[0].photos_uploaded, 50);

    let interrupted_id = db.runs.start_sync_run(Some("sync")).unwrap();
    let _active_id = db.runs.start_sync_run(Some("sync")).unwrap();
    db.runs
        .update_sync_run_progress(&UpdateSyncRunProgressParams {
            run_id: interrupted_id,
            duration_sec: 777.0,
            batches_synced: 7,
            wall_pages: 7,
            photos_discovered: 77,
            photos_matched: 77,
            photos_uploaded: 77,
            photos_rejected: 77,
            photos_failed: 77,
            bytes_downloaded: 777,
        })
        .unwrap();
    let after_interrupted = db.runs.get_recent_runs(5).unwrap();
    let interrupted = after_interrupted
        .iter()
        .find(|r| r.run_id == interrupted_id)
        .unwrap();
    assert_eq!(interrupted.status, Some(RunStatus::Interrupted));
    assert_eq!(interrupted.completed_at, None);
    assert_eq!(interrupted.duration_sec, None);
    assert_eq!(interrupted.batches_synced, 0);
    assert_eq!(interrupted.photos_uploaded, 0);
}

#[test]
fn child_process_readonly_probe() {
    let Ok(target) = std::env::var("W2G_TEST_CONCURRENT_SQLITE_PATH") else {
        return;
    };
    let path = Path::new(&target);
    let ro = ReadOnlyDb::open_for(path, "child-cli").unwrap();
    assert!(ro.check_integrity().unwrap());
    let stats = ro.get_stats().unwrap();
    assert!(stats.uploaded_photos >= 1);

    let pool = ReadOnlyPool::new(path);
    let page = pool
        .query_photos(&PhotoFilterParams {
            status: Some("uploaded"),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert!(page.total >= 1);
}

#[test]
fn child_process_hot_wal_writer() {
    let Ok(target) = std::env::var("W2G_TEST_HOT_WAL_PATH") else {
        return;
    };
    let path = Path::new(&target);
    let db = SyncDatabase::open(path).unwrap();
    db.albums
        .set_album_id("CommittedAlb", "ga-committed")
        .unwrap();
    db.close();

    // Start a write transaction, insert, then die without committing: the WAL
    // is left hot for the parent process to recover from.
    let conn = SqliteConnection::open(path).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    conn.execute(
        "INSERT INTO albums (album_num, name) VALUES (424242, 'UncommittedAlb')",
        [],
    )
    .unwrap();
    std::process::abort();
}

#[test]
fn hot_wal_reopen_recovers_committed_data() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("hot_wal.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("SeedAlb", "ga-seed").unwrap();
    db.close();

    let exe = std::env::current_exe().unwrap();
    let child_out = Command::new(exe)
        .arg("--exact")
        .arg("runs::child_process_hot_wal_writer")
        .arg("--nocapture")
        .env("W2G_TEST_HOT_WAL_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        !child_out.status.success(),
        "child writer was expected to abort mid-transaction"
    );

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.get_album_id("CommittedAlb").unwrap().as_deref(),
        Some("ga-committed")
    );
    assert_eq!(ro.get_album_id("UncommittedAlb").unwrap(), None);
    assert_eq!(
        ro.get_album_id("SeedAlb").unwrap().as_deref(),
        Some("ga-seed")
    );
    assert!(ro.check_integrity().unwrap());
}

// An idle WAL reader still holds a SHARED lock on the main database file.
// SQLite's EXCLUSIVE locking mode in a separate process detects a lost lock.
#[cfg(target_os = "linux")]
#[test]
fn child_process_exclusive_sqlite_probe() {
    use std::io::Write as _;

    let Some(path) = std::env::var_os("W2G_TEST_EXCLUSIVE_SQLITE_PATH") else {
        return;
    };
    let conn = SqliteConnection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .unwrap();
    conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    conn.pragma_update(None, "locking_mode", "EXCLUSIVE")
        .unwrap();
    let result = match conn.execute_batch("BEGIN EXCLUSIVE") {
        Ok(()) => {
            conn.execute_batch("ROLLBACK").unwrap();
            "W2G_EXCLUSIVE_LOCK_ACQUIRED"
        }
        Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
            "W2G_EXCLUSIVE_LOCK_BLOCKED"
        }
        Err(err) => panic!("unexpected SQLite lock probe error: {err}"),
    };
    writeln!(std::io::stdout().lock(), "{result}").unwrap();
}

#[cfg(target_os = "linux")]
fn exclusive_sqlite_probe(path: &Path) -> std::io::Result<bool> {
    let child = Command::new(std::env::current_exe()?)
        .arg("--exact")
        .arg("runs::child_process_exclusive_sqlite_probe")
        .arg("--nocapture")
        .env("W2G_TEST_EXCLUSIVE_SQLITE_PATH", path)
        .output()?;
    if !child.status.success() {
        return Err(std::io::Error::other(format!(
            "exclusive lock probe failed: {}",
            String::from_utf8_lossy(&child.stderr)
        )));
    }
    let result = String::from_utf8_lossy(&child.stdout);
    let acquired = result.contains("W2G_EXCLUSIVE_LOCK_ACQUIRED");
    if acquired == result.contains("W2G_EXCLUSIVE_LOCK_BLOCKED") {
        return Err(std::io::Error::other(format!(
            "child must report one real lock result: {result}"
        )));
    }
    Ok(acquired)
}

#[cfg(target_os = "linux")]
#[test]
fn reopening_sqlite_preserves_other_connections_posix_lock() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("lock.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    db.albums.set_album_id("Synthetic", "fixture").unwrap();
    db.close();

    let reader = ReadOnlyPool::new(&path);
    let initial = reader.query_albums().unwrap();
    assert!(initial.iter().any(|album| album.album_name == "Synthetic"));
    assert!(
        !exclusive_sqlite_probe(&path).unwrap(),
        "reader must hold the main-file lock"
    );

    SyncDatabase::open_existing(&path).unwrap().close();
    assert!(
        !exclusive_sqlite_probe(&path).unwrap(),
        "open_existing released a live reader's POSIX lock"
    );
    SyncDatabase::open(&path).unwrap().close();
    assert!(
        !exclusive_sqlite_probe(&path).unwrap(),
        "open released a live reader's POSIX lock"
    );
    assert_eq!(reader.query_albums().unwrap(), initial);
    drop(reader);
    assert!(
        exclusive_sqlite_probe(&path).unwrap(),
        "probe can acquire the lock after the reader closes"
    );
}

#[test]
fn test_windows_multi_handle_and_multi_process_concurrent_read_write() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("concurrent.sqlite3");
    let writer = Arc::new(SyncDatabase::open(&db_path).unwrap());
    writer.albums.set_album_id("LiveAlb", "ga-live").unwrap();

    let mut init_rec = PhotoRecord::new("pid_0", "post_0", PhotoStatus::Uploaded);
    init_rec.taken_ts = Some(1_700_000_000.0);
    init_rec.media_key = Some("mk_0".to_owned());
    init_rec.filename = Some("pid_0.jpg".to_owned());
    writer
        .photos
        .record_batch_sync("u1", 1, &["post_0"], &[init_rec], Some("LiveAlb"), &[])
        .unwrap();

    // 1. Spawn a separate child OS process reading via ReadOnlyDb + ReadOnlyPool while `writer` stays open!
    let exe = std::env::current_exe().unwrap();
    let child_out = Command::new(exe)
        .arg("--exact")
        .arg("runs::child_process_readonly_probe")
        .arg("--nocapture")
        .env("W2G_TEST_CONCURRENT_SQLITE_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        child_out.status.success(),
        "child process read failed: {}",
        String::from_utf8_lossy(&child_out.stderr)
    );

    // 2. Concurrent multi-thread writers + ReadOnlyPool + ReadOnlyDb + db_version_token + vacuum.
    let barrier = Arc::new(Barrier::new(3));
    let w_path = db_path.clone();
    let w_handle = Arc::clone(&writer);
    let b1 = Arc::clone(&barrier);
    let writer_thread = thread::spawn(move || {
        b1.wait();
        for i in 1..=20 {
            let pid = format!("pid_{i}");
            let post_id = format!("post_{i}");
            let mut rec = PhotoRecord::new(&pid, &post_id, PhotoStatus::Uploaded);
            rec.taken_ts = Some(1_700_000_000.0 + f64::from(i));
            rec.media_key = Some(format!("mk_{i}"));
            rec.filename = Some(format!("{pid}.jpg"));
            w_handle
                .photos
                .record_batch_sync(
                    "u1",
                    i64::from(i + 1),
                    &[&post_id],
                    &[rec],
                    Some("LiveAlb"),
                    &[],
                )
                .unwrap();
        }
        let peer_writer = SyncDatabase::open(&w_path).unwrap();
        peer_writer.albums.mark_sorted("LiveAlb").unwrap();
    });

    let r_path = db_path.clone();
    let b2 = Arc::clone(&barrier);
    let reader_thread = thread::spawn(move || {
        let pool = ReadOnlyPool::new(&r_path);
        let ro = ReadOnlyDb::open(&r_path).unwrap();
        b2.wait();
        let mut prev_uploaded = 0_i64;
        for _ in 0..25 {
            let _tok = db_version_token(&r_path);
            let stats = ro.get_stats().unwrap();
            assert!(stats.uploaded_photos >= prev_uploaded);
            prev_uploaded = stats.uploaded_photos;
            let page = pool
                .query_photos(&PhotoFilterParams {
                    album: Some("LiveAlb"),
                    status: Some("uploaded"),
                    order: PhotoSortOrder::Newest,
                    page: 1,
                    per_page: 5,
                    ..Default::default()
                })
                .unwrap();
            assert!(page.total >= 1);
        }
    });

    barrier.wait();
    writer_thread.join().unwrap();
    reader_thread.join().unwrap();

    writer.vacuum().unwrap();
    let final_ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(final_ro.get_stats().unwrap().uploaded_photos, 21);
    assert_eq!(
        final_ro.unsorted_albums().unwrap(),
        Vec::<(String, String)>::new()
    );
}

#[test]
fn test_vacuum_backoff_succeeds_under_active_reader_and_idx_post_uid_posted() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("backoff_posted.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    // Verify `IDX_POST_UID_POSTED` + `get_latest_posted_ts` (O(1) probe per UID).
    let mut p_old = PostRecord::new("p_old");
    p_old.posted_ts = Some(1_700_000_100.0);
    let mut p_new = PostRecord::new("p_new");
    p_new.posted_ts = Some(1_700_000_900.0);
    db.discovery
        .add_pending("u1", &["p_old", "p_new"], &[], &[p_old, p_new])
        .unwrap();
    let latest = db
        .discovery
        .get_latest_posted_ts(&["u1", "u_missing"])
        .unwrap();
    assert_eq!(latest.get("u1").copied(), Some(1_700_000_900.0));
    assert_eq!(latest.get("u_missing"), None);

    // Open-ended prefix ranges must NOT truncate keys starting with `\u{10FFFF}a`.
    let high_key = "\u{10FFFF}a_high";
    db.albums.set_album_id(high_key, "ga-high").unwrap();
    let mut rec = PhotoRecord::new(high_key, "p_high", PhotoStatus::Uploaded);
    rec.phash = Some(0x00ab);
    rec.media_key = Some("mk_high".to_owned());
    rec.filename = Some("high.jpg".to_owned());
    db.photos
        .record_batch_sync("u_high", 1, &["p_high"], &[rec], Some(high_key), &[])
        .unwrap();
    assert_eq!(db.albums.get_album_phashes(high_key).unwrap().len(), 1);
    assert!(
        db.discovery
            .get_known_pids("u_high")
            .unwrap()
            .contains(high_key)
    );
    assert_eq!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_photo_ext(high_key)
            .unwrap()
            .as_deref(),
        Some(".jpg")
    );

    // Hold an active ReadTransaction on a background thread for 150ms (> old 90ms retry cap)
    // and verify `db.vacuum()` waits with bounded backoff and succeeds cleanly!
    let reader_path = db_path;
    let started = Arc::new(Barrier::new(2));
    let started_child = Arc::clone(&started);
    let reader_thread = thread::spawn(move || {
        let conn = SqliteConnection::open_with_flags(
            &reader_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        conn.execute_batch("BEGIN").unwrap();
        let _: i64 = conn
            .query_row("SELECT COUNT(*) FROM photos", [], |row| row.get(0))
            .unwrap();
        started_child.wait();
        thread::sleep(std::time::Duration::from_millis(150));
        conn.execute_batch("COMMIT").unwrap();
    });
    started.wait();
    db.vacuum().unwrap();
    reader_thread.join().unwrap();
    assert!(db.check_integrity().unwrap());
}

#[test]
fn reset_accounts_validates_upfront_and_commits_in_one_transaction() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("reset_many.sqlite3")).unwrap();
    for uid in ["u1", "u2"] {
        db.discovery
            .add_pending(
                uid,
                &["p1"],
                &[PendingPhoto::new("pid1", "p1", None, 1, 1)],
                &[],
            )
            .unwrap();
    }

    // A missing UID fails the whole call before any account is mutated.
    let err = db
        .reset_accounts(
            &["u1".to_owned(), "missing".to_owned()],
            ResetMode::Wipe,
            false,
        )
        .unwrap_err();
    assert!(matches!(err, DbError::RecordNotFound(msg) if msg.contains("missing")));
    assert!(db.discovery.summarize_account("u1").unwrap().is_some());
    assert!(db.discovery.summarize_account("u2").unwrap().is_some());

    let dry = db
        .reset_accounts(
            &["u1".to_owned(), "u2".to_owned()],
            ResetMode::Discovery,
            true,
        )
        .unwrap();
    assert_eq!(dry.len(), 2);
    assert!(dry.iter().all(|outcome| outcome.dry_run));
    assert!(db.discovery.summarize_account("u1").unwrap().is_some());

    let done = db
        .reset_accounts(&["u1".to_owned(), "u2".to_owned()], ResetMode::Wipe, false)
        .unwrap();
    assert_eq!(done.len(), 2);
    assert!(done.iter().all(|outcome| outcome.wiped.is_some()));
    assert!(db.discovery.summarize_account("u1").unwrap().is_none());
    assert!(db.discovery.summarize_account("u2").unwrap().is_none());
    assert!(db.check_integrity().unwrap());
}

#[test]
fn consistency_reports_orphan_uploaded_photos_and_pending_posts() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("consistency_orphans.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    for (uid, pid, album) in [
        ("u1", "pid1", Some("A")),
        ("u2", "pid2", None),
        ("u3", "pid3", None),
    ] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["p1"],
                &[PhotoRecord::new(pid, "p1", PhotoStatus::Uploaded)],
                album,
                &[],
            )
            .unwrap();
    }
    db.discovery
        .add_pending(
            "u1",
            &["p_pend"],
            &[PendingPhoto::new("pid_pend", "p_pend", None, 1, 1)],
            &[],
        )
        .unwrap();
    db.close();

    let raw = raw_sqlite(&db_path);
    raw.execute("DELETE FROM users WHERE uid = 'u3'", [])
        .unwrap();
    raw.execute(
        "DELETE FROM posts WHERE uid = 'u1' AND post_id = 'p_pend'",
        [],
    )
    .unwrap();
    raw.execute("DELETE FROM albums", []).unwrap();
    drop(raw);

    let db = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(
        db.check_consistency().unwrap(),
        vec![
            "1 uploaded photo(s) belong to unknown user(s)",
            "1 uploaded photo(s) belong to account(s) without an album",
            "1 uploaded photo(s) reference missing album(s)",
            "1 pending photo(s) reference missing post(s)",
        ]
    );
}

#[test]
fn lowered_run_counter_preserves_previous_history() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("run-recovery.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let original = db.runs.start_sync_run(Some("original")).unwrap();
    db.close();
    // Simulate a stale allocator checkpoint without modifying the historical run.
    assert_eq!(
        raw_sqlite(&path)
            .execute("UPDATE meta SET value = '1' WHERE key = 'next_run_id'", [])
            .unwrap(),
        1
    );
    let db = SyncDatabase::open_existing(&path).unwrap();
    let next = db.runs.start_sync_run(Some("recovery")).unwrap();
    assert!(next > original);
    let history = db.runs.get_recent_runs(2).unwrap();
    assert!(history.iter().any(|run| run.run_id == original
        && run.mode.as_deref() == Some("original")
        && run.status == Some(RunStatus::Interrupted)));
    assert!(history.iter().any(|run| run.run_id == next
        && run.mode.as_deref() == Some("recovery")
        && run.status.is_none()));
}

#[test]
fn test_two_multi_writer_handles_with_concurrent_readers_do_not_deadlock() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("multi_writer_deadlock.sqlite3");
    let db1 = Arc::new(SyncDatabase::open(&db_path).unwrap());
    db1.albums
        .ensure_runtime_album_for_uids("SyncAlb", &["u1".to_owned()])
        .unwrap();
    db1.albums
        .ensure_runtime_album_for_uids("MaintAlb", &["u2".to_owned()])
        .unwrap();

    let db2 = Arc::new(SyncDatabase::open_existing(&db_path).unwrap());
    let ro = Arc::new(ReadOnlyDb::open(&db_path).unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(7));

    let mut readers = Vec::new();
    for _ in 0..4 {
        let db1 = Arc::clone(&db1);
        let stop = Arc::clone(&stop);
        let b = Arc::clone(&barrier);
        readers.push(thread::spawn(move || {
            b.wait();
            while !stop.load(Ordering::Acquire) {
                let _ = db1.get_stats().unwrap();
            }
        }));
    }
    let ro_reader = Arc::clone(&ro);
    let ro_stop = Arc::clone(&stop);
    let ro_barrier = Arc::clone(&barrier);
    readers.push(thread::spawn(move || {
        ro_barrier.wait();
        while !ro_stop.load(Ordering::Acquire) {
            let _ = ro_reader.get_stats().unwrap();
        }
    }));

    let w1_db = Arc::clone(&db1);
    let b1 = Arc::clone(&barrier);
    let w1 = thread::spawn(move || {
        b1.wait();
        for i in 0..25 {
            let pid = format!("s_pid_{i}");
            let post = format!("s_post_{i}");
            let rec = PhotoRecord::new(&pid, &post, PhotoStatus::Uploaded);
            w1_db
                .photos
                .record_batch_sync("u1", i + 1, &[&post], &[rec], Some("SyncAlb"), &[])
                .unwrap();
        }
    });

    let w2_db = Arc::clone(&db2);
    let b2 = Arc::clone(&barrier);
    let w2 = thread::spawn(move || {
        b2.wait();
        for i in 0..25 {
            let pid = format!("m_pid_{i}");
            let post = format!("m_post_{i}");
            let rec = PhotoRecord::new(&pid, &post, PhotoStatus::Uploaded);
            w2_db
                .photos
                .record_batch_sync("u2", i + 1, &[&post], &[rec], Some("MaintAlb"), &[])
                .unwrap();
        }
    });

    w1.join().unwrap();
    w2.join().unwrap();
    stop.store(true, Ordering::Release);
    for r in readers {
        r.join().unwrap();
    }

    let stats = db1.get_stats().unwrap();
    assert_eq!(stats.uploaded_photos, 50);
}
