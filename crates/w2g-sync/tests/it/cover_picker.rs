//! Integration tests for the DB-backed cover picker blocking API.

use tempfile::TempDir;
use w2g_core::datetime::display_year_start_unix_secs;
use w2g_core::models::PhotoStatus;
use w2g_db::records::{AlbumShardRecord, CoverSlotKey, PhotoRecord, PostRecord};
use w2g_db::{DbError, ReadOnlyDb, ReadOnlyPool, SyncDatabase};
use w2g_sync::maint::cover_picker::{COVER_CELL_LIMIT, CoverError, PickerState, albums_payload};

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
    let picker = PickerState::new(db_path);
    let focused = picker
        .albums_blocking(Some("Album A"))
        .expect("rank candidates");
    let cells = &focused.albums[0].cells;
    assert_eq!(COVER_CELL_LIMIT, 36);
    assert_eq!(cells.len(), COVER_CELL_LIMIT);
    assert_eq!(cells[0].pid, format!("photo-{COVER_CELL_LIMIT}"));
    assert_eq!(cells[COVER_CELL_LIMIT - 1].pid, "photo-1");

    // A saved cover outside the ranked 36 remains available in `cover_cell` without displacing rank 36.
    db.albums
        .set_cover_pick("u1", "photo-0")
        .expect("pick cover outside top 36");
    let after_pick = picker
        .albums_blocking(Some("Album A"))
        .expect("reload ranked candidates with saved cover");
    let album = &after_pick.albums[0];
    assert_eq!(album.cells.len(), COVER_CELL_LIMIT);
    assert!(album.cells.iter().all(|cell| cell.pid != "photo-0"));
    let saved = album
        .cover_cell
        .as_ref()
        .expect("saved cover photo outside ranked 36");
    assert_eq!(saved.pid, "photo-0");
    assert_eq!(saved.media_key.as_deref(), Some("key-0"));
    assert_eq!(saved.cell, 0);

    let reader = ReadOnlyDb::open(&picker.db_path).expect("open Studio reader");
    let all = albums_payload(&reader, Some("Album A"), 0).expect("all ranked candidates");
    let main = &all.albums[0];
    assert_eq!(&main.cells[..COVER_CELL_LIMIT], cells);
    assert_eq!(main.cells.len(), COVER_CELL_LIMIT + 2);
    assert_eq!(main.cover_cell.as_ref(), main.cells.get(COVER_CELL_LIMIT));
    assert_eq!(main.cells.last().unwrap().pid, "pid-main");
    assert_eq!(all.albums[1].cells, focused.albums[1].cells);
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

fn displayed_slot(path: &std::path::Path, pid: &str) -> CoverSlotKey {
    let (detail, slot) = ReadOnlyPool::with_actor(path, "cover-picker-test")
        .query_photo_detail_with_cover_slot("u1", pid)
        .expect("read photo and cover slot together")
        .expect("photo exists");
    assert_eq!(detail.item.pid, pid);
    slot.expect("eligible for a cover").key
}

fn assert_stale_cover(picker: &PickerState, pid: &str, slot: CoverSlotKey) {
    assert!(matches!(
        picker.pick_cover_target_if_current_blocking("u1", pid, slot),
        Err(CoverError::Db(DbError::InvalidInput(message))) if message.contains("destination changed")
    ));
}

