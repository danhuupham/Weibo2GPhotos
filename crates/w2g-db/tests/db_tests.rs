use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::Connection as SqliteConnection;
use tempfile::TempDir;
use w2g_core::config_profiles::{AlbumEntry, AlbumOverrides};
use w2g_core::constants::SCHEMA_VERSION;
use w2g_core::models::{CaptionStatus, PhotoStatus, PostStatus, RunStatus};
use w2g_db::core::ResetMode;
use w2g_db::queries::{
    PhotoCursorDirection, PhotoCursorHint, PhotoFilterParams, PhotoSortOrder, classify_error,
};
use w2g_db::runs::{FinishSyncRunParams, UpdateSyncRunProgressParams};
use w2g_db::{
    CoverPickStatus, DISPLACED_TRASH_PENDING_PREFIX, DbError, FeedWatermark, JOB_RUNS_RETENTION,
    NewJobRun, PendingPhoto, PendingUpload, PhotoFailureParams, PhotoRecord, PostRecord,
    ReadOnlyDb, ReadOnlyPool, SyncDatabase, UploadCheckpoint, UploadedMediaRow, db_version_token,
    read_user_version, require_current_schema,
};

const ALL_TABLES: [&str; 10] = [
    "meta",
    "albums",
    "album_shards",
    "album_covers",
    "users",
    "posts",
    "photos",
    "sync_runs",
    "album_repair_jobs",
    "job_runs",
];

fn create_custom_sqlite(
    path: &Path,
    user_version: Option<i32>,
    tables: &[&str],
) -> Result<(), DbError> {
    let conn = SqliteConnection::open(path)?;
    for table in tables {
        conn.execute_batch(&format!("CREATE TABLE {table} (x INTEGER)"))?;
    }
    if let Some(v) = user_version {
        conn.pragma_update(None, "user_version", v)?;
    }
    Ok(())
}

#[expect(clippy::unwrap_used, reason = "test raw-sqlite helper")]
fn raw_sqlite(db_path: &Path) -> SqliteConnection {
    SqliteConnection::open(db_path).unwrap()
}

#[expect(clippy::unwrap_used, reason = "test raw-sqlite helper")]
fn sqlite_index_exists(conn: &SqliteConnection, name: &str) -> bool {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            rusqlite::params![name],
            |row| row.get(0),
        )
        .unwrap();
    count > 0
}

fn seed_uploaded_album_photo(db: &SyncDatabase) -> Result<(), DbError> {
    db.albums.set_album_id("A", "aid_2")?;
    db.discovery.record_discovery_page(
        "u1",
        &["p1"],
        &[
            PendingPhoto::new("pid1", "p1", Some("2026-05-01T10:00:00".to_owned()), 1, 2),
            PendingPhoto::new("pid2", "p1", Some("2026-05-01T10:00:01".to_owned()), 2, 2),
        ],
        Some("  cursor_2 "),
        false,
        &[],
    )?;
    db.discovery.record_discovery_page(
        "u1",
        &["p2"],
        &[PendingPhoto::new(
            "pid3",
            "p2",
            Some("2026-05-02T10:00:00".to_owned()),
            1,
            1,
        )],
        Some("0"),
        true,
        &[PostRecord {
            post_id: "p2".to_owned(),
            posted_ts: Some(1_777_700_000.0),
            content: Some("hello".to_owned()),
            status: Some(PostStatus::Pending),
            ..PostRecord::new("p2")
        }],
    )?;

    let mut rec1 = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
    rec1.media_key = Some("mk1".to_owned());
    rec1.filename = Some("u1-p1-i01.jpg".to_owned());
    rec1.dedup_key = Some("DK1".to_owned());
    rec1.phash = Some(0x00ff);
    rec1.photo_score = 90.0;
    rec1.final_bytes = Some(12345);
    rec1.live_embedded = true;
    rec1.taken_ts = Some(1_999_999_999.0);
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[rec1], Some("A"), &[])?;
    let _ = db.albums.set_cover_pick("u1", "pid1")?;
    Ok(())
}

#[test]
fn test_schema_version_gates_and_readonly_handles() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    assert!(db.check_integrity().unwrap());
    db.close();

    assert_eq!(read_user_version(&db_path), Some(SCHEMA_VERSION));
    require_current_schema(&db_path, "dashboard").unwrap();
    let ro = ReadOnlyDb::open_for(&db_path, "dashboard").unwrap();
    assert!(ro.check_integrity().unwrap());
    drop(ro);

    assert_incompatible_schema_gates(dir.path());
}

#[expect(
    clippy::unwrap_used,
    reason = "integration test schema gate fixture helper"
)]
fn assert_incompatible_schema_gates(dir: &Path) {
    let v16 = dir.join("v16.sqlite3");
    create_custom_sqlite(&v16, Some(16), &ALL_TABLES).unwrap();
    assert!(
        matches!(SyncDatabase::open(&v16), Err(DbError::SchemaVersion(msg)) if msg.contains("supported backup"))
    );
    assert!(matches!(
        ReadOnlyDb::open(&v16),
        Err(DbError::SchemaVersion(_))
    ));
    assert!(matches!(
        require_current_schema(&v16, "dashboard"),
        Err(DbError::SchemaVersion(msg)) if msg.contains("dashboard")
    ));
    let pool_v16 = ReadOnlyPool::new(&v16);
    assert!(matches!(
        pool_v16.query_albums(),
        Err(DbError::SchemaVersion(msg)) if msg.contains("dashboard")
    ));

    let v_newer = dir.join("v_newer.sqlite3");
    create_custom_sqlite(&v_newer, Some(SCHEMA_VERSION + 1), &ALL_TABLES).unwrap();
    assert!(
        matches!(SyncDatabase::open(&v_newer), Err(DbError::SchemaVersion(msg)) if msg.contains("newer"))
    );
    assert!(
        matches!(require_current_schema(&v_newer, "dashboard"), Err(DbError::SchemaVersion(msg)) if msg.contains("newer"))
    );
    assert_missing_and_corrupt_schema_gates(dir);
}

#[expect(
    clippy::unwrap_used,
    reason = "integration test schema gate fixture helper"
)]
fn assert_missing_and_corrupt_schema_gates(dir: &Path) {
    let v0 = dir.join("v0.sqlite3");
    create_custom_sqlite(&v0, None, &["legacy"]).unwrap();
    assert!(matches!(
        SyncDatabase::open(&v0),
        Err(DbError::SchemaVersion(msg)) if msg.contains("schema v0")
    ));

    let bad_tables = dir.join("bad_tables.sqlite3");
    create_custom_sqlite(&bad_tables, Some(SCHEMA_VERSION), &["albums"]).unwrap();
    assert!(
        matches!(SyncDatabase::open(&bad_tables), Err(DbError::SchemaVersion(msg)) if msg.contains("missing table"))
    );
    assert!(
        matches!(ReadOnlyDb::open(&bad_tables), Err(DbError::SchemaVersion(msg)) if msg.contains("missing table"))
    );

    let missing_db = dir.join("missing.sqlite3");
    assert_eq!(read_user_version(&missing_db), None);
    assert!(matches!(
        require_current_schema(&missing_db, "dashboard"),
        Err(DbError::NotFound(_))
    ));
    assert!(matches!(
        ReadOnlyDb::open(&missing_db),
        Err(DbError::NotFound(_))
    ));
    assert!(
        !missing_db.exists(),
        "read-only open must never create file"
    );
}

fn sample_job_run(summary: &str) -> NewJobRun {
    NewJobRun {
        kind: "search_and_trash".to_owned(),
        outcome: "completed".to_owned(),
        ok: true,
        interrupted: false,
        dry_run: false,
        started_at: "2026-12-23 10:00:00".to_owned(),
        finished_at: "2026-12-23 10:01:00".to_owned(),
        summary: summary.to_owned(),
        error: None,
        scope: None,
        phase: None,
        processed: Some(2),
        skipped: None,
        failed: Some(0),
        matched: Some(2),
        remaining: None,
    }
}

#[test]
fn test_previous_schema_version_migrates_in_place() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
    db.runs
        .finish_sync_run(&FinishSyncRunParams::completed(run_id))
        .unwrap();
    db.close();

    // Rewind to exactly the previous schema: drop the new table, restore the
    // old stamp. Existing rows must survive the migration.
    let conn = SqliteConnection::open(&db_path).unwrap();
    conn.execute_batch(&format!(
        "DROP TABLE job_runs; DROP INDEX idx_users_album; PRAGMA user_version = {};",
        SCHEMA_VERSION - 1
    ))
    .unwrap();
    drop(conn);
    assert_eq!(read_user_version(&db_path), Some(SCHEMA_VERSION - 1));

    // Read-only opens never migrate; they explain how to upgrade.
    match ReadOnlyDb::open(&db_path) {
        Err(DbError::SchemaVersion(msg)) => {
            assert!(msg.contains("Desktop Studio"), "unexpected message: {msg}");
        }
        other => panic!("expected schema error, got {other:?}"),
    }

    // A plain writer open of an existing file must not migrate either: only
    // the explicitly locked upgrade path may change the schema.
    assert!(matches!(
        SyncDatabase::open_existing(&db_path),
        Err(DbError::SchemaVersion(_))
    ));
    assert_eq!(read_user_version(&db_path), Some(SCHEMA_VERSION - 1));

    // The upgrade path migrates in place and repairs missing indexes.
    let db = SyncDatabase::open_existing_for_upgrade(&db_path).unwrap();
    assert_eq!(read_user_version(&db_path), Some(SCHEMA_VERSION));
    assert!(sqlite_index_exists(
        &raw_sqlite(&db_path),
        "idx_users_album"
    ));
    assert_eq!(db.runs.get_recent_runs(10).unwrap().len(), 1);
    db.job_runs.insert(&sample_job_run("first")).unwrap();
    db.close();

    // The migrated table is complete enough to read through both facades.
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let rows = ro.get_recent_job_runs(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "search_and_trash");
    assert_eq!(rows[0].processed, Some(2));
    assert_eq!(rows[0].skipped, None);
    drop(ro);

    // Reopening an already-current database is a no-op.
    let db = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(db.job_runs.recent(10).unwrap().len(), 1);
}

#[test]
fn failed_schema_verification_rolls_back_the_entire_upgrade() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state.sqlite3");
    SyncDatabase::open(&path).unwrap().close();
    let conn = SqliteConnection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE job_runs; DROP TABLE users; PRAGMA user_version = 20;")
        .unwrap();

    assert!(matches!(
        SyncDatabase::open_existing_for_upgrade(&path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("users")
    ));
    assert_eq!(read_user_version(&path), Some(20));
    assert!(!conn.table_exists(None, "job_runs").unwrap());
}

#[test]
fn test_job_runs_history_is_bounded() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    for i in 0..JOB_RUNS_RETENTION + 2 {
        db.job_runs
            .insert(&sample_job_run(&format!("run {i}")))
            .unwrap();
    }
    let rows = db.job_runs.recent(usize::MAX).unwrap();
    assert_eq!(i64::try_from(rows.len()).unwrap(), JOB_RUNS_RETENTION);
    assert_eq!(rows[0].summary, format!("run {}", JOB_RUNS_RETENTION + 1));
    assert_eq!(rows.last().unwrap().summary, format!("run {}", 2));
}

#[test]
fn test_albums_discovery_and_batch_sync() {
    assert_eq!(
        "discovery".parse::<ResetMode>().unwrap(),
        ResetMode::Discovery
    );
    assert_eq!(ResetMode::Wipe.to_string(), "wipe");
    assert!("invalid".parse::<ResetMode>().is_err());

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    assert_eq!(db.albums.get_album_id("A").unwrap(), None);
    db.albums.set_album_id("A", "aid_1").unwrap();
    assert_eq!(
        db.albums.get_album_id("A").unwrap().as_deref(),
        Some("aid_1")
    );
    assert_eq!(
        db.albums.unsorted_albums().unwrap(),
        vec![("A".to_owned(), "aid_1".to_owned())]
    );
    db.albums.mark_sorted("A").unwrap();
    assert_eq!(
        db.albums.unsorted_albums().unwrap(),
        Vec::<(String, String)>::new()
    );

    seed_uploaded_album_photo(&db).unwrap();
    assert_eq!(
        db.albums.unsorted_albums().unwrap(),
        vec![("A".to_owned(), "aid_2".to_owned())]
    );
    assert!(
        db.discovery
            .get_user_state("u1")
            .unwrap()
            .discovery_completed
    );
    assert_eq!(
        db.discovery.get_user_state("u1").unwrap().discovery_cursor,
        None
    );
    assert_eq!(
        db.photos.find_uploaded_by_media_key("A", "mk1").unwrap(),
        vec![UploadedMediaRow {
            uid: "u1".to_owned(),
            pid: "pid1".to_owned(),
            filename: Some("u1-p1-i01.jpg".to_owned()),
            taken_at: Some("2026-05-01T10:00:00".to_owned()),
            photo_score: 90.0,
            dedup_key: Some("DK1".to_owned()),
        }]
    );

    db.photos
        .record_photo_failure(&PhotoFailureParams {
            uid: "u1",
            pid: "pid2",
            post_id: "p1",
            error: "temporary CDN timeout",
            pic_idx: 2,
            total_pics: 2,
            ext: ".jpg",
            taken_at: Some("2026-05-01T10:00:01"),
            taken_ts: None,
            live_video_url: None,
        })
        .unwrap();
    let failed_detail = db.query_photo_detail("u1", "pid2").unwrap().unwrap();
    assert_eq!(failed_detail.item.status, "pending");
    assert_eq!(failed_detail.item.attempts, 1);
    assert_eq!(
        failed_detail.item.last_error.as_deref(),
        Some("temporary CDN timeout")
    );

    let ro_mid = ReadOnlyDb::open(&db_path).unwrap();
    let counters = ro_mid
        .query_progress_counters("2000-01-01T00:00:00+00:00")
        .unwrap();
    assert_eq!(counters.uploaded_since, 1);
    assert_eq!(counters.queued_photos, 2);
    assert_eq!(counters.indexed_posts, 2);
    assert_eq!(
        ro_mid.query_photo_ext("pid1").unwrap().as_deref(),
        Some(".jpg")
    );
    assert_eq!(ro_mid.query_photo_ext("nope").unwrap(), None);
    let preview = ro_mid.preview_reset_account("u1", ResetMode::Wipe).unwrap();
    assert!(preview.dry_run);
    assert_eq!(preview.summary.posts_count, 2);
    assert_eq!(
        db.albums.get_album_phashes("A").unwrap(),
        vec![(0x00FF, "pid1".to_owned(), Some("u1".to_owned()))]
    );
}

#[test]
fn test_captions_and_post_metadata() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_uploaded_album_photo(&db).unwrap();

    let empty_strs: &[&str] = &[];
    assert!(
        db.metadata
            .get_post_metadata("u1", empty_strs)
            .unwrap()
            .is_empty()
    );
    let mut p_meta = PostRecord::new("p1");
    p_meta.content = Some("hello".to_owned());
    p_meta.source = Some("iPhone".to_owned());
    db.photos
        .record_batch_sync("u1", 2, &["p1"], &[], None, &[p_meta])
        .unwrap();
    let fetched_meta = db.metadata.get_post_metadata("u1", &["p1", "p1"]).unwrap();
    assert_eq!(fetched_meta["p1"].content.as_deref(), Some("hello"));
    assert_eq!(fetched_meta["p1"].source.as_deref(), Some("iPhone"));

    assert_eq!(
        db.metadata
            .count_pending_captions("u1", empty_strs)
            .unwrap(),
        0
    );
    assert_eq!(
        db.metadata.count_pending_captions("u1", &["pid1"]).unwrap(),
        1
    );
    assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);
    let needing = db.metadata.get_photos_needing_caption(10).unwrap();
    assert_eq!(needing.len(), 1);
    assert_eq!(needing[0].caption_status, CaptionStatus::Pending);

    db.metadata
        .mark_captions_applied(&[("u1".to_owned(), "pid1".to_owned())])
        .unwrap();
    assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 0);
    assert_eq!(
        db.metadata.count_pending_captions("u1", &["pid1"]).unwrap(),
        0
    );

    let mut rec_embedded = PhotoRecord::new("pid_emb", "p1", PhotoStatus::Uploaded);
    rec_embedded.dedup_key = Some("DK_EMB".to_owned());
    rec_embedded.caption_status = CaptionStatus::Applied;
    db.photos
        .record_batch_sync("u1", 3, &["p1"], &[rec_embedded], Some("A"), &[])
        .unwrap();
    assert_eq!(
        db.metadata
            .count_pending_captions("u1", &["pid_emb"])
            .unwrap(),
        0
    );
    let rec_reupsert = PhotoRecord::new("pid_emb", "p1", PhotoStatus::Uploaded);
    db.photos
        .record_batch_sync("u1", 4, &["p1"], &[rec_reupsert], Some("A"), &[])
        .unwrap();
    assert_eq!(
        db.metadata
            .count_pending_captions("u1", &["pid_emb"])
            .unwrap(),
        0
    );
    assert!(db.photos.mark_replaced("u1", "pid_emb", "cleanup").unwrap());
    assert!(!db.photos.mark_replaced("u1", "pid_emb", "cleanup").unwrap());
}

#[test]
fn test_favorites_trash_and_replace_cover_cleanup() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_uploaded_album_photo(&db).unwrap();

    assert_eq!(
        db.metadata
            .get_favorite_candidates(80.0, None, None)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        db.metadata
            .filter_favoritable_photos(&[
                ("u1".to_owned(), "pid1".to_owned()),
                ("u1".to_owned(), "missing".to_owned()),
            ])
            .unwrap(),
        HashSet::from([("u1".to_owned(), "pid1".to_owned())])
    );
    assert_eq!(
        db.metadata
            .get_favorite_candidates(80.0, None, Some(&HashMap::from([("A".to_owned(), 80.0)])))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        db.metadata
            .get_favorite_candidates(
                80.0,
                None,
                Some(&HashMap::from([
                    ("A".to_owned(), 95.0),
                    ("B".to_owned(), 70.0),
                ]))
            )
            .unwrap()
            .len(),
        0
    );
    db.metadata.set_photo_favorite("u1", "pid1", true).unwrap();
    assert_eq!(
        db.metadata
            .get_favorite_candidates(80.0, None, None)
            .unwrap()
            .len(),
        0
    );
    assert!(
        db.metadata
            .filter_favoritable_photos(&[("u1".to_owned(), "pid1".to_owned())])
            .unwrap()
            .is_empty()
    );
    db.metadata.set_photo_favorite("u1", "pid1", false).unwrap();
    assert_eq!(
        db.metadata
            .filter_favoritable_photos(&[("u1".to_owned(), "pid1".to_owned())])
            .unwrap()
            .len(),
        1
    );

    let note = "search match trashed by the trash search pass [keyword:'QR']";
    let marked = db
        .photos
        .mark_trashed_by_dedup_keys(&HashMap::from([("DK1".to_owned(), note.to_owned())]))
        .unwrap();
    assert_eq!(marked, 1);
    assert!(
        db.metadata
            .filter_favoritable_photos(&[("u1".to_owned(), "pid1".to_owned())])
            .unwrap()
            .is_empty()
    );
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
    assert_eq!(
        db.photos.trashed_dedup_keys_with_note(note).unwrap(),
        vec!["DK1"]
    );
    assert_eq!(
        db.photos
            .restore_trashed_by_dedup_keys(&["DK1"], note)
            .unwrap(),
        1
    );

    let restored_pick = db.albums.set_cover_pick("u1", "pid1").unwrap().unwrap();
    assert_eq!(restored_pick.pid, "pid1");
    assert!(
        db.photos
            .mark_replaced("u1", "pid1", "better copy")
            .unwrap()
    );
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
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

