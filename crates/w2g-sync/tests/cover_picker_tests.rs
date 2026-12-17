//! Integration tests for the DB-backed cover picker blocking API.
#![expect(clippy::expect_used, reason = "integration test assertions")]

use tempfile::TempDir;
use w2g_core::datetime::display_year_start_unix_secs;
use w2g_core::models::PhotoStatus;
use w2g_db::SyncDatabase;
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_sync::maint::cover_picker::{COVER_CELL_LIMIT, CoverError, PickerState};

fn uploaded_photo(pid: &str, media_key: &str, taken_ts: f64) -> PhotoRecord {
    let mut photo = PhotoRecord::new(pid, "p1", PhotoStatus::Uploaded);
    photo.media_key = Some(media_key.to_owned());
    photo.taken_ts = Some(taken_ts);
    photo
}

fn seed_db(dir: &TempDir) -> std::path::PathBuf {
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).expect("open temp db");
    db.discovery
        .set_user_screen_name("u1", "User 1")
        .expect("screen name");
    db.albums
        .upsert_album_preserving_metadata(None, "Album A", None, vec!["u1".to_owned()])
        .expect("configure album");
    db.albums
        .set_album_id("Album A", "gp-a")
        .expect("primary id");
    db.albums
        .upsert_album_shard("Album A", 2015, 2020, "gp-a-2015", false)
        .expect("shard");
    let shard_ts = display_year_start_unix_secs(2018).expect("year start") as f64 + 100.0;
    let recent_ts = display_year_start_unix_secs(2024).expect("year start") as f64 + 100.0;
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1".to_owned()],
            &[
                uploaded_photo("pid-shard", "mk-shard", shard_ts),
                uploaded_photo("pid-main", "mk-main", recent_ts),
            ],
            Some("Album A"),
            &[PostRecord::new("p1")],
        )
        .expect("record photos");
    db_path
}

#[test]
fn albums_blocking_returns_one_entry_per_google_photos_target() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = seed_db(&dir);
    let state = PickerState::new(db_path);

    let roster = state.albums_blocking(None).expect("roster");
    assert_eq!(roster.total, 2);
    assert_eq!(roster.picked, 0);
    assert_eq!(roster.albums[0].album_name, "Album A");
    assert_eq!(roster.albums[0].start_year, i32::MIN);
    assert_eq!(roster.albums[0].cells, Vec::new());
    assert_eq!(roster.albums[1].album_name, "Album A 2015–2020");
    assert_eq!(roster.albums[1].start_year, 2015);
    assert_eq!(roster.albums[1].end_year, 2020);
    assert_eq!(roster.albums[1].cells, Vec::new());

    let focused = state.albums_blocking(Some("Album A")).expect("focused");
    assert_eq!(focused.albums[0].cells.len(), 1);
    assert_eq!(focused.albums[0].cells[0].pid, "pid-main");
    assert_eq!(focused.albums[1].cells.len(), 1);
    assert_eq!(focused.albums[1].cells[0].pid, "pid-shard");
    assert_eq!(focused.albums[1].cells[0].uid, "u1");
    assert_eq!(
        focused.albums[1].cells[0].media_key.as_deref(),
        Some("mk-shard")
    );
}

#[test]
fn focused_album_fills_the_cover_sheet_with_the_highest_ranked_candidates() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = seed_db(&dir);
    let db = SyncDatabase::open(&db_path).expect("open temp db");
    let ts = display_year_start_unix_secs(2025).expect("year start") as f64;
    let photos: Vec<_> = (0..=COVER_CELL_LIMIT)
        .map(|i| uploaded_photo(&format!("photo-{i}"), &format!("key-{i}"), ts + i as f64))
        .collect();
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1".to_owned()],
            &photos,
            Some("Album A"),
            &[PostRecord::new("p1")],
        )
        .expect("record candidates");
    let focused = PickerState::new(db_path)
        .albums_blocking(Some("Album A"))
        .expect("rank candidates");
    let cells = &focused.albums[0].cells;
    assert_eq!(cells.len(), COVER_CELL_LIMIT);
    assert_eq!(cells[0].pid, format!("photo-{COVER_CELL_LIMIT}"));
    assert_eq!(cells[COVER_CELL_LIMIT - 1].pid, "photo-1");
}

#[test]
fn pick_cover_blocking_writes_the_target_row_and_rejects_ineligible_photos() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = seed_db(&dir);
    let state = PickerState::new(db_path);

    let (target, payload) = state
        .pick_cover_target_blocking("u1", "pid-shard")
        .expect("pick shard");
    assert_eq!(target.title, "Album A 2015–2020");
    assert_eq!(target.logical_album, "Album A");
    assert_eq!(target.start_year, 2015);
    assert_eq!(target.album_num, payload.albums[1].album_num);
    assert_eq!(payload.picked, 1);
    assert_eq!(payload.albums[1].cover.as_deref(), Some("mk-shard"));
    assert!(payload.albums[1].picked);
    assert!(payload.albums.iter().all(|album| album.cells.is_empty()));
    assert!(!payload.albums[0].picked);

    assert!(matches!(
        state.pick_cover_blocking("u1", "unknown_pid"),
        Err(CoverError::Validation(_))
    ));
    assert!(matches!(
        state.pick_cover_blocking("unknown_uid", "pid-main"),
        Err(CoverError::Validation(_))
    ));

    let (title, payload) = state
        .pick_cover_blocking("u1", "pid-main")
        .expect("pick primary");
    assert_eq!(title, "Album A");
    assert_eq!(payload.picked, 2);
    assert_eq!(payload.albums[0].cover.as_deref(), Some("mk-main"));
}

#[test]
fn albums_blocking_on_a_missing_database_is_empty() {
    let dir = TempDir::new().expect("tempdir");
    let state = PickerState::new(dir.path().join("missing.sqlite3"));
    let roster = state
        .albums_blocking(Some("Album A"))
        .expect("empty roster");
    assert_eq!(roster.total, 0);
    assert_eq!(roster.picked, 0);
    assert_eq!(roster.albums, Vec::new());
}
