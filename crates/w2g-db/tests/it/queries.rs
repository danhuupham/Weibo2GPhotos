//! Integration tests for `queries`.

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_db::queries::{
    PhotoCursorDirection, PhotoCursorHint, PhotoFilterParams, PhotoSortOrder, classify_error,
};
use w2g_db::{
    DbError, PendingPhoto, PhotoFailureParams, PhotoRecord, PostRecord, ReadOnlyDb, ReadOnlyPool,
    SyncDatabase,
};

use crate::support::raw_sqlite;

pub(crate) fn seed_dashboard_failure_and_upload_rows(db: &SyncDatabase) -> Result<(), DbError> {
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

    raw_sqlite(&db_path)
        .execute_batch(
            "WITH RECURSIVE runs(id) AS (VALUES (1) UNION ALL SELECT id + 1 FROM runs WHERE id < 54)
             INSERT INTO sync_runs (run_id, started_at, mode, status)
             SELECT id, '2026-12-23 10:00:00', 'watch', 'interrupted' FROM runs",
        )
        .unwrap();
    let newest = db.runs.start_sync_run(Some("watch")).unwrap();
    assert_eq!(newest, 55);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let overview = ro.query_overview_summary().unwrap();
    assert_eq!(overview.recent_runs.len(), 50);
    assert_eq!(overview.recent_runs[0].run_id, newest);
    assert_eq!(overview.recent_runs[49].run_id, 6);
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