fn seed_dashboard_failure_and_upload_rows(db: &SyncDatabase) -> Result<(), DbError> {
    db.discovery.set_user_screen_name("u1", "One")?;
    db.albums.set_album_id("Alb", "ga-1")?;
    db.discovery.add_pending(
        "u1",
        &["p1"],
        &[
            PendingPhoto::new("f1", "p1", None, 1, 5),
            PendingPhoto::new("f2", "p1", None, 2, 5),
            PendingPhoto::new("f3", "p1", None, 3, 5),
            PendingPhoto::new("f4", "p1", None, 4, 5),
            PendingPhoto::new("u_ok", "p1", None, 5, 5),
        ],
        &[],
    )?;

    for (pid, attempts, err) in [
        ("f1", 3, "live photo video unavailable"),
        ("f2", 2, "live photo video unavailable"),
        ("f3", 1, "HTTP Error 404: Not Found"),
    ] {
        for _ in 0..attempts {
            db.photos.record_photo_failure(&PhotoFailureParams {
                uid: "u1",
                pid,
                post_id: "p1",
                error: err,
                pic_idx: 1,
                total_pics: 5,
                ext: ".jpg",
                taken_at: None,
                taken_ts: None,
                live_video_url: None,
            })?;
        }
    }

    let mut dead = PhotoRecord::new("f4", "p1", PhotoStatus::Failed);
    dead.last_error = Some("boom-terminal: 7 things".to_owned());
    let mut ok = PhotoRecord::new("u_ok", "p1", PhotoStatus::Uploaded);
    ok.media_key = Some("mk_ok".to_owned());
    ok.filename = Some("u1-p1-i05.jpg".to_owned());
    ok.final_bytes = Some(4096);
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[dead], None, &[])?;
    db.photos
        .record_batch_sync("u1", 2, &["p1"], &[ok], Some("Alb"), &[])?;
    Ok(())
}

#[test]
fn retry_failed_photo_only_requeues_an_unchanged_unuploaded_failure() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("retry.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    seed_dashboard_failure_and_upload_rows(&db).unwrap();
    let mut partial = PhotoRecord::new("partial", "p2", PhotoStatus::Failed);
    partial.media_key = Some("already-uploaded".into());
    partial.last_error = Some("attach failed".into());
    db.photos
        .record_batch_sync("u1", 3, &["p2"], &[partial], None, &[])
        .unwrap();

    let failures = ReadOnlyPool::new(&path).query_failures().unwrap();
    let find = |pid: &str| {
        failures
            .classes
            .iter()
            .flat_map(|c| &c.examples)
            .find(|f| f.pid == pid)
            .unwrap()
    };
    let failed = find("f4");
    let mut stale = failed.clone();
    stale.attempts += 1;
    assert!(db.photos.retry_failed_photo(&stale).is_err());
    assert!(db.photos.retry_failed_photo(find("partial")).is_err());
    db.photos.retry_failed_photo(failed).unwrap();
    assert!(db.photos.retry_failed_photo(failed).is_err());
    let item = |pid| db.query_photo_detail("u1", pid).unwrap().unwrap().item;
    assert_eq!(item("f4").status, "pending");
    assert_eq!(item("partial").status, "failed");
    assert_eq!(item("u_ok").status, "uploaded");
}

#[test]
fn test_dashboard_queries_failures_and_readonly_pool() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("dashboard.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_dashboard_failure_and_upload_rows(&db).unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    let capped = pool.query_failures_with_cap(2).unwrap();
    assert!(capped.truncated);
    assert_eq!(capped.retrying_total, 3);
    assert_eq!(capped.dead_total, 1);
    let sum_counts: i64 = capped.classes.iter().map(|c| c.count).sum();
    assert_eq!(sum_counts, 4);

    let uploads_page = pool
        .query_photos(&PhotoFilterParams {
            order: PhotoSortOrder::Uploads,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(uploads_page.total, 5);
    assert_eq!(uploads_page.items[0].pid, "u_ok");

    let (summary, series) = pool.query_overview_bundle(12, None, true).unwrap();
    assert_eq!(summary.unwrap().photos_total, 5);
    assert_eq!(series.chart_step_minutes, 720);

    let (no_summary, hourly_series) = pool.query_overview_bundle(1, Some(12), false).unwrap();
    assert!(no_summary.is_none());
    assert_eq!(hourly_series.chart_step_minutes, 30);

    let (_, long_series) = pool.query_overview_bundle(72, None, false).unwrap();
    assert_eq!(long_series.chart_step_minutes, 4320);
    assert_eq!(long_series.uploads_per_day.len(), 24);
    assert_eq!(
        long_series
            .uploads_per_day
            .iter()
            .map(|b| b.count)
            .sum::<i64>(),
        1,
        "long-range step must not drop uploads into unlisted keys"
    );

    assert_eq!(classify_error(Some("HTTP 503: Unavailable")), "http 503");
    assert_eq!(pool.query_albums().unwrap().len(), 1);
    assert_eq!(pool.query_users().unwrap().len(), 1);
}

#[test]
fn test_null_album_favorites_and_cover_cleanup() {
    let dir = TempDir::new().unwrap();
    let keyset_path = dir.path().join("keyset.sqlite3");
    let db = SyncDatabase::open(&keyset_path).unwrap();

    db.albums.set_album_id("A", "ga_id").unwrap();
    db.albums.set_album_id("B", "gb_id").unwrap();

    let mut null_alb = PhotoRecord::new("null_alb", "p1", PhotoStatus::Uploaded);
    null_alb.dedup_key = Some("DK_NULL".to_owned());
    null_alb.photo_score = 99.0;
    let mut alb_a = PhotoRecord::new("alb_a", "p2", PhotoStatus::Uploaded);
    alb_a.dedup_key = Some("DK_A".to_owned());
    alb_a.media_key = Some("mk_alb_a".to_owned());
    alb_a.photo_score = 88.0;
    let mut alb_b = PhotoRecord::new("alb_b", "p3", PhotoStatus::Uploaded);
    alb_b.dedup_key = Some("DK_B".to_owned());
    alb_b.photo_score = 92.0;
    db.photos
        .record_batch_sync("u_null", 1, &["p1"], &[null_alb], None, &[])
        .unwrap();
    db.photos
        .record_batch_sync("u1", 2, &["p2"], &[alb_a], Some("A"), &[])
        .unwrap();
    db.photos
        .record_batch_sync("u2", 1, &["p3"], &[alb_b], Some("B"), &[])
        .unwrap();

    let favs = db
        .metadata
        .get_favorite_candidates(
            75.0,
            None,
            Some(&HashMap::from([
                ("A".to_owned(), 90.0),
                ("B".to_owned(), 85.0),
            ])),
        )
        .unwrap();
    assert_eq!(favs.len(), 1);
    assert_eq!(favs[0].pid, "alb_b");

    let pick = db.albums.set_cover_pick("u1", "alb_a").unwrap().unwrap();
    assert_eq!(pick.pid, "alb_a");
    assert!(db.discovery.wipe_account("u1").unwrap().is_some());
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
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
fn overview_backlog_estimate_requires_recent_processing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("overview-backlog.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    db.discovery
        .add_pending(
            "u1",
            &["p1"],
            &[
                PendingPhoto::new("first", "p1", None, 1, 2),
                PendingPhoto::new("second", "p1", None, 2, 2),
            ],
            &[],
        )
        .unwrap();
    let ro = ReadOnlyDb::open(&path).unwrap();
    let backlog = ro.query_overview_summary().unwrap().backlog;
    assert!(backlog.rate_per_day.abs() < f64::EPSILON);
    assert_eq!(backlog.eta_days, None);

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1"],
            &[PhotoRecord::new("first", "p1", PhotoStatus::Uploaded)],
            None,
            &[],
        )
        .unwrap();
    let backlog = ro.query_overview_summary().unwrap().backlog;
    assert!((backlog.rate_per_day - 1.0 / 7.0).abs() < f64::EPSILON);
    assert!((backlog.eta_days.unwrap() - 7.0).abs() < f64::EPSILON);
}

#[test]
fn overview_recent_runs_keeps_newest_50() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("recent_runs.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    let mut ids = Vec::new();
    for _ in 0..55 {
        ids.push(db.runs.start_sync_run(Some("watch")).unwrap());
    }

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let overview = ro.query_overview_summary().unwrap();
    assert_eq!(overview.recent_runs.len(), 50);
    assert_eq!(overview.recent_runs[0].run_id, *ids.last().unwrap());
    // Oldest kept run is the 6th started (50th newest) of the 55.
    assert_eq!(overview.recent_runs[49].run_id, ids[5]);
}

fn seed_overview_and_stats_fixture(db: &SyncDatabase) -> Result<(), DbError> {
    db.discovery.set_user_screen_name("u1", "One")?;
    db.albums.set_album_id("Alb", "ga-1")?;

    let mut pend_0 = PendingPhoto::new("pend_0", "p1", None, 1, 4);
    pend_0.live_video_url = Some("https://live/2".to_owned());
    db.discovery.add_pending(
        "u1",
        &["p1"],
        &[
            pend_0,
            PendingPhoto::new("pend_2", "p1", None, 2, 4),
            PendingPhoto::new("pend_5", "p1", None, 3, 4),
            PendingPhoto::new("dead_9", "p1", None, 4, 4),
        ],
        &[],
    )?;

    for (pid, n) in [("pend_2", 2), ("pend_5", 5), ("dead_9", 9)] {
        for _ in 0..n {
            db.photos.record_photo_failure(&PhotoFailureParams {
                uid: "u1",
                pid,
                post_id: "p1",
                error: "timeout",
                pic_idx: 2,
                total_pics: 4,
                ext: ".jpg",
                taken_at: None,
                taken_ts: None,
                live_video_url: None,
            })?;
        }
    }

    let mut up_1 = PhotoRecord::new("up_1", "p1", PhotoStatus::Uploaded);
    up_1.live_video_url = Some("https://live/1".to_owned());
    up_1.live_embedded = true;
    up_1.caption_status = CaptionStatus::Applied;
    up_1.final_bytes = Some(1000);
    up_1.phash = Some(0xaa11);
    up_1.media_key = Some("mk1".to_owned());
    up_1.filename = Some("up1.jpg".to_owned());

    let mut up_2 = PhotoRecord::new("up_2", "p1", PhotoStatus::Uploaded);
    up_2.caption_status = CaptionStatus::Failed;
    up_2.final_bytes = Some(2500);
    up_2.phash = Some(0xbb22);
    up_2.media_key = Some("mk2".to_owned());
    up_2.filename = Some("up2.jpg".to_owned());

    let mut up_3 = PhotoRecord::new("up_3", "p1", PhotoStatus::Uploaded);
    up_3.final_bytes = Some(500);
    up_3.media_key = Some("mk3".to_owned());
    up_3.filename = Some("up3.jpg".to_owned());

    let mut dead_9 = PhotoRecord::new("dead_9", "p1", PhotoStatus::Failed);
    dead_9.last_error = Some("fatal".to_owned());
    dead_9.phash = Some(0xcc33);

    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[up_1, up_2, up_3], Some("Alb"), &[])?;
    db.photos
        .record_batch_sync("u1", 2, &["p1"], &[dead_9], None, &[])?;
    db.metadata.set_photo_favorite("u1", "up_1", true)?;
    db.metadata.set_photo_favorite("u1", "up_3", true)?;
    Ok(())
}

#[test]
fn test_overview_and_stats_with_retrying_failed_and_uploaded() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("overview.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_overview_and_stats_fixture(&db).unwrap();
    db.close();

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let summary = ro.query_overview_summary().unwrap();
    assert_eq!(summary.photos_total, 7);
    assert_eq!(summary.live.clips, 2);
    assert_eq!(summary.live.embedded, 1);
    assert_eq!(summary.captions.applied, 1);
    assert_eq!(summary.captions.failed, 1);
    assert_eq!(summary.captions.missing, 1);
    assert_eq!(summary.uploaded_bytes, 4000);
    assert_eq!(summary.favorites, 2);
    assert_eq!(summary.pending.stuck, 2);
    assert_eq!(summary.pending.worst_attempts, 5);

    let stats = ro.get_stats().unwrap();
    assert_eq!(stats.live_photos, 2);
    assert_eq!(stats.live_embedded, 1);
    assert_eq!(stats.captions_applied, 1);
    assert_eq!(stats.favorites, 2);
    assert_eq!(stats.bytes_uploaded, 4000);
    assert_eq!(stats.hashes_count, 3);
}

#[test]
fn overview_keeps_unknown_statuses_and_counts_only_pending_retries() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("retry_status_mix.sqlite3");
    SyncDatabase::open(&path).unwrap().close();
    let raw = raw_sqlite(&path);
    raw.execute_batch(
        "INSERT INTO photos (uid, pid, post_id, status, attempts) VALUES
         ('u','a','post','archiving',7), ('u','z','post','zoomed',10),
         ('u','1','post','pending',0), ('u','2','post','pending',2),
         ('u','3','post','pending',4), ('u','4','post','uploaded',5),
         ('u','5','post','failed',9);",
    )
    .unwrap();
    let report = || {
        ReadOnlyDb::open(&path)
            .unwrap()
            .query_overview_summary()
            .unwrap()
    };
    let summary = report();
    assert_eq!(summary.photos_total, 7);
    assert_eq!(summary.photos_by_status["archiving"], 1);
    assert_eq!(summary.photos_by_status["zoomed"], 1);
    assert_eq!(summary.photos_by_status["uploaded"], 1);
    assert_eq!(
        (summary.pending.stuck, summary.pending.worst_attempts),
        (2, 4)
    );

    // Pending becomes the smaller set; failed rows must not supply the worst retry.
    raw.execute_batch("UPDATE photos SET status='failed' WHERE pid IN ('1','2');")
        .unwrap();
    let summary = report();
    assert_eq!(
        (summary.pending.stuck, summary.pending.worst_attempts),
        (1, 4)
    );
    raw.execute_batch("UPDATE photos SET status='uploaded' WHERE pid='3';")
        .unwrap();
    let summary = report();
    assert!(!summary.photos_by_status.contains_key("pending"));
    assert_eq!(
        (summary.pending.stuck, summary.pending.worst_attempts),
        (0, 0)
    );
}

#[test]
fn overview_missing_captions_includes_watch_add_only() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("overview_watch_caption.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.discovery.set_user_screen_name("u1", "One").unwrap();
    db.albums.set_album_id("Alb", "ga-1").unwrap();

    let mut ordinary = PhotoRecord::new("ordinary", "p1", PhotoStatus::Uploaded);
    ordinary.media_key = Some("mk1".to_owned());
    ordinary.filename = Some("ordinary.jpg".to_owned());
    let mut watch_late = PhotoRecord::new("watch_late", "p1", PhotoStatus::Uploaded);
    watch_late.media_key = Some("mk2".to_owned());
    watch_late.filename = Some("watch_late.jpg".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[ordinary, watch_late], Some("Alb"), &[])
        .unwrap();
    db.close();

    let conn = raw_sqlite(&db_path);
    conn.execute(
        "INSERT INTO meta (key, value) VALUES \
         ('watch_add_only:' || json_array('u1', 'watch_late'), '[1,\"ga-1\",null,null,\"ga-1\"]')",
        [],
    )
    .unwrap();
    drop(conn);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.query_overview_summary().unwrap().captions.missing, 2);
}

fn seed_photos_fast_path(db: &SyncDatabase) -> Result<(), DbError> {
    db.discovery.set_user_screen_name("u1", "One")?;
    db.discovery.set_user_screen_name("u2", "Two")?;
    db.discovery.set_user_screen_name("u3", "Three")?;
    db.albums.set_album_id("AlbA", "ga-a")?;
    db.albums.set_album_id("AlbB", "ga-b")?;

    let mut pend = PendingPhoto::new("pend", "p1", None, 1, 1);
    pend.taken_ts = Some(300.0);
    db.discovery.add_pending("u1", &["p1"], &[pend], &[])?;

    let mk_up = |pid: &str, post_id: &str, ts: f64| {
        let mut r = PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
        r.taken_ts = Some(ts);
        r.media_key = Some(format!("mk_{pid}"));
        r.filename = Some(format!("{pid}.jpg"));
        r
    };
    db.photos.record_batch_sync(
        "u1",
        1,
        &["p1"],
        &[mk_up("a_old", "p1", 100.0), mk_up("a_new", "p1", 200.0)],
        Some("AlbA"),
        &[],
    )?;
    db.photos.record_batch_sync(
        "u3",
        1,
        &["p3"],
        &[mk_up("b_up", "p3", 250.0)],
        Some("AlbB"),
        &[],
    )?;
    db.photos.record_batch_sync(
        "u2",
        1,
        &["p2"],
        &[mk_up("a_mid", "p2", 150.0)],
        Some("AlbA"),
        &[],
    )?;
    Ok(())
}