#[test]
fn stale_cover_after_uid_moves_preserves_both_albums() {
    let dir = TempDir::new().expect("tempdir");
    let path = seed_db(&dir);
    let picker = PickerState::new(path.clone());
    let db = SyncDatabase::open(&path).expect("open temp db");
    let stale = displayed_slot(&path, "pid-main");

    db.albums
        .upsert_album_preserving_metadata(None, "Album B", None, vec!["u2".to_owned()])
        .expect("configure destination profile");
    db.albums.set_album_id("Album B", "gp-b").expect("bind B");
    let ts = display_year_start_unix_secs(2025).expect("year start") as f64;
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["p1".to_owned()],
            &[uploaded_photo("pid-b", "mk-b", ts)],
            Some("Album B"),
            &[PostRecord::new("p1")],
        )
        .expect("store B's existing photo");
    let b_pick = db
        .albums
        .set_cover_pick("u2", "pid-b")
        .expect("pick B's existing cover")
        .expect("eligible B cover");
    assert!(
        db.albums
            .mark_cover_applied(&b_pick, "gp-b", "fixture-cover-b")
            .expect("mark B's existing cover applied")
    );
    assert!(
        db.albums
            .set_cover_pick("u1", "pid-shard")
            .expect("pick a cover for A")
            .is_some()
    );

    db.albums
        .upsert_album_preserving_metadata(None, "Album A", None, vec!["u_keep".to_owned()])
        .expect("remove u1 from A while keeping A configured");
    db.albums
        .upsert_album_preserving_metadata(
            None,
            "Album B",
            None,
            vec!["u2".to_owned(), "u1".to_owned()],
        )
        .expect("move u1 into B");
    let current = displayed_slot(&path, "pid-main");
    assert_ne!(stale.album_num, current.album_num);
    assert_eq!(stale.start_year, current.start_year);
    let before_click = db
        .albums
        .list_covers(None)
        .expect("snapshot A and B after move");

    assert_stale_cover(&picker, "pid-main", stale);
    assert_eq!(
        db.albums.list_covers(None).expect("read retained covers"),
        before_click
    );
    assert!(before_click.iter().any(
        |row| row.pid == "pid-b" && row.applied_cover_id.as_deref() == Some("fixture-cover-b")
    ));
}

#[test]
fn stale_cover_after_shard_remap_preserves_picks_and_fresh_click_uses_new_shard() {
    let dir = TempDir::new().expect("tempdir");
    let path = seed_db(&dir);
    let picker = PickerState::new(path.clone());
    let db = SyncDatabase::open(&path).expect("open temp db");
    let stale = displayed_slot(&path, "pid-main");
    assert_eq!(stale.start_year, i32::MIN);
    let shard_cover = db
        .albums
        .set_cover_pick("u1", "pid-shard")
        .expect("pick existing shard cover")
        .expect("eligible shard cover");
    assert!(
        db.albums
            .mark_cover_applied(&shard_cover, "gp-a-2015", "fixture-shard-cover")
            .expect("mark shard cover applied")
    );

    db.albums
        .replace_album_shards_and_primary(
            "Album A",
            "gp-a",
            false,
            &[AlbumShardRecord {
                start_year: 2015,
                end_year: 2024,
                album_id: "gp-a-2015".to_owned(),
                sort_synced: false,
            }],
        )
        .expect("move 2024 from primary to year shard");
    let current = displayed_slot(&path, "pid-main");
    assert_eq!(current.album_num, stale.album_num);
    assert_eq!(current.start_year, 2015);
    let before_click = db
        .albums
        .list_covers(None)
        .expect("snapshot covers after remap");
    assert!(before_click.iter().any(|row| row.pid == "pid-shard"));

    assert_stale_cover(&picker, "pid-main", stale);
    assert_eq!(
        db.albums.list_covers(None).expect("read retained covers"),
        before_click
    );
    let (committed, _) = picker
        .pick_cover_target_if_current_blocking("u1", "pid-main", current)
        .expect("pick from the refreshed cover slot");
    assert_eq!(committed.album_num, current.album_num);
    assert_eq!(committed.start_year, current.start_year);
    let pick = db
        .albums
        .get_cover(current.album_num, current.start_year)
        .expect("read new pick")
        .expect("pick exists");
    assert_eq!(pick.pid, "pid-main");
    assert!(pick.applied_cover_id.is_none());
}

#[test]
fn loupe_reader_keeps_detail_when_the_photo_is_not_eligible_for_a_cover() {
    let dir = TempDir::new().expect("tempdir");
    let path = seed_db(&dir);
    let db = SyncDatabase::open(&path).expect("open temp db");
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1".to_owned()],
            &[PhotoRecord::new("pid-pending", "p1", PhotoStatus::Pending)],
            Some("Album A"),
            &[PostRecord::new("p1")],
        )
        .expect("store a pending photo");
    let reader = ReadOnlyPool::with_actor(&path, "cover-picker-test");
    let (detail, slot) = reader
        .query_photo_detail_with_cover_slot("u1", "pid-pending")
        .expect("read photo detail")
        .expect("pending photo is still visible");
    assert_eq!(detail.item.pid, "pid-pending");
    assert!(slot.is_none());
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
