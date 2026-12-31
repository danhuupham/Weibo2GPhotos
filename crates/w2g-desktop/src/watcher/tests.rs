use super::poll::select_watch_watermarks;
use super::timing::{compute_next_watch_delay, format_local_now};
use super::*;
use crate::types::ConnectionStatus;
use std::time::Duration;
use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::credentials::CredentialKey;
use w2g_core::credentials::CredentialStore;
use w2g_platform::desktop_config::{DesktopSettings, save_desktop_settings};
use w2g_sync::discovery::feed::FeedDiscoveryConfig;
use w2g_sync::discovery::watch::WatchPollOutcome;

#[test]
fn select_watch_watermarks_protects_db_watermark_against_seeding_and_mismatches() {
    let base = WatchPollOutcome {
        group_id: "110001234567890".to_owned(),
        group_id_num: Some(110_001_234_567_890),
        pages_fetched: 1,
        posts_scanned: 25,
        new_posts: Vec::new(),
        newest_watermark: Some((500_200, 1_796_210_000)),
        reached_watermark: true,
        seeded_only: false,
    };
    let existing = FeedWatermark {
        group_id: 110_001_234_567_890,
        post_id: 500_100,
        posted_ts: 1_796_205_000,
    };

    // Transient detail error yields neither session nor DB watermark.
    assert_eq!(
        select_watch_watermarks(&base, Some(existing), true),
        (None, None)
    );

    // seeded_only updates only session memory, never DB.
    let seeded = WatchPollOutcome {
        reached_watermark: false,
        seeded_only: true,
        ..base.clone()
    };
    assert_eq!(
        select_watch_watermarks(&seeded, None, false),
        (
            Some(FeedWatermark {
                group_id: 110_001_234_567_890,
                post_id: 500_200,
                posted_ts: 1_796_210_000,
            }),
            None
        )
    );

    // No existing DB watermark (fresh DB) keeps DB watermark None until full sync commits.
    assert_eq!(select_watch_watermarks(&base, None, false).1, None);

    // Mismatched group ID in DB watermark refuses DB advancement.
    let other_group = FeedWatermark {
        group_id: 999,
        ..existing
    };
    assert_eq!(
        select_watch_watermarks(&base, Some(other_group), false).1,
        None
    );

    // Gap-free poll over matching DB baseline advances both session and DB watermark.
    assert_eq!(
        select_watch_watermarks(&base, Some(existing), false),
        (
            Some(FeedWatermark {
                group_id: 110_001_234_567_890,
                post_id: 500_200,
                posted_ts: 1_796_210_000,
            }),
            Some((110_001_234_567_890, 500_200, 1_796_210_000))
        )
    );
}

#[test]
fn sync_config_snapshot_and_manual_check_update_state_immediately() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    let desktop = DesktopSettings {
        live_watch_enabled: true,
        live_watch_interval_minutes: 15,
        ..DesktopSettings::default()
    };
    save_desktop_settings(&cfg_path, &desktop).unwrap();
    let config = ConfigService::new(dir.path().to_path_buf(), cfg_path, db_path.clone());
    let loop_handle = LiveWatchLoop::new(dir.path().to_path_buf(), db_path);

    loop_handle.sync_config_snapshot(true, 15);
    let snap_on = loop_handle.snapshot();
    assert!(snap_on.enabled);
    assert_eq!(snap_on.interval_minutes, 15);

    let check_resp = loop_handle.trigger_check_now(&config).unwrap();
    assert!(check_resp.ok);
    assert!(loop_handle.take_forced_check());
    assert!(!loop_handle.take_forced_check());

    loop_handle.sync_config_snapshot(false, 20);
    let snap_off = loop_handle.snapshot();
    assert!(!snap_off.enabled);
    assert_eq!(snap_off.interval_minutes, 20);
    assert_eq!(snap_off.state, LiveWatchState::Disabled);
    assert!(snap_off.next_check_at.is_none());
}