#[test]
fn test_query_photos_album_uploaded_fast_path_and_known_total() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photos_fast.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_photos_fast_path(&db).unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    let uploaded_alb_a = pool
        .query_photos(&PhotoFilterParams {
            album: Some("AlbA"),
            status: Some("uploaded"),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(uploaded_alb_a.total, 3);
    assert_eq!(
        uploaded_alb_a
            .items
            .iter()
            .map(|p| p.pid.as_str())
            .collect::<Vec<_>>(),
        vec!["a_new", "a_mid", "a_old"]
    );

    let pending_alb_a = pool
        .query_photos(&PhotoFilterParams {
            album: Some("AlbA"),
            status: Some("pending"),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(pending_alb_a.total, 1);
    assert_eq!(pending_alb_a.items[0].pid, "pend");

    let page2 = pool
        .query_photos_with_total(
            &PhotoFilterParams {
                album: Some("AlbA"),
                status: Some("uploaded"),
                order: PhotoSortOrder::Newest,
                page: 2,
                per_page: 2,
                ..Default::default()
            },
            Some(3),
        )
        .unwrap();
    assert_eq!(page2.total, 3);
    assert_eq!(page2.pages, 2);
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].pid, "a_old");

    let empty = pool
        .query_photos_with_total(
            &PhotoFilterParams {
                album: Some("AlbA"),
                status: Some("uploaded"),
                order: PhotoSortOrder::Newest,
                page: 1,
                per_page: 2,
                ..Default::default()
            },
            Some(0),
        )
        .unwrap();
    assert_eq!(empty.total, 0);
    assert!(empty.items.is_empty());

    let huge = pool
        .query_photos_with_total(
            &PhotoFilterParams {
                album: Some("AlbA"),
                status: Some("uploaded"),
                order: PhotoSortOrder::Newest,
                page: 2,
                per_page: 2,
                ..Default::default()
            },
            Some(i64::MAX),
        )
        .unwrap();
    assert_eq!(huge.pages, i64::MAX.unsigned_abs().div_ceil(2) as i64);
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
        .arg("child_process_hot_wal_writer")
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
        .arg("child_process_exclusive_sqlite_probe")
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
    SyncDatabase::open_existing_for_upgrade(&path)
        .unwrap()
        .close();
    assert!(
        !exclusive_sqlite_probe(&path).unwrap(),
        "open_existing_for_upgrade released a live reader's POSIX lock"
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
        .arg("child_process_readonly_probe")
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
fn test_cjk_two_char_search_and_note_prefix_no_panic() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cjk_search.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("中文相册", "ga-cjk").unwrap();

    let mut rec1 = PhotoRecord::new("pid_cn_1", "p1", PhotoStatus::Uploaded);
    rec1.filename = Some("中文测试_01.jpg".to_owned());
    rec1.media_key = Some("mk_cn1".to_owned());
    rec1.last_error = Some("备注中文关键词".to_owned());
    let mut rec2 = PhotoRecord::new("pid_en_2", "p1", PhotoStatus::Uploaded);
    rec2.filename = Some("english_02.jpg".to_owned());
    rec2.media_key = Some("mk_en2".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[rec1, rec2], Some("中文相册"), &[])
        .unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    // 2-char CJK string is 6 UTF-8 bytes with byte 5 mid-codepoint — must NOT panic!
    let page_cjk = pool
        .query_photos(&PhotoFilterParams {
            q: Some("中文"),
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_cjk.total, 1);
    assert_eq!(page_cjk.items[0].pid, "pid_cn_1");

    let page_miss = pool
        .query_photos(&PhotoFilterParams {
            q: Some("日本"),
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_miss.total, 0);

    let page_note_cjk = pool
        .query_photos(&PhotoFilterParams {
            q: Some("NoTe:中文"),
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_note_cjk.total, 1);
    assert_eq!(page_note_cjk.items[0].pid, "pid_cn_1");

    let page_any_note = pool
        .query_photos(&PhotoFilterParams {
            q: Some("note:"),
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_any_note.total, 1);
}

#[test]
fn test_uploads_order_tie_break_scoped_and_null_tail_parity() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("uploads_order.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("Alb1", "ga-1").unwrap();
    db.albums.set_album_id("Alb2", "ga-2").unwrap();

    // Pending photo (uploaded_at = None)
    let mut pend = PendingPhoto::new("p_pend", "post1", None, 1, 1);
    pend.taken_ts = Some(500.0);
    db.discovery
        .add_pending("u1", &["post1"], &[pend], &[])
        .unwrap();

    // Same-batch uploads share identical `uploaded_at` (tie-break must be uid ASC, pid ASC!).
    let mk = |pid: &str, ts: f64| {
        let mut r = PhotoRecord::new(pid, "post1", PhotoStatus::Uploaded);
        r.taken_ts = Some(ts);
        r.media_key = Some(format!("mk_{pid}"));
        r.filename = Some(format!("shared_{pid}.jpg"));
        r.last_error = Some(format!("shared_{pid}"));
        r
    };
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post1"],
            &[mk("pid_b", 100.0), mk("pid_a", 200.0)],
            Some("Alb1"),
            &[],
        )
        .unwrap();
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post2"],
            &[mk("pid_c", 150.0)],
            Some("Alb2"),
            &[],
        )
        .unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    // Global `order=uploads`: uploaded rows come first, then pending tail (null uploaded_at), total == 4.
    let all_up = pool
        .query_photos(&PhotoFilterParams {
            order: PhotoSortOrder::Uploads,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all_up.total, 4);
    assert_eq!(all_up.items.len(), 4);
    assert_eq!(all_up.items[3].pid, "p_pend");
    // Same-timestamp ties within `u1` must be ordered `pid_a` before `pid_b` (ASC)!
    let u1_pids: Vec<&str> = all_up
        .items
        .iter()
        .filter(|i| i.uid == "u1" && i.status == "uploaded")
        .map(|i| i.pid.as_str())
        .collect();
    assert_eq!(u1_pids, vec!["pid_a", "pid_b"]);

    // Scoped `order=uploads` for Alb1 + search `q=shared_` must match tie-break order.
    let scoped = pool
        .query_photos(&PhotoFilterParams {
            album: Some("Alb1"),
            status: Some("uploaded"),
            order: PhotoSortOrder::Uploads,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(scoped.total, 2);
    assert_eq!(
        scoped
            .items
            .iter()
            .map(|i| i.pid.as_str())
            .collect::<Vec<_>>(),
        vec!["pid_a", "pid_b"]
    );

    let searched = pool
        .query_photos(&PhotoFilterParams {
            album: Some("Alb1"),
            q: Some("shared_"),
            order: PhotoSortOrder::Uploads,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        searched
            .items
            .iter()
            .map(|i| i.pid.as_str())
            .collect::<Vec<_>>(),
        vec!["pid_a", "pid_b"]
    );

    // Tail-only page (offset >= uploaded count) returns only the null-upload row.
    let tail_page = pool
        .query_photos(&PhotoFilterParams {
            order: PhotoSortOrder::Uploads,
            page: 4,
            per_page: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tail_page.items.len(), 1);
    assert_eq!(tail_page.items[0].pid, "p_pend");
}

#[test]
fn test_check_integrity_detects_structural_and_record_corruption() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("deep_integrity.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_uploaded_album_photo(&db).unwrap();
    assert!(db.check_integrity().unwrap());
    db.close();

    // 1) An orphan shard row breaks structural parity.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "INSERT INTO album_shards (album_num, start_year, end_year, album_id, sort_synced, \
         created_at, updated_at) VALUES (99999, 2000, 2001, 'ga-ghost', 0, '', '')",
        [],
    )
    .unwrap();
    assert!(
        !ReadOnlyDb::open(&db_path)
            .unwrap()
            .check_integrity()
            .unwrap()
    );
    raw.execute("DELETE FROM album_shards WHERE album_num = 99999", [])
        .unwrap();
    assert!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .check_integrity()
            .unwrap()
    );

    // 2) An undecodable status value surfaces as corruption on read.
    raw.execute(
        "UPDATE photos SET status = 'bogus' WHERE uid = 'u1' AND pid = 'pid1'",
        [],
    )
    .unwrap();
    drop(raw);
    assert!(matches!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_photo_detail("u1", "pid1"),
        Err(DbError::Corrupt(_))
    ));
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "UPDATE photos SET status = 'uploaded' WHERE uid = 'u1' AND pid = 'pid1'",
        [],
    )
    .unwrap();
    drop(raw);
    assert!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_photo_detail("u1", "pid1")
            .unwrap()
            .is_some()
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
fn write_coalescing_helpers_preserve_parity_and_elide_noop_discovery_pages() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("coalesce.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    // First empty completed page initializes user state; repeating the exact same state elides the write.
    let empty_ids: &[&str] = &[];
    assert_eq!(
        db.discovery
            .record_discovery_page("u_noop", empty_ids, &[], None, true, &[])
            .unwrap(),
        0
    );
    let rev_after_init = db_version_token(&db_path);
    assert_eq!(
        db.discovery
            .record_discovery_page("u_noop", empty_ids, &[], None, true, &[])
            .unwrap(),
        0
    );
    assert_eq!(db_version_token(&db_path), rev_after_init);

    // Changing cursor or completion flag still commits.
    db.discovery
        .record_discovery_page("u_noop", empty_ids, &[], Some("cur_2"), false, &[])
        .unwrap();
    assert_ne!(db_version_token(&db_path), rev_after_init);

    // Batched discovery page + failures record posts and cursor in one transaction, and
    // `clear_discovery_failures` clears multiple posts atomically.
    db.discovery
        .record_discovery_page_with_failures(
            "u_batch",
            empty_ids,
            &[],
            &[("pf1", "timeout"), ("pf2", "502 bad gateway")],
            Some("cur_f"),
            false,
            &[],
        )
        .unwrap();
    assert_eq!(
        db.discovery.get_discovery_failure_ids("u_batch").unwrap(),
        vec!["pf1".to_owned(), "pf2".to_owned()]
    );
    db.discovery
        .clear_discovery_failures("u_batch", &["pf1", "pf2"])
        .unwrap();
    assert_eq!(
        db.discovery.get_discovery_failure_ids("u_batch").unwrap(),
        Vec::<String>::new()
    );

    // Mismatched `PhotoFailureParams.uid` is rejected before mutating cross-table state.
    let bad_failure = [PhotoFailureParams {
        uid: "other_uid",
        pid: "pid_bad",
        post_id: "post_bad",
        error: "wrong uid",
        pic_idx: 1,
        total_pics: 1,
        ext: ".jpg",
        taken_at: None,
        taken_ts: None,
        live_video_url: None,
    }];
    assert!(matches!(
        db.photos.record_batch_sync_with_failures(
            "u_batch",
            1,
            &["post_bad"],
            &[],
            &bad_failure,
            None,
            &[],
        ),
        Err(DbError::InvalidInput(_))
    ));

    // `record_batch_sync_with_failures` commits uploaded items and retryable failures atomically.
    db.albums.set_album_id("AlbBatch", "ga-batch").unwrap();
    let mut up1 = PhotoRecord::new("pid_up1", "post_ok", PhotoStatus::Uploaded);
    up1.media_key = Some("mk_up1".to_owned());
    up1.filename = Some("up1.jpg".to_owned());
    let mut up2 = PhotoRecord::new("pid_up2", "post_ok", PhotoStatus::Uploaded);
    up2.media_key = Some("mk_up2".to_owned());
    up2.filename = Some("up2.jpg".to_owned());
    let failures = [PhotoFailureParams {
        uid: "u_batch",
        pid: "pid_fail1",
        post_id: "post_fail",
        error: "download reset",
        pic_idx: 1,
        total_pics: 1,
        ext: ".jpg",
        taken_at: Some("2026-06-01T00:00:00Z"),
        taken_ts: Some(1_780_000_000.0),
        live_video_url: None,
    }];
    db.photos
        .record_batch_sync_with_failures(
            "u_batch",
            1,
            &["post_ok", "post_fail"],
            &[up1, up2],
            &failures,
            Some("AlbBatch"),
            &[],
        )
        .unwrap();
    let pick = db
        .albums
        .set_cover_pick("u_batch", "pid_up1")
        .unwrap()
        .unwrap();
    assert_eq!(pick.pid, "pid_up1");

    // `mark_replaced_batch` retires multiple displaced rows and clears stale cover picks once.
    let replaced = db
        .photos
        .mark_replaced_batch(
            &[("u_batch", "pid_up1"), ("u_batch", "pid_up2")],
            "Replaced by higher-quality duplicate",
        )
        .unwrap();
    assert_eq!(replaced, 2);
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
    assert_eq!(
        db.discovery.count_pending_photos(Some("u_batch")).unwrap(),
        1
    );
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
}

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
fn seed_multi_year_shard_album(db: &SyncDatabase) {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::datetime::display_year_start_unix_secs;

    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Old Artist", vec!["u1".to_owned()]))
        .unwrap();
    db.albums
        .set_album_id("Old Artist", "gp-primary-0")
        .unwrap();

    let ts_2019 = display_year_start_unix_secs(2019).unwrap() as f64 + 100.0;
    let ts_2022_end = display_year_start_unix_secs(2023).unwrap() as f64 - 1.0;
    let ts_2023_start = display_year_start_unix_secs(2023).unwrap() as f64;

    let mut p_2019 = PhotoRecord::new("pid_2019", "post_1", PhotoStatus::Uploaded);
    p_2019.taken_ts = Some(ts_2019);
    p_2019.dedup_key = Some("dk-2019".to_owned());

    let mut p_2022 = PhotoRecord::new("pid_2022", "post_2", PhotoStatus::Uploaded);
    p_2022.taken_ts = Some(ts_2022_end);
    p_2022.media_key = Some("mk-2022".to_owned());

    let mut p_2023 = PhotoRecord::new("pid_2023", "post_3", PhotoStatus::Uploaded);
    p_2023.taken_ts = Some(ts_2023_start);
    p_2023.media_key = Some("mk-2023".to_owned());

    // Deriving the instant from this stored offset puts the photo in 2024 in Weibo time.
    let mut p_2024_no_ts = PhotoRecord::new("pid_2024", "post_4", PhotoStatus::Uploaded);
    p_2024_no_ts.taken_at = Some("2023-12-31T23:30:00+07:00".to_owned());
    p_2024_no_ts.media_key = Some("mk-2024".to_owned());

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1", "post_2", "post_3", "post_4"],
            &[p_2019, p_2022, p_2023, p_2024_no_ts],
            Some("Old Artist"),
            &[
                PostRecord::new("post_1"),
                PostRecord::new("post_2"),
                PostRecord::new("post_3"),
                PostRecord::new("post_4"),
            ],
        )
        .unwrap();
}

#[test]
fn test_album_shards_crud_and_primary_count() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shards_crud.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);

    assert_eq!(db.albums.count_primary_uploaded("Old Artist").unwrap(), 4);

    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    assert!(matches!(
        db.albums
            .upsert_album_shard("Old Artist", 2020, 2023, "gp-shard-bad", false),
        Err(DbError::InvalidInput(_))
    ));
    assert!(matches!(
        db.albums
            .upsert_album_shard("Old Artist", 2025, 2024, "gp-shard-bad2", false),
        Err(DbError::InvalidInput(_))
    ));

    assert_eq!(db.albums.count_primary_uploaded("Old Artist").unwrap(), 2);

    let items = db.albums.list_album_uploaded_items("Old Artist").unwrap();
    assert_eq!(items.len(), 4);
    let years: Vec<(&str, i32)> = items.iter().map(|i| (i.pid.as_str(), i.year)).collect();
    assert!(years.contains(&("pid_2019", 2019)));
    assert!(years.contains(&("pid_2022", 2022)));
    assert!(years.contains(&("pid_2023", 2023)));
    assert!(years.contains(&("pid_2024", 2024)));
    let stored = db.query_photo_detail("u1", "pid_2024").unwrap().unwrap();
    assert_eq!(
        stored.item.taken_at.as_deref(),
        Some("2023-12-31T23:30:00+07:00")
    );
    assert_eq!(stored.item.status, "uploaded");
}

#[test]
fn cleanup_reports_other_owners_of_the_effective_destination_only() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("destinations.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2019, 2022, "split", false)
        .unwrap();
    let view = db.read_view();
    let targets = [
        ("u1".to_owned(), "pid_2019".to_owned()),
        ("u1".to_owned(), "pid_2023".to_owned()),
    ];
    let clean = view.query_photo_cleanup_rows(&targets).unwrap();
    assert_eq!(clean.len(), targets.len());
    assert!(
        clean
            .iter()
            .all(|row| row.has_saved_destination() && row.conflicting_bindings.is_empty())
    );
    assert_eq!(
        view.conflicting_album_binding("split", Some(("Old Artist", Some(2019))))
            .unwrap(),
        None
    );

    // Retired albums can still own precisely the remote ID we are about to use.
    db.albums.set_album_id("Retired primary", "split").unwrap();
    db.albums
        .set_album_id("Retired split", "other-primary")
        .unwrap();
    db.albums
        .upsert_album_shard("Retired split", 2010, 2011, "gp-primary-0", false)
        .unwrap();
    let primary_conflict = "Retired split (shard starting in 2010)";
    assert_eq!(
        view.conflicting_album_binding("gp-primary-0", Some(("Old Artist", None)))
            .unwrap()
            .as_deref(),
        Some(primary_conflict)
    );
    let rows = view.query_photo_cleanup_rows(&targets).unwrap();
    for (target, owner) in targets.iter().zip(["Retired primary", primary_conflict]) {
        let row = rows.iter().find(|row| &row.target == target).unwrap();
        assert!(row.has_saved_destination());
        assert_eq!(row.conflicting_bindings, [owner]);
    }
}

#[test]
fn primary_threshold_recounts_aliases_after_a_same_total_backfill() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("backfill.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    seed_multi_year_shard_album(&db);
    let other = SyncDatabase::open_existing(&path).unwrap();
    let album = "Old Artist";
    for reader in [&db, &other] {
        assert!(reader.albums.primary_at_threshold(album, 4).unwrap());
    }

    // The 2019 and 2022 posts turn out to reference the same library photo.
    assert_eq!(
        db.albums
            .backfill_uploaded_media_keys(&[("u1".into(), "pid_2019".into(), "mk-2022".into())])
            .unwrap(),
        1
    );
    assert_eq!(db.albums.album_uploaded_count(album).unwrap(), 4);
    assert_eq!(db.albums.count_primary_uploaded(album).unwrap(), 3);
    for reader in [&db, &other] {
        assert!(!reader.albums.primary_at_threshold(album, 4).unwrap());
        assert!(reader.albums.primary_at_threshold(album, 2).unwrap());
        let years = reader.albums.count_album_uploaded_years(album).unwrap();
        assert!(!years.contains_key(&2019));
        assert_eq!(years.get(&2022), Some(&1));
    }
}

#[test]
fn album_filters_and_backlog_include_every_owner_of_a_shared_media_key() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album-owners.sqlite3")).unwrap();
    for (uid, album, pid, media, key) in [
        ("u1", "Selected", "plain", "media-plain", Some("plain")),
        ("u1", "Selected", "shared", "media-shared", Some("shared")),
        ("u2", "Excluded", "alias", "media-shared", None),
        (
            "u2",
            "Excluded",
            "outside",
            "media-outside",
            Some("outside"),
        ),
        (
            "u3",
            "Unrelated",
            "unrelated",
            "media-unrelated",
            Some("unrelated"),
        ),
    ] {
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
        photo.media_key = Some(media.into());
        photo.dedup_key = key.map(str::to_owned);
        db.photos
            .record_batch_sync(uid, 1, &[pid], &[photo], Some(album), &[])
            .unwrap();
    }

    // Backlog has only the shared key: the media-only alias is an owner, too.
    assert_eq!(
        db.photos
            .dedup_key_owner_albums(&HashSet::from(["shared", "missing"]))
            .unwrap(),
        HashSet::from(["Selected".to_owned(), "Excluded".to_owned()])
    );

    // Even explicit inclusion cannot override an excluded owner. An unrelated
    // album and a nonexistent key cannot become eligible merely by not being excluded.
    let keys = HashSet::from(["plain", "shared", "outside", "unrelated", "missing"]);
    let included = ["Selected".to_owned(), "Excluded".to_owned()];
    let excluded = ["Excluded".to_owned()];
    assert_eq!(
        db.photos
            .dedup_keys_owned_by_albums(&keys, Some(&included), &excluded)
            .unwrap(),
        HashSet::from(["plain".to_owned()])
    );
}

#[test]
fn attachment_history_resolves_keys_only_for_confirmed_posts_in_this_album() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("reposts.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    let album = "Old Artist";
    assert_eq!(
        db.albums
            .count_album_uploaded_years(album)
            .unwrap()
            .get(&2022),
        Some(&1)
    );
    let pending = |pid: &str, media: Option<&str>| {
        let mut photo = PhotoRecord::new(pid, "later", PhotoStatus::Pending);
        photo.taken_at = Some("2024-12-31T23:30:00+07:00".into());
        photo.media_key = media.map(str::to_owned);
        photo.dedup_key = Some("shared".into());
        UploadCheckpoint {
            album_name: album,
            uid: "u1",
            photo,
        }
    };
    db.photos
        .checkpoint_uploads(&[
            pending("known", Some("mk-2022")),
            pending("other-key", Some("alias")),
            pending("hash-only", None),
        ])
        .unwrap();
    let history = db
        .albums
        .attachment_history(album, &[], &["shared"])
        .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(
        db.albums
            .attachment_history(album, &["alias".into()], &[])
            .unwrap()
            .len(),
        3
    );
    assert!(
        history
            .iter()
            .all(|p| p.dedup_key.as_deref() == Some("shared"))
    );
    assert_eq!(history.iter().filter(|p| p.year == 2025).count(), 2);
    assert_eq!(
        db.albums.list_album_committed_items(album).unwrap().len(),
        6
    );
    assert_eq!(db.albums.list_album_uploaded_items(album).unwrap().len(), 4);
    let years = db.albums.count_album_uploaded_years(album).unwrap();
    assert_eq!(years.get(&2025), Some(&1));
    assert!(!years.contains_key(&2022));
    let mut conflict = pending("conflict", Some("alias"));
    conflict.photo.dedup_key = Some("unrelated".into());
    db.photos.checkpoint_uploads(&[conflict]).unwrap();
    assert!(matches!(
        db.albums.attachment_history(album, &["alias".into()], &[]),
        Err(DbError::InvalidInput(_))
    ));
}

#[test]
fn test_photo_cover_target_routes_to_year_shard_and_requires_media_key() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shards_cover_target.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    let ro = ReadOnlyDb::open(&db_path).unwrap();

    // 2022 is inside the shard range, so the cover belongs to the shard album.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2022").unwrap(),
        Some(("Old Artist 2015–2022".to_owned(), "mk-2022".to_owned()))
    );
    // 2023 stays in the main album.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2023").unwrap(),
        Some(("Old Artist".to_owned(), "mk-2023".to_owned()))
    );
    // No media key and unknown photo both resolve to nothing.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2019").unwrap(),
        None
    );
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "missing").unwrap(),
        None
    );
}

#[test]
fn test_cover_candidates_split_between_main_album_and_year_shard() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shards_covers.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();

    let main: Vec<_> = db
        .photos
        .get_cover_candidates("Old Artist", None, None)
        .unwrap()
        .into_iter()
        .map(|c| c.pid)
        .collect();
    assert_eq!(main.len(), 2);
    assert!(main.contains(&"pid_2023".to_owned()));
    assert!(main.contains(&"pid_2024".to_owned()));
    assert!(!main.contains(&"pid_2022".to_owned()));

    let shard = db
        .photos
        .get_cover_candidates_in_years("Old Artist", 2015, 2022, None, None)
        .unwrap();
    assert_eq!(shard.len(), 1);
    assert_eq!(shard[0].pid, "pid_2022");
}

