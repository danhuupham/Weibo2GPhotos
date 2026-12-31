//! Integration tests for the pure-Rust dashboard query engine, versioned caches, and Sina CDN helpers.

use std::path::Path;
use std::sync::Arc;

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::{CaptionStatus, PhotoStatus, PostStatus};
use w2g_core::net::sina_cdn::{CdnError, ThumbSize, next_sina_url, rotate_sina_host};
use w2g_db::queries::{DEFAULT_CHART_DAYS, PhotoFilterParams, PhotoSortOrder, classify_error};
use w2g_db::runs::FinishSyncRunParams;
use w2g_db::{
    PendingPhoto, PhotoFailureParams, PhotoRecord, PostRecord, ReadOnlyDb, SyncDatabase,
    db_version_token, require_current_schema,
};
use w2g_desktop::dashboard_cache::{CdnFetcher, DashboardState};
use w2g_desktop::types::JobKind;

struct MockCdn;

impl CdnFetcher for MockCdn {
    fn fetch_bytes(&self, _url: &str) -> Result<Vec<u8>, CdnError> {
        Ok(b"\xff\xd8FAKEJPEG\xff\xd9".to_vec())
    }
}

fn create_empty_db(path: &Path) {
    let db = SyncDatabase::open(path).expect("open temp db");
    db.close();
}

fn seed_base_db(path: &Path) {
    let db = SyncDatabase::open(path).expect("open db for seed");
    db.discovery
        .set_user_screen_name("uid123", "Tester One")
        .expect("user 1");
    db.discovery
        .set_user_screen_name("uid456", "Tester Two")
        .expect("user 2");
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["uid123".to_owned()]))
        .expect("configured album");
    db.albums
        .set_album_id("Album A", "gphotos-id-1")
        .expect("album");

    let mut post_1 = PostRecord::new("post_1");
    post_1.bid = Some("BID1".to_owned());
    post_1.posted_ts = Some(1_700_000_000.0);
    post_1.content = Some("post one text".to_owned());
    post_1.pic_count = 2;
    post_1.status = Some(PostStatus::Done);

    let mut post_2 = PostRecord::new("post_2");
    post_2.bid = Some("BID2".to_owned());
    post_2.posted_ts = Some(1_700_000_500.0);
    post_2.content = Some("post two text".to_owned());
    post_2.pic_count = 1;
    post_2.status = Some(PostStatus::Pending);

    let mut post_3 = PostRecord::new("post_3");
    post_3.bid = Some("BID3".to_owned());
    post_3.posted_ts = Some(1_700_000_900.0);
    post_3.content = Some("post three text".to_owned());
    post_3.pic_count = 1;
    post_3.status = Some(PostStatus::Pending);

    let mut abc100 = PhotoRecord::new("abc100", "post_1", PhotoStatus::Uploaded);
    abc100.pic_idx = 1;
    abc100.total_pics = 2;
    abc100.taken_ts = Some(1_700_000_000.0);
    abc100.taken_at = Some("2023-11-14".to_owned());
    abc100.final_bytes = Some(12345);
    abc100.width = Some(4000);
    abc100.height = Some(6000);
    abc100.face_confidence = Some(0.95);
    abc100.filename = Some("u123-p1-i01.jpg".to_owned());
    abc100.dedup_key = Some("dedup-1".to_owned());
    abc100.caption_status = CaptionStatus::Applied;

    let mut abc300 = PhotoRecord::new("abc300", "post_1", PhotoStatus::NoFace);
    abc300.pic_idx = 2;
    abc300.total_pics = 2;
    abc300.taken_ts = Some(1_700_000_100.0);
    abc300.taken_at = Some("2023-11-14".to_owned());
    abc300.filename = Some("u123-p1-i02.jpg".to_owned());

    db.photos
        .record_batch_sync(
            "uid123",
            3,
            &["post_1", "post_2"],
            &[abc100, abc300],
            Some("Album A"),
            &[post_1, post_2],
        )
        .expect("seed uid123 batch");
    db.metadata
        .set_photo_favorite("uid123", "abc100", true)
        .expect("favorite");
    db.discovery
        .record_discovery_page("uid123", &["post_2"], &[], Some("cursor-abc"), true, &[])
        .expect("cursor");

    for _ in 0..2 {
        db.photos
            .record_photo_failure(&PhotoFailureParams {
                uid: "uid123",
                pid: "abc200",
                post_id: "post_2",
                error: "boom",
                pic_idx: 1,
                total_pics: 1,
                ext: ".jpg",
                taken_at: Some("2023-11-14"),
                taken_ts: Some(1_700_000_500.0),
                live_video_url: None,
            })
            .expect("abc200 failure");
    }

    let mut gif400 = PhotoRecord::new("gif400", "post_3", PhotoStatus::Gif);
    gif400.pic_idx = 1;
    gif400.total_pics = 1;
    ".gif".clone_into(&mut gif400.ext);
    gif400.taken_ts = Some(1_700_000_900.0);
    gif400.taken_at = Some("2023-11-14".to_owned());
    gif400.filename = Some("u456-p3-i01.gif".to_owned());
    db.photos
        .record_batch_sync("uid456", 0, &["post_3"], &[gif400], None, &[post_3])
        .expect("seed uid456 batch");

    let run_id = db.runs.start_sync_run(Some("sync")).expect("start run");
    let mut fin = FinishSyncRunParams::completed(run_id);
    fin.photos_uploaded = 1;
    fin.photos_rejected = 1;
    db.runs.finish_sync_run(&fin).expect("finish run");
    db.close();
}

