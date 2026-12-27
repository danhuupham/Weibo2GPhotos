use super::*;

#[test]
fn save_weibo_qr_session_clears_rejected_login_and_blocks_demo_mode() {
    use w2g_core::credentials::{CredentialSource, MemoryCredentialStore, ResolvedCredential};

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredentialStore::default());
    let cloned = Arc::clone(&store);
    let runtime_store: Arc<dyn CredentialStore> = cloned;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        runtime_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let serialized = serde_json::json!([
        {
            "name": "SUB",
            "value": "_2A25RuntimeQrClearRejected",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": true
        }
    ])
    .to_string();
    let cookies = personal_cookies(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: Some(serialized.clone()),
    })
    .unwrap();
    let login = personal_login_id(&cookies).unwrap();
    login.set_rejected(true);
    assert!(login.is_rejected());

    let baseline = runtime.snapshot_weibo_credential_baseline().unwrap();
    let result = QrLoginResult::from_parts(serialized.clone(), vec!["SUB".to_owned()]);
    let resp = runtime
        .save_weibo_qr_session_sync(&result, &baseline, None)
        .unwrap();
    assert!(!login.is_rejected());
    assert!(resp.updated_weibo_cookie);
    assert_eq!(
        resp.auth.weibo_status,
        crate::types::ConnectionStatus::Configured
    );

    let invalid = QrLoginResult::from_parts("[]".to_owned(), Vec::new());
    let baseline2 = runtime.snapshot_weibo_credential_baseline().unwrap();
    assert!(
        runtime
            .save_weibo_qr_session_sync(&invalid, &baseline2, None)
            .is_err()
    );

    // Concurrent Clear discards stale QR result without restoring old or QR cookies.
    let before_clear = runtime.snapshot_weibo_credential_baseline().unwrap();
    delete_credential_from(store.as_ref(), CredentialKey::WeiboCookie).unwrap();
    let stale_after_clear = runtime
        .save_weibo_qr_session_sync(&result, &before_clear, None)
        .unwrap_err();
    assert_eq!(stale_after_clear.kind, BackendErrorKind::Conflict);
    assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);

    // Concurrent Replace discards stale QR result without overwriting newer login.
    let before_replace = runtime.snapshot_weibo_credential_baseline().unwrap();
    let manual = "SUB=_2A25ManualNewerLogin";
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, manual).unwrap();
    let stale_after_replace = runtime
        .save_weibo_qr_session_sync(&result, &before_replace, None)
        .unwrap_err();
    assert_eq!(stale_after_replace.kind, BackendErrorKind::Conflict);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(manual)
    );

    // Cancellation before persistence leaves stored credentials untouched.
    let before_cancel = runtime.snapshot_weibo_credential_baseline().unwrap();
    let stop = StopEvent::new();
    stop.set();
    let canceled = runtime
        .save_weibo_qr_session_sync(&result, &before_cancel, Some(&stop))
        .unwrap_err();
    assert_eq!(canceled.kind, BackendErrorKind::Unavailable);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(manual)
    );

    // Fresh baseline commits deliberately switching from manual account to QR account.
    let switch_baseline = runtime.snapshot_weibo_credential_baseline().unwrap();
    let switched = runtime
        .save_weibo_qr_session_sync(&result, &switch_baseline, None)
        .unwrap();
    assert!(switched.updated_weibo_cookie);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(serialized.as_str())
    );

    #[cfg(feature = "demo")]
    {
        let demo_runtime = DesktopRuntime::demo(temp.path(), w2g_db::demo::Scenario::Empty);
        assert!(demo_runtime.snapshot_weibo_credential_baseline().is_err());
        assert!(
            demo_runtime
                .save_weibo_qr_session_sync(&result, &switch_baseline, None)
                .is_err()
        );
    }
}

