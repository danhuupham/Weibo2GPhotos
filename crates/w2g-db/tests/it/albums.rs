//! Integration tests for `albums`.

use std::collections::HashMap;

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::PhotoStatus;
use w2g_db::{DbError, PhotoFailureParams, PhotoRecord, PostRecord, ReadOnlyPool, SyncDatabase};

use crate::support::raw_sqlite;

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
