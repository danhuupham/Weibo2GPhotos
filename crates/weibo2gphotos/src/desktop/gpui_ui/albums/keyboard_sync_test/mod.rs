//! Keyboard-only first sync through the actual scoped job runner and SQLite.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use serde_json::Value;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument, MetadataMode, ScreeningMode};
use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};
use w2g_core::models::RunStatus;
use w2g_db::records::{AccountSummary, UserState};
use w2g_db::{SyncDatabase, db_version_token};

use super::{AlbumDraft, AlbumReceipt, AlbumsPane, Confirmation, DesktopRuntime};
use crate::desktop::gpui_ui::first_profile_fixture::{
    DESTINATION, FIRST, FirstProfileFixture, PEER, PEER_DESTINATION, PEER_SOURCE, SOURCE,
    SYNC_MEDIA, SYNC_PHOTO,
};
use crate::desktop::gpui_ui::{
    StudioRoot, locale,
    photos::{require, require_equal},
    preferences::{Language, Style},
    theme,
};
use crate::desktop::jobs_sync::FixtureSyncPorts;
use crate::desktop::types::{JobKind, JobOutcomeKind};
use crate::platform::lock::ProcessLock;

mod native;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct WorkerGuard {
    runtime: DesktopRuntime,
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        // Publish stop, disconnect the held fixture, then drain while the
        // disposable database is still alive, even on assertion failure.
        let release = self.release.take();
        self.runtime.drain_fixture_workers(move || drop(release));
    }
}

fn tree(cx: &mut VisualTestContext) -> TestResult<Value> {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let rendered = window
            .debug_a11y_tree_json()
            .ok_or("missing rendered tree")?;
        Ok(serde_json::from_str(&rendered)?)
    })
}

fn has_label(tree: &Value, role: &str, label: &str) -> bool {
    tree["nodes"].as_object().is_some_and(|nodes| {
        nodes
            .values()
            .any(|node| node["aria"]["role"] == role && node["aria"]["label"] == label)
    })
}

fn tab_to(cx: &mut VisualTestContext, role: &str, label: &str) -> TestResult {
    let mut visited = Vec::new();
    for _ in 0..96 {
        cx.run_until_parked();
        let tree = tree(cx)?;
        if let Some(id) = tree["gpui_focus"].as_str() {
            let node = &tree["nodes"][id]["aria"];
            if node["role"] == role && node["label"] == label {
                return Ok(());
            }
            visited.push((node["role"].clone(), node["label"].clone()));
        }
        cx.simulate_keystrokes("tab");
    }
    Err(format!("Keyboard focus did not reach {role} {label:?}; visited {visited:?}").into())
}

fn has_text(tree: &Value, text: &str) -> bool {
    tree["nodes"].as_object().is_some_and(|nodes| {
        nodes
            .values()
            .any(|node| node["aria"]["role"] == "Label" && node["aria"]["value"] == text)
    })
}

fn shortcut_that_must_not_write(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
) -> TestResult {
    cx.update(|window, app| -> TestResult {
        let focus = window.focused(app).ok_or("form field is not focused")?;
        require(
            window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-s")?, app),
            "Ctrl+S was not dispatched",
        )?;
        require(
            !pane.read(app).writing,
            "Rejected or unchanged profile started a write",
        )?;
        window.refresh();
        window.draw(app).clear(app);
        require(
            focus.is_focused(window) && focus.is_rendered(window),
            "Rejected or unchanged profile lost its focused field",
        )?;
        Ok(())
    })?;
    cx.run_until_parked();
    Ok(())
}