#[test]
fn save_google_photos_connection_enforces_baseline_cancellation_and_demo_guard() {
    use w2g_core::credentials::{
        CredentialKey, CredentialStore, MemoryCredentialStore, delete_credential_from,
        save_credential_to,
    };
    use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;

    let make_cred = |email: &str, token: &str| {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|key| match *key {
                "Email" => format!("Email={}", email.replace('@', "%40")),
                "Token" => format!("Token={token}"),
                other => format!("{other}=v"),
            })
            .collect::<Vec<_>>()
            .join("&")
    };

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredentialStore::default());
    let cloned_store = Arc::clone(&store);
    let dyn_store: Arc<dyn CredentialStore> = cloned_store;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        dyn_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let initial_raw = make_cred("first@example.com", "aas_et/first_token");
    let verified = VerifiedGooglePhotosAuth::from_verified_credential(&initial_raw).unwrap();
    let login = CredentialKey::GpAuthData.login_id(verified.serialized());
    login.set_rejected(true);
    assert!(login.is_rejected());

    let baseline = runtime.snapshot_google_photos_baseline().unwrap();
    assert!(!baseline.has_value());
    assert_eq!(baseline.revision(), 0);
    let resp = runtime
        .save_google_photos_connection_sync(&verified, &baseline, None)
        .unwrap();
    assert!(!login.is_rejected());
    assert!(resp.updated_gp_auth);
    assert!(!resp.updated_weibo_cookie);
    assert_eq!(
        resp.auth.gp_auth_status,
        crate::types::ConnectionStatus::Configured
    );

    // Concurrent Clear discards stale verified connection.
    let before_clear = runtime.snapshot_google_photos_baseline().unwrap();
    assert_eq!(
        before_clear
            .map_value(extract_gp_auth_email)
            .flatten()
            .as_deref(),
        Some("first@example.com")
    );
    delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
    let stale_after_clear = runtime
        .save_google_photos_connection_sync(&verified, &before_clear, None)
        .unwrap_err();
    assert_eq!(stale_after_clear.kind, BackendErrorKind::Conflict);
    assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

    // Concurrent Replace discards stale verified connection without overwriting newer manual save.
    let manual = make_cred("manual@example.com", "aas_et/manual_token");
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &manual).unwrap();
    let before_replace = runtime.snapshot_google_photos_baseline().unwrap();
    let manual_newer = make_cred("manual@example.com", "aas_et/manual_newer");
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &manual_newer).unwrap();
    let manual_refresh = VerifiedGooglePhotosAuth::from_verified_credential(&make_cred(
        "manual@example.com",
        "aas_et/embedded_refresh",
    ))
    .unwrap();
    let stale_after_replace = runtime
        .save_google_photos_connection_sync(&manual_refresh, &before_replace, None)
        .unwrap_err();
    assert_eq!(stale_after_replace.kind, BackendErrorKind::Conflict);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_newer.as_str())
    );

    // Cancellation leaves stored credentials untouched.
    let before_cancel = runtime.snapshot_google_photos_baseline().unwrap();
    let stop = StopEvent::new();
    stop.set();
    let canceled = runtime
        .save_google_photos_connection_sync(&manual_refresh, &before_cancel, Some(&stop))
        .unwrap_err();
    assert_eq!(canceled.kind, BackendErrorKind::Unavailable);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_newer.as_str())
    );

    // Fresh baseline commits proven same-account refresh.
    let refresh_baseline = runtime.snapshot_google_photos_baseline().unwrap();
    let refreshed = runtime
        .save_google_photos_connection_sync(&manual_refresh, &refresh_baseline, None)
        .unwrap();
    assert!(refreshed.updated_gp_auth);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_refresh.serialized())
    );

    #[cfg(feature = "demo")]
    {
        let demo_runtime = DesktopRuntime::demo(temp.path(), w2g_db::demo::Scenario::Empty);
        assert!(demo_runtime.snapshot_google_photos_baseline().is_err());
        assert!(
            demo_runtime
                .save_google_photos_connection_sync(&manual_refresh, &refresh_baseline, None)
                .is_err()
        );
    }
}