#[test]
fn read_only_missing_db_never_created_and_current_schema_accepted() {
    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("absent.db");
    assert!(ReadOnlyDb::open_for(&missing, "dashboard").is_err());
    assert!(!missing.exists(), "missing DB must never be created");

    let db_path = dir.path().join("current.db");
    create_empty_db(&db_path);
    require_current_schema(&db_path, "dashboard").expect("schema accepted");
    let ro = ReadOnlyDb::open_for(&db_path, "dashboard").expect("open ro");
    assert!(ro.check_integrity().expect("integrity"));
}

fn seed_backlog_rows(path: &Path) {
    let db = SyncDatabase::open(path).expect("open db for backlog seed");

    let mut post_9 = PostRecord::new("post_9");
    post_9.bid = Some("BID9".to_owned());
    post_9.posted_ts = Some(1_700_001_000.0);
    post_9.content = Some("fixture post".to_owned());
    post_9.pic_count = 12;
    post_9.status = Some(PostStatus::Pending);

    let mut bk1 = PhotoRecord::new("bk1", "post_9", PhotoStatus::Uploaded);
    bk1.pic_idx = 1;
    bk1.taken_ts = Some(1_700_001_001.0);
    bk1.filename = Some("u123-p9-i01.jpg".to_owned());

    let mut bk3 = PhotoRecord::new("bk3", "post_9", PhotoStatus::NoFace);
    bk3.pic_idx = 3;
    bk3.taken_ts = Some(1_700_001_003.0);
    bk3.filename = Some("u123-p9-i03.jpg".to_owned());

    let mut bk4 = PhotoRecord::new("bk4", "post_9", PhotoStatus::Uploaded);
    bk4.pic_idx = 4;
    bk4.taken_ts = Some(1_700_001_004.0);
    bk4.filename = Some("u123-p9-i04.jpg".to_owned());

    let mut fx5 = PhotoRecord::new("fx5", "post_9", PhotoStatus::Failed);
    fx5.pic_idx = 9;
    fx5.taken_ts = Some(1_700_001_009.0);
    fx5.filename = Some("u123-p9-i09.jpg".to_owned());
    fx5.last_error = Some("boom-terminal: 7 things".to_owned());

    db.photos
        .record_batch_sync(
            "uid123",
            4,
            &["post_9"],
            &[bk1, bk3, bk4, fx5],
            None,
            &[post_9],
        )
        .expect("seed backlog batch");

    let mut bk2 = PendingPhoto::new("bk2", "post_9", None, 2, 12);
    bk2.taken_ts = Some(1_700_001_002.0);
    let mut fx6 = PendingPhoto::new("fx6", "post_9", None, 10, 12);
    fx6.taken_ts = Some(1_700_001_010.0);
    db.discovery
        .add_pending("uid123", &["post_9"], &[bk2, fx6], &[])
        .expect("pending rows");

    let retries = [
        ("fx1", 5, 1_700_001_005.0, 3, "live photo video unavailable"),
        ("fx2", 6, 1_700_001_006.0, 2, "live photo video unavailable"),
        ("fx3", 7, 1_700_001_007.0, 1, "HTTP Error 404: Not Found"),
        ("fx4", 8, 1_700_001_008.0, 4, "Error encoding field 1->1->2"),
    ];
    for (pid, pic_idx, ts, attempts, err) in retries {
        for _ in 0..attempts {
            db.photos
                .record_photo_failure(&PhotoFailureParams {
                    uid: "uid123",
                    pid,
                    post_id: "post_9",
                    error: err,
                    pic_idx,
                    total_pics: 12,
                    ext: ".jpg",
                    taken_at: None,
                    taken_ts: Some(ts),
                    live_video_url: None,
                })
                .expect("retry row");
        }
    }
    db.close();
}