#[test]
fn cover_roster_limits_each_target_and_preserves_rank_across_uids() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("cover_roster.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_entry(
            Some("Old Artist"),
            AlbumEntry::new("Old Artist", vec!["u1".to_owned(), "u2".to_owned()]),
        )
        .unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Another", vec!["u3".to_owned()]))
        .unwrap();
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "shard", false)
        .unwrap();
    let mut photos = Vec::new();
    for (pid, score, year) in [
        ("low", 1.0, 2026),
        ("tie-z", 2.0, 2025),
        ("tie-a", 2.0, 2025),
        ("older", 2.0, 2024),
        ("best", 3.0, 2023),
        ("blank", 4.0, 2024),
        ("pending", 5.0, 2024),
    ] {
        let mut photo = PhotoRecord::new(pid, "post", PhotoStatus::Uploaded);
        photo.taken_at = Some(format!("{year}-05-01T00:00:00+07:00"));
        photo.photo_score = score;
        photo.media_key = Some(if pid == "blank" {
            String::new()
        } else {
            format!("mk-{pid}")
        });
        if pid == "pending" {
            photo.status = PhotoStatus::Pending;
        }
        photos.push(photo);
    }
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post"],
            &photos,
            Some("Old Artist"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    db.albums.set_cover_pick("u1", "pid_2022").unwrap();
    let roster = db
        .read_view()
        .query_cover_targets(Some("Old Artist"), 2)
        .unwrap();
    assert_eq!(roster.len(), 3);
    assert_eq!(roster[0].album_name, "Another");
    assert_eq!(roster[0].candidates, Vec::new());
    let pids = |idx: usize| {
        roster[idx]
            .candidates
            .iter()
            .map(|p| p.pid.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(pids(1), ["best", "tie-a"]);
    assert_eq!(pids(2), ["pid_2022"]);
    assert_eq!(roster[2].media_key.as_deref(), Some("mk-2022"));
    let all = db
        .photos
        .get_cover_candidates("Old Artist", Some(0), None)
        .unwrap();
    assert_eq!(&all[..2], roster[1].candidates);
    assert_eq!(all[2].pid, "tie-z");
    let since = w2g_core::datetime::display_year_start_unix_secs(2025).unwrap() as f64;
    let recent = db
        .photos
        .get_cover_candidates("Old Artist", Some(2), Some(since))
        .unwrap();
    assert_eq!(recent, all[1..3]);
}

#[test]
fn test_album_shards_replace_rename_and_backfill() {
    use w2g_db::AlbumShardRecord;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shards_replace.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_multi_year_shard_album(&db);

    let backfilled = db
        .albums
        .backfill_uploaded_media_keys(&[
            (
                "u1".to_owned(),
                "pid_2019".to_owned(),
                "mk-2019-recovered".to_owned(),
            ),
            (
                "u1".to_owned(),
                "pid_2022".to_owned(),
                "mk-should-not-overwrite".to_owned(),
            ),
        ])
        .unwrap();
    assert_eq!(backfilled, 1);

    let album_num = db.albums.album_num_for_name("Old Artist").unwrap().unwrap();
    let pick = db.albums.set_cover_pick("u1", "pid_2024").unwrap().unwrap();
    assert_eq!(pick.start_year, i32::MIN);
    assert!(
        db.albums
            .mark_cover_applied(&pick, "gp-primary-0", "cover-1")
            .unwrap()
    );
    db.albums
        .replace_album_shards_and_primary(
            "Old Artist",
            "gp-primary-1",
            true,
            &[AlbumShardRecord {
                start_year: 2015,
                end_year: 2022,
                album_id: "gp-shard-1".to_owned(),
                sort_synced: false,
            }],
        )
        .unwrap();
    let remapped = db.albums.get_cover(album_num, i32::MIN).unwrap().unwrap();
    assert_eq!(remapped.pid, "pid_2024");
    assert_eq!(remapped.applied_cover_id, None);
    assert_eq!(remapped.applied_album_id, None);
    assert_eq!(
        db.albums.unsorted_album_shards().unwrap(),
        vec![("Old Artist".to_owned(), 2015, 2022, "gp-shard-1".to_owned())]
    );
    db.albums
        .mark_album_shard_sorted("Old Artist", 2015)
        .unwrap();
    assert_eq!(db.albums.unsorted_album_shards().unwrap(), Vec::new());

    db.albums
        .upsert_album_preserving_metadata(
            Some("Old Artist"),
            "New Artist",
            None,
            vec!["u1".to_owned()],
        )
        .unwrap();
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.get_album_shards("New Artist").unwrap(),
        vec![AlbumShardRecord {
            start_year: 2015,
            end_year: 2022,
            album_id: "gp-shard-1".to_owned(),
            sort_synced: true,
        }]
    );
    assert_eq!(ro.count_primary_uploaded("New Artist").unwrap(), 2);
    assert_eq!(
        ro.get_album_id("New Artist").unwrap().as_deref(),
        Some("gp-primary-1")
    );
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
}

#[test]
fn feed_watermark_persists_monotonically_and_resets_on_group_change() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    assert_eq!(db.discovery.get_feed_watermark().unwrap(), None);

    // Non-positive group_id or post_id is ignored.
    db.discovery
        .set_feed_watermark(0, 100, 1_700_000_000)
        .unwrap();
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 0, 1_700_000_000)
        .unwrap();
    assert_eq!(db.discovery.get_feed_watermark().unwrap(), None);

    // Initial set succeeds.
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 5_000_000, 1_796_000_000)
        .unwrap();
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_000,
            posted_ts: 1_796_000_000,
        })
    );

    // Lower or equal post_id for same group does not regress.
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 4_999_999, 1_795_999_000)
        .unwrap();
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_000,
            posted_ts: 1_796_000_000,
        })
    );

    // Higher post_id for same group advances cleanly.
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 5_000_500, 1_796_001_000)
        .unwrap();
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_500,
            posted_ts: 1_796_001_000,
        })
    );

    // Switching group_id replaces the watermark cleanly even if post_id is lower.
    db.discovery
        .set_feed_watermark(1_000_000_000_000_001, 4_000_000, 1_795_500_000)
        .unwrap();
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 1_000_000_000_000_001,
            post_id: 4_000_000,
            posted_ts: 1_795_500_000,
        })
    );

    assert!(db.check_integrity().unwrap());
    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
}

#[test]
fn readonly_db_exposes_watch_discovery_helpers() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .ensure_runtime_album_for_uids("WatchAlb", &[String::from("u1")])
        .unwrap();
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 5_000_123, 1_796_000_000)
        .unwrap();
    db.discovery
        .add_pending(
            "u1",
            &["5000200"],
            &[PendingPhoto::new("pid_w1", "5000200", None, 0, 1)],
            &[PostRecord {
                post_id: "5000200".to_owned(),
                bid: Some("BidW".to_owned()),
                content: None,
                source: None,
                posted_at: Some("2026-12-02T10:00:00+08:00".to_owned()),
                posted_ts: Some(1_796_176_800.0),
                is_original: true,
                is_long_text: false,
                pic_count: 1,
                live_count: 0,
                status: Some(PostStatus::Pending),
            }],
        )
        .unwrap();

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_123,
            posted_ts: 1_796_000_000,
        })
    );
    assert!(ro.is_post_known("u1", "5000200").unwrap());
    assert!(!ro.is_post_known("u1", "5000999").unwrap());
    assert_eq!(ro.count_pending_photos(None).unwrap(), 1);
    assert_eq!(ro.count_pending_photos(Some("u1")).unwrap(), 1);
    assert_eq!(ro.count_pending_photos(Some("u2")).unwrap(), 0);
}

#[test]
fn photo_pid_post_queries_and_archive_restore_mutations_work() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photo_actions_db.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    let mut p_shared_1 = PhotoRecord::new("pid_shared", "post_a", PhotoStatus::Uploaded);
    p_shared_1.dedup_key = Some("dk_1".to_owned());
    p_shared_1.last_error = Some("archive:manual".to_owned());
    p_shared_1.taken_ts = Some(1_700_000_200.0);

    let mut p_other = PhotoRecord::new("pid_other", "post_a", PhotoStatus::Uploaded);
    p_other.dedup_key = Some("dk_2".to_owned());
    p_other.last_error = Some("custom_note".to_owned());
    p_other.taken_ts = Some(1_700_000_100.0);

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_a"],
            &[p_shared_1, p_other],
            Some("AlbOne"),
            &[PostRecord::new("post_a")],
        )
        .unwrap();

    let mut p_shared_2 = PhotoRecord::new("pid_shared", "post_b", PhotoStatus::Trashed);
    p_shared_2.dedup_key = Some("dk_shared_trash".to_owned());
    p_shared_2.last_error = Some("manual".to_owned());
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post_b"],
            &[p_shared_2],
            Some("AlbTwo"),
            &[PostRecord::new("post_b")],
        )
        .unwrap();

    assert_eq!(
        db.photos.find_uids_by_pid("pid_shared").unwrap(),
        vec!["u1".to_owned(), "u2".to_owned()]
    );
    assert_eq!(
        db.photos.find_uids_by_pid("pid_other").unwrap(),
        vec!["u1".to_owned()]
    );
    assert_eq!(
        db.photos.find_uids_by_pid("missing").unwrap(),
        Vec::<String>::new()
    );

    assert_eq!(
        db.photos.find_keys_by_post_id(None, "post_a").unwrap(),
        vec![
            ("u1".to_owned(), "pid_other".to_owned()),
            ("u1".to_owned(), "pid_shared".to_owned()),
        ]
    );
    assert_eq!(
        db.photos
            .find_keys_by_post_id(Some("u2"), "post_a")
            .unwrap(),
        Vec::<(String, String)>::new()
    );

    // Clear archive:* notes leaves non-archive notes untouched.
    assert_eq!(
        db.photos
            .clear_archived_notes_by_dedup_keys(&["dk_1", "dk_2"])
            .unwrap(),
        1
    );
    let d1 = db.query_photo_detail("u1", "pid_shared").unwrap().unwrap();
    assert_eq!(d1.item.last_error, None);
    let d2 = db.query_photo_detail("u1", "pid_other").unwrap().unwrap();
    assert_eq!(d2.item.last_error.as_deref(), Some("custom_note"));

    // Restore trashed regardless of note.
    assert_eq!(
        db.photos
            .restore_trashed_by_dedup_keys_any_note(&["dk_shared_trash"])
            .unwrap(),
        1
    );
    let d3 = db.query_photo_detail("u2", "pid_shared").unwrap().unwrap();
    assert_eq!(d3.item.status, "uploaded");
    assert_eq!(d3.item.last_error, None);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let page = ro
        .query_photos_by_post(
            &PhotoFilterParams {
                page: 1,
                per_page: 10,
                ..Default::default()
            },
            "post_a",
        )
        .unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].pid, "pid_shared");
    assert_eq!(page.items[1].pid, "pid_other");

    let filtered = ro
        .query_photos_by_post(
            &PhotoFilterParams {
                q: Some("note:custom"),
                page: 1,
                per_page: 10,
                ..Default::default()
            },
            "post_a",
        )
        .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.items[0].pid, "pid_other");
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
}

#[test]
fn album_lists_follow_vietnamese_alphabetical_order() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("album_order.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    for (name, uid) in [("Zed", "u1"), ("Âm", "u2"), ("alpha", "u3"), ("Đà", "u4")] {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
            .unwrap();
    }
    let configured: Vec<String> = db
        .albums
        .list_configured_albums()
        .unwrap()
        .into_iter()
        .map(|album| album.name)
        .collect();
    assert_eq!(configured, ["alpha", "Âm", "Đà", "Zed"]);
    db.close();

    let pooled: Vec<String> = ReadOnlyPool::new(&db_path)
        .query_albums()
        .unwrap()
        .into_iter()
        .map(|album| album.album_name)
        .collect();
    assert_eq!(pooled, ["alpha", "Âm", "Đà", "Zed"]);
}

#[test]
fn diff_index_updates_and_album_uid_lifecycle_preserve_parity() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("diff_parity.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();

    db.albums
        .upsert_album_entry(None, AlbumEntry::new("AlbA", vec!["u1".to_owned()]))
        .unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("AlbB", vec!["u2".to_owned()]))
        .unwrap();

    let mut p1 = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Pending);
    p1.taken_ts = Some(1_700_000_100.0);
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1"],
            &[p1],
            Some("AlbA"),
            &[PostRecord::new("post_1")],
        )
        .unwrap();

    db.photos
        .record_photo_failure(&PhotoFailureParams {
            uid: "u1",
            pid: "pid_1",
            post_id: "post_1",
            error: "HTTP 503 temporary",
            pic_idx: 1,
            total_pics: 1,
            ext: "jpg",
            taken_at: None,
            taken_ts: Some(1_700_000_100.0),
            live_video_url: None,
        })
        .unwrap();
    assert!(db.check_integrity().unwrap());

    let mut p1_up = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Uploaded);
    p1_up.taken_ts = Some(1_700_000_100.0);
    p1_up.photo_score = 92.5;
    p1_up.filename = Some("u1-post_1-i01.jpg".to_owned());
    p1_up.media_key = Some("mk_1".to_owned());
    p1_up.dedup_key = Some("dk_1".to_owned());
    p1_up.final_bytes = Some(4096);
    db.photos
        .record_batch_sync("u1", 2, &["post_1"], &[p1_up], Some("AlbA"), &[])
        .unwrap();
    assert!(db.check_integrity().unwrap());

    db.metadata
        .mark_captions_applied(&[("u1".to_owned(), "pid_1".to_owned())])
        .unwrap();
    db.metadata.set_photo_favorite("u1", "pid_1", true).unwrap();
    assert!(db.check_integrity().unwrap());

    // Archive note add -> clear -> trash -> restore -> migrate album -> wipe account.
    let mut notes = HashMap::new();
    notes.insert("dk_1".to_owned(), "archive:review".to_owned());
    assert_eq!(
        db.photos.mark_archived_notes_by_dedup_keys(&notes).unwrap(),
        1
    );
    assert_eq!(
        db.photos
            .clear_archived_notes_by_dedup_keys(&["dk_1"])
            .unwrap(),
        1
    );
    assert_eq!(db.photos.mark_trashed_by_dedup_keys(&notes).unwrap(), 1);
    assert_eq!(
        db.photos
            .restore_trashed_by_dedup_keys(&["dk_1"], "archive:review")
            .unwrap(),
        1
    );
    assert!(db.check_integrity().unwrap());

    // Reassign u1 to AlbB and remove placeholder album AlbC.
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("AlbC", vec!["u_placeholder".to_owned()]),
        )
        .unwrap();
    assert!(db.albums.remove_configured_album("AlbC").unwrap());
    assert!(db.albums.remove_configured_album("AlbA").unwrap());
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("AlbB", vec!["u2".to_owned(), "u1".to_owned()]),
        )
        .unwrap();
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.albums.album_uploaded_count("AlbB").unwrap(), 1);

    assert!(db.discovery.wipe_account("u1").unwrap().is_some());
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.albums.album_uploaded_count("AlbB").unwrap(), 0);
}

#[test]
fn missing_indexes_rebuild_on_demand_and_queries_stay_correct() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("legacy_backfill.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let mut rec = PhotoRecord::new("pid_legacy", "post_legacy", PhotoStatus::Uploaded);
    rec.taken_ts = Some(1_700_000_000.0);
    rec.photo_score = 77.0;
    rec.filename = Some("Legacy_File.JPG".to_owned());
    rec.last_error = Some("archive:old".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_legacy"],
            &[rec],
            Some("LegacyAlb"),
            &[PostRecord::new("post_legacy")],
        )
        .unwrap();
    db.close();

    // Drop three indexes outright; SQLite answers from scans, so reads stay correct.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch(
        "DROP INDEX idx_photos_note; DROP INDEX idx_photos_score_sort; DROP INDEX idx_users_album;",
    )
    .unwrap();
    drop(raw);

    let pool = ReadOnlyPool::new(&db_path);
    let hit = pool
        .query_photos(&PhotoFilterParams {
            q: Some("archive"),
            order: PhotoSortOrder::Score,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hit.total, 1);
    assert_eq!(hit.items[0].pid, "pid_legacy");

    let reopened = SyncDatabase::open(&db_path).unwrap();
    assert!(reopened.check_integrity().unwrap());
    assert_eq!(reopened.rebuild_photos_indexes().unwrap(), 1);
    assert!(reopened.check_integrity().unwrap());
    reopened.close();

    let raw = raw_sqlite(&db_path);
    assert!(sqlite_index_exists(&raw, "idx_photos_note"));
    assert!(sqlite_index_exists(&raw, "idx_photos_score_sort"));
    assert!(sqlite_index_exists(&raw, "idx_users_album"));
    drop(raw);

    let hit = pool
        .query_photos(&PhotoFilterParams {
            q: Some("archive"),
            order: PhotoSortOrder::Score,
            page: 1,
            per_page: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hit.total, 1);
    assert_eq!(hit.items[0].pid, "pid_legacy");

    assert_eq!(
        SyncDatabase::rebuild_photos_indexes_at(&db_path).unwrap(),
        1
    );
    assert!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .check_integrity()
            .unwrap()
    );
}