#[test]
fn idle_watch_only_requests_a_worker_for_configured_retryable_work() {
    use crate::types::BackendErrorKind;
    use w2g_db::{PhotoFailureParams, SyncDatabase};

    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let path = home.join("state.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    let creds: Arc<dyn CredentialStore> =
        Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
    let config = Arc::new(ConfigService::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        path.clone(),
        Arc::clone(&creds),
    ));
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album", vec!["100".to_owned()]))
        .unwrap();
    let auth = Arc::new(AuthProbe::with_credential_store(home.to_path_buf(), creds));
    let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let jobs = JobRunner::new(
        home.to_path_buf(),
        path.clone(),
        config,
        Arc::clone(&auth),
        Arc::clone(&noop),
        Arc::clone(&noop),
    );
    // The shutdown guard rejects worker reservations before any network calls.
    jobs.begin_shutdown();
    let deps = WatcherDeps {
        app_home: home,
        db_path: &path,
        auth: &auth,
        jobs: &jobs,
        notify_ui: &noop,
    };
    let ctx = WatchPollCtx {
        deps: &deps,
        configured_uids: &HashSet::from(["100".to_owned()]),
        db_watermark: None,
        now_stamp: format_local_now(),
        interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
        allow_rechecks: true,
    };
    let poll = || LiveWatchLoop::drain_watch_retries(&ctx);
    assert_eq!(poll().unwrap(), LiveWatchState::Watching);
    for uid in ["unconfigured", "100"] {
        db.photos
            .record_photo_failure(&PhotoFailureParams {
                uid,
                pid: "pic",
                post_id: "post",
                pic_idx: 1,
                total_pics: 1,
                ext: ".jpg",
                taken_at: None,
                taken_ts: None,
                error: "transient 503",
                live_video_url: None,
            })
            .unwrap();
        if uid == "unconfigured" {
            assert_eq!(poll().unwrap(), LiveWatchState::Watching);
        }
    }
    let lock = jobs.config.acquire_run_lock().unwrap();
    assert_eq!(poll().unwrap(), LiveWatchState::Watching);
    drop(lock);
    assert_eq!(poll().unwrap_err().kind, BackendErrorKind::Unavailable);
    assert_eq!(poll().unwrap_err().kind, BackendErrorKind::Unavailable);
    assert!(!jobs.is_sync_active());

    // A failed retry dispatch must not force a second page-one-only seed poll.
    let watcher = LiveWatchLoop::new(home.to_path_buf(), path.clone());
    let mut session = WatcherSession::default();
    let empty = WatchPollOutcome {
        group_id: "110001234567890".to_owned(),
        group_id_num: Some(110_001_234_567_890),
        pages_fetched: 1,
        posts_scanned: 25,
        new_posts: Vec::new(),
        newest_watermark: Some((500_200, 1_796_210_000)),
        reached_watermark: false,
        seeded_only: true,
    };
    watcher.handle_empty_poll(&mut session, &empty, ctx);
    assert_eq!(watcher.snapshot().state, LiveWatchState::Backoff);
    assert_eq!(
        session.session_watermark.map(|wm| wm.post_id),
        Some(500_200)
    );
    assert!(db.discovery.get_feed_watermark().unwrap().is_none());
}

#[test]
fn compute_next_watch_delay_applies_jitter_and_backoff_cap() {
    assert_eq!(
        compute_next_watch_delay(10, 0, 1.0),
        Duration::from_secs(600)
    );
    assert_eq!(
        compute_next_watch_delay(1, 0, 1.0),
        Duration::from_secs(120)
    );
    assert_eq!(
        compute_next_watch_delay(10, 0, 0.5),
        Duration::from_secs(540)
    );
    assert_eq!(
        compute_next_watch_delay(10, 0, 1.5),
        Duration::from_mins(11)
    );

    // Exponential backoff: 10m -> 20m -> 40m -> 60m cap.
    assert_eq!(
        compute_next_watch_delay(10, 1, 1.0),
        Duration::from_mins(20)
    );
    assert_eq!(
        compute_next_watch_delay(10, 2, 1.0),
        Duration::from_mins(40)
    );
    assert_eq!(
        compute_next_watch_delay(10, 3, 1.0),
        Duration::from_secs(3600)
    );
    assert_eq!(
        compute_next_watch_delay(10, 8, 1.0),
        Duration::from_secs(3600)
    );

    // Large configured interval (>= 60m) keeps its base floor under backoff.
    assert_eq!(
        compute_next_watch_delay(120, 1, 1.0),
        Duration::from_secs(7200)
    );
}