#[test]
fn classify_errors_and_sina_cdn_helpers() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("ver.db");
    create_empty_db(&db_path);
    seed_base_db(&db_path);
    seed_backlog_rows(&db_path);

    let ro = ReadOnlyDb::open(&db_path).expect("ro");
    let capped = ro.query_failures_with_cap(2).expect("capped failures");
    assert!(capped.truncated);
    assert_eq!(capped.retrying_total, 5);
    assert_eq!(capped.dead_total, 1);
    let sum_counts: i64 = capped.classes.iter().map(|c| c.count).sum();
    assert_eq!(sum_counts, 6);

    assert_eq!(classify_error(None), "unknown");
    assert_eq!(classify_error(Some("   ")), "unknown");
    assert_eq!(
        classify_error(Some("HTTP Error 404: Not Found")),
        "http 404"
    );
    assert_eq!(classify_error(Some("HTTP 503: Unavailable")), "http 503");
    assert_eq!(
        classify_error(Some("protobuf encode failed")),
        "upload protobuf encode"
    );
    assert_eq!(
        classify_error(Some("live photo video unavailable")),
        "live photo clip unavailable"
    );
    assert_eq!(
        classify_error(Some("Cannot open blob 42 at https://wx1.sinaimg.cn/x.jpg")),
        "Cannot open blob # at <url>"
    );

    let _ = db_version_token(&db_path);
    let u1 = next_sina_url("https://wx1.sinaimg.cn/thumb300/abc.jpg");
    let u2 = rotate_sina_host(&u1, 1);
    assert_ne!(u1, u2);
}

#[test]
fn job_kind_display_labels_are_human_readable() {
    assert_eq!(JobKind::Sync.display_label(), "Sync");
    assert_eq!(JobKind::SetCovers.display_label(), "Apply Covers");
    assert_eq!(JobKind::SetCovers.display_label(), "Apply Covers");
    assert_eq!(JobKind::SetSortOrder.display_label(), "Sort Order");
    assert_eq!(JobKind::SearchAndTrash.display_label(), "Search & Trash");
    assert_eq!(
        JobKind::SearchAndArchive.display_label(),
        "Search & Archive"
    );
    assert_eq!(JobKind::ArchiveToTrash.display_label(), "Archive to Trash");
    assert_eq!(JobKind::RestoreTrash.display_label(), "Restore Trash");
    assert_eq!(JobKind::CheckDb.display_label(), "Check DB");
    assert_eq!(JobKind::Vacuum.display_label(), "Vacuum");
    assert_eq!(JobKind::ResetAccount.display_label(), "Reset Account");
}

#[test]
fn dashboard_blocking_methods_handle_missing_db_without_creating_file() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("absent_studio.db");
    let state = DashboardState::new(db_path.clone(), Arc::new(MockCdn));

    let ov = state
        .overview_blocking(DEFAULT_CHART_DAYS, Some(12), false)
        .expect("missing db overview");
    assert_eq!(ov.summary.photos_total, 0);
    assert_eq!(ov.series.uploads_per_day.len(), 24);
    assert!(ov.db_size_bytes.is_none());

    assert!(state.albums_blocking(false).expect("albums").is_empty());
    assert_eq!(state.photo_accounts_blocking().expect("accounts"), []);

    let failures = state.failures_blocking(false).expect("failures");
    assert_eq!(failures.retrying_total, 0);
    assert_eq!(failures.dead_total, 0);
    assert!(failures.classes.is_empty());

    let page = state
        .photos_blocking(&PhotoFilterParams {
            per_page: 18,
            ..Default::default()
        })
        .expect("photos");
    assert_eq!(page.total, 0);
    assert_eq!(page.per_page, 18);
    assert_eq!(page.pages, 1);
    assert!(page.items.is_empty());

    assert!(
        state
            .photo_detail_blocking("uid123", "abc100")
            .expect("detail")
            .is_none()
    );
    assert!(
        state
            .resolve_thumb_url_with_ext_blocking("abc100", None, ThumbSize::Small)
            .expect("thumb")
            .is_none()
    );
    assert!(!db_path.exists(), "missing DB must never be created");
}

