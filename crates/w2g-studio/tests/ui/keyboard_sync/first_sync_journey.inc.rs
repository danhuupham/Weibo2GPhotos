fn keyboard_first_sync(cx: &mut TestAppContext, save_shortcut: bool) -> TestResult {
    let _locale = locale::lock_component_locale_for_test();
    let mut fixture = JourneyFixture::new()?;
    let (root, cx) = cx.add_window_view(|window, cx| {
        StudioRoot::in_kit(fixture.runtime.clone(), true, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(1200.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("Studio root must be mounted")?;

    // From here on, only keyboard events drive the window. Read-only
    // snapshots assert what was actually mounted, dispatched and persisted.
    cx.simulate_keystrokes("alt-5");
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.albums.clone())
        .ok_or("Albums did not open with Alt+5")?;
    let before_sync = prepare_profile(cx, &pane, &fixture, save_shortcut)?;
    preview_profile(cx, &pane, &fixture, &before_sync)?;
    run_and_observe(cx, &studio, &pane, &mut fixture, &before_sync)?;
    assert_uploaded(&fixture)
}

fn prepare_profile(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    fixture: &JourneyFixture,
    save_shortcut: bool,
) -> TestResult<String> {
    let db = &fixture.db;
    let remote = &fixture.remote;
    require(
        db.albums.album_num_for_name(FIRST)?.is_none(),
        "First profile must not be pre-seeded",
    )?;
    activate(cx, "New")?;
    require(
        pane.read_with(cx, |pane, _| pane.creating),
        "Keyboard New must create the profile draft",
    )?;
    tab_to(cx, "TextInput", "Album name")?;
    cx.simulate_input(FIRST);
    tab_to(
        cx,
        "TextInput",
        "Weibo UIDs (comma-separated, primary first)",
    )?;
    if save_shortcut {
        // Invalid (no UID) does not start a write or move keyboard focus.
        shortcut_that_must_not_write(cx, pane)?;
        require(
            pane.read_with(cx, |pane, _| matches!(pane.notice, Some(Err(_)))),
            "Invalid shortcut must show a validation failure",
        )?;
        require(
            db.albums.album_num_for_name(FIRST)?.is_none(),
            "Invalid shortcut must not persist a profile",
        )?;
    }
    cx.simulate_input(SOURCE);
    if save_shortcut {
        // Check the first pending frame, not merely recovery after persistence.
        pending_action_focus(cx, pane, "ctrl-s", |pane| pane.writing, false)?;
        cx.run_until_parked();
    } else {
        activate_pending(cx, pane, "Save profile", |pane| pane.writing)?;
    }
    wait_until(cx, "saved first profile", |cx| {
        Ok(pane.read_with(cx, |pane, _| {
            !pane.creating
                && !pane.loading
                && !pane.writing
                && pane.selected.as_deref() == Some(FIRST)
        }))
    })?;
    if !save_shortcut {
        require(
            cx.update(|window, app| pane.read(app).pane_focus.is_focused(window)),
            "The Save button must leave the pane focused",
        )?;
    }
    let first_num = db
        .albums
        .album_num_for_name(FIRST)?
        .ok_or("actual saved profile was not persisted")?;
    require(
        db.albums.get_album_id(FIRST)?.is_none(),
        "New profile must not already have a binding",
    )?;
    let saved_version = db_version_token(&db.db_path);
    if save_shortcut {
        // An unchanged saved profile must not move focus or write again.
        tab_to(
            cx,
            "TextInput",
            "Weibo UIDs (comma-separated, primary first)",
        )?;
        shortcut_that_must_not_write(cx, pane)?;
        require_equal(&db_version_token(&db.db_path), &saved_version)?;
    }
    remote.assert_reads(&[]);

    tab_to(cx, "TextInput", "Google Photos album ID")?;
    cx.simulate_input(DESTINATION);
    activate(cx, "Review destination…")?;
    let cancel = pane.read_with(cx, |pane, _| pane.cancel_focus.clone());
    require(
        cx.update(|window, _| cancel.is_focused(window)),
        "Binding review defaults to Cancel",
    )?;
    require(
        pane.read_with(cx, |pane, _| {
            matches!(
                &pane.confirmation,
                Some(Confirmation::Bind { name, album_num, destination, .. })
                    if name == FIRST && *album_num == first_num && destination == DESTINATION
            )
        }),
        "Binding review must target the exact saved profile and destination",
    )?;
    activate(cx, "Confirm")?;
    wait_until(cx, "verified saved binding", |cx| {
        Ok(pane.read_with(cx, |pane, _| !pane.writing && !pane.loading))
    })?;
    require_equal(
        &db.albums.get_album_id(FIRST)?.as_deref(),
        &Some(DESTINATION),
    )?;
    require(
        db_version_token(&db.db_path) != saved_version,
        "expected distinct values after confirmed binding",
    )?;
    remote.assert_reads(&[DESTINATION]);
    Ok(db_version_token(&db.db_path))
}

fn preview_profile(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    fixture: &JourneyFixture,
    before_sync: &str,
) -> TestResult {
    let db = &fixture.db;
    let remote = &fixture.remote;
    activate(cx, "Preview sync…")?;
    let cancel = pane.read_with(cx, |pane, _| pane.cancel_focus.clone());
    require(
        cx.update(|window, _| cancel.is_focused(window)),
        "Preview review defaults to Cancel",
    )?;
    require(
        pane.read_with(cx, |pane, _| {
            matches!(
                &pane.confirmation, Some(Confirmation::Preview { name, sources, .. })
                    if name == FIRST && sources == &[SOURCE]
            )
        }),
        "Preview review must contain only the selected saved source",
    )?;
    activate(cx, "Confirm")?;
    wait_until(cx, "read-only preview", |cx| {
        Ok(pane.read_with(cx, |pane, _| {
            matches!(
                &pane.notice, Some(Ok(AlbumReceipt::Preview { name, report }))
                    if name == FIRST && report.new_ids == 1 && report.tracked_here == 0
                        && report.tracked_elsewhere == 0 && report.unknown == 0
            )
        }))
    })?;
    remote.assert_preview_reads(&[SOURCE]);
    remote.assert_reads(&[DESTINATION]);
    remote.assert_sync_calls(&[])?;
    require_equal(&db_version_token(&db.db_path), &before_sync)?;
    require_equal(
        &db.runs.get_recent_runs(1)?,
        &Vec::<w2g_db::SyncRunRecord>::new(),
    )?;
    require_equal(&db.job_runs.recent(1)?, &Vec::<w2g_db::JobRunRecord>::new())?;

    Ok(())
}

fn reject_locked_sync(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    fixture: &JourneyFixture,
    before_sync: &str,
) -> TestResult {
    let observed = &fixture.runtime;
    let db = &fixture.db;
    let remote = &fixture.remote;
    // Negative control: actual keyboard dispatch while the run lock is
    // held must not start a worker, touch a provider or write a run row.
    let lock_path = fixture.home.path().join(".weibo2gphotos.lock");
    let mut held = ProcessLock::new(lock_path);
    held.acquire()?;
    activate(cx, "Sync Album")?;
    wait_until(cx, "rejected locked sync", |cx| {
        Ok(pane.read_with(cx, |pane, _| {
            !pane.sync_starting && matches!(pane.notice, Some(Err(_)))
        }))
    })?;
    require_equal(
        &observed.app_state_sync().active_jobs,
        &Vec::<w2g_desktop::types::ActiveJobDto>::new(),
    )?;
    require_equal(
        &db.runs.get_recent_runs(1)?,
        &Vec::<w2g_db::SyncRunRecord>::new(),
    )?;
    require_equal(&db.job_runs.recent(1)?, &Vec::<w2g_db::JobRunRecord>::new())?;
    require_equal(&db_version_token(&db.db_path), &before_sync)?;
    remote.assert_reads(&[DESTINATION]);
    remote.assert_sync_calls(&[])?;
    held.release();
    Ok(())
}

fn run_and_observe(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    pane: &Entity<AlbumsPane>,
    fixture: &mut JourneyFixture,
    before_sync: &str,
) -> TestResult {
    let observed = &fixture.runtime;
    let db = &fixture.db;
    reject_locked_sync(cx, pane, fixture, before_sync)?;
    let lock_path = fixture.home.path().join(".weibo2gphotos.lock");

    activate_pending(cx, pane, "Sync Album", |pane| pane.sync_starting)?;
    fixture
        .wall_pending
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("Actual scoped worker did not reach wall: {error}"))?;
    let app = observed.app_state_sync();
    let [active] = app.active_jobs.as_slice() else {
        return Err(format!("Expected one active scoped job: {app:?}").into());
    };
    let job_id = active.id;
    require_equal(&active.kind, &JobKind::Sync)?;
    require_equal(&active.scope.as_deref(), &Some(FIRST))?;
    require(!active.dry_run, "Sync Album must not dispatch a dry run")?;
    require(
        ProcessLock::new(lock_path.clone()).probe(),
        "Real sync worker must hold the disposable run lock",
    )?;
    let runs = db.runs.get_recent_runs(2)?;
    require_equal(&runs.len(), &1)?;
    require(
        runs[0].completed_at.is_none(),
        "Run must still be pending while the wall request is held",
    )?;
    require(
        db.query_photo_detail(SOURCE, SYNC_PHOTO)?.is_none(),
        "Selected synthetic photo must not be present before upload",
    )?;

    cx.simulate_keystrokes("ctrl-j");
    wait_until(cx, "Activity shows pending first sync", |cx| {
        let showing = studio.read_with(cx, |studio, app| {
            studio.activity_open
                && studio
                    .dashboard
                    .read(app)
                    .app
                    .as_ref()
                    .is_some_and(|state| {
                        state
                            .activity_jobs()
                            .any(|job| job.id == job_id && job.scope.as_deref() == Some(FIRST))
                    })
        });
        let tree = tree(cx)?;
        Ok(showing
            && has_label(&tree, "Dialog", "Activity")
            && has_text(&tree, &format!("Scope: {FIRST}")))
    })?;
    let activity_focus = cx
        .update(|window, app| window.focused(app))
        .ok_or("Activity lacks keyboard focus while real job is pending")?;
    fixture
        .worker
        .release
        .take()
        .ok_or("missing wall release sender")?
        .send(())
        .map_err(|error| format!("Cannot release actual held wall request: {error}"))?;
    wait_until(cx, "completed worker and history", |_| {
        let state = observed.app_state_sync();
        Ok(state.active_jobs.is_empty()
            && state
                .last_outcome
                .as_ref()
                .is_some_and(|last| last.id == job_id))
    })?;
    require_equal(
        &cx.update(|window, app| window.focused(app)).as_ref(),
        &Some(&activity_focus),
    )
    .map_err(|error| format!("Completion must not reclaim focus from Activity: {error}"))?;
    let last = observed
        .app_state_sync()
        .last_outcome
        .ok_or("missing actual outcome")?;
    require(last.ok, &format!("{last:?}"))?;
    require_equal(&last.outcome_kind(), &JobOutcomeKind::Completed)?;
    require_equal(&last.scope.as_deref(), &Some(FIRST))?;
    let counts = last.details.ok_or("missing typed sync outcome")?.counts;
    require_equal(
        &(counts.processed, counts.matched, counts.failed),
        &(Some(1), Some(1), Some(0)),
    )?;
    require(
        !ProcessLock::new(lock_path).probe(),
        "Finished worker must release the run lock",
    )?;

    // The test window has no native shell event loop. Deliver the real
    // shell's coalescable refresh notification to the still-mounted Activity.
    studio.update_in(cx, |studio, window, cx| {
        studio.refresh_status(window, cx);
    });
    assert_activity_receipt(cx, studio, job_id, &activity_focus)
}

fn assert_uploaded(fixture: &JourneyFixture) -> TestResult {
    let db = &fixture.db;
    let remote = &fixture.remote;
    let runs = db.runs.get_recent_runs(2)?;
    require_equal(&runs.len(), &1)?;
    let run = &runs[0];
    require_equal(&run.status, &Some(RunStatus::Completed))?;
    require(
        run.completed_at.is_some(),
        "Actual database run must have a completion timestamp",
    )?;
    require_equal(
        &(run.photos_uploaded, run.photos_matched, run.photos_failed),
        &(1, 1, 0),
    )?;
    // Sync History is owned by sync_runs, not duplicated in the
    // maintenance/early-failure job_runs table.
    require_equal(&db.job_runs.recent(2)?, &Vec::<w2g_db::JobRunRecord>::new())?;
    let photo = db
        .query_photo_detail(SOURCE, SYNC_PHOTO)?
        .ok_or("actual uploaded row missing")?;
    require_equal(&photo.item.status, &"uploaded")?;
    require_equal(&photo.item.album_name.as_deref(), &Some(FIRST))?;
    require(
        photo.item.uploaded_at.is_some(),
        "Actual uploaded row must have an upload timestamp",
    )?;
    require_equal(&photo.media_key.as_deref(), &Some(SYNC_MEDIA))?;
    require_equal(
        &photo.dedup_key.as_deref(),
        &Some(remote.sync_dedup_key()?.as_str()),
    )?;
    require(
        db.query_photo_detail(PEER_SOURCE, SYNC_PHOTO)?.is_none(),
        "Synthetic photo must not be uploaded under peer source",
    )?;
    require_equal(
        &db.albums.get_album_id(PEER)?.as_deref(),
        &Some(PEER_DESTINATION),
    )?;
    require_equal(
        &db.albums.get_album_id(FIRST)?.as_deref(),
        &Some(DESTINATION),
    )?;
    require_equal(
        &db.albums
            .list_configured_albums()?
            .into_iter()
            .find(|album| album.name == PEER)
            .as_ref(),
        &Some(&fixture.peer_entry),
    )?;
    require_equal(
        &db.discovery.get_user_state(PEER_SOURCE)?,
        &fixture.peer_state,
    )?;
    require_equal(
        &db.discovery.summarize_account(PEER_SOURCE)?,
        &fixture.peer_summary,
    )?;
    require_equal(&db.discovery.count_pending_photos(Some(PEER_SOURCE))?, &0)?;
    remote.assert_reads(&[DESTINATION, DESTINATION]);
    remote.assert_binding_exhausted();
    remote.assert_preview_reads(&[SOURCE]);
    remote.assert_sync_calls(&[
        "user", "wall", "detail", "preview", "original", "hash", "upload", "commit", "attach",
    ])?;
    Ok(())
}

fn assert_activity_receipt(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    job_id: u64,
    activity_focus: &gpui::FocusHandle,
) -> TestResult {
    // The same mounted Activity must load the real recorded outcome.
    wait_until(cx, "Activity loads completed first sync", |cx| {
        let showing = studio.read_with(cx, |studio, app| {
            studio.activity_open
                && studio
                    .dashboard
                    .read(app)
                    .app
                    .as_ref()
                    .is_some_and(|state| {
                        state
                            .last_outcome
                            .as_ref()
                            .is_some_and(|outcome| outcome.id == job_id)
                    })
        });
        Ok(showing && has_label(&tree(cx)?, "Dialog", "Activity"))
    })?;
    let activity = tree(cx)?;
    require(
        has_text(&activity, "Synced: 1 uploaded, 1 matched, 0 failed"),
        "Mounted Activity must show the actual upload receipt",
    )?;
    require(
        has_text(&activity, &format!("Scope: {FIRST}")),
        "Mounted Activity must show the exact reviewed scope",
    )?;
    require_equal(
        &cx.update(|window, app| window.focused(app)).as_ref(),
        &Some(activity_focus),
    )
    .map_err(|error| {
        format!(
            "{}: {error}",
            "settled Activity refresh must not reclaim focus"
        )
    })?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    require(
        !studio.read_with(cx, |studio, _| studio.activity_open),
        "Escape must dismiss Activity",
    )?;
    Ok(())
}