#[expect(clippy::unwrap_used, reason = "test parity helper")]
fn assert_sort_cursor_parity(pool: &ReadOnlyPool, order: PhotoSortOrder, album: Option<&str>) {
    let full = pool
        .query_photos(&PhotoFilterParams {
            album,
            order,
            page: 1,
            per_page: 20,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(full.total, 8);
    let expected: Vec<String> = full
        .items
        .iter()
        .map(|i| format!("{}:{}", i.uid, i.pid))
        .collect();

    if order == PhotoSortOrder::Oldest {
        assert_eq!(expected[0], "u2:u2_t050_s0");
        assert_eq!(expected[1], "u1:u1_t100_s50");
        assert!(expected[6..].iter().all(|k| k.contains("null")));
    }
    if order == PhotoSortOrder::Score {
        assert_eq!(expected[0], "u2:u2_t250_s95");
        assert_eq!(expected[1], "u1:u1_t300_s90");
        assert_eq!(expected[2], "u2:u2_t150_s50");
        assert_eq!(expected[3], "u1:u1_t100_s50");
        assert_eq!(expected[4], "u2:u2_null_s10");
    }

    let mut offset_collected = Vec::new();
    let mut boundaries = Vec::new();
    for page_num in 1..=4 {
        let res = pool
            .query_photos_with_cursor(
                &PhotoFilterParams {
                    album,
                    order,
                    page: page_num,
                    per_page: 2,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
        offset_collected.extend(
            res.page
                .items
                .iter()
                .map(|i| format!("{}:{}", i.uid, i.pid)),
        );
        boundaries.push(res.boundary.unwrap());
    }
    assert_eq!(
        offset_collected, expected,
        "offset parity failed for {order:?} {album:?}"
    );

    for idx in 0..3 {
        let next_res = pool
            .query_photos_with_cursor(
                &PhotoFilterParams {
                    album,
                    order,
                    page: (idx + 2) as i64,
                    per_page: 2,
                    ..Default::default()
                },
                Some(8),
                Some(PhotoCursorHint {
                    direction: PhotoCursorDirection::After,
                    key: &boundaries[idx].last,
                }),
            )
            .unwrap();
        let got: Vec<String> = next_res
            .page
            .items
            .iter()
            .map(|i| format!("{}:{}", i.uid, i.pid))
            .collect();
        assert_eq!(got, expected[(idx + 1) * 2..(idx + 2) * 2]);
    }
    for idx in (1..4).rev() {
        let prev_res = pool
            .query_photos_with_cursor(
                &PhotoFilterParams {
                    album,
                    order,
                    page: idx as i64,
                    per_page: 2,
                    ..Default::default()
                },
                Some(8),
                Some(PhotoCursorHint {
                    direction: PhotoCursorDirection::Before,
                    key: &boundaries[idx].first,
                }),
            )
            .unwrap();
        let got: Vec<String> = prev_res
            .page
            .items
            .iter()
            .map(|i| format!("{}:{}", i.uid, i.pid))
            .collect();
        assert_eq!(got, expected[(idx - 1) * 2..idx * 2]);
    }
}

#[test]
fn photos_sort_oldest_score_reverse_and_cursor_parity() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("sort_cursor.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("MultiAlb", vec!["u1".to_owned(), "u2".to_owned()]),
        )
        .unwrap();

    let mk = |pid: &str, st: PhotoStatus, taken: Option<f64>, score: f64| {
        let mut r = PhotoRecord::new(pid, "post_1", st);
        r.taken_ts = taken;
        r.photo_score = score;
        r
    };

    let u1_rows = vec![
        mk("u1_t300_s90", PhotoStatus::Uploaded, Some(300.0), 90.0),
        mk("u1_t100_s50", PhotoStatus::Uploaded, Some(100.0), 50.0),
        mk("u1_null_s0", PhotoStatus::Pending, None, 0.0),
        mk("u1_t200_s0", PhotoStatus::NoFace, Some(200.0), 0.0),
    ];
    let u2_rows = vec![
        mk("u2_t250_s95", PhotoStatus::Uploaded, Some(250.0), 95.0),
        mk("u2_t150_s50", PhotoStatus::Uploaded, Some(150.0), 50.0),
        mk("u2_t050_s0", PhotoStatus::Trashed, Some(50.0), 0.0),
        mk("u2_null_s10", PhotoStatus::Uploaded, None, 10.0),
    ];
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1"],
            &u1_rows,
            Some("MultiAlb"),
            &[PostRecord::new("post_1")],
        )
        .unwrap();
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post_1"],
            &u2_rows,
            Some("MultiAlb"),
            &[PostRecord::new("post_1")],
        )
        .unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    for order in [
        PhotoSortOrder::Newest,
        PhotoSortOrder::Oldest,
        PhotoSortOrder::Uploads,
        PhotoSortOrder::Score,
    ] {
        for album in [None, Some("MultiAlb")] {
            assert_sort_cursor_parity(&pool, order, album);
        }
    }
}

#[test]
fn photos_note_search_is_case_and_diacritic_insensitive() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("hybrid_search.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let mut r1 = PhotoRecord::new(
        "001SyntheticPid000001",
        "5371963172455423",
        PhotoStatus::Uploaded,
    );
    r1.taken_ts = Some(200.0);
    r1.filename = Some("AlbumMau_Portrait_01.JPG".to_owned());
    r1.last_error = Some("Album Mẫu".to_owned());
    let mut r2 = PhotoRecord::new("other_pid_2", "5371963172455499", PhotoStatus::Trashed);
    r2.taken_ts = Some(100.0);
    r2.last_error = Some("Archive:ManualReview".to_owned());
    let mut r3 = PhotoRecord::new(
        "prefix_1234567890_pid",
        "5371963172455501",
        PhotoStatus::Uploaded,
    );
    r3.taken_ts = Some(150.0);
    r3.filename = Some("1234567890_cover.jpg".to_owned());
    let mut r4 = PhotoRecord::new("mid_match_pid", "9991234567890888", PhotoStatus::Uploaded);
    r4.taken_ts = Some(140.0);
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &[
                "5371963172455423",
                "5371963172455499",
                "5371963172455501",
                "9991234567890888",
            ],
            &[r1, r2, r3, r4],
            Some("AlbSearch"),
            &[
                PostRecord::new("5371963172455423"),
                PostRecord::new("5371963172455499"),
                PostRecord::new("5371963172455501"),
                PostRecord::new("9991234567890888"),
            ],
        )
        .unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    let search = |q: &str| {
        pool.query_photos(&PhotoFilterParams {
            q: Some(q),
            per_page: 18,
            ..Default::default()
        })
        .unwrap()
        .items
        .into_iter()
        .map(|item| (item.uid, item.pid))
        .collect::<Vec<_>>()
    };

    // Note substring search is case- and diacritic-insensitive.
    assert_eq!(
        search("album mau"),
        vec![("u1".to_owned(), "001SyntheticPid000001".to_owned())]
    );
    assert_eq!(
        search("manual"),
        vec![("u1".to_owned(), "other_pid_2".to_owned())]
    );
    assert_eq!(
        search("note:MANUAL"),
        vec![("u1".to_owned(), "other_pid_2".to_owned())]
    );

    // Free text is note-only: pid, post_id and filename fragments no longer match.
    assert_eq!(search("001syntheticpid0"), Vec::<(String, String)>::new());
    assert_eq!(search("999123"), Vec::<(String, String)>::new());
    assert_eq!(search("portrait_01"), Vec::<(String, String)>::new());

    // Post ID lookup stays available through its dedicated index.
    assert_eq!(
        pool.query_photo_keys_by_post_id(None, "5371963172455499")
            .unwrap(),
        vec![("u1".to_owned(), "other_pid_2".to_owned())]
    );
}

#[test]
fn pending_displaced_trash_targets_and_finalize_displaced_trash() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("displaced_trash.sqlite3")).unwrap();

    let mut p1 = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Uploaded);
    p1.dedup_key = Some("dk_1".to_owned());
    let mut p2 = PhotoRecord::new("pid_2", "post_2", PhotoStatus::Uploaded);
    p2.dedup_key = Some("dk_2".to_owned());
    let mut p3_concurrent = PhotoRecord::new("pid_3", "post_3", PhotoStatus::Uploaded);
    p3_concurrent.dedup_key = Some("dk_1".to_owned());
    p3_concurrent.media_key = Some("mk_3".to_owned());

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1", "post_2", "post_3"],
            &[p1, p2, p3_concurrent],
            Some("Alb"),
            &[
                PostRecord::new("post_1"),
                PostRecord::new("post_2"),
                PostRecord::new("post_3"),
            ],
        )
        .unwrap();
    let _pick = db.albums.set_cover_pick("u1", "pid_3").unwrap().unwrap();

    let pending_note =
        format!("{DISPLACED_TRASH_PENDING_PREFIX}Replaced by higher-quality duplicate in Alb");
    assert_eq!(
        db.photos
            .mark_replaced_batch(&[("u1", "pid_1"), ("u1", "pid_2")], &pending_note)
            .unwrap(),
        2
    );

    let mut pending = db.photos.pending_displaced_trash_targets().unwrap();
    pending.sort();
    assert_eq!(
        pending,
        vec![
            ("u1".to_owned(), "pid_1".to_owned(), "dk_1".to_owned()),
            ("u1".to_owned(), "pid_2".to_owned(), "dk_2".to_owned()),
        ]
    );

    let trashed_notes = HashMap::from([("dk_1".to_owned(), "Displaced in Alb".to_owned())]);
    let settled = vec!["dk_1".to_owned(), "dk_2".to_owned()];
    let updated = db
        .photos
        .finalize_displaced_trash(&trashed_notes, &settled)
        .unwrap();
    assert_eq!(updated, 3);
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        Vec::<(String, String, String)>::new()
    );

    let d1 = db.query_photo_detail("u1", "pid_1").unwrap().unwrap().item;
    assert_eq!(d1.status, "duplicate");
    assert_eq!(
        d1.last_error.as_deref(),
        Some("Replaced by higher-quality duplicate in Alb")
    );

    let d2 = db.query_photo_detail("u1", "pid_2").unwrap().unwrap().item;
    assert_eq!(d2.status, "duplicate");
    assert_eq!(
        d2.last_error.as_deref(),
        Some("Replaced by higher-quality duplicate in Alb")
    );

    let d3 = db.query_photo_detail("u1", "pid_3").unwrap().unwrap().item;
    assert_eq!(d3.status, "trashed");
    assert_eq!(d3.last_error.as_deref(), Some("Displaced in Alb"));
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
}

#[test]
fn pending_head_sees_new_work_and_drain_on_a_sibling_uid() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("pending_head.sqlite3")).unwrap();
    let album = db
        .albums
        .ensure_runtime_album_for_uids("Album", &["u1".to_owned(), "u2".to_owned()])
        .unwrap();
    let peek = || {
        db.discovery
            .peek_album_pending_head_filtered(album, &[], None, None)
            .unwrap()
    };
    assert!(peek().is_none());

    db.discovery
        .add_pending(
            "u2",
            &["post"],
            &[PendingPhoto::new("pid", "post", None, 1, 1)],
            &[PostRecord::new("post")],
        )
        .unwrap();
    let allowed = ["u1".to_owned()];
    for scope in [allowed.as_slice(), &[]] {
        assert!(
            db.discovery
                .peek_album_pending_head_filtered(album, &[], None, Some(scope))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.discovery
                .collect_album_pending_chunk_filtered(album, 10, &[], None, Some(scope))
                .unwrap(),
            []
        );
    }
    let head = peek().unwrap();
    assert_eq!(head.uid, "u2");
    assert_eq!(head.post_id, "post");
    assert_eq!(head.photo_count, 1);

    let in_flight = HashSet::from([(head.uid, head.post_id)]);
    assert!(
        db.discovery
            .peek_album_pending_head_filtered(album, &[&in_flight], None, None)
            .unwrap()
            .is_none()
    );
    let settled = PhotoRecord::new("pid", "post", PhotoStatus::Duplicate);
    db.photos
        .record_batch_sync("u2", 1, &["post"], &[settled], None, &[])
        .unwrap();
    assert!(peek().is_none());
}

#[test]
fn legacy_watch_marker_grants_only_the_exact_pending_uid_pid_until_requeue() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("legacy-watch.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let album = db
        .albums
        .ensure_runtime_album_for_uids("Album", &["u1".to_owned(), "u2".to_owned()])
        .unwrap();
    for uid in ["u1", "u2"] {
        db.discovery
            .add_pending(
                uid,
                &["post"],
                &[
                    PendingPhoto::new("late", "post", None, 1, 2),
                    PendingPhoto::new("sibling", "post", None, 2, 2),
                ],
                &[],
            )
            .unwrap();
    }
    // Identity only: the old destination no longer matches, and a half-attached PID may have a key.
    let conn = raw_sqlite(&path);
    conn.execute_batch(
        "INSERT INTO meta (key, value) VALUES ('watch_add_only:' || json_array('u1','late'), '[99,\"obsolete\",null,null,\"obsolete\"]');
         UPDATE photos SET media_key = 'checkpoint' WHERE uid = 'u1' AND pid = 'late';"
    ).unwrap();
    drop(conn);
    let ro = db.read_view();
    assert_eq!(
        ro.pending_watch_uids(0).unwrap(),
        HashSet::from(["u1".to_owned()])
    );
    assert!(ro.pending_watch_uids(-1).unwrap().is_empty());
    assert!(ro.pending_retry_uids(3).unwrap().is_empty());
    for limit in [0, -1] {
        let filter = HashMap::from(
            ["u1", "u2"].map(|uid| (uid.to_owned(), w2g_db::PendingAttempts::retries(limit))),
        );
        let head = db
            .discovery
            .peek_album_pending_head_filtered(album, &[], Some(&filter), None)
            .unwrap();
        let chunk = db
            .discovery
            .collect_album_pending_chunk_filtered(album, 10, &[], Some(&filter), None)
            .unwrap();
        if limit < 0 {
            assert!(head.is_none());
            assert_eq!(chunk, []);
        } else {
            let head = head.unwrap();
            assert_eq!((head.uid.as_str(), head.photo_count), ("u1", 1));
            assert_eq!(chunk.len(), 1);
            assert_eq!(chunk[0].1.len(), 1);
            assert_eq!(chunk[0].1[0].pid, "late");
        }
    }

    // A terminal row left by an older binary can still have its marker. A manual requeue is not a new Watch submission.
    raw_sqlite(&path)
        .execute(
            "UPDATE photos SET status = 'no_face' WHERE uid = 'u1' AND pid = 'late'",
            [],
        )
        .unwrap();
    assert!(ro.pending_watch_uids(0).unwrap().is_empty());
    db.photos
        .requeue_photos_by_status(PhotoStatus::NoFace, None, Some("u1"), false)
        .unwrap();
    assert!(ro.pending_watch_uids(0).unwrap().is_empty());

    let conn = raw_sqlite(&path);
    conn.execute(
        "INSERT INTO meta VALUES('watch_first_attempt:' || json_array('u1','sibling'), '1')",
        [],
    )
    .unwrap();
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &[PhotoRecord::new("sibling", "post", PhotoStatus::NoFace)],
            None,
            &[],
        )
        .unwrap();
    // Neither requeue nor a settled first attempt leaves provenance behind.
    let markers: i64 = conn
        .query_row(
            "SELECT count(*) FROM meta WHERE key IN ('watch_add_only:' || json_array('u1','late'),
         'watch_first_attempt:' || json_array('u1','sibling'))",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(markers, 0);
}

#[test]
fn filtered_pending_queue_uses_the_same_attempt_ranges_for_ranking_and_selection() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("filtered_pending.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids("Alb", &[String::from("u1"), String::from("u2")])
        .unwrap();

    let post_with_ts = |id: &str, ts: f64| {
        let mut p = PostRecord::new(id);
        p.posted_ts = Some(ts);
        p
    };
    db.discovery
        .add_pending(
            "u1",
            &["p_failed", "p_mixed"],
            &[
                PendingPhoto::new("pid_failed_only", "p_failed", None, 1, 1),
                PendingPhoto::new("pid_mixed_fresh", "p_mixed", None, 1, 2),
                PendingPhoto::new("pid_mixed_retrying", "p_mixed", None, 2, 2),
            ],
            &[
                post_with_ts("p_failed", 300.0),
                post_with_ts("p_mixed", 200.0),
            ],
        )
        .unwrap();
    db.discovery
        .add_pending(
            "u2",
            &["p_fresh"],
            &[PendingPhoto::new("pid_u2_fresh", "p_fresh", None, 1, 1)],
            &[post_with_ts("p_fresh", 100.0)],
        )
        .unwrap();

    for (pid, post_id) in [
        ("pid_failed_only", "p_failed"),
        ("pid_mixed_retrying", "p_mixed"),
    ] {
        let params = PhotoFailureParams {
            uid: "u1",
            pid,
            post_id,
            pic_idx: 1,
            total_pics: 1,
            ext: ".jpg",
            taken_at: None,
            taken_ts: None,
            error: "transient 500",
            live_video_url: None,
        };
        db.photos.record_photo_failure(&params).unwrap();
    }

    let head = |filter: Option<&w2g_db::PendingAttemptsByUid>| {
        db.discovery
            .peek_album_pending_head_filtered(album_num, &[], filter, None)
            .unwrap()
            .unwrap()
    };
    let pids = |filter: &w2g_db::PendingAttemptsByUid| {
        db.discovery
            .collect_album_pending_chunk_filtered(album_num, 10, &[], Some(filter), None)
            .unwrap()
            .into_iter()
            .flat_map(|(_, photos)| photos.into_iter().map(|p| p.pid))
            .collect::<Vec<_>>()
    };
    assert_eq!(head(None).post_id, "p_failed");

    let fresh = HashMap::from(
        [("u1", "p_mixed"), ("u2", "p_fresh")].map(|(uid, post_id)| {
            (
                uid.to_owned(),
                w2g_db::PendingAttempts {
                    max_attempts: 0,
                    fresh_posts: HashSet::from([post_id.to_owned()]),
                },
            )
        }),
    );
    let filtered_head = head(Some(&fresh));
    assert_eq!(filtered_head.post_id, "p_mixed");
    assert_eq!(filtered_head.photo_count, 1);
    assert_eq!(pids(&fresh), ["pid_mixed_fresh", "pid_u2_fresh"]);

    // A different watch submission on u1 must not pull in p_mixed's untouched photo.
    let mut other_post = fresh;
    other_post.get_mut("u1").unwrap().fresh_posts = HashSet::from(["other".to_owned()]);
    assert_eq!(head(Some(&other_post)).post_id, "p_fresh");
    assert_eq!(pids(&other_post), ["pid_u2_fresh"]);

    let retries = HashMap::from([("u1".to_owned(), w2g_db::PendingAttempts::retries(1))]);
    assert_eq!(head(Some(&retries)).post_id, "p_failed");
    assert_eq!(pids(&retries), ["pid_failed_only", "pid_mixed_retrying"]);

    // Counts via both SyncDatabase and ReadOnlyDb reflect filtered vs unfiltered pending totals.
    let both: &[&str] = &["u1", "u2"];
    let single: &[&str] = &["u1"];
    let cases = [
        (both, None, None, 4),
        (both, Some(0), None, 2),
        (single, Some(0), None, 1),
        (both, Some(1), None, 4),
        (both, Some(0), Some(1), 1),
    ];
    for (uids, max_att, cap, expected) in cases {
        let rw_got = db
            .discovery
            .count_pending_photos_for_uids_filtered(uids, max_att, cap)
            .unwrap();
        assert_eq!(rw_got, expected);
    }

    db.close();
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.pending_retry_uids(1).unwrap(),
        HashSet::from(["u1".to_owned()])
    );
    assert!(ro.pending_retry_uids(0).unwrap().is_empty());
    for (uids, max_att, cap, expected) in cases {
        let ro_got = ro
            .count_pending_photos_for_uids_filtered(uids, max_att, cap)
            .unwrap();
        assert_eq!(ro_got, expected);
    }
}

#[test]
fn requeue_photos_by_status_updates_counters_posts_and_scopes() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("AlbumA", "aid_a").unwrap();
    db.albums.set_album_id("AlbumB", "aid_b").unwrap();

    db.discovery
        .record_discovery_page(
            "u1",
            &["p1"],
            &[
                PendingPhoto::new(
                    "pid_nf1",
                    "p1",
                    Some("2026-05-01T10:00:00".to_owned()),
                    1,
                    2,
                ),
                PendingPhoto::new(
                    "pid_up1",
                    "p1",
                    Some("2026-05-01T10:00:01".to_owned()),
                    2,
                    2,
                ),
            ],
            None,
            false,
            &[],
        )
        .unwrap();
    db.discovery
        .record_discovery_page(
            "u2",
            &["p2"],
            &[PendingPhoto::new(
                "pid_nf2",
                "p2",
                Some("2026-05-02T10:00:00".to_owned()),
                1,
                1,
            )],
            None,
            false,
            &[],
        )
        .unwrap();

    let mut nf1 = PhotoRecord::new("pid_nf1", "p1", PhotoStatus::NoFace);
    nf1.face_confidence = Some(0.75);
    nf1.face_count = Some(0);
    let mut up1 = PhotoRecord::new("pid_up1", "p1", PhotoStatus::Uploaded);
    up1.media_key = Some("mk1".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[nf1, up1], Some("AlbumA"), &[])
        .unwrap();

    let nf2 = PhotoRecord::new("pid_nf2", "p2", PhotoStatus::NoFace);
    db.photos
        .record_batch_sync("u2", 1, &["p2"], &[nf2], Some("AlbumB"), &[])
        .unwrap();

    for rejected in [
        PhotoStatus::Uploaded,
        PhotoStatus::Trashed,
        PhotoStatus::Pending,
    ] {
        assert!(matches!(
            db.photos
                .requeue_photos_by_status(rejected, None, None, false),
            Err(DbError::InvalidInput(_))
        ));
    }

    let assert_requeue =
        |album: Option<&str>, uid: Option<&str>, dry: bool, exp: (usize, usize, usize, usize)| {
            let res = db
                .photos
                .requeue_photos_by_status(PhotoStatus::NoFace, album, uid, dry)
                .unwrap();
            assert_eq!(
                (
                    res.matched,
                    res.requeued,
                    res.affected_uids,
                    res.affected_posts
                ),
                exp
            );
        };
    assert_requeue(None, None, true, (2, 0, 2, 0));
    assert_requeue(Some("AlbumA"), None, false, (1, 1, 1, 1));
    let stats = db.get_stats().unwrap();
    assert_eq!(
        (
            stats.photos_by_status.get("pending").copied(),
            stats.photos_by_status.get("no_face").copied(),
            stats.photos_by_status.get("uploaded").copied(),
            stats.pending_posts,
        ),
        (Some(1), Some(1), Some(1), 1)
    );
    assert_requeue(None, Some("u2"), false, (1, 1, 1, 1));

    let stats = db.get_stats().unwrap();
    assert_eq!(stats.photos_by_status.get("pending").copied(), Some(2));
    assert_eq!(stats.photos_by_status.get("no_face").copied(), None);
    assert_eq!(stats.pending_posts, 2);
    assert!(db.check_integrity().unwrap());
}