fn press_activation_key(cx: &mut VisualTestContext, key: &'static str) -> TestResult {
    let keystroke = gpui::Keystroke::parse(key)?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

fn activate(cx: &mut VisualTestContext, label: &str) -> TestResult {
    tab_to(cx, "Button", label)?;
    press_activation_key(cx, "enter")
}

fn pending_action_focus(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    key: &'static str,
    pending: fn(&AlbumsPane) -> bool,
    keep_original: bool,
) -> TestResult<gpui::FocusHandle> {
    cx.update(|window, app| {
        let prior = window
            .focused(app)
            .ok_or("Initiating control not focused")?;
        let keystroke = gpui::Keystroke::parse(key)?;
        if key == "enter" {
            let down = window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                app,
            );
            let up = window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                app,
            );
            require(
                !down.propagate || !up.propagate || pending(pane.read(app)),
                "The actual keyboard action was not dispatched",
            )?;
        } else {
            require(
                window.dispatch_keystroke(keystroke, app),
                "The actual keyboard action was not dispatched",
            )?;
        }
        require(
            pending(pane.read(app)),
            "The request must actually be pending",
        )?;
        window.refresh();
        window.draw(app).clear(app);
        require(
            pending(pane.read(app)),
            "The first rendered frame must still be pending",
        )?;
        let current = window
            .focused(app)
            .ok_or("Pending action has no focused handle")?;
        require(
            current.is_rendered(window),
            "Pending action lost mounted focus",
        )?;
        if keep_original {
            require(
                prior.is_rendered(window),
                "The stable control must remain mounted",
            )?;
            require(
                prior.is_focused(window),
                "Save shortcut stole focus from a still-rendered control",
            )?;
        } else {
            require(
                !prior.is_focused(window),
                "Disabled initiating control must lose focus",
            )?;
            require(
                pane.read(app).pane_focus.is_focused(window),
                "Disabled control must transfer focus to the mounted pane",
            )?;
        }
        Ok(current)
    })
}

fn activate_pending(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    label: &str,
    pending: fn(&AlbumsPane) -> bool,
) -> TestResult {
    tab_to(cx, "Button", label)?;
    pending_action_focus(cx, pane, "enter", pending, false)?;
    cx.run_until_parked();
    Ok(())
}

