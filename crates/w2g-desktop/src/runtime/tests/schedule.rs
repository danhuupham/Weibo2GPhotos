use super::*;

#[test]
fn stale_cleanup_edit_cannot_restore_archive_or_touch_startup() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let calls = std::cell::Cell::new(0);
    let startup = |_| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    runtime
        .update_schedule_with_startup(&req, false, startup)
        .unwrap();
    assert_eq!(
        load_config_doc(&config)
            .unwrap()
            .search_trash
            .scheduled_cleanup,
        ScheduledCleanup::Both
    );
    // Another process changes the saved mode using the same writer as the CLI.
    w2g_platform::desktop_config::edit_schedule_settings(&config, |desktop, _| {
        Ok((desktop.clone(), ScheduledCleanup::SearchAndTrash))
    })
    .unwrap();
    let before = std::fs::read(&config).unwrap();
    req.cleanup_change = Some(CleanupScheduleChange {
        enable_scope: None,
        expected: CleanupScheduleSnapshot {
            mode: ScheduledCleanup::Both,
            enabled: true,
            interval_hours: 1,
            interval_start: None,
            ..CleanupScheduleSnapshot::default()
        },
        mode: Some(ScheduledCleanup::ArchiveToTrash),
        enabled: None,
        update_times: false,
        update_interval: false,
    });
    req.run_at_login = Some(true);
    let error = runtime
        .update_schedule_with_startup(&req, false, startup)
        .unwrap_err();
    assert_eq!(error.kind, BackendErrorKind::Conflict);
    assert_eq!(std::fs::read(&config).unwrap(), before);

    req.cleanup_change = None;
    req.run_at_login = None;
    req.live_watch_interval_minutes = 62;
    runtime
        .update_schedule_with_startup(&req, true, startup)
        .unwrap();
    assert_eq!(calls.get(), 0, "no startup registration attempted");
    let saved = load_config_doc(&config).unwrap();
    assert_eq!(saved.desktop.live_watch_interval_minutes, 62);
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        ScheduledCleanup::SearchAndTrash
    );
}

#[test]
fn enabling_cleanup_rejects_changed_or_reordered_rules_before_startup_or_write() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let document = |keywords: &str| {
        format!(
            "[desktop]\ncleanup_enabled = false\nauto_trash_interval_hours = 1\n[search_trash.keywords]\n{keywords}\n"
        )
    };
    let original = document("poster = 'all'\nportrait = 'all'");
    std::fs::write(&config, &original).unwrap();
    let rules = load_config_doc(&config).unwrap().search_trash;
    let change = req.cleanup_change.as_mut().unwrap();
    change.expected.enabled = false;
    change.enabled = Some(true);
    change.mode = None;
    change.enable_scope = Some(rules.clone());
    req.run_at_login = Some(true);

    for actual in [
        document("poster = 'all'\nconcert = 'all'"), // same counts, different matches
        document("portrait = 'all'\nposter = 'all'"), // same matches, different budget priority
    ] {
        std::fs::write(&config, &actual).unwrap();
        let error = runtime
            .update_schedule_with_startup(&req, false, |_| panic!("startup before scope check"))
            .unwrap_err();
        assert_eq!(error.kind, BackendErrorKind::Conflict);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), actual);
    }

    std::fs::write(&config, &original).unwrap();
    req.cleanup_change.as_mut().unwrap().enable_scope = None;
    assert_eq!(
        runtime
            .update_schedule_with_startup(&req, false, |_| panic!("missing scope"))
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    req.cleanup_change.as_mut().unwrap().enable_scope = Some(rules);
    let saved = runtime
        .update_schedule_with_startup(&req, false, |_| Ok(()))
        .unwrap();
    assert!(saved.auto_trash_enabled);
    // Stopping the clock must not require a snapshot of the rules.
    let change = req.cleanup_change.as_mut().unwrap();
    change.expected.enabled = true;
    change.enabled = Some(false);
    change.enable_scope = None;
    req.auto_trash_enabled = false;
    req.run_at_login = None;
    let stopped = runtime
        .update_schedule_with_startup(&req, true, |_| Ok(()))
        .unwrap();
    assert!(!stopped.auto_trash_enabled);
}

