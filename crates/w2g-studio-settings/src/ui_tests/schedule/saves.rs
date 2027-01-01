//! Exercise both pages against the same disposable library, without starting a worker.

use super::*;
use w2g_core::config::load_config_doc;

const INITIAL: &str = "[desktop]
auto_sync_enabled = true
auto_sync_times = ['08:30']
auto_trash_enabled = true
auto_trash_times = ['09:00']
[search_trash]
scheduled_cleanup = 'both'
scheduled_archive_allow_all_albums = true
include_albums = ['Example']
collections = ['Receipts']
";

fn setup(
    cx: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<SettingsPane>,
    &mut VisualTestContext,
) {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    std::fs::write(&config, INITIAL).unwrap();
    let db = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db).unwrap());
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_owned(),
        config,
        db,
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    cx.simulate_resize(gpui::size(px(1280.), px(1900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Schedule, window, cx)
    });
    cx.run_until_parked();
    redraw(cx);
    (home, pane, cx)
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(
        point(bounds.left() + px(10.), bounds.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    redraw(cx);
}

#[gpui::test]
fn watch_only_save_keeps_the_new_sync_clock_before_refresh(cx: &mut gpui::TestAppContext) {
    let (home, pane, cx) = setup(cx);
    let path = home.path().join("config.toml");
    click(cx, "settings-watch-switch");
    let newer = INITIAL.replace("08:30", "22:00");
    std::fs::write(&path, &newer).unwrap();
    click(cx, "settings-save-schedule");
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.desktop.live_watch_enabled);
    assert_eq!(saved.desktop.auto_sync_times, ["22:00"]);
    pane.read_with(cx, |pane, app| {
        assert!(!pane.is_dirty());
        assert_eq!(pane.test_sync_times_input().read(app).value(), "22:00");
    });
}

#[gpui::test]
fn divergent_sync_clock_survives_refresh_and_retries_until_revert(cx: &mut gpui::TestAppContext) {
    let (home, pane, cx) = setup(cx);
    let path = home.path().join("config.toml");
    click(cx, "sync-toggle-add-time");
    click(cx, "settings-watch-switch");
    let newer = INITIAL
        .replace("08:30", "22:00")
        .replace("[desktop]", "[desktop] # other writer");
    std::fs::write(&path, &newer).unwrap();
    pane.update_in(cx, SettingsPane::refresh);
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane
            .app
            .as_ref()
            .unwrap()
            .schedule
            .auto_sync_times
            .clone()),
        ["22:00"]
    );
    for _ in 0..2 {
        click(cx, "settings-save-schedule");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
        assert!(
            cx.update(|window, _| window.debug_a11y_tree_json())
                .unwrap()
                .contains("Sync timing changed")
        );
        pane.read_with(cx, |pane, app| {
            assert!(pane.schedule_dirty && pane.flags.watch);
            assert_eq!(
                pane.test_sync_times_input().read(app).value(),
                "00:00, 08:30"
            );
        });
    }
    click(cx, "settings-revert-schedule");
    pane.read_with(cx, |pane, app| {
        assert!(!pane.is_dirty());
        assert_eq!(pane.test_sync_times_input().read(app).value(), "22:00");
    });
    click(cx, "sync-toggle-add-time");
    click(cx, "settings-save-schedule");
    assert_eq!(
        load_config_doc(&path).unwrap().desktop.auto_sync_times,
        ["00:00", "22:00"]
    );
}

#[gpui::test]
fn local_archive_revocation_does_not_invalidate_cleanup_clock_or_watch(
    cx: &mut gpui::TestAppContext,
) {
    let (home, pane, cx) = setup(cx);
    let path = home.path().join("config.toml");
    click(cx, "cleanup-toggle-add-time");
    click(cx, "settings-watch-switch");
    click(cx, "edit-trash-rules");
    click(cx, "allow-scheduled-archive");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert!(!saved.search_trash.scheduled_archive_allow_all_albums);
    assert!(!saved.desktop.live_watch_enabled);
    assert_eq!(saved.desktop.auto_trash_times, ["09:00"]);
    click(cx, "edit-schedule");
    click(cx, "settings-save-schedule");
    let saved = load_config_doc(&path).unwrap();
    assert!(!saved.search_trash.scheduled_archive_allow_all_albums);
    assert!(saved.desktop.live_watch_enabled);
    assert_eq!(saved.desktop.auto_trash_times, ["00:00", "09:00"]);
    assert!(!pane.read_with(cx, |pane, _| pane.is_dirty()));
}

#[gpui::test]
fn schedule_mode_save_keeps_the_pending_rules_revocation(cx: &mut gpui::TestAppContext) {
    let (home, pane, cx) = setup(cx);
    let path = home.path().join("config.toml");
    click(cx, "edit-trash-rules");
    click(cx, "allow-scheduled-archive");
    click(cx, "edit-schedule");
    click(cx, "settings-cleanup-mode");
    click(cx, "cleanup-mode-option-archive_to_trash");
    click(cx, "cleanup-toggle-add-time");
    click(cx, "settings-save-schedule");
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.search_trash.scheduled_archive_allow_all_albums);
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        ScheduledCleanup::ArchiveToTrash
    );
    click(cx, "edit-trash-rules");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert!(!saved.search_trash.scheduled_archive_allow_all_albums);
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        ScheduledCleanup::ArchiveToTrash
    );
    assert_eq!(saved.desktop.auto_trash_times, ["00:00", "09:00"]);
    assert!(!pane.read_with(cx, |pane, _| pane.is_dirty()));
}

#[gpui::test]
fn external_archive_revocation_is_not_accepted_by_an_unrelated_local_save(
    cx: &mut gpui::TestAppContext,
) {
    let (home, pane, cx) = setup(cx);
    let path = home.path().join("config.toml");
    click(cx, "cleanup-toggle-add-time");
    let newer = INITIAL.replace("allow_all_albums = true", "allow_all_albums = false");
    std::fs::write(&path, newer).unwrap();
    pane.update_in(cx, SettingsPane::refresh);
    cx.run_until_parked();
    redraw(cx);
    click(cx, "edit-trash-rules");
    click(cx, "allow-scheduled-search");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.search_trash.scheduled_search_allow_all_albums);
    assert!(!saved.search_trash.scheduled_archive_allow_all_albums);
    click(cx, "edit-schedule");
    click(cx, "settings-save-schedule");
    assert_eq!(load_config_doc(&path).unwrap(), saved);
    assert!(
        cx.update(|window, _| window.debug_a11y_tree_json())
            .unwrap()
            .contains("cleanup settings changed")
    );
    pane.read_with(cx, |pane, app| {
        assert!(pane.schedule_dirty);
        assert_eq!(
            pane.timers[TimerField::CleanupTimes as usize]
                .read(app)
                .value(),
            "00:00, 09:00"
        );
    });
}