#[test]
fn wait_slice_returns_immediately_when_wake_seq_advances_before_wait() {
    let dir = TempDir::new().unwrap();
    let watcher = LiveWatchLoop::new(dir.path().to_path_buf(), dir.path().join("state.sqlite3"));

    let seq1 = lock_mutex(&watcher.control).wake_seq;
    watcher.notify_config_changed();
    let started1 = Instant::now();
    assert_eq!(
        watcher.wait_slice(Duration::from_secs(10), seq1),
        (false, false)
    );
    assert!(started1.elapsed() < Duration::from_millis(500));

    let seq2 = lock_mutex(&watcher.control).wake_seq;
    watcher.sync_config_snapshot(true, 15);
    let started2 = Instant::now();
    assert_eq!(
        watcher.wait_slice(Duration::from_secs(10), seq2),
        (false, false)
    );
    assert!(started2.elapsed() < Duration::from_millis(500));
}

#[test]
fn resident_watcher_pauses_on_invalid_reload_and_resumes_after_fix() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let db_path = home.join("state.sqlite3"); // No album DB or network polling.
    let config_path = home.join("config.toml");
    let creds: Arc<dyn CredentialStore> =
        Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
    let config = Arc::new(ConfigService::with_credential_store(
        home.to_path_buf(),
        config_path.clone(),
        db_path.clone(),
        Arc::clone(&creds),
    ));
    let auth = Arc::new(AuthProbe::with_credential_store(home.to_path_buf(), creds));
    let (tx, rx) = std::sync::mpsc::channel();
    let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = tx.send(());
    });
    let jobs = JobRunner::new(
        home.to_path_buf(),
        db_path.clone(),
        Arc::clone(&config),
        Arc::clone(&auth),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let watcher = LiveWatchLoop::new(home.to_path_buf(), db_path);
    let write_interval = |minutes| {
        std::fs::write(
            &config_path,
            format!(
                "[desktop]\nlive_watch_enabled = true\nlive_watch_interval_minutes = {minutes}\n"
            ),
        )
        .unwrap();
        watcher.notify_config_changed();
    };
    let await_state = |state| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = watcher.snapshot();
            if snapshot.state == state {
                return Some(snapshot);
            }
            if rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .is_err()
            {
                return None;
            }
        }
    };

    write_interval(10);
    watcher.start(config, auth, jobs, notify, None).unwrap();
    let started = await_state(LiveWatchState::Watching);
    write_interval(1);
    let paused = await_state(LiveWatchState::Backoff);
    write_interval(15);
    let resumed = await_state(LiveWatchState::Watching);
    watcher.stop_and_join();

    assert_eq!(started.unwrap().interval_minutes, 10);
    let paused = paused.unwrap();
    assert!(paused.enabled);
    assert!(paused.next_check_at.is_none());
    assert!(paused.last_error.unwrap().contains("invalid config.toml"));
    let resumed = resumed.unwrap();
    assert_eq!(resumed.interval_minutes, 15);
    assert!(resumed.last_error.is_none());
}