#[test]
fn backfill_only_updates_missing_boxes_on_previously_detected_faces() {
    use w2g_db::photos::PhotoFaceBox;

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let mut uploaded = PhotoRecord::new("old", "p1", PhotoStatus::Uploaded);
    uploaded.face_count = Some(1);
    uploaded.face_confidence = Some(0.97);
    uploaded.media_key = Some("media".to_owned());
    uploaded.photo_score = 87.0;
    let mut empty = PhotoRecord::new("empty", "p1", PhotoStatus::NoFace);
    empty.face_count = Some(0);
    db.photos
        .record_batch_sync(
            "u",
            1,
            &["p1"],
            &[uploaded, empty],
            None,
            &[PostRecord::new("p1")],
        )
        .unwrap();
    let face = |pid: &str, x| PhotoFaceBox {
        uid: "u".to_owned(),
        pid: pid.to_owned(),
        bounds: (x, 0.1, 0.3, 0.4),
    };
    let detail = || db.query_photo_detail("u", "old").unwrap().unwrap();
    let before = detail();
    assert!(before.item.has_faces);
    let saved = db
        .photos
        .backfill_face_boxes(vec![
            face("empty", 0.2),
            face("old", f64::NAN),
            face("old", 0.2),
            face("old", 0.6),
        ])
        .unwrap();
    assert_eq!(saved, [face("old", 0.2)]);
    let mut after = detail();
    assert_eq!(after.item.face_box_norm.take(), Some(saved[0].bounds));
    assert_eq!(
        serde_json::to_value(after).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert!(
        !db.query_photo_detail("u", "empty")
            .unwrap()
            .unwrap()
            .item
            .has_faces
    );
    assert!(db.check_integrity().unwrap());
}

#[test]
fn face_box_tracks_screening_and_clears_on_requeue() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let pool = ReadOnlyPool::new(&path);
    let write = |photo| {
        db.photos
            .record_batch_sync("u1", 1, &["p1"], &[photo], None, &[PostRecord::new("p1")])
    };
    let read = || {
        pool.query_photos(&PhotoFilterParams::default())
            .unwrap()
            .items[0]
            .face_box_norm
    };
    let mut group = PhotoRecord::new("pid", "p1", PhotoStatus::MultiFace);
    group.face_count = Some(2);
    group.face_confidence = Some(0.95);
    group.face_box_norm = Some((0.6, 0.1, 0.2, 0.35));
    write(group.clone()).unwrap();
    assert_eq!(read(), group.face_box_norm);
    write(PhotoRecord::new("pid", "p1", PhotoStatus::MultiFace)).unwrap();
    assert_eq!(read(), group.face_box_norm);

    let mut no_face = PhotoRecord::new("pid", "p1", PhotoStatus::NoFace);
    no_face.face_count = Some(0);
    write(no_face).unwrap();
    assert_eq!(read(), None);
    let mut invalid = group.clone();
    invalid.face_box_norm = Some((0.6, f64::NAN, 0.2, 0.35));
    write(invalid).unwrap();
    assert_eq!(read(), None);
    write(group.clone()).unwrap();
    assert_eq!(read(), group.face_box_norm);
    db.photos
        .requeue_photos_by_status(PhotoStatus::MultiFace, None, None, false)
        .unwrap();
    let stale = w2g_db::photos::PhotoFaceBox {
        uid: "u1".to_owned(),
        pid: "pid".to_owned(),
        bounds: group.face_box_norm.unwrap(),
    };
    assert_eq!(db.photos.backfill_face_boxes(vec![stale]).unwrap(), []);
    assert_eq!(read(), None);
}

#[test]
fn requeue_duplicate_skips_displaced_uploaded_rows() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("AlbumA", "aid_a").unwrap();

    db.discovery
        .record_discovery_page(
            "u1",
            &["p1"],
            &[
                PendingPhoto::new(
                    "p_dup_fresh",
                    "p1",
                    Some("2026-05-01T10:00:00".to_owned()),
                    1,
                    2,
                ),
                PendingPhoto::new("p_disp", "p1", Some("2026-05-01T10:00:01".to_owned()), 2, 2),
            ],
            None,
            false,
            &[],
        )
        .unwrap();

    let fresh_dup = PhotoRecord::new("p_dup_fresh", "p1", PhotoStatus::Duplicate);
    let mut disp = PhotoRecord::new("p_disp", "p1", PhotoStatus::Uploaded);
    disp.media_key = Some("mk_disp".to_owned());
    disp.dedup_key = Some("dk_disp".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[fresh_dup, disp], Some("AlbumA"), &[])
        .unwrap();
    assert!(
        db.photos
            .mark_replaced("u1", "p_disp", "trash-pending:replaced by better copy")
            .unwrap()
    );

    let dry = db
        .photos
        .requeue_photos_by_status(PhotoStatus::Duplicate, None, None, true)
        .unwrap();
    assert_eq!(dry.matched, 1);
    assert_eq!(dry.requeued, 0);

    let live = db
        .photos
        .requeue_photos_by_status(PhotoStatus::Duplicate, None, None, false)
        .unwrap();
    assert_eq!(live.matched, 1);
    assert_eq!(live.requeued, 1);

    let fresh_after = db.query_photo_detail("u1", "p_dup_fresh").unwrap().unwrap();
    assert_eq!(fresh_after.item.status, "pending");
    let disp_after = db.query_photo_detail("u1", "p_disp").unwrap().unwrap();
    assert_eq!(disp_after.item.status, "duplicate");
    assert_eq!(
        disp_after.item.last_error.as_deref(),
        Some("trash-pending:replaced by better copy")
    );
    assert_eq!(disp_after.media_key.as_deref(), Some("mk_disp"));
    assert_eq!(disp_after.dedup_key.as_deref(), Some("dk_disp"));
    assert!(disp_after.item.uploaded_at.is_some());
    assert!(db.check_integrity().unwrap());
}

#[test]
fn exact_memory_path_opens_fresh_and_existing_only_refuses() {
    const CHILD: &str = "W2G_TEST_MEMORY_PATH_CHILD";
    let path = Path::new(":memory:");
    if std::env::var_os(CHILD).is_some() {
        let db = SyncDatabase::open(path).unwrap();
        assert_eq!(db.db_path, path);
        db.albums.set_album_id("Synthetic", "memory").unwrap();
        assert_eq!(
            db.albums.get_album_id("Synthetic").unwrap().as_deref(),
            Some("memory")
        );
        assert!(db.check_integrity().unwrap());
        assert!(matches!(
            SyncDatabase::open_existing(path),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            SyncDatabase::open_existing_for_upgrade(path),
            Err(DbError::NotFound(_))
        ));
        db.close();
        let fresh = SyncDatabase::open(path).unwrap();
        assert_eq!(fresh.albums.get_album_id("Synthetic").unwrap(), None);
        fresh.close();
        return;
    }

    let dir = TempDir::new().unwrap();
    let run_probe = || {
        let probe = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("exact_memory_path_opens_fresh_and_existing_only_refuses")
            .arg("--nocapture")
            .current_dir(dir.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "memory database probe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        assert!(String::from_utf8_lossy(&probe.stdout).contains("1 passed"));
    };
    run_probe();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    #[cfg(unix)]
    {
        // Unlike Windows, Unix permits a literal file with SQLite's reserved name.
        let literal = dir.path().join(path);
        fs::write(&literal, b"not a database").unwrap();
        run_probe();
        assert_eq!(fs::read(&literal).unwrap(), b"not a database");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn open_refuses_zero_byte_existing_database() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("truncated.sqlite3");
    fs::write(&db_path, b"").unwrap();

    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::Corrupt(msg)) if msg.contains("empty")
    ));
    assert_eq!(fs::metadata(&db_path).unwrap().len(), 0);
}

#[test]
fn non_sqlite_existing_files_are_refused_without_initializing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("not-sqlite");
    for bytes in [b"x".as_slice(), b"not a SQLite database", &[0; 512]] {
        fs::write(&path, bytes).unwrap();
        assert!(
            matches!(SyncDatabase::open(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
        );
        assert!(
            matches!(SyncDatabase::open_existing(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
        );
        assert!(
            matches!(SyncDatabase::open_existing_for_upgrade(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!dir.path().join("not-sqlite-wal").exists());
        assert!(!dir.path().join("not-sqlite-shm").exists());
    }
}

#[test]
fn existing_database_path_must_be_regular_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("not-a-file");
    fs::create_dir_all(&path).unwrap();
    assert!(
        matches!(SyncDatabase::open(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
    );
    assert!(
        matches!(SyncDatabase::open_existing(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
    );
    assert!(
        matches!(SyncDatabase::open_existing_for_upgrade(&path), Err(DbError::SchemaVersion(msg)) if msg.contains("not a SQLite database"))
    );
    assert!(path.is_dir());
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn open_existing_never_creates_missing_database() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing.sqlite3");
    assert!(matches!(
        SyncDatabase::open_existing(&missing),
        Err(DbError::NotFound(_))
    ));
    assert!(!missing.exists());

    let db = SyncDatabase::open(&missing).unwrap();
    db.close();
    assert!(SyncDatabase::open_existing(&missing).is_ok());
}

#[test]
fn watch_queue_keeps_account_identity_and_exact_expiry_across_reopen() {
    const NOW: i64 = 100_000;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("watch.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let uids: HashSet<_> = ["u1", "u2", "unconfigured"].map(str::to_owned).into();
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("Watch", vec!["u1".into(), "u2".into()]),
        )
        .unwrap();
    for (uid, post, posted_at) in [
        ("u1", "shared", NOW - 7200),
        ("u2", "shared", NOW),
        ("u2", "another", NOW),
        ("u1", "too-old", NOW - 7201),
        ("u1", "future", NOW + 1),
        ("unconfigured", "shared", NOW),
    ] {
        let mut metadata = PostRecord::new(post);
        metadata.posted_ts = Some(posted_at as f64);
        assert_eq!(
            db.discovery
                .add_watch_discovery(
                    uid,
                    &metadata,
                    &[PendingPhoto::new(post, post, None, 1, 1)],
                    NOW
                )
                .unwrap(),
            Some(1)
        );
    }
    drop(db);
    let db = SyncDatabase::open_existing(&path).unwrap();
    let due = |now| db.read_view().due_watch_rechecks(&uids, now, 10).unwrap();
    assert_eq!(due(NOW + 1799), []);
    let tickets = due(NOW + 1800);
    let keys: HashSet<_> = tickets
        .iter()
        .map(|t| (t.uid.as_str(), t.post_id.as_str()))
        .collect();
    assert_eq!(
        keys,
        HashSet::from([("u1", "shared"), ("u2", "shared"), ("u2", "another")])
    );
    let ticket = tickets.iter().find(|t| t.uid == "u1").unwrap();
    assert!(db.discovery.wipe_account("u2").unwrap().is_some());
    assert_eq!(due(NOW + 10_799).as_slice(), std::slice::from_ref(ticket));
    assert_eq!(due(NOW + 10_800), []);
    assert!(
        db.discovery
            .claim_watch_recheck(ticket, NOW + 10_800)
            .unwrap()
            .is_none()
    );
    let claimed = db
        .discovery
        .claim_watch_recheck(ticket, NOW + 1800)
        .unwrap()
        .unwrap();
    // A retry falling exactly on expiration must never become eligible.
    db.discovery
        .commit_watch_recheck(&claimed, &[], NOW + 1800, Some(9000))
        .unwrap();
    assert_eq!(due(NOW + 10_799), []);
    assert!(
        db.discovery
            .claim_watch_recheck(&claimed, NOW + 2400)
            .unwrap()
            .is_none()
    );
}

#[test]
fn watch_recheck_persists_only_new_photos_for_its_claimed_post() {
    const NOW: i64 = 100_000;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("late-photos.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Watch", vec!["u1".into()]))
        .unwrap();
    let mut post = PostRecord::new("watched");
    post.posted_ts = Some(NOW as f64);
    let photo = |pid: &str, post_id: &str| PendingPhoto::new(pid, post_id, None, 1, 1);
    db.discovery
        .add_watch_discovery("u1", &post, &[photo("original", "watched")], NOW)
        .unwrap();
    let now = NOW + 1800;
    let tickets = db
        .read_view()
        .due_watch_rechecks(&HashSet::from(["u1".to_owned()]), now, 1)
        .unwrap();
    let claim = db
        .discovery
        .claim_watch_recheck(&tickets[0], now)
        .unwrap()
        .unwrap();
    let batch = [
        photo("foreign", "another-post"),
        photo("late-a", "watched"),
        photo("late-a", "watched"),
        photo("original", "watched"),
        photo("late-b", "watched"),
    ];
    assert_eq!(
        db.discovery
            .commit_watch_recheck(&claim, &batch, now, None)
            .unwrap(),
        2
    );
    drop(db);
    let db = SyncDatabase::open_existing(&path).unwrap();
    assert_eq!(
        db.discovery.get_known_pids("u1").unwrap(),
        ["original", "late-a", "late-b"].map(str::to_owned).into()
    );
}

#[test]
fn album_batch_persists_attempt_transitions_and_keeps_uploaded_verdicts() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("replay.sqlite3")).unwrap();
    let commit = |photo: PhotoRecord| {
        db.photos
            .record_album_batch_sync(
                "Fixture",
                &[w2g_db::UidBatchCommit {
                    uid: "owner",
                    post_ids: &[],
                    photos: &[photo],
                    failures: &[],
                    posts: &[],
                }],
            )
            .unwrap()
    };
    let read = || db.query_photo_detail("owner", "picture").unwrap().unwrap();
    let mut first = PhotoRecord::new("picture", "post", PhotoStatus::Failed);
    first.pic_idx = 0;
    first.total_pics = 0;
    assert_eq!(commit(first.clone()), [("owner".to_owned(), 1)]);
    let initial = read().item;
    assert_eq!(
        (initial.attempts, initial.pic_idx, initial.total_pics),
        (1, 1, 1)
    );
    assert_eq!(commit(first.clone()), [("owner".to_owned(), 2)]);
    assert_eq!(
        read().item.attempts,
        1,
        "replaying a verdict is not another attempt"
    );
    commit(PhotoRecord::new("picture", "post", PhotoStatus::Pending));
    commit(first);
    assert_eq!(read().item.attempts, 2);

    let mut uploaded = PhotoRecord::new("picture", "post", PhotoStatus::Uploaded);
    uploaded.caption_status = CaptionStatus::Failed;
    uploaded.photo_score = 84.0;
    uploaded.live_embedded = true;
    uploaded.pic_idx = 2;
    uploaded.total_pics = 3;
    commit(uploaded.clone());
    let item = read().item;
    assert_eq!(item.caption_status, "failed");
    assert_eq!((item.pic_idx, item.total_pics), (2, 3));
    uploaded.caption_status = CaptionStatus::Applied;
    commit(uploaded);
    commit(PhotoRecord::new("picture", "post", PhotoStatus::Failed));
    let item = read().item;
    assert_eq!(item.status, "uploaded");
    assert_eq!(item.caption_status, "applied");
    assert_eq!(item.attempts, 2);
    assert_eq!(item.live_embedded, 1);
    assert_eq!(item.photo_score.to_bits(), 84.0_f64.to_bits());
    assert_eq!(batches_synced(&db, "owner"), 7);
}

#[test]
fn pending_chunk_preserves_whole_posts_at_and_across_the_budget() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("chunk.sqlite3")).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Queue", vec!["u".into()]))
        .unwrap();
    let num = db.albums.album_num_for_name("Queue").unwrap().unwrap();
    for (id, count) in [("a", 2), ("b", 2), ("c", 1)] {
        let photos: Vec<_> = (1..=count)
            .map(|i| PendingPhoto::new(format!("{id}-{i}"), id, None, i, count))
            .collect();
        assert_eq!(
            db.discovery.add_pending("u", &[id], &photos, &[]).unwrap(),
            photos.len()
        );
    }
    let chunk = |budget| {
        db.discovery
            .collect_album_pending_chunk(num, budget, &[])
            .unwrap()
            .into_iter()
            .map(|(post, photos)| (post.post_id, photos.len()))
            .collect::<Vec<_>>()
    };
    assert_eq!(chunk(1), [("a".to_owned(), 2)]);
    assert_eq!(chunk(3), [("a".to_owned(), 2)]);
    assert_eq!(chunk(4), [("a".to_owned(), 2), ("b".to_owned(), 2)]);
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
    assert!(matches!(err, DbError::NotFound(msg) if msg.contains("missing")));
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
fn first_binding_rechecks_the_configured_profile_and_all_destination_slots() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    let albums = &db.albums;
    albums
        .create_album_entry(&AlbumEntry::new("Fixture", vec!["1000000001".into()]))
        .unwrap();
    let num = albums.album_num_for_name("Fixture").unwrap().unwrap();
    albums.set_album_id("Other", "occupied").unwrap();
    albums
        .upsert_album_shard("Other", 2020, 2021, "shard", false)
        .unwrap();
    for id in ["occupied", "shard", ""] {
        assert!(albums.bind_empty_primary(num, "Fixture", id).is_err());
    }
    assert!(albums.bind_empty_primary(num, "Other", "free").is_err());
    assert_eq!(albums.get_album_id("Fixture").unwrap(), None);
    albums.bind_empty_primary(num, "Fixture", "free").unwrap();
    assert!(
        albums
            .bind_empty_primary(num, "Fixture", "replacement")
            .is_err()
    );
    assert_eq!(
        albums.get_album_id("Fixture").unwrap().as_deref(),
        Some("free")
    );
}

#[test]
fn create_profile_refuses_existing_titles_without_changing_sources_or_binding() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    let original = AlbumEntry::new("Fixture", vec!["1000000001".to_owned()]);
    db.albums.create_album_entry(&original).unwrap();
    db.albums
        .set_album_id("Fixture", "fixture-binding")
        .unwrap();
    // Runtime-only rows may already own a remote binding despite being absent from the roster.
    db.albums
        .set_album_id("Runtime", "runtime-binding")
        .unwrap();
    for title in ["  Fixture  ", "Runtime"] {
        let other = AlbumEntry::new(title, vec!["1000000002".to_owned()]);
        assert!(matches!(
            db.albums.create_album_entry(&other),
            Err(DbError::InvalidInput(msg)) if msg.contains("already exists")
        ));
    }
    assert_eq!(db.albums.list_configured_albums().unwrap(), vec![original]);
    assert!(
        db.discovery
            .summarize_account("1000000002")
            .unwrap()
            .is_none()
    );
    for (title, binding) in [
        ("Fixture", "fixture-binding"),
        ("Runtime", "runtime-binding"),
    ] {
        assert_eq!(
            db.albums.get_album_id(title).unwrap().as_deref(),
            Some(binding)
        );
    }

    // Explicit set is still allowed to replace sources on the same album.
    db.albums
        .upsert_album_preserving_metadata(None, "Fixture", None, vec!["1000000002".to_owned()])
        .unwrap();
    let sources = db.albums.uid_to_album_map().unwrap();
    assert_eq!(
        sources.get("1000000002").map(String::as_str),
        Some("Fixture")
    );
    assert!(!sources.contains_key("1000000001"));
}

#[test]
fn dropped_uid_moves_between_albums_and_placeholder_rows_are_deleted() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("uid_move.sqlite3")).unwrap();
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("A", vec!["u1".to_owned(), "u2".to_owned()]),
        )
        .unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("B", vec!["u3".to_owned()]))
        .unwrap();
    // Give `u2` real history so dropping it does not delete it as an empty placeholder.
    db.discovery
        .record_discovery_page("u2", &["p_u2"], &[], None, false, &[])
        .unwrap();

    // While A still lists `u2`, B cannot claim it.
    let err = db
        .albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("B", vec!["u3".to_owned(), "u2".to_owned()]),
        )
        .unwrap_err();
    assert!(matches!(err, DbError::InvalidInput(msg) if msg.contains("already belongs")));

    // Dropping it from A keeps the row (it has history) and unblocks the move to B.
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    assert!(db.discovery.summarize_account("u2").unwrap().is_some());
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("B", vec!["u3".to_owned(), "u2".to_owned()]),
        )
        .unwrap();
    let map = db.albums.uid_to_album_map().unwrap();
    assert_eq!(map.get("u2").map(String::as_str), Some("B"));
    assert!(db.check_integrity().unwrap());

    // A dropped UID that is an empty placeholder is deleted, not left dangling in `IDX_ALBUM_UID`.
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("C", vec!["u_ph".to_owned()]))
        .unwrap();
    assert!(db.discovery.summarize_account("u_ph").unwrap().is_some());
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("C", vec!["u_keep".to_owned()]))
        .unwrap();
    assert!(db.discovery.summarize_account("u_ph").unwrap().is_none());
    assert!(db.check_integrity().unwrap());
}