#[test]
fn watch_only_save_preserves_cleanup_edits_from_another_process() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    // CLI-style config edit after the Studio draft captured Search/1h/no fixed time.
    w2g_platform::desktop_config::edit_schedule_settings(&config, |old, _| {
        let mut next = old.clone();
        next.auto_trash_interval_hours = 24;
        next.auto_trash_times = vec!["05:00".to_owned()];
        Ok((next, ScheduledCleanup::Both))
    })
    .unwrap();
    req.cleanup_change = None;
    let schedule = runtime
        .update_schedule_with_startup(&req, false, |_| Ok(()))
        .unwrap();
    let saved = load_config_doc(&config).unwrap();
    assert_eq!(saved.desktop.live_watch_interval_minutes, 61);
    assert_eq!(saved.desktop.auto_trash_interval_hours, 24);
    assert_eq!(saved.desktop.auto_trash_times, ["05:00"]);
    assert!(saved.desktop.auto_trash_enabled);
    assert_eq!(saved.search_trash.scheduled_cleanup, ScheduledCleanup::Both);
    assert_eq!(schedule.auto_trash_interval_hours, 24);
}

#[test]
fn general_save_changes_only_requested_fields_and_schedule_preserves_current_tray() {
    let (_home, config, runtime, mut schedule) = schedule_fixture();
    // Simulate an external schedule/cleanup edit after the draft opened.
    w2g_platform::desktop_config::edit_schedule_settings(&config, |old, _| {
        let mut next = old.clone();
        next.auto_trash_interval_hours = 24;
        next.auto_trash_times = vec!["05:00".to_owned()];
        next.live_watch_interval_minutes = 73;
        next.close_to_tray = false;
        Ok((next, ScheduledCleanup::Both))
    })
    .unwrap();
    let before = std::fs::read_to_string(&config).unwrap();
    let request = GeneralUpdateReq {
        run_at_login: Some(true),
        close_to_tray: Some(true),
    };
    let calls = std::cell::Cell::new(0);
    let general = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            calls.set(calls.get() + 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(
        general,
        GeneralSettings {
            run_at_login: true,
            close_to_tray: true
        }
    );
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        before.replace("close_to_tray = false", "close_to_tray = true")
    );

    // The stale schedule draft may save its own values but never the
    // hidden General draft. Read the latest tray value under the same lock.
    schedule.cleanup_change = None;
    schedule.close_to_tray = None;
    schedule.run_at_login = None;
    schedule.live_watch_interval_minutes = 75;
    let saved = runtime
        .update_schedule_with_startup(&schedule, true, |_| {
            panic!("schedule must not change startup registration");
        })
        .unwrap();
    let doc = load_config_doc(&config).unwrap();
    assert!(doc.desktop.close_to_tray);
    assert!(saved.close_to_tray && saved.run_at_login);
    assert_eq!(doc.desktop.live_watch_interval_minutes, 75);
    assert_eq!(doc.desktop.auto_trash_interval_hours, 24);
    assert_eq!(doc.desktop.auto_trash_times, ["05:00"]);
    assert_eq!(doc.search_trash.scheduled_cleanup, ScheduledCleanup::Both);
}

#[test]
fn tray_startup_edit_is_ordered_with_general_save_omitting_startup() {
    let (_home, _config, runtime, _) = schedule_fixture();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let settings = &runtime;
        scope.spawn(move || {
            settings.with_startup_edit(|| {
                ready_tx.send(()).unwrap();
                attempt_rx.recv().unwrap();
                let saved = settings
                    .update_general_with_startup(
                        GeneralUpdateReq {
                            run_at_login: None,
                            close_to_tray: Some(false),
                        },
                        false,
                        |_| panic!("omitted startup cannot write the registry"),
                    )
                    .unwrap();
                assert!(!saved.run_at_login);
            });
        });
        let tray = runtime.clone();
        scope.spawn(move || {
            ready_rx.recv().unwrap();
            assert!(tray.inner.startup_edit.try_lock().is_err());
            attempt_tx.send(()).unwrap();
            // Simulate the tray command's publication under the exact shared
            // lock, with no real Registry interaction.
            tray.with_startup_edit(|| tray.inner.jobs.set_run_at_login_flag(true));
        });
    });
    assert!(runtime.app_state_sync().schedule.run_at_login);
}