#[test]
fn dashboard_blocking_methods_cache_invalidate_and_resolve_thumbs() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("blocking_studio.db");
    create_empty_db(&db_path);
    seed_base_db(&db_path);
    seed_backlog_rows(&db_path);

    let state = DashboardState::new(db_path.clone(), Arc::new(MockCdn));
    let ver1 = db_version_token(&db_path);
    assert_ne!(ver1, "missing");

    let ov1 = state.overview_blocking(14, None, false).expect("ov1");
    let ov2 = state.overview_blocking(14, None, false).expect("ov2");
    assert!(Arc::ptr_eq(&ov1, &ov2));
    assert_eq!(
        (ov1.summary.photos_total, ov1.summary.albums_total),
        (14, 1)
    );

    let ov_12h = state.overview_blocking(14, Some(12), false).expect("ov12h");
    assert_eq!(
        (
            ov_12h.series.uploads_per_day.len(),
            ov_12h.summary.photos_total
        ),
        (24, 14)
    );

    let al1 = state.albums_blocking(false).expect("albums1");
    let al2 = state.albums_blocking(false).expect("albums2");
    assert!(Arc::ptr_eq(&al1, &al2));
    assert_eq!(al1.len(), 1);

    let accounts = state.photo_accounts_blocking().expect("accounts");
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().any(|a| a.uid == "uid123"
        && a.screen_name.as_deref() == Some("Tester One")
        && a.album.as_deref() == Some("Album A")));

    let fa1 = state.failures_blocking(false).expect("failures1");
    let fa2 = state.failures_blocking(false).expect("failures2");
    assert!(Arc::ptr_eq(&fa1, &fa2));
    assert_eq!((fa1.retrying_total, fa1.dead_total), (5, 1));

    let page1 = state
        .photos_blocking(&PhotoFilterParams {
            album: Some(" Album A "),
            status: Some("pending"),
            page: 1,
            per_page: 2,
            ..Default::default()
        })
        .expect("page1");
    assert!(page1.total >= 1);

    let detail = state
        .photo_detail_blocking("uid123", "abc100")
        .expect("detail")
        .expect("abc100 exists");
    assert_eq!(detail.screen_name.as_deref(), Some("Tester One"));
    assert!(
        state
            .photo_detail_blocking("", "abc100")
            .expect("empty uid")
            .is_none()
    );

    let (sm_url, sm_ext) = state
        .resolve_thumb_url_with_ext_blocking("abc100", None, ThumbSize::Small)
        .expect("small thumb")
        .expect("known pid");
    assert!(sm_url.ends_with("/thumb300/abc100.jpg"));
    assert_eq!(sm_ext, ".jpg");

    let (pv_url, pv_ext) = state
        .resolve_thumb_url_with_ext_blocking("abc100", None, ThumbSize::Preview)
        .expect("preview thumb from ext_cache")
        .expect("known pid");
    assert!(pv_url.ends_with("/mw1024/abc100.jpg"));
    assert_eq!(pv_ext, ".jpg");

    assert!(
        state
            .resolve_thumb_url_with_ext_blocking("unknown_pid", None, ThumbSize::Small)
            .expect("unknown thumb")
            .is_none()
    );
    assert!(
        state
            .resolve_thumb_url_with_ext_blocking("../bad", None, ThumbSize::Small)
            .is_err()
    );
    assert_eq!(
        state
            .resolve_thumb_url_with_ext_blocking("gif400", None, ThumbSize::Small)
            .unwrap(),
        Some((
            "https://wx1.sinaimg.cn/thumb300/gif400.gif".into(),
            ".gif".into()
        ))
    );

    let db = SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album B", vec!["uid789".to_owned()]))
        .expect("configured album B");
    db.albums
        .set_album_id("Album B", "gphotos-id-2")
        .expect("insert album B");
    db.close();

    assert_ne!(db_version_token(&db_path), ver1);
    assert_eq!(state.albums_blocking(false).expect("albums3").len(), 2);
    assert_eq!(
        state
            .overview_blocking(14, None, true)
            .expect("ov force")
            .summary
            .albums_total,
        2
    );
}

