//! Shared test helpers for `w2g-db` integration tests.

#![allow(
    dead_code,
    reason = "shared helpers used selectively across test submodules"
)]

use std::path::Path;

use rusqlite::Connection as SqliteConnection;
use w2g_core::models::{PhotoStatus, PostStatus};
use w2g_db::{DbError, NewJobRun, PendingPhoto, PhotoRecord, PostRecord, SyncDatabase};

pub(crate) const ALL_TABLES: [&str; 10] = [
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

pub(crate) fn create_custom_sqlite(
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
pub(crate) fn raw_sqlite(db_path: &Path) -> SqliteConnection {
    SqliteConnection::open(db_path).unwrap()
}

#[expect(clippy::unwrap_used, reason = "test raw-sqlite helper")]
pub(crate) fn sqlite_index_exists(conn: &SqliteConnection, name: &str) -> bool {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            rusqlite::params![name],
            |row| row.get(0),
        )
        .unwrap();
    count > 0
}

pub(crate) fn seed_uploaded_album_photo(db: &SyncDatabase) -> Result<(), DbError> {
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

pub(crate) fn sample_job_run(summary: &str) -> NewJobRun {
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

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
pub(crate) fn seed_multi_year_shard_album(db: &SyncDatabase) {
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