#[test]
fn google_photos_shared_store_blocks_cross_home_switch_and_clear_then_connect() {
    use w2g_core::credentials::{
        CredentialKey, CredentialStore, MemoryCredentialStore, delete_credential_from,
        save_credential_to,
    };

    // Two synthetic homes (populated Home A and clean secondary Home B) share one OS store.
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let db_a = home_a.path().join("state.sqlite3");
    let store = Arc::new(MemoryCredentialStore::default());
    let runtime_a = test_runtime_with_store(home_a.path(), &store);
    let runtime_b = test_runtime_with_store(home_b.path(), &store);

    let alice = sample_google_auth("alice@example.com", "aas_et/alice_1");
    let alice_refresh = sample_google_auth("alice@example.com", "aas_et/alice_2");
    let bob = sample_google_auth("bob@example.com", "aas_et/bob_1");

    // Home A connects first on untouched store, then accumulates bound Google Photos state.
    save_credential_to(
        store.as_ref(),
        CredentialKey::GpAuthData,
        alice.serialized(),
    )
    .unwrap();
    let db = w2g_db::SyncDatabase::open(&db_a).unwrap();
    db.albums.set_album_id("Saved", "ga-album-a").unwrap();
    db.close();

    // 1. Clean secondary Home B cannot replace global credential with Bob.
    let b_baseline = runtime_b.snapshot_google_photos_baseline().unwrap();
    assert!(matches!(
        runtime_b.evaluate_google_photos_connection(&b_baseline, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("shared GP_AUTH_DATA")
    ));
    assert_eq!(
        runtime_b
            .save_google_photos_connection_sync(&bob, &b_baseline, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice.serialized())
    );

    // 2. Active run lock and foreground watch lock on Home A block even same-account refresh.
    let a_baseline = runtime_a.snapshot_google_photos_baseline().unwrap();
    let held_run = acquire_run_lock_for_db(&db_a, home_a.path()).unwrap();
    assert!(matches!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("Stop active sync")
    ));
    drop(held_run);

    let mut fg_watch = ProcessLock::new(crate::ipc::app_lock_path_for_db(&db_a));
    fg_watch.acquire_with_metadata("mode=watch").unwrap();
    assert!(matches!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("foreground watch/scheduler")
    ));
    assert_eq!(
        runtime_a
            .save_google_photos_connection_sync(&alice_refresh, &a_baseline, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    drop(fg_watch);

    // Once Home A is idle, proven same-account refresh succeeds.
    assert_eq!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::RefreshSameAccount
    );
    runtime_a
        .save_google_photos_connection_sync(&alice_refresh, &a_baseline, None)
        .unwrap();
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice_refresh.serialized())
    );

    // 3. Clear-then-Connect from clean secondary Home B is also blocked (revision > 0).
    delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
    let b_after_clear = runtime_b.snapshot_google_photos_baseline().unwrap();
    assert!(!b_after_clear.has_value());
    assert!(b_after_clear.revision() > 0);
    assert!(matches!(
        runtime_b.evaluate_google_photos_connection(&b_after_clear, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("previously cleared")
    ));
    assert_eq!(
        runtime_b
            .save_google_photos_connection_sync(&bob, &b_after_clear, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

    // 4. Even on an untouched store (revision == 0), a populated DB rejects unproven connect.
    let fresh_store = Arc::new(MemoryCredentialStore::default());
    let runtime_populated = test_runtime_with_store(home_a.path(), &fresh_store);
    let fresh_base = runtime_populated.snapshot_google_photos_baseline().unwrap();
    assert_eq!(fresh_base.revision(), 0);
    assert!(matches!(
        runtime_populated.evaluate_google_photos_connection(&fresh_base, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("saved Google Photos bindings")
    ));
}

#[test]
fn google_photos_blocks_unparseable_existing_credential_without_email() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let snapshot = GoogleCredentialSnapshot {
        existing_email: None,
        has_existing_value: true,
        prior_history: false,
    };
    assert!(matches!(
        evaluate_google_account_decision(&snapshot, "alice@example.com", &db_path, false),
        GoogleAccountDecision::Blocked(msg) if msg.contains("account email could not be parsed")
    ));
}

#[test]
fn google_photos_blocking_store_distinguishes_pre_commit_cancel_from_committed_write() {
    use std::sync::mpsc;
    use w2g_core::credentials::{
        CredentialError, CredentialKey, CredentialSource, CredentialStore, MemoryCredentialStore,
    };

    #[derive(Debug)]
    struct BlockingCredentialStore {
        inner: MemoryCredentialStore,
        entered_set: Mutex<Option<mpsc::Sender<()>>>,
        release_set: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl CredentialStore for BlockingCredentialStore {
        fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
            self.inner.get(key)
        }

        fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
            let entered = self.entered_set.lock().unwrap().take();
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            let release = self.release_set.lock().unwrap().take();
            if let Some(rx) = release {
                let _ = rx.recv();
            }
            self.inner.set(key, value)
        }

        fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
            self.inner.delete(key)
        }

        fn backend_label(&self) -> &'static str {
            "Blocking mock keyring"
        }

        fn source(&self) -> CredentialSource {
            CredentialSource::Keyring
        }

        fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
            self.inner.key_revision(key)
        }
    }

    let verified = sample_google_auth("blocking@example.com", "aas_et/blocking_tok");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let store = Arc::new(BlockingCredentialStore {
        inner: MemoryCredentialStore::default(),
        entered_set: Mutex::new(Some(entered_tx)),
        release_set: Mutex::new(Some(release_rx)),
    });
    let cloned_store = Arc::clone(&store);
    let dyn_store: Arc<dyn CredentialStore> = cloned_store;

    let temp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        dyn_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let baseline = runtime.snapshot_google_photos_baseline().unwrap();
    let stop = StopEvent::new();
    let stop_bg = stop.clone();
    let verified_bg = verified.clone();

    let handle = std::thread::spawn(move || {
        runtime.save_google_photos_connection_sync(&verified_bg, &baseline, Some(&stop_bg))
    });

    // Wait until the OS keyring write has passed pre-commit cancellation and is in flight.
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    stop.set();
    release_tx.send(()).unwrap();

    // In-flight write returns authoritative Ok (committed), never falsely claiming Canceled.
    let resp = handle.join().unwrap().unwrap();
    assert!(resp.updated_gp_auth);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(verified.serialized())
    );
}