fn wait_until(
    cx: &mut VisualTestContext,
    description: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> TestResult<bool>,
) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if ready(cx)? {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            &format!("Timed out waiting for {description}"),
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn keyboard_first_sync_runs_real_worker_and_persists_only_reviewed_profile(
    cx: &mut TestAppContext,
) {
    let result = keyboard_first_sync(cx, false);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn keyboard_save_shortcut_keeps_first_sync_journey_reachable(cx: &mut TestAppContext) {
    let result = keyboard_first_sync(cx, true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_preserves_roster_search_focus(cx: &mut TestAppContext) {
    let result =
        save_shortcut_from_control(cx, "TextInput", "Search titles, Han or Weibo UID", true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_preserves_stage_tab_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "Tab", "Profile", true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_transfers_disabled_profile_action_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "Button", "Save profile", false);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_transfers_disabled_roster_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "List", "", false);
    assert!(result.is_ok(), "{result:?}");
}

fn save_shortcut_from_control(
    cx: &mut TestAppContext,
    role: &str,
    label: &str,
    keep_original: bool,
) -> TestResult {
    let _locale = locale::lock_component_locale_for_test();
    let fixture = JourneyFixture::new()?;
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
    cx.simulate_keystrokes("alt-5");
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.albums.clone())
        .ok_or("Albums did not open with Alt+5")?;

    activate(cx, "New")?;
    tab_to(cx, "TextInput", "Album name")?;
    cx.simulate_input(FIRST);
    tab_to(
        cx,
        "TextInput",
        "Weibo UIDs (comma-separated, primary first)",
    )?;
    cx.simulate_input(SOURCE);
    if role == "List" {
        let focus = pane.read_with(cx, |pane, app| pane.roster.read(app).focus_handle(app));
        for _ in 0..96 {
            if cx.update(|window, _| focus.is_focused(window)) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        if !cx.update(|window, _| focus.is_focused(window)) {
            return Err("Tab did not reach the mounted album roster".into());
        }
    } else {
        tab_to(cx, role, label)?;
    }
    let focus = pending_action_focus(cx, &pane, "ctrl-s", |pane| pane.writing, keep_original)?;
    wait_until(cx, "saved profile via shortcut", |cx| {
        Ok(pane.read_with(cx, |pane, _| {
            !pane.creating && !pane.writing && !pane.loading
        }))
    })?;
    require(
        cx.update(|window, _| focus.is_focused(window) && focus.is_rendered(window)),
        "Settled Save stole keyboard focus",
    )?;
    require(
        fixture.db.albums.album_num_for_name(FIRST)?.is_some(),
        "Shortcut must persist the new profile",
    )?;
    fixture.remote.assert_reads(&[]);
    fixture.remote.assert_sync_calls(&[])?;
    Ok(())
}

struct JourneyFixture {
    // Drain the worker before closing or removing any disposable DB handle.
    worker: WorkerGuard,
    runtime: DesktopRuntime,
    db: SyncDatabase,
    home: tempfile::TempDir,
    remote: Arc<FirstProfileFixture>,
    wall_pending: std::sync::mpsc::Receiver<()>,
    peer_entry: AlbumEntry,
    peer_state: UserState,
    peer_summary: Option<AccountSummary>,
}

impl JourneyFixture {
    fn new() -> TestResult<Self> {
        Self::with_notify(Arc::new(|| {}))
    }

    fn with_notify(notify: Arc<dyn Fn() + Send + Sync>) -> TestResult<Self> {
        let home = tempfile::tempdir()?;
        let config = home.path().join("config.toml");
        let mut doc = ConfigDocument::default();
        doc.screening.mode = ScreeningMode::AllPhotos;
        doc.metadata.mode = MetadataMode::Preserve;
        doc.discovery.feed_discovery = false;
        doc.discovery.wall_page_delay = 0.0;
        doc.safety.check_remote_duplicates = true;
        save_config_doc(&config, &doc)?;

        // Deliberately INVALID cookie, not a fake valid session: if any fixture
        // seam regresses to the HTTP client, parsing fails before Visitor setup.
        // Google Photos credentials are unset, so its live constructor fails too.
        let credentials = Arc::new(MemoryCredentialStore::new());
        require(
            w2g_weibo::parse_weibo_cookie_str("Cookie:").is_err(),
            "Malformed fixture credential must fail before network setup",
        )?;
        credentials.set(CredentialKey::WeiboCookie, "Cookie:")?;
        require(
            credentials.get(CredentialKey::GpAuthData)?.is_none(),
            "Fixture Google Photos credentials must be unset",
        )?;
        let mut runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            config,
            home.path().join("state.sqlite3"),
            credentials,
            notify,
            Arc::new(|| {}),
        );
        // A distinct saved peer is the only pre-existing library data. The
        // selected profile and its upload must be created by this journey.
        runtime.upsert_album_sync(
            AlbumDraft {
                name: PEER.to_owned(),
                uids_text: PEER_SOURCE.to_owned(),
                ..AlbumDraft::default()
            }
            .to_upsert_req()
            .map_err(|problem| problem.text())?,
        )?;
        let db = SyncDatabase::open(runtime.db_path())?;
        db.albums.set_album_id(PEER, PEER_DESTINATION)?;
        let peer_entry = db
            .albums
            .list_configured_albums()?
            .pop()
            .ok_or("missing peer profile")?;
        require_equal(&peer_entry.name, &PEER)?;
        let peer_state = db.discovery.get_user_state(PEER_SOURCE)?;
        let peer_summary = db.discovery.summarize_account(PEER_SOURCE)?;

        let (remote, wall_pending, release_wall) = FirstProfileFixture::for_keyboard_sync()?;
        let remote = Arc::new(remote);
        runtime.install_fixture_sync(FixtureSyncPorts {
            weibo: Arc::<FirstProfileFixture>::clone(&remote),
            media: Arc::<FirstProfileFixture>::clone(&remote),
            gphotos: Arc::<FirstProfileFixture>::clone(&remote),
        });
        runtime.fixture_cdn = Some(Arc::<FirstProfileFixture>::clone(&remote));
        let preview = Arc::clone(&remote);
        runtime.fixture_first_page = Some(Arc::new(move |uid| preview.first_page(uid)));
        let worker = WorkerGuard {
            runtime: runtime.clone(),
            release: Some(release_wall),
        };
        Ok(Self {
            worker,
            runtime,
            db,
            home,
            remote,
            wall_pending,
            peer_entry,
            peer_state,
            peer_summary,
        })
    }
}

fn start_held_fixture_worker(fixture: &JourneyFixture) -> TestResult<(u64, std::path::PathBuf)> {
    let draft = AlbumDraft {
        name: FIRST.to_owned(),
        uids_text: SOURCE.to_owned(),
        ..AlbumDraft::default()
    };
    fixture
        .runtime
        .create_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    let album_num = fixture
        .db
        .albums
        .album_num_for_name(FIRST)?
        .ok_or("Missing saved fixture")?;
    fixture
        .runtime
        .bind_primary_sync(FIRST, album_num, DESTINATION)?;
    let request = super::scoped_sync_request(FIRST)?;
    require(
        fixture
            .runtime
            .start_album_sync(&request, &[SOURCE.to_owned()])?
            .ok,
        "The actual fixture job must start",
    )?;
    fixture.wall_pending.recv_timeout(Duration::from_secs(5))?;
    let state = fixture.runtime.app_state_sync();
    let [job] = state.active_jobs.as_slice() else {
        return Err("Expected the actual pending worker".into());
    };
    let job_id = job.id;
    let lock_path = fixture.home.path().join(".weibo2gphotos.lock");
    require(
        ProcessLock::new(lock_path.clone()).probe(),
        "Pending worker must hold the lock",
    )?;

    Ok((job_id, lock_path))
}

fn assert_interrupted_fixture_worker(
    runtime: &DesktopRuntime,
    db: &SyncDatabase,
    remote: &FirstProfileFixture,
    lock_path: std::path::PathBuf,
    job_id: u64,
) -> TestResult {
    require(
        !ProcessLock::new(lock_path).probe(),
        "Guard must drain and release the run lock",
    )?;
    let state = runtime.app_state_sync();
    require(
        state.active_jobs.is_empty(),
        "Guard must finish the pending job",
    )?;
    let last = state.last_outcome.ok_or("Missing drained worker outcome")?;
    require_equal(&last.id, &job_id)?;
    require_equal(&last.outcome_kind(), &JobOutcomeKind::Interrupted)?;
    let runs = db.runs.get_recent_runs(2)?;
    require_equal(&runs.len(), &1)?;
    require_equal(&runs[0].status, &Some(RunStatus::Interrupted))?;
    require(
        runs[0].completed_at.is_some(),
        "Drained run must be settled",
    )?;
    require_equal(&runs[0].photos_uploaded, &0)?;
    require(
        db.query_photo_detail(SOURCE, SYNC_PHOTO)?.is_none(),
        "Guard abort must not upload a photo",
    )?;
    // Only the explicit binding verification occurred. The interrupted
    // wall read never advanced to the upload-time destination check.
    remote.assert_reads(&[DESTINATION]);
    remote.assert_sync_calls(&["user", "wall"])?;
    Ok(())
}

#[test]
fn fixture_worker_guard_disconnects_pending_wall_before_drain() -> TestResult {
    let fixture = JourneyFixture::new()?;
    let (job_id, lock_path) = start_held_fixture_worker(&fixture)?;
    // The actual RAII cleanup sends no release message and drains before
    // the disposable database can be removed.
    drop(fixture.worker);
    assert_interrupted_fixture_worker(
        &fixture.runtime,
        &fixture.db,
        &fixture.remote,
        lock_path,
        job_id,
    )
}

fn wait_for_fixture_settlement(runtime: &DesktopRuntime, job_id: u64) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = runtime.app_state_sync();
        if state.active_jobs.is_empty()
            && state
                .last_outcome
                .as_ref()
                .is_some_and(|outcome| outcome.id == job_id)
        {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            "Worker must settle while cleanup is paused",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn fixture_cleanup_publishes_stop_before_wall_disconnect() -> TestResult {
    let mut fixture = JourneyFixture::new()?;
    let (job_id, lock_path) = start_held_fixture_worker(&fixture)?;
    let release = fixture
        .worker
        .release
        .take()
        .ok_or("Missing release sender")?;
    let mut settled = Err("Disconnect callback did not run".into());
    // Permit the actual worker to finish during a deliberate scheduling
    // pause immediately after the sender is disconnected. A stop signal
    // published only after this callback is too late for run finalization.
    fixture.runtime.drain_fixture_workers(|| {
        drop(release);
        settled = wait_for_fixture_settlement(&fixture.runtime, job_id);
    });
    settled?;
    assert_interrupted_fixture_worker(
        &fixture.runtime,
        &fixture.db,
        &fixture.remote,
        lock_path,
        job_id,
    )
}

#[test]
fn fixture_wall_gate_disconnects_before_request() -> TestResult {
    use w2g_sync::ports::WeiboClientOps;

    let (fixture, pending, release) = FirstProfileFixture::for_keyboard_sync()?;
    drop(release);
    let (finished, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let aborted = fixture
            .get_image_wall(SOURCE, None)
            .is_err_and(|error| error.is_aborted());
        finished.send((aborted, fixture.assert_sync_calls(&["wall"])))
    });
    pending.recv_timeout(Duration::from_secs(5))?;
    let (aborted, calls) = result.recv_timeout(Duration::from_secs(5))?;
    worker.join().map_err(|payload| {
        let detail = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic payload");
        format!("Fixture wall worker panicked: {detail}")
    })??;
    require(aborted, "Disconnected gate must return a cancellation")?;
    calls?;
    Ok(())
}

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
        &Vec::<crate::desktop::types::ActiveJobDto>::new(),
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
