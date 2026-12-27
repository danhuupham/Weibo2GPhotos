//! Full sync run around discovery and audit writes. No test hooks in production.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rusqlite::Connection;
use tempfile::TempDir;
use w2g_core::config::Settings;
use w2g_core::config_profiles::{AlbumEntry, MetadataMode, ScreeningMode};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::SyncDatabase;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::error::SyncError;
use w2g_sync::models::SyncStats;
use w2g_sync::sync_run::{SyncDeps, run_sync_with_deps};
use w2g_weibo::models::{ImageWallItem, Post};

use super::ledger::{ALBUM, Mode};
use super::support::{MockMedia, MockWeibo, make_patterned_jpeg, test_settings_and_db_at};
use super::{OWNER, PEER, local_album, path, remote};

const PID: &str = "photo1";
const POST: &str = "1000001";

fn scoped_settings(root: &Path) -> (Settings, Arc<SyncDatabase>) {
    let (mut settings, db) = test_settings_and_db_at(
        root,
        &path(root),
        vec![(local_album(root).to_owned(), vec![OWNER.to_owned()])],
    );
    settings.scoped = true;
    settings.screening.mode = ScreeningMode::AllPhotos;
    settings.metadata_mode = MetadataMode::Preserve;
    (settings, db)
}

fn setup(root: &Path) -> Settings {
    let (settings, db) = scoped_settings(root);
    for (name, uid, id) in [
        (local_album(root), OWNER, ALBUM),
        ("Unselected", PEER, "unselected-id"),
    ] {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(name, vec![uid.to_owned()]))
            .unwrap();
        db.albums.set_album_id(name, id).unwrap();
    }
    settings
}

fn run(root: &Path, settings: &Settings) -> (Result<SyncStats, SyncError>, usize) {
    run_with_mode(root, settings, Mode::Online)
}

fn run_with_mode(
    root: &Path,
    settings: &Settings,
    mode: Mode,
) -> (Result<SyncStats, SyncError>, usize) {
    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_pages.lock().unwrap().insert(
        OWNER.into(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: POST.into(),
                pid_hint: Some(PID.into()),
            }],
            None,
        )],
    );
    let original = format!("https://wx1.sinaimg.cn/large/{PID}.jpg");
    weibo.posts.lock().unwrap().insert(
        POST.into(),
        Ok(Post {
            id: POST.into(),
            pic_urls: vec![original.clone()],
            ..Default::default()
        }),
    );
    let media = Arc::new(MockMedia::default());
    let image = make_patterned_jpeg(180, 180, 13);
    media.previews.lock().unwrap().insert(
        format!("https://wx1.sinaimg.cn/mw1024/{PID}.jpg"),
        image.clone(),
    );
    media
        .originals
        .lock()
        .unwrap()
        .insert(original, Ok(Some(image)));
    let gp_client = Arc::new(
        GPhotosClient::with_backend("synthetic", remote(root, mode)).with_retry_sleeps(false),
    );
    let result = run_sync_with_deps(
        settings,
        SyncDeps {
            db: Arc::new(SyncDatabase::open_existing(path(root)).unwrap()),
            weibo: Arc::<MockWeibo>::clone(&weibo),
            gp_client,
            media,
            face_filter: None,
            shutdown: Arc::new(GracefulShutdown::new()),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        Some(1),
        true,
    );
    (result, weibo.wall_calls.load(Ordering::SeqCst))
}