#[test]
fn set_album_id_clears_primary_cover_but_keeps_the_pick() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("cover_invalidate.sqlite3")).unwrap();
    db.albums.set_album_id("A", "id_1").unwrap();
    db.albums
        .upsert_album_shard("A", 2015, 2022, "shard-1", false)
        .unwrap();

    let mut photo = PhotoRecord::new("pid_cover", "post_1", PhotoStatus::Uploaded);
    photo.media_key = Some("mk_cover".to_owned());
    let mut old = PhotoRecord::new("pid_old", "post_2", PhotoStatus::Uploaded);
    old.taken_at = Some("2019-06-01T00:00:00+00:00".to_owned());
    old.media_key = Some("mk_old".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1", "post_2"],
            &[photo, old],
            Some("A"),
            &[],
        )
        .unwrap();

    let album_num = db.albums.album_num_for_name("A").unwrap().unwrap();
    let primary_pick = db
        .albums
        .set_cover_pick("u1", "pid_cover")
        .unwrap()
        .unwrap();
    let shard_pick = db.albums.set_cover_pick("u1", "pid_old").unwrap().unwrap();
    assert_eq!(primary_pick.start_year, i32::MIN);
    assert_eq!(shard_pick.start_year, 2015);
    assert!(
        db.albums
            .mark_cover_applied(&primary_pick, "id_1", "cover-1")
            .unwrap()
    );
    assert!(
        db.albums
            .mark_cover_applied(&shard_pick, "shard-1", "cover-s")
            .unwrap()
    );

    // Same id: the applied state is kept.
    db.albums.set_album_id("A", "id_1").unwrap();
    assert!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .applied_cover_id
            .is_some()
    );

    // New remote album id: only the primary target is invalidated, the shard pick is untouched.
    db.albums.set_album_id("A", "id_2").unwrap();
    let primary = db.albums.get_cover(album_num, i32::MIN).unwrap().unwrap();
    assert_eq!(primary.applied_cover_id, None);
    assert_eq!(primary.pid, "pid_cover");
    assert!(
        db.albums
            .get_cover(album_num, 2015)
            .unwrap()
            .unwrap()
            .applied_cover_id
            .is_some()
    );

    // Clearing the album id keeps the pick too.
    db.albums.set_album_id("A", "").unwrap();
    assert_eq!(db.albums.list_covers(Some(album_num)).unwrap().len(), 2);
}

#[test]
fn uploaded_last_error_note_survives_reupload_without_error() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("last_error.sqlite3")).unwrap();
    let mut rec = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
    rec.last_error = Some("archive:review".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[rec], None, &[])
        .unwrap();

    let mut again = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
    again.dedup_key = Some("DK".to_owned());
    db.photos
        .record_batch_sync("u1", 2, &["p1"], &[again], None, &[])
        .unwrap();

    let detail = db.query_photo_detail("u1", "pid1").unwrap().unwrap();
    assert_eq!(detail.item.last_error.as_deref(), Some("archive:review"));
}

#[test]
fn count_primary_uploaded_excludes_only_shard_covered_years() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shard_gaps.sqlite3")).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    let year_ts =
        |year: i32| w2g_core::datetime::display_year_start_unix_secs(year).unwrap() as f64 + 10.0;
    let photo = |pid: &str, year: i32| {
        let mut rec = PhotoRecord::new(pid, "post_1", PhotoStatus::Uploaded);
        rec.taken_ts = Some(year_ts(year));
        rec
    };
    // `taken_at` is resolved into `taken_ts`, so these rows use the normal rev keys: 2021 is
    // inside a shard, 2019 in the gap, and 2022 the inclusive end year of the second shard.
    let photo_at = |pid: &str, taken_at: &str| {
        let mut rec = PhotoRecord::new(pid, "post_1", PhotoStatus::Uploaded);
        rec.taken_at = Some(taken_at.to_owned());
        rec
    };
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1"],
            &[
                photo("p2014", 2014),
                photo("p2019", 2019),
                photo("p2020", 2020),
                photo("p2023", 2023),
                photo_at("p_at_inside", "2021-06-01T12:00:00+00:00"),
                photo_at("p_at_gap", "2019-06-01T12:00:00+00:00"),
                photo_at("p_at_end", "2022-06-01T12:00:00+00:00"),
            ],
            Some("A"),
            &[],
        )
        .unwrap();
    db.albums
        .upsert_album_shard("A", 2015, 2018, "shard-a", false)
        .unwrap();
    db.albums
        .upsert_album_shard("A", 2020, 2022, "shard-b", false)
        .unwrap();

    // 2014 is older than the first shard, 2019 sits in the gap, 2023 is newer than the last one;
    // only 2020 is covered by a shard interval. The `taken_at` rows: 2021 is inside a shard,
    // 2019 in the gap, and 2022 is the inclusive end year of the second shard.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 4);
}

#[test]
fn count_primary_uploaded_handles_u64_max_rows() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shard_max_rev.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    // Absent `taken_ts` plus an unusable `taken_at` leave the index key at `u64::MAX`; the year
    // then falls back to `discovered_at` (today).
    let mut rec = PhotoRecord::new("pid_max", "post_1", PhotoStatus::Uploaded);
    rec.taken_at = Some("not-a-timestamp".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["post_1"], &[rec], Some("A"), &[])
        .unwrap();

    db.albums
        .upsert_album_shard("A", 2000, 2099, "shard-wide", false)
        .unwrap();
    // `discovered_at` (now) is covered by the wide shard, so the `u64::MAX` row is not primary.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 0);

    db.albums
        .replace_album_shards_and_primary(
            "A",
            "gp-primary",
            false,
            &[w2g_db::AlbumShardRecord {
                start_year: 2000,
                end_year: 2001,
                album_id: "shard-narrow".to_owned(),
                sort_synced: false,
            }],
        )
        .unwrap();
    // `discovered_at` (now) is outside the narrow shard: the `u64::MAX` row counts as primary.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 1);
    db.close();

    // A photo row deleted behind the scenes is not counted as primary.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "DELETE FROM photos WHERE uid = 'u1' AND pid = 'pid_max'",
        [],
    )
    .unwrap();
    drop(raw);

    let db = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 0);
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
fn missing_index_open_still_works_and_rebuild_restores_it() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missing_index.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1"],
            &[PhotoRecord::new("pid1", "p1", PhotoStatus::Pending)],
            Some("A"),
            &[],
        )
        .unwrap();
    assert!(db.check_integrity().unwrap());
    db.close();

    // A missing secondary index only costs speed in SQLite; opens stay healthy.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP INDEX idx_users_album;").unwrap();
    drop(raw);

    let reopened = SyncDatabase::open(&db_path).unwrap();
    assert!(reopened.check_integrity().unwrap());
    assert_eq!(reopened.albums.album_uploaded_count("A").unwrap(), 0);
    assert_eq!(reopened.rebuild_photos_indexes().unwrap(), 1);
    let raw = raw_sqlite(&db_path);
    assert!(sqlite_index_exists(&raw, "idx_users_album"));
}

#[test]
fn missing_index_rebuild_repairs_and_missing_table_rejected() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missing_dedup_index.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1"],
            &[PhotoRecord::new("pid1", "p1", PhotoStatus::Pending)],
            Some("A"),
            &[],
        )
        .unwrap();
    assert!(db.check_integrity().unwrap());
    db.close();

    // A dropped secondary index does not block a normal open in SQLite.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP INDEX idx_photos_dedup;").unwrap();
    drop(raw);
    let reopened = SyncDatabase::open(&db_path).unwrap();
    assert!(reopened.check_integrity().unwrap());
    reopened.close();

    // `rebuild-indexes` recreates the missing index.
    assert_eq!(
        SyncDatabase::rebuild_photos_indexes_at(&db_path).unwrap(),
        1
    );
    let raw = raw_sqlite(&db_path);
    assert!(sqlite_index_exists(&raw, "idx_photos_dedup"));
    drop(raw);
    assert!(
        SyncDatabase::open(&db_path)
            .unwrap()
            .check_integrity()
            .unwrap()
    );

    // A missing required table is rejected by the schema gate.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP TABLE album_shards;").unwrap();
    drop(raw);
    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_shards")
    ));
}

#[test]
fn writer_open_heals_dropped_secondary_index() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("heal_index.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.close();

    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP INDEX idx_photos_dedup;").unwrap();
    drop(raw);

    // Reopening with a writer connection recreates the missing index.
    let reopened = SyncDatabase::open(&db_path).unwrap();
    reopened.close();
    let raw = raw_sqlite(&db_path);
    assert!(sqlite_index_exists(&raw, "idx_photos_dedup"));
}

#[test]
fn db_version_token_is_stable_and_changes_after_write() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("token.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let t1 = db_version_token(&db_path);
    let t2 = db_version_token(&db_path);
    assert_eq!(t1, t2);
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    let t3 = db_version_token(&db_path);
    assert_ne!(t1, t3);
}

#[test]
fn deleted_placeholder_album_number_is_not_reused_after_reopen() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("placeholder.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    db.albums
        .create_album_entry(&AlbumEntry::new("Old", vec!["source".into()]))
        .unwrap();
    let old = db.albums.album_num_for_name("Old").unwrap().unwrap();
    assert!(db.albums.remove_configured_album("Old").unwrap());
    assert_eq!(db.albums.album_num_for_name("Old").unwrap(), None);
    db.close();
    let db = SyncDatabase::open_existing(&path).unwrap();
    db.albums
        .create_album_entry(&AlbumEntry::new("New", vec!["source".into()]))
        .unwrap();
    assert!(db.albums.album_num_for_name("New").unwrap().unwrap() > old);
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
fn discovery_persists_skipped_text_and_reposts_but_queues_original_photos() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("post-state.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let mut repost = PostRecord::new("repost");
    repost.is_original = false;
    db.discovery
        .add_pending(
            "owner",
            &["text", "", "text"],
            &[
                PendingPhoto::new("source-photo", "original", None, 1, 1),
                PendingPhoto::new("repost-photo", "repost", None, 1, 1),
            ],
            &[repost],
        )
        .unwrap();
    db.close();
    // Text-only posts have no photo detail view. Read the persisted production
    // state rather than inferring the result from photo counts.
    let raw = raw_sqlite(&path);
    let mut query = raw
        .prepare("SELECT post_id, status FROM posts WHERE uid='owner' ORDER BY post_id")
        .unwrap();
    let rows = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            ("original".to_owned(), "pending".to_owned()),
            ("repost".to_owned(), "skipped".to_owned()),
            ("text".to_owned(), "skipped".to_owned()),
        ]
    );
}

#[test]
fn corrupt_or_lowered_album_counter_never_overwrites_existing_album() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("corrupt_meta.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    db.close();

    // A parseable but lowered counter still allocates above the existing max.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "UPDATE meta SET value = '1' WHERE key = 'next_album_num'",
        [],
    )
    .unwrap();
    drop(raw);
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("B", vec!["u2".to_owned()]))
        .unwrap();
    db.close();
    let raw = raw_sqlite(&db_path);
    let b_num: i64 = raw
        .query_row("SELECT album_num FROM albums WHERE name = 'B'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(b_num, 2);
    drop(raw);

    // An unparseable counter is corruption, not a silent reset to 1.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "UPDATE meta SET value = 'abc' WHERE key = 'next_album_num'",
        [],
    )
    .unwrap();
    drop(raw);
    let db = SyncDatabase::open(&db_path).unwrap();
    let err = db
        .albums
        .upsert_album_entry(None, AlbumEntry::new("C", vec!["u3".to_owned()]))
        .unwrap_err();
    assert!(matches!(err, DbError::Corrupt(_)), "{err:?}");
}

#[test]
fn schema_gate_rejects_missing_required_table() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missing_table.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.close();

    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP TABLE sync_runs;").unwrap();
    drop(raw);

    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("sync_runs")
    ));
}

#[test]
fn rebuild_indexes_repairs_all_secondary_indexes_and_counters() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("full_rebuild.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    db.discovery
        .record_discovery_page(
            "u1",
            &["p1"],
            &[PendingPhoto::new(
                "pid_pend",
                "p1",
                Some("2026-05-01T10:00:00".to_owned()),
                1,
                1,
            )],
            None,
            false,
            &[],
        )
        .unwrap();
    let mut up = PhotoRecord::new("pid_up", "p1", PhotoStatus::Uploaded);
    up.taken_ts = Some(1_700_000_000.0);
    up.phash = Some(0xabcd);
    up.photo_score = 88.0;
    up.filename = Some("UP.JPG".to_owned());
    up.dedup_key = Some("DK".to_owned());
    up.media_key = Some("MK".to_owned());
    up.last_error = Some("archive:note".to_owned());
    up.final_bytes = Some(1000);
    up.caption_status = CaptionStatus::Applied;
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[up], Some("A"), &[])
        .unwrap();
    assert!(db.check_integrity().unwrap());
    db.close();

    // Two indexes missing entirely; SQLite data stays intact and readable.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP INDEX idx_photos_dedup; DROP INDEX idx_users_album;")
        .unwrap();
    drop(raw);
    let broken = ReadOnlyDb::open(&db_path).unwrap();
    assert!(broken.check_integrity().unwrap());
    assert_eq!(broken.get_stats().unwrap().uploaded_photos, 1);
    drop(broken);

    assert_eq!(
        SyncDatabase::rebuild_photos_indexes_at(&db_path).unwrap(),
        2
    );
    assert!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .check_integrity()
            .unwrap()
    );
}

#[test]
fn record_batch_sync_refreshes_post_status_even_when_post_ids_slice_is_empty() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids("A", &["u1".to_owned()])
        .unwrap();
    db.discovery
        .add_pending(
            "u1",
            &["p_implicit"],
            &[PendingPhoto::new("pid_imp", "p_implicit", None, 0, 1)],
            &[PostRecord::new("p_implicit")],
        )
        .unwrap();
    assert_eq!(db.discovery.count_pending_photos(Some("u1")).unwrap(), 1);
    assert_eq!(
        db.discovery
            .collect_album_pending_chunk(album_num, 10, &[&HashSet::new()])
            .unwrap()
            .len(),
        1
    );

    let mut uploaded = PhotoRecord::new("pid_imp", "p_implicit", PhotoStatus::Uploaded);
    uploaded.media_key = Some("mk_imp".to_owned());
    let empty_posts: &[&str] = &[];
    db.photos
        .record_batch_sync("u1", 1, empty_posts, &[uploaded], Some("A"), &[])
        .unwrap();

    assert_eq!(db.discovery.count_pending_photos(Some("u1")).unwrap(), 0);
    assert_eq!(
        db.discovery
            .collect_album_pending_chunk(album_num, 10, &[&HashSet::new()])
            .unwrap()
            .len(),
        0
    );
    let stats = db.get_stats().unwrap();
    assert_eq!(stats.posts_synced, 1);
    assert_eq!(stats.pending_posts, 0);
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

#[test]
fn trashed_notes_for_dedup_keys_ignores_active_uploaded_copies() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();

    let mut trashed_only = PhotoRecord::new("pid_t1", "post_t1", PhotoStatus::Trashed);
    trashed_only.dedup_key = Some("dk_trashed_only".to_owned());
    trashed_only.last_error = Some("search:group".to_owned());

    let mut trashed_but_active = PhotoRecord::new("pid_t2", "post_t2", PhotoStatus::Trashed);
    trashed_but_active.dedup_key = Some("dk_mixed".to_owned());
    trashed_but_active.last_error = Some("search:group".to_owned());

    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_t1", "post_t2"],
            &[trashed_only, trashed_but_active],
            Some("AlbA"),
            &[PostRecord::new("post_t1"), PostRecord::new("post_t2")],
        )
        .unwrap();

    let mut active_copy = PhotoRecord::new("pid_u2", "post_u2", PhotoStatus::Uploaded);
    active_copy.dedup_key = Some("dk_mixed".to_owned());
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post_u2"],
            &[active_copy],
            Some("AlbB"),
            &[PostRecord::new("post_u2")],
        )
        .unwrap();

    let found = db
        .photos
        .trashed_notes_for_dedup_keys(&["dk_trashed_only", "dk_mixed", "dk_missing"])
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        found.get("dk_trashed_only"),
        Some(&Some("search:group".to_owned()))
    );
    assert!(!found.contains_key("dk_mixed"));
}

#[test]
fn mark_trashed_by_dedup_keys_settles_sibling_attach_pending_and_post_status() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();

    let mut uploaded = PhotoRecord::new("pid_a", "post_a", PhotoStatus::Uploaded);
    uploaded.dedup_key = Some("dk_shared".to_owned());
    uploaded.media_key = Some("mk_shared".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_a"],
            &[uploaded],
            Some("AlbA"),
            &[PostRecord::new("post_a")],
        )
        .unwrap();

    let mut sibling_attach = PhotoRecord::new("pid_b", "post_b", PhotoStatus::Pending);
    sibling_attach.dedup_key = Some("dk_shared".to_owned());
    sibling_attach.media_key = Some("mk_shared".to_owned());
    sibling_attach.last_error = Some("network timeout during later retry".to_owned());

    let mut unrelated_pending = PhotoRecord::new("pid_c", "post_c", PhotoStatus::Pending);
    unrelated_pending.dedup_key = Some("dk_shared".to_owned());
    unrelated_pending.last_error = Some("temporary timeout".to_owned());

    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post_b", "post_c"],
            &[sibling_attach, unrelated_pending],
            Some("AlbB"),
            &[PostRecord::new("post_b"), PostRecord::new("post_c")],
        )
        .unwrap();

    let mut notes = HashMap::new();
    notes.insert("dk_shared".to_owned(), "search:group".to_owned());
    let updated = db.photos.mark_trashed_by_dedup_keys(&notes).unwrap();
    assert_eq!(updated, 2);

    let d_a = db.query_photo_detail("u1", "pid_a").unwrap().unwrap();
    assert_eq!(d_a.item.status, "trashed");
    assert_eq!(d_a.item.last_error.as_deref(), Some("search:group"));

    let d_b = db.query_photo_detail("u2", "pid_b").unwrap().unwrap();
    assert_eq!(d_b.item.status, "trashed");
    assert_eq!(d_b.item.last_error.as_deref(), Some("search:group"));
    assert_eq!(d_b.post_status.as_deref(), Some("done"));

    let d_c = db.query_photo_detail("u2", "pid_c").unwrap().unwrap();
    assert_eq!(d_c.item.status, "pending");
    assert_eq!(d_c.item.last_error.as_deref(), Some("temporary timeout"));
}

