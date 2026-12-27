//! Integration tests for `discovery`.

use std::collections::{HashMap, HashSet};

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::{PhotoStatus, PostStatus};
use w2g_db::core::ResetMode;
use w2g_db::{
    DbError, FeedWatermark, PendingPhoto, PhotoFailureParams, PhotoRecord, PostRecord, ReadOnlyDb,
    SyncDatabase, UploadedMediaRow, db_version_token,
};

use crate::support::{raw_sqlite, seed_uploaded_album_photo};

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