#[test]
fn general_startup_failure_preserves_disk_and_partial_success_is_reported() {
    let (_home, config, runtime, _schedule) = schedule_fixture();
    w2g_platform::desktop_config::edit_schedule_settings(&config, |old, mode| {
        let mut next = old.clone();
        next.close_to_tray = false;
        Ok((next, mode))
    })
    .unwrap();
    let before = std::fs::read(&config).unwrap();
    let request = GeneralUpdateReq {
        run_at_login: Some(true),
        close_to_tray: Some(true),
    };
    let error = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "fixture denial",
            ))
        })
        .unwrap_err();
    assert!(error.message.contains("fixture denial"));
    assert_eq!(std::fs::read(&config).unwrap(), before);

    let backup = config.with_extension("original");
    let error = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            std::fs::rename(&config, &backup)?;
            std::fs::create_dir_all(&config)
        })
        .unwrap_err();
    assert!(
        error
            .message
            .contains("Run at login changed, but the general settings were not saved")
    );
    assert_eq!(std::fs::read(&backup).unwrap(), before);
    let invalid = runtime.app_state_sync();
    assert!(invalid.config_error.is_some());
    assert!(invalid.schedule.run_at_login);
    // The fallback happens to equal the desired but unsaved tray value.
    assert!(invalid.schedule.close_to_tray);

    std::fs::remove_dir(&config).unwrap();
    std::fs::rename(&backup, &config).unwrap();
    let restored = runtime.app_state_sync();
    assert!(restored.config_error.is_none());
    assert!(restored.schedule.run_at_login);
    assert!(!restored.schedule.close_to_tray);
    let saved = runtime
        .update_general_with_startup(
            GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true),
            },
            true,
            |_| panic!("retry must not rewrite the startup registration"),
        )
        .unwrap();
    assert!(saved.run_at_login && saved.close_to_tray);
    assert!(load_config_doc(&config).unwrap().desktop.close_to_tray);
}

#[test]
fn schedule_write_failure_reports_already_applied_startup_without_claiming_schedule_saved() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let backup = config.with_extension("original");
    let before = std::fs::read(&config).unwrap();
    req.run_at_login = Some(true);
    let result = runtime.update_schedule_with_startup(&req, false, |enabled| {
        assert!(enabled);
        // Make the destination unwritable after validation, without a real registry write.
        std::fs::rename(&config, &backup)?;
        std::fs::create_dir_all(&config)
    });
    let error = result.unwrap_err();
    assert!(
        error
            .message
            .contains("Run at login changed, but the schedule was not saved")
    );
    assert_eq!(std::fs::read(&backup).unwrap(), before);
}

#[test]
fn startup_registration_failure_cannot_enable_archive_on_disk() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let before = std::fs::read(&config).unwrap();
    req.run_at_login = Some(true);
    let result = runtime.update_schedule_with_startup(&req, false, |enabled| {
        assert!(enabled);
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "fixture denial",
        ))
    });
    assert!(result.unwrap_err().message.contains("fixture denial"));
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let doc = load_config_doc(&config).unwrap();
    assert_eq!(
        doc.search_trash.scheduled_cleanup,
        ScheduledCleanup::SearchAndTrash
    );
}

