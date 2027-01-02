//! Integration tests for `photos`.

use std::collections::{HashMap, HashSet};

use tempfile::TempDir;
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_db::queries::PhotoFilterParams;
use w2g_db::{
    DISPLACED_TRASH_PENDING_PREFIX, DbError, PendingPhoto, PhotoRecord, PostRecord, ReadOnlyDb,
    ReadOnlyPool, SyncDatabase,
};

use crate::checkpoints::batches_synced;
use crate::queries::seed_dashboard_failure_and_upload_rows;
use crate::support::seed_uploaded_album_photo;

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

    let matches = db
        .read_view()
        .cleanup_key_matches(&[
            "dk_trashed_only",
            "dk_trashed_only",
            "dk_mixed",
            "dk_missing",
            "dk_missing",
            "",
        ])
        .unwrap();
    assert_eq!(
        matches.uploaded_notes,
        HashMap::from([("dk_mixed".into(), None)])
    );
    assert_eq!(
        matches.local_trashed,
        HashSet::from(["dk_trashed_only".into()])
    );
    assert!(matches.other_status.is_empty());
    assert_eq!(matches.untracked, 1);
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

#[test]
fn search_trash_only_reconciles_unambiguous_uploads_and_committed_attaches() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    use PhotoStatus::{Failed, Pending, Uploaded};
    use w2g_db::PendingUpload;
    for (pid, key, media, status) in [
        ("one", Some("key-1"), "two-keys", Uploaded),
        ("two", Some("key-2"), "two-keys", Uploaded),
        ("conflicting-key", None, "two-keys", Uploaded),
        ("three", Some("key-3"), "media-3a", Uploaded),
        ("four", Some("key-3"), "media-3b", Uploaded),
        ("conflicting-media", None, "media-3a", Uploaded),
        ("five", Some("key-5"), "media-5", Uploaded),
        ("committed", None, "media-5", Pending),
        ("ambiguous-attach", None, "two-keys", Pending),
        ("historical", None, "media-5", Failed),
        ("intent", Some("key-5"), "", Pending),
        ("keyless", None, "", Pending),
    ] {
        let mut photo = PhotoRecord::new(pid, pid, status);
        photo.dedup_key = key.map(str::to_owned);
        photo.media_key = Some(media.to_owned());
        db.photos
            .record_batch_sync("u", 1, &[pid], &[photo], None, &[PostRecord::new(pid)])
            .unwrap();
    }
    let notes = ["key-1", "key-3", "key-5", "remote-only"]
        .map(|k| (k.into(), "search:poster".into()))
        .into();
    let pending = |pid| db.photos.pending_upload("u", pid).unwrap();
    assert!(matches!(
        pending("committed"),
        Some(PendingUpload::Attach {
            dedup_key: None,
            ..
        })
    ));
    assert_eq!(db.photos.mark_search_matches_trashed(&notes).unwrap(), 5);
    assert_eq!(pending("committed"), None);
    let committed = db.query_photo_detail("u", "committed").unwrap().unwrap();
    assert_eq!(committed.item.status, "trashed");
    assert_eq!(committed.dedup_key.as_deref(), Some("key-5"));
    assert_eq!(committed.item.last_error.as_deref(), Some("search:poster"));
    assert_eq!(committed.post_status.as_deref(), Some("done"));
    assert!(
        matches!(pending("intent"), Some(PendingUpload::Reconcile { dedup_key }) if dedup_key == "key-5")
    );
    assert!(matches!(
        pending("ambiguous-attach"),
        Some(PendingUpload::Attach {
            dedup_key: None,
            ..
        })
    ));
    for (pid, status) in [
        ("conflicting-key", "uploaded"),
        ("conflicting-media", "uploaded"),
        ("ambiguous-attach", "pending"),
        ("historical", "failed"),
        ("keyless", "pending"),
    ] {
        let row = db.query_photo_detail("u", pid).unwrap().unwrap();
        assert_eq!(row.dedup_key, None);
        assert_eq!(row.item.status, status);
        assert_eq!(row.item.last_error, None);
    }
}