/// `(pid, status, media_key, dedup_key, last_error)`; post ID derives from pid.
type ProgressSeed = (
    &'static str,
    PhotoStatus,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

fn progress_record(
    pid: &str,
    status: PhotoStatus,
    media_key: Option<&str>,
    dedup_key: Option<&str>,
    last_error: Option<&str>,
) -> PhotoRecord {
    let mut rec = PhotoRecord::new(pid, format!("post_{pid}"), status);
    rec.media_key = media_key.map(ToOwned::to_owned);
    rec.dedup_key = dedup_key.map(ToOwned::to_owned);
    rec.last_error = last_error.map(ToOwned::to_owned);
    rec
}

/// Fresh DB with `seed` committed for uid `u1` in album `Alb` (one batch).
#[expect(clippy::unwrap_used, reason = "test fixture helper")]
fn seeded_db(seed: &[ProgressSeed]) -> (TempDir, SyncDatabase) {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    let photos: Vec<PhotoRecord> = seed
        .iter()
        .map(|(pid, status, mk, dk, err)| progress_record(pid, *status, *mk, *dk, *err))
        .collect();
    let post_ids: Vec<String> = seed.iter().map(|(pid, ..)| format!("post_{pid}")).collect();
    let posts: Vec<PostRecord> = post_ids
        .iter()
        .map(|p| PostRecord::new(p.clone()))
        .collect();
    db.photos
        .record_batch_sync("u1", 1, &post_ids, &photos, Some("Alb"), &posts)
        .unwrap();
    (dir, db)
}

fn checkpoint<'a>(
    album_name: &'a str,
    uid: &'a str,
    pid: &'a str,
    status: PhotoStatus,
    media_key: Option<&str>,
    dedup_key: Option<&str>,
) -> UploadCheckpoint<'a> {
    UploadCheckpoint {
        album_name,
        uid,
        photo: progress_record(pid, status, media_key, dedup_key, None),
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture helper")]
fn batches_synced(db: &SyncDatabase, uid: &str) -> i64 {
    db.discovery
        .summarize_account(uid)
        .unwrap()
        .unwrap()
        .batches_synced
}

#[test]
fn pending_upload_classifies_keys_and_only_reads_pending_rows() {
    let (_dir, db) = seeded_db(&[
        ("pid_none", PhotoStatus::Pending, None, None, None),
        ("pid_dk", PhotoStatus::Pending, None, Some("dk_only"), None),
        // A media key wins even though a later retry overwrote `last_error`.
        (
            "pid_mk",
            PhotoStatus::Pending,
            Some("mk_1"),
            Some("dk_1"),
            Some("network timeout"),
        ),
        ("pid_mkonly", PhotoStatus::Pending, Some("mk_2"), None, None),
        (
            "pid_up",
            PhotoStatus::Uploaded,
            Some("mk_3"),
            Some("dk_3"),
            None,
        ),
    ]);
    let pending = |pid: &str| db.photos.pending_upload("u1", pid).unwrap();
    assert_eq!(pending("pid_none"), None);
    assert_eq!(
        pending("pid_dk"),
        Some(PendingUpload::Reconcile {
            dedup_key: "dk_only".to_owned()
        })
    );
    assert_eq!(
        pending("pid_mk"),
        Some(PendingUpload::Attach {
            media_key: "mk_1".to_owned(),
            dedup_key: Some("dk_1".to_owned()),
        })
    );
    assert_eq!(
        pending("pid_mkonly"),
        Some(PendingUpload::Attach {
            media_key: "mk_2".to_owned(),
            dedup_key: None
        })
    );
    // Non-pending rows and missing keys are invisible to the typed reader.
    assert_eq!(pending("pid_up"), None);
    assert_eq!(pending("pid_missing"), None);
    assert_eq!(
        db.photos.pending_upload("u_missing", "pid_dk").unwrap(),
        None
    );
    // Existing dedup readers stay scoped to their statuses.
    assert!(!db.photos.has_uploaded_dedup_key("dk_only").unwrap());
    assert!(db.photos.has_uploaded_dedup_key("dk_3").unwrap());
    assert_eq!(
        db.photos.dedup_keys_for_albums(&["Alb"]).unwrap(),
        HashSet::from(["dk_3".to_owned()])
    );
}

#[test]
fn checkpoint_batch_rejects_incomplete_identity_before_persisting_progress() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("checkpoints.sqlite3")).unwrap();
    for (album, uid, pid, post) in [
        (" ", "owner", "picture", "post"),
        ("album", " ", "picture", "post"),
        ("album", "owner", " ", "post"),
        ("album", "owner", "picture", " "),
    ] {
        let mut bad = checkpoint(
            album,
            uid,
            pid,
            PhotoStatus::Pending,
            Some("uploaded"),
            None,
        );
        bad.photo.post_id = post.to_owned();
        let first = checkpoint(
            "album",
            "owner",
            "good",
            PhotoStatus::Pending,
            Some("first"),
            None,
        );
        assert!(matches!(
            db.photos.checkpoint_uploads(&[first, bad]),
            Err(DbError::InvalidInput(_))
        ));
        assert!(db.albums.album_num_for_name("album").unwrap().is_none());
        assert!(db.query_photo_detail("owner", "good").unwrap().is_none());
    }
}

#[test]
fn checkpoint_uploads_creates_stubs_without_batch_increment() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();

    // Direct commit caller: no prior discovery/batch write for this album.
    db.photos
        .checkpoint_uploads(&[
            checkpoint(
                "AlbNew",
                "u_new",
                "pid_hash",
                PhotoStatus::Pending,
                None,
                Some("dk_hash"),
            ),
            checkpoint(
                "AlbNew",
                "u_new",
                "pid_mk",
                PhotoStatus::Pending,
                Some("mk_1"),
                Some("dk_1"),
            ),
        ])
        .unwrap();
    assert!(db.albums.album_num_for_name("AlbNew").unwrap().is_some());
    assert_eq!(batches_synced(&db, "u_new"), 0);
    assert_eq!(
        db.photos.pending_upload("u_new", "pid_hash").unwrap(),
        Some(PendingUpload::Reconcile {
            dedup_key: "dk_hash".to_owned()
        })
    );
    assert_eq!(
        db.photos.pending_upload("u_new", "pid_mk").unwrap(),
        Some(PendingUpload::Attach {
            media_key: "mk_1".to_owned(),
            dedup_key: Some("dk_1".to_owned()),
        })
    );

    // Explicit pending checkpoint replaces both keys: None/None clears them.
    db.photos
        .checkpoint_uploads(&[checkpoint(
            "AlbNew",
            "u_new",
            "pid_mk",
            PhotoStatus::Pending,
            None,
            None,
        )])
        .unwrap();
    assert_eq!(db.photos.pending_upload("u_new", "pid_mk").unwrap(), None);
    let detail = db.query_photo_detail("u_new", "pid_mk").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(batches_synced(&db, "u_new"), 0);
}

#[test]
fn checkpoint_uploads_settles_trashed_and_rejects_nonsensical_states() {
    let (_dir, db) = seeded_db(&[
        ("pid_t", PhotoStatus::Pending, None, None, None),
        (
            "pid_up",
            PhotoStatus::Uploaded,
            Some("mk_up"),
            Some("dk_up"),
            None,
        ),
    ]);
    let status = |pid: &str| {
        db.query_photo_detail("u1", pid)
            .unwrap()
            .unwrap()
            .item
            .status
    };

    let mut trashed = checkpoint(
        "Alb",
        "u1",
        "pid_t",
        PhotoStatus::Trashed,
        Some("mk_t"),
        Some("dk_t"),
    );
    trashed.photo.last_error = Some("search:group".to_owned());
    db.photos
        .checkpoint_uploads(std::slice::from_ref(&trashed))
        .unwrap();
    let settled = db.query_photo_detail("u1", "pid_t").unwrap().unwrap();
    assert_eq!(settled.item.status, "trashed");
    assert_eq!(settled.post_status.as_deref(), Some("done"));
    assert_eq!(batches_synced(&db, "u1"), 1);
    // Re-checkpointing the same trashed row is idempotent.
    db.photos.checkpoint_uploads(&[trashed]).unwrap();

    // Rejections: undoing stored trashed/uploaded, wrong input status,
    // trashed without a media key, and an empty pid.
    for row in [
        checkpoint(
            "Alb",
            "u1",
            "pid_t",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_up",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_bad",
            PhotoStatus::Uploaded,
            Some("mk_b"),
            Some("dk_b"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_bad",
            PhotoStatus::Trashed,
            None,
            Some("dk_b"),
        ),
        checkpoint("Alb", "u1", "", PhotoStatus::Pending, None, None),
    ] {
        let rejected = db.photos.checkpoint_uploads(std::slice::from_ref(&row));
        assert!(matches!(rejected, Err(DbError::InvalidInput(_))));
    }
    assert_eq!(status("pid_t"), "trashed");
    assert_eq!(status("pid_up"), "uploaded");
    assert!(db.query_photo_detail("u1", "pid_bad").unwrap().is_none());

    // Atomicity at the SQL layer: a valid new album/photo stub followed by a
    // well-formed pending checkpoint against the stored uploaded row (in its
    // existing album) rolls back the whole transaction.
    let rejected = db.photos.checkpoint_uploads(&[
        checkpoint(
            "AlbAtomic",
            "u1",
            "pid_ok",
            PhotoStatus::Pending,
            Some("mk_ok"),
            None,
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_up",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
    ]);
    assert!(matches!(rejected, Err(DbError::InvalidInput(_))));
    assert!(db.query_photo_detail("u1", "pid_ok").unwrap().is_none());
    assert!(db.albums.album_num_for_name("AlbAtomic").unwrap().is_none());
    assert_eq!(status("pid_up"), "uploaded");
}

#[test]
fn explicit_pending_rollback_in_batch_sync_clears_upload_keys() {
    let (_dir, db) = seeded_db(&[(
        "pid_r",
        PhotoStatus::Pending,
        Some("mk_old"),
        Some("dk_old"),
        None,
    )]);
    let rollback = progress_record(
        "pid_r",
        PhotoStatus::Pending,
        None,
        None,
        Some("re-upload failed"),
    );
    db.photos
        .record_batch_sync("u1", 2, &["post_pid_r"], &[rollback], Some("Alb"), &[])
        .unwrap();
    let detail = db.query_photo_detail("u1", "pid_r").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(db.photos.pending_upload("u1", "pid_r").unwrap(), None);
}

#[test]
fn requeue_clears_stale_upload_progress() {
    let (_dir, db) = seeded_db(&[(
        "pid_f",
        PhotoStatus::Failed,
        Some("mk_old"),
        Some("dk_old"),
        None,
    )]);
    let summary = db
        .photos
        .requeue_photos_by_status(PhotoStatus::Failed, None, Some("u1"), false)
        .unwrap();
    assert_eq!(summary.requeued, 1);
    let detail = db.query_photo_detail("u1", "pid_f").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(db.photos.pending_upload("u1", "pid_f").unwrap(), None);
}

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
fn seed_cover_album(db: &SyncDatabase, photos: &[(&str, i32)]) {
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Cover Alb", vec!["u1".to_owned()]))
        .unwrap();
    let records: Vec<PhotoRecord> = photos
        .iter()
        .map(|(pid, year)| {
            let mut rec = PhotoRecord::new(*pid, "post_1", PhotoStatus::Uploaded);
            rec.taken_at = Some(format!("{year}-06-01T00:00:00+00:00"));
            rec.media_key = Some(format!("mk_{pid}"));
            rec.dedup_key = Some(format!("dk_{pid}"));
            rec
        })
        .collect();
    db.photos
        .record_batch_sync("u1", 1, &["post_1"], &records, Some("Cover Alb"), &[])
        .unwrap();
}

#[test]
fn album_cover_pick_roundtrip_filter_and_cas() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("album_covers_roundtrip.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p_old", 2020), ("p_new", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();

    let primary_pick = db.albums.set_cover_pick("u1", "p_new").unwrap().unwrap();
    assert_eq!(
        (
            primary_pick.album_num,
            primary_pick.start_year,
            primary_pick.media_key.as_str(),
            primary_pick.dedup_key.as_deref(),
            primary_pick.status("gp-primary"),
        ),
        (
            album_num,
            i32::MIN,
            "mk_p_new",
            Some("dk_p_new"),
            CoverPickStatus::Pending,
        )
    );
    assert_eq!(
        db.albums.get_cover(album_num, i32::MIN).unwrap(),
        Some(primary_pick.clone())
    );

    // A new shard gives `p_old` a shard target.
    db.albums
        .upsert_album_shard("Cover Alb", 2019, 2021, "gp-shard", false)
        .unwrap();
    let shard_pick = db.albums.set_cover_pick("u1", "p_old").unwrap().unwrap();
    assert_eq!(shard_pick.start_year, 2019);
    assert_eq!(db.albums.list_covers(Some(album_num)).unwrap().len(), 2);
    assert_eq!(db.albums.list_covers(None).unwrap().len(), 2);
    assert_eq!(
        db.albums.list_covers(Some(album_num + 1)).unwrap(),
        Vec::new()
    );

    // Applied CAS: the first write wins, a stale snapshot is discarded.
    assert!(
        db.albums
            .mark_cover_applied(&primary_pick, "gp-primary", "cover-1")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .status("gp-primary"),
        CoverPickStatus::Applied
    );
    assert!(
        !db.albums
            .mark_cover_applied(&primary_pick, "gp-primary", "cover-2")
            .unwrap()
    );

    // Failure state is recorded, and a later apply clears it.
    assert!(
        db.albums
            .mark_cover_failed(&shard_pick, "rpc timeout")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, 2019)
            .unwrap()
            .unwrap()
            .status("gp-shard"),
        CoverPickStatus::Failed
    );
    assert!(
        db.albums
            .mark_cover_applied(&shard_pick, "gp-shard", "cover-s1")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, 2019)
            .unwrap()
            .unwrap()
            .status("gp-shard"),
        CoverPickStatus::Applied
    );
    // A failure carrying a stale snapshot must not overwrite the applied row.
    assert!(
        !db.albums
            .mark_cover_failed(&shard_pick, "late failure")
            .unwrap()
    );
    let mut missing = shard_pick;
    missing.start_year = 1999;
    assert!(!db.albums.mark_cover_failed(&missing, "missing").unwrap());

    // Read-only surfaces mirror the writable ones.
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.query_album_covers(None).unwrap().len(), 2);
    assert!(ro.query_album_cover(album_num, i32::MIN).unwrap().is_some());
    assert!(ro.query_album_cover(album_num, 2019).unwrap().is_some());
    assert!(ro.query_album_cover(album_num, 2018).unwrap().is_none());
    assert_eq!(
        ReadOnlyPool::new(&db_path)
            .query_album_covers(Some(album_num))
            .unwrap()
            .len(),
        2
    );
    drop(ro);

    assert!(db.albums.remove_cover(album_num, i32::MIN).unwrap());
    assert!(!db.albums.remove_cover(album_num, i32::MIN).unwrap());
}

#[test]
fn missing_album_covers_table_rejected_by_gate() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("pre_album_covers.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p1", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();
    let _pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    db.close();

    // The covers table is part of the required schema: dropping it fails the gate.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP TABLE album_covers;").unwrap();
    drop(raw);

    assert!(matches!(
        ReadOnlyDb::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_covers")
    ));
    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_covers")
    ));
    let _ = album_num;
}

#[test]
fn album_cover_remap_keeps_moves_deletes_and_resolves_collisions() {
    use w2g_db::AlbumShardRecord;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("album_covers_remap.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p_2019", 2019), ("p_2023", 2023), ("p_2024", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary-1").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();

    let shard_pick = db.albums.set_cover_pick("u1", "p_2019").unwrap().unwrap();
    let primary_pick = db.albums.set_cover_pick("u1", "p_2024").unwrap().unwrap();
    assert_eq!(shard_pick.start_year, 2015);
    assert_eq!(primary_pick.start_year, i32::MIN);
    assert!(
        db.albums
            .mark_cover_applied(&shard_pick, "gp-shard-1", "cover-s1")
            .unwrap()
    );
    assert!(
        db.albums
            .mark_cover_applied(&primary_pick, "gp-primary-1", "cover-p1")
            .unwrap()
    );

    let shard = |start_year, end_year, album_id: &str| AlbumShardRecord {
        start_year,
        end_year,
        album_id: album_id.to_owned(),
        sort_synced: false,
    };

    // Same targets and ids: everything is kept, applied state survives.
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-1",
            false,
            &[shard(2015, 2022, "gp-shard-1")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (2, 0, 0));
    assert_eq!(stats.collisions, Vec::new());
    assert!(
        db.albums
            .get_cover(album_num, 2015)
            .unwrap()
            .unwrap()
            .applied_cover_id
            .is_some()
    );

    // Same targets, new remote ids: picks stay, applied state is cleared.
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2022, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (2, 0, 0));
    assert_eq!(
        db.albums
            .get_cover(album_num, 2015)
            .unwrap()
            .unwrap()
            .applied_cover_id,
        None
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .applied_album_id,
        None
    );

    // A cover whose photo row vanished is deleted by the remap.
    db.close();
    let raw = raw_sqlite(&db_path);
    raw.execute("DELETE FROM photos WHERE uid = 'u1' AND pid = 'p_2024'", [])
        .unwrap();
    drop(raw);
    let db = SyncDatabase::open(&db_path).unwrap();
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2022, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (1, 0, 1));

    // Move + collision: `p_2023` was picked in the primary, then the shard widened over it.
    let p_2023_pick = db.albums.set_cover_pick("u1", "p_2023").unwrap().unwrap();
    assert_eq!(p_2023_pick.start_year, i32::MIN);
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2023, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (0, 1, 1));
    assert_eq!(
        stats.collisions,
        vec![(
            "u1:p_2023".to_owned(),
            "u1:p_2019".to_owned(),
            "Cover Alb 2015–2023".to_owned()
        )]
    );
    let rows = db.albums.list_covers(Some(album_num)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].pid, "p_2023");
    assert_eq!(rows[0].start_year, 2015);
}

#[test]
fn album_cover_remap_moves_a_shard_pick_to_an_empty_primary() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_empty_id.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p1", 2019)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2022, "gp-shard", false)
        .unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();
    let pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert_eq!(pick.start_year, 2015);
    assert!(
        db.albums
            .mark_cover_applied(&pick, "gp-shard", "cover-1")
            .unwrap()
    );

    // Shard target -> primary with no remote album id: the row moves to the primary key.
    let stats = db
        .albums
        .replace_album_shards_and_primary("Cover Alb", "", false, &[])
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (0, 1, 0));
    assert_eq!(db.albums.get_cover(album_num, 2015).unwrap(), None);
    let row = db.albums.get_cover(album_num, i32::MIN).unwrap().unwrap();
    assert_eq!(row.pid, "p1");
    assert_eq!(row.applied_cover_id, None);
    assert_eq!(row.applied_album_id, None);
    assert_eq!(row.applied_at, None);

    // A recorded failure is cleared when the empty target is remapped again.
    let empty_pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert!(
        db.albums
            .mark_cover_failed(&empty_pick, "rpc failed")
            .unwrap()
    );
    assert!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .last_error
            .is_some()
    );
    let stats = db
        .albums
        .replace_album_shards_and_primary("Cover Alb", "", false, &[])
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (1, 0, 0));
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .last_error,
        None
    );
}

#[test]
fn stale_cover_pick_is_deleted_when_its_photo_is_replaced() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_stale.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p1", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let _pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert_eq!(db.albums.list_covers(None).unwrap().len(), 1);

    assert!(db.photos.mark_replaced("u1", "p1", "better copy").unwrap());
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
}

#[test]
fn consistency_flags_cover_targets_sharing_an_album_id() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_consistency.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p_2016", 2016), ("p_2021", 2021)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2018, "gp-dup", false)
        .unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2020, 2022, "gp-dup", false)
        .unwrap();
    let first = db.albums.set_cover_pick("u1", "p_2016").unwrap().unwrap();
    let second = db.albums.set_cover_pick("u1", "p_2021").unwrap().unwrap();
    assert_eq!(first.start_year, 2015);
    assert_eq!(second.start_year, 2020);

    assert_eq!(
        db.check_consistency().unwrap(),
        vec!["1 cover target(s) share an album id"]
    );
}

mod repair_jobs {
    use super::*;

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
}
