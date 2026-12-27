//! Integration tests for `schema`.

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection as SqliteConnection;
use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::constants::SCHEMA_VERSION;
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_db::queries::{PhotoFilterParams, PhotoSortOrder};
use w2g_db::runs::FinishSyncRunParams;
use w2g_db::{
    DbError, PendingPhoto, PhotoRecord, PostRecord, ReadOnlyDb, ReadOnlyPool, SyncDatabase,
    db_version_token, read_user_version, require_current_schema,
};

use crate::support::{
    ALL_TABLES, create_custom_sqlite, raw_sqlite, sample_job_run, seed_uploaded_album_photo,
    sqlite_index_exists,
};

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
            .arg("schema::exact_memory_path_opens_fresh_and_existing_only_refuses")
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