#[test]
fn failed_completion_receipt_is_not_reported_as_success() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let settings = setup(root);
    let probe = Connection::open(path(root)).unwrap();
    probe.execute_batch("CREATE TRIGGER synthetic_receipt BEFORE INSERT ON sync_runs WHEN NEW.completed_at IS NOT NULL
        BEGIN SELECT RAISE(ABORT,'synthetic final receipt failure'); END").unwrap();
    let (first, wall_calls) = run(root, &settings);
    assert!(
        wall_calls <= 1,
        "unexpected repeated discovery: {wall_calls}"
    );
    assert_eq!(
        remote(root, Mode::Online).counts(),
        (1, 1, 1),
        "fixture must complete real upload and attachment before receipt failure"
    );
    let pending_receipts: i64 = probe
        .query_row(
            "SELECT count(*) FROM sync_runs WHERE status IS NULL AND completed_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pending_receipts, 1);
    let err =
        first.expect_err("successful sync must not be reported if the final receipt was not saved");
    assert!(
        err.to_string().contains("synthetic final receipt failure"),
        "{err}"
    );
    probe
        .execute_batch("DROP TRIGGER synthetic_receipt")
        .unwrap();
    let (resumed, wall_calls) = run(root, &settings);
    assert!(
        wall_calls <= 1,
        "unexpected repeated discovery: {wall_calls}"
    );
    assert_eq!(resumed.unwrap().uploaded, 0);
    assert_eq!(remote(root, Mode::Online).counts(), (1, 1, 1));
    let statuses = probe
        .prepare("SELECT status FROM sync_runs ORDER BY run_id")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(statuses, ["interrupted", "completed"]);
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    assert_eq!(
        db.query_photo_detail(OWNER, PID)
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
    assert!(db.query_photo_detail(PEER, PID).unwrap().is_none());
}

#[test]
fn discovery_write_failure_never_advances_past_a_lost_page() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let settings = setup(root);
    let probe = Connection::open(path(root)).unwrap();
    probe.execute_batch("CREATE TRIGGER synthetic_discovery BEFORE INSERT ON photos WHEN NEW.status='pending' AND NEW.dedup_key IS NULL
        BEGIN SELECT RAISE(ABORT,'synthetic discovery failure'); END").unwrap();
    let (first, wall_calls) = run(root, &settings);
    assert!(
        wall_calls <= 1,
        "unexpected repeated discovery: {wall_calls}"
    );
    assert!(first.is_err() || first.is_ok_and(|stats| stats.uploaded == 0));
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let state = db.discovery.get_user_state(OWNER).unwrap();
    assert!(
        !state.discovery_completed
            && !state.full_sync_completed
            && state.discovery_cursor.is_none()
    );
    assert!(db.query_photo_detail(OWNER, PID).unwrap().is_none());
    assert_eq!(remote(root, Mode::Online).counts(), (0, 0, 0));
    probe
        .execute_batch("DROP TRIGGER synthetic_discovery")
        .unwrap();
    let (resumed, wall_calls) = run(root, &settings);
    assert!(
        wall_calls <= 1,
        "unexpected repeated discovery: {wall_calls}"
    );
    assert_eq!(resumed.unwrap().uploaded, 1);
    assert_eq!(remote(root, Mode::Online).counts(), (1, 1, 1));
    assert_eq!(
        db.query_photo_detail(OWNER, PID)
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
    assert!(db.query_photo_detail(PEER, PID).unwrap().is_none());
}

#[test]
fn process_exit_after_discovery_keeps_the_queue_and_interrupted_receipt() {
    const CHILD: &str = "W2G_RECOVERY_SYNTHETIC_JOB_EXIT";
    const NAME: &str =
        "receipts::process_exit_after_discovery_keeps_the_queue_and_interrupted_receipt";
    if std::env::var_os(CHILD).is_some() {
        let dir = std::env::current_dir().unwrap();
        assert!(dir.join("synthetic-worker-marker").is_file());
        let (settings, _) = scoped_settings(&dir);
        let result = run_with_mode(&dir, &settings, Mode::ExitAt("before-commit".into()));
        panic!("synthetic provider must exit before commit: {result:?}");
    }
    let home = TempDir::new().unwrap();
    let root = home.path();
    let settings = setup(root);
    std::fs::write(root.join("synthetic-worker-marker"), b"offline test only").unwrap();
    super::expect_worker_exit(root, NAME, CHILD, "before-commit");
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let row = db.query_photo_detail(OWNER, PID).unwrap().unwrap();
    assert_eq!(row.item.status, "pending");
    assert!(row.dedup_key.is_some() && row.media_key.is_none());
    assert!(db.query_photo_detail(PEER, PID).unwrap().is_none());
    let provider = remote(root, Mode::Online);
    assert_eq!(provider.counts(), (0, 0, 1));
    let probe = Connection::open(path(root)).unwrap();
    assert_eq!(
        probe
            .query_row::<i64, _, _>(
                "SELECT COUNT(*) FROM sync_runs WHERE completed_at IS NULL AND status IS NULL",
                [],
                |r| r.get(0)
            )
            .unwrap(),
        1
    );
    let (resumed, wall_calls) = run(root, &settings);
    assert!(
        wall_calls <= 1,
        "unexpected repeated discovery: {wall_calls}"
    );
    assert_eq!(resumed.unwrap().uploaded, 1);
    let statuses = probe
        .prepare("SELECT status FROM sync_runs ORDER BY run_id")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(statuses, ["interrupted", "completed"]);
    assert_eq!(provider.counts(), (1, 1, 2));
    let row = db.query_photo_detail(OWNER, PID).unwrap().unwrap();
    assert_eq!(row.item.status, "uploaded");
    assert_eq!(row.media_key.as_deref(), Some("item-1"));
    assert!(db.query_photo_detail(PEER, PID).unwrap().is_none());
}