#[test]
fn cleanup_snapshot_shows_only_the_effective_passes_and_hides_blocked_clock() {
    let schedule = ScheduleDto {
        auto_trash_enabled: true,
        next_trash_at: Some("2026-12-18 03:00".to_owned()),
        ..ScheduleDto::default()
    };
    let mut config = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::Both,
        keywords: [(
            "fixture".to_owned(),
            w2g_core::config_profiles::KeywordScope::Filtered {
                only: Some(vec![]),
                except: vec![],
            },
        )]
        .into(),
        include_albums: Some(Vec::new()),
        ..SearchTrashConfig::default()
    };
    let one_pass = with_cleanup_scope(schedule.clone(), Some(&config), true);
    assert_eq!(one_pass.next_trash_at, schedule.next_trash_at);
    assert_eq!(
        one_pass.cleanup_scope,
        Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
            configured_search_sources: 1,
            active_search_sources: 0,
            skipped_search_sources: 1,
            unrestricted_search_sources: 0,
            restricted_albums: false,
        })
    );

    config.keywords["fixture"] = w2g_core::config_profiles::KeywordScope::All;
    let both = with_cleanup_scope(schedule.clone(), Some(&config), true);
    assert_eq!(
        both.cleanup_scope,
        Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::Both),
            configured_search_sources: 1,
            active_search_sources: 1,
            skipped_search_sources: 0,
            unrestricted_search_sources: 1,
            restricted_albums: false,
        })
    );

    let no_db = with_cleanup_scope(schedule.clone(), Some(&config), false);
    assert_eq!(no_db.cleanup_scope.unwrap().allowed_mode, None);
    assert!(no_db.next_trash_at.is_none());

    let invalid = with_cleanup_scope(schedule.clone(), None, true);
    assert!(invalid.cleanup_scope.is_none());
    assert!(invalid.next_trash_at.is_none());

    config.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
    config.keywords["fixture"] = w2g_core::config_profiles::KeywordScope::Filtered {
        only: Some(vec![]),
        except: vec![],
    };
    let no_scope = with_cleanup_scope(schedule, Some(&config), true);
    assert!(no_scope.auto_trash_enabled);
    assert_eq!(no_scope.cleanup_scope.unwrap().allowed_mode, None);
    assert!(no_scope.next_trash_at.is_none());
}

#[test]
fn disabled_cleanup_clock_does_not_hide_the_saved_scope() {
    let config = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::ArchiveToTrash,
        ..SearchTrashConfig::default()
    };
    let schedule = with_cleanup_scope(ScheduleDto::default(), Some(&config), true);
    assert!(!schedule.auto_trash_enabled);
    assert!(schedule.next_trash_at.is_none());
    assert_eq!(
        schedule.cleanup_scope.unwrap().allowed_mode,
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    let bare = serde_json::to_value(ScheduleDto::default()).unwrap();
    assert!(bare.get("cleanup_scope").is_none());
    assert!(
        serde_json::from_value::<ScheduleDto>(bare)
            .unwrap()
            .cleanup_scope
            .is_none()
    );
}

#[test]
fn external_lock_admission_changes_are_observed_between_timer_polls() {
    let home = tempfile::tempdir().unwrap();
    use std::sync::atomic::{AtomicUsize, Ordering};
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::new()),
        Arc::new(move || {
            wake_count.fetch_add(1, Ordering::Relaxed);
        }),
        Arc::new(|| {}),
    );
    let initial_wakes = wakes.load(Ordering::Relaxed);
    let revision = runtime.state_revision();
    assert!(!runtime.live_watch_status().enabled);
    assert!(!runtime.sync_start_blocked());
    assert_eq!(wakes.load(Ordering::Relaxed), initial_wakes);
    let lock = acquire_run_lock_for_db(runtime.db_path(), home.path()).unwrap();
    // The lock producer cannot notify this runtime. An unrelated tray refresh
    // can nevertheless publish its blocked state before the next timer poll.
    assert_eq!(runtime.state_revision(), revision);
    assert!(runtime.tray_snapshot().sync_start_blocked);
    let blocked_revision = runtime.state_revision();
    assert!(blocked_revision > revision);
    assert!(runtime.sync_start_blocked());
    assert_eq!(runtime.state_revision(), blocked_revision);
    assert_eq!(wakes.load(Ordering::Relaxed), initial_wakes + 1);
    drop(lock);
    // Timer sampled false before and after the transient lock. The shared
    // observation revision still changes, so it must wake blocked controls.
    assert_eq!(runtime.state_revision(), blocked_revision);
    assert!(!runtime.sync_start_blocked());
    assert!(runtime.state_revision() > blocked_revision);
    let free_revision = runtime.state_revision();
    assert!(!runtime.tray_snapshot().sync_start_blocked);
    assert_eq!(runtime.state_revision(), free_revision);
    assert_eq!(wakes.load(Ordering::Relaxed), initial_wakes + 2);

    let lock = acquire_run_lock_for_db(runtime.db_path(), home.path()).unwrap();
    assert!(!runtime.app_state_sync().can_start_sync());
    drop(lock);
    assert!(runtime.app_state_sync().can_start_sync());
    assert!(runtime.state_revision() > free_revision);
}