#[test]
fn photos_page_cursor_search_caches_and_ext_fast_path() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("photos_caches.sqlite3");
    let db = SyncDatabase::open(&db_path).expect("open db");

    let mut rows = Vec::new();
    for i in 1..=6 {
        let mut rec = PhotoRecord::new(format!("pid_{i:02}"), "post_cache", PhotoStatus::Uploaded);
        rec.taken_ts = Some(1_700_000_000.0 + f64::from(i * 10));
        rec.photo_score = f64::from(i * 10);
        rec.filename = Some(format!("Cached_Shot_{i:02}.png"));
        rec.last_error = Some(format!("cached_shot_{i:02}"));
        rows.push(rec);
    }
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_cache"],
            &rows,
            Some("CacheAlb"),
            &[PostRecord::new("post_cache")],
        )
        .expect("seed batch");
    db.close();

    let state = DashboardState::new(db_path, Arc::new(MockCdn));

    let oldest_p1 = state
        .photos_blocking(&PhotoFilterParams {
            order: PhotoSortOrder::Oldest,
            page: 1,
            per_page: 2,
            ..Default::default()
        })
        .expect("oldest p1");
    assert_eq!(oldest_p1.items[0].pid, "pid_01");
    assert_eq!(oldest_p1.items[1].pid, "pid_02");

    let score_p1 = state
        .photos_blocking(&PhotoFilterParams {
            order: PhotoSortOrder::Score,
            page: 1,
            per_page: 2,
            ..Default::default()
        })
        .expect("score p1");
    assert_eq!(score_p1.items[0].pid, "pid_06");
    assert_eq!(score_p1.items[1].pid, "pid_05");

    let score_p2 = state
        .photos_blocking(&PhotoFilterParams {
            order: PhotoSortOrder::Score,
            page: 2,
            per_page: 2,
            ..Default::default()
        })
        .expect("score p2");
    assert_eq!(score_p2.items[0].pid, "pid_04");
    assert_eq!(score_p2.items[1].pid, "pid_03");

    let score_p1_cached = state
        .photos_blocking(&PhotoFilterParams {
            order: PhotoSortOrder::Score,
            page: 1,
            per_page: 2,
            ..Default::default()
        })
        .expect("score p1 cached");
    assert_eq!(score_p1_cached.items[0].pid, "pid_06");

    let search_p1 = state
        .photos_blocking(&PhotoFilterParams {
            q: Some("cached_shot"),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: 2,
            ..Default::default()
        })
        .expect("search p1");
    assert_eq!(search_p1.total, 6);
    assert_eq!(search_p1.items[0].pid, "pid_06");
    let search_p2 = state
        .photos_blocking(&PhotoFilterParams {
            q: Some("cached_shot"),
            order: PhotoSortOrder::Newest,
            page: 2,
            per_page: 2,
            ..Default::default()
        })
        .expect("search p2");
    assert_eq!(search_p2.items[0].pid, "pid_04");

    assert_note_page_boundaries(&state);

    let (fast_url, fast_ext) = state
        .resolve_thumb_url_with_ext_blocking("unindexed_pid_fast", Some(".webp"), ThumbSize::Small)
        .expect("fast ext")
        .expect("some url");
    assert!(fast_url.ends_with("/thumb300/unindexed_pid_fast.webp"));
    assert_eq!(fast_ext, ".webp");
    let (gif, ext) = state
        .resolve_thumb_url_with_ext_blocking("pid_01", Some("GIF"), ThumbSize::Small)
        .unwrap()
        .unwrap();
    assert_eq!(gif, "https://wx1.sinaimg.cn/thumb300/pid_01.gif");
    assert_eq!(ext, ".gif");
    assert!(
        state
            .resolve_thumb_url_with_ext_blocking("pid_01", Some(".svg"), ThumbSize::Small)
            .is_err()
    );
}

fn assert_note_page_boundaries(state: &DashboardState) {
    // A cached count for a broad query must not leak into a narrow or empty
    // search. Changing sort and page size must retain the *same* scoped total.
    for (note, order, page, per_page, total, pids) in [
        (
            "note:",
            PhotoSortOrder::Oldest,
            2,
            3,
            6,
            vec!["pid_04", "pid_05", "pid_06"],
        ),
        (
            "cached_shot_04",
            PhotoSortOrder::Uploads,
            1,
            1,
            1,
            vec!["pid_04"],
        ),
        (
            "CACHED_SHOT_04",
            PhotoSortOrder::Score,
            i64::MAX,
            2,
            1,
            vec![],
        ),
        ("no match", PhotoSortOrder::Newest, 1, 30, 0, vec![]),
    ] {
        let result = state
            .photos_blocking(&PhotoFilterParams {
                q: Some(note),
                order,
                page,
                per_page,
                ..Default::default()
            })
            .expect("scoped note results");
        assert_eq!((result.total, result.page), (total, page));
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.pid.as_str())
                .collect::<Vec<_>>(),
            pids
        );
    }
}