#[test]
fn watcher_rebuilds_client_after_external_keyring_write_on_needs_cookie_and_auth_expired() {
    if std::env::var_os("WEIBO_COOKIE").is_some() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let db_path = home.join("state.sqlite3");
    let creds: Arc<dyn CredentialStore> =
        Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
    let config = Arc::new(ConfigService::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        db_path.clone(),
        Arc::clone(&creds),
    ));
    let auth = Arc::new(AuthProbe::with_credential_store(
        home.to_path_buf(),
        Arc::clone(&creds),
    ));
    let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let jobs = JobRunner::new(
        home.to_path_buf(),
        db_path.clone(),
        config,
        Arc::clone(&auth),
        Arc::clone(&noop),
        Arc::clone(&noop),
    );
    let watcher = LiveWatchLoop::new(home.to_path_buf(), db_path.clone());
    let deps = WatcherDeps {
        app_home: home,
        db_path: &db_path,
        auth: &auth,
        jobs: &jobs,
        notify_ui: &noop,
    };
    let mut session = WatcherSession::default();
    let feed_cfg = FeedDiscoveryConfig::default();

    // 1) Without a personal cookie, watcher enters NeedsCookie and clears cached client.
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::NeedsCookie);
    assert!(session.client.is_none());

    // 2) External CLI writes cookie directly into store (without bumping credential_generation).
    creds
        .set(CredentialKey::WeiboCookie, "SUB=_2A25external")
        .unwrap();
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
    assert!(
        session
            .client
            .as_ref()
            .is_some_and(WeiboClient::has_personal_cookie)
    );

    // 3) Another client writes an updated keyring entry without waking the watcher.
    creds
        .set(CredentialKey::WeiboCookie, "SUB=replacement")
        .unwrap();
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(
        session
            .client
            .as_ref()
            .unwrap()
            .saved_weibo_credential()
            .as_ref(),
        Some(&session.credential)
    );
    assert_eq!(session.credential.value.as_deref(), Some("SUB=replacement"));

    // 4) Even if the pre-poll snapshot is stale, the rejected session stays paused.
    let login = CredentialKey::WeiboCookie.login_id("replacement");
    login.set_rejected(true);
    session.credential.value = Some("SUB=before_rotation".to_owned());
    watcher.handle_auth_expired(&deps, &mut session, "expired".to_owned());
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::AuthExpired);
    assert_eq!(watcher.snapshot().state.display_label(), "Login Required");
    assert_eq!(
        auth.check_cached().weibo_status,
        ConnectionStatus::LoginRequired
    );
    assert!(session.client.is_none());
    login.set_rejected(false);
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
    assert_eq!(
        auth.check_cached().weibo_status,
        ConnectionStatus::Configured
    );
    creds
        .set(
            CredentialKey::WeiboCookie,
            r#"[{"name":"SUB","value":"old","domain":"weibo.com","expires":1}]"#,
        )
        .unwrap();
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::AuthExpired);
    assert_eq!(auth.check_cached().weibo_status, ConnectionStatus::Expired);
    assert!(
        watcher
            .snapshot()
            .last_error
            .unwrap()
            .contains("copy a fresh cookie")
    );
    creds.set(CredentialKey::WeiboCookie, "SUB=fresh").unwrap();
    watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
    assert_eq!(
        auth.check_cached().weibo_status,
        ConnectionStatus::Configured
    );
    assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
}

#[test]
fn update_and_live_watch_poll_are_mutually_exclusive_even_without_a_sync_job() {
    use crate::types::BackendErrorKind;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let db = home.join("never-created.sqlite3");
    // An empty in-memory store deterministically reaches NeedsCookie before any HTTP/DB.
    let creds: Arc<dyn CredentialStore> =
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default());
    let auth = Arc::new(AuthProbe::with_credential_store(
        home.to_owned(),
        Arc::clone(&creds),
    ));
    let config = Arc::new(ConfigService::with_credential_store(
        home.to_owned(),
        home.join("config.toml"),
        db.clone(),
        creds,
    ));
    let jobs = JobRunner::new(
        home.to_owned(),
        db.clone(),
        config,
        Arc::clone(&auth),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let observed = Arc::new(AtomicBool::new(false));
    let checked = Arc::clone(&observed);
    let during = Arc::clone(&jobs);
    let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        assert!(during.snapshot_for_app_state().active_jobs.is_empty());
        assert_eq!(
            during.reserve_update_restart().unwrap_err().kind,
            BackendErrorKind::Conflict
        );
        checked.store(true, Ordering::Release);
    });
    let deps = WatcherDeps {
        app_home: home,
        db_path: &db,
        auth: &auth,
        jobs: &jobs,
        notify_ui: &notify,
    };
    let watcher = LiveWatchLoop::new(home.to_owned(), db.clone());
    let mut session = WatcherSession::default();
    let cfg = FeedDiscoveryConfig::default();

    // Update wins: Watch must not even access the credential store or publish a new status.
    let before = watcher.snapshot();
    jobs.reserve_update_restart().unwrap();
    assert_eq!(
        watcher.execute_watch_cycle(&deps, &mut session, &cfg, 0.0, 10, true),
        timing::DEFERRED_RETRY_DELAY
    );
    assert_eq!(watcher.snapshot(), before);
    assert!(!observed.load(Ordering::Acquire));
    // Watch wins: a real tick notifies its terminal state while its reservation is held.
    jobs.cancel_update_restart();
    watcher.execute_watch_cycle(&deps, &mut session, &cfg, 0.0, 10, true);
    assert_eq!(watcher.snapshot().state, LiveWatchState::NeedsCookie);
    assert!(observed.load(Ordering::Acquire));
    jobs.reserve_update_restart().unwrap();
    assert!(!db.exists());
}
