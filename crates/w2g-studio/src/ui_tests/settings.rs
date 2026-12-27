//! Cross-workspace `StudioRoot` GPUI tests for Settings, notices, and search.

use std::sync::Arc;

use gpui::{
    AppContext as _, Entity, Focusable, Modifiers, Pixels, Point, TestAppContext,
    VisualTestContext, Window, point, px, size,
};
use gpui_component::input::InputState;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{
    AppStateDto, AuthStatusDto, CleanupScopeDto, GeneralSettings, GeneralUpdateReq,
    LiveWatchStatusDto, ScheduleDto, ScheduledCleanup,
};
use w2g_studio_core::{
    appearance::DarkTheme,
    input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport},
    locale::{Language, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, Notices},
    preferences::Style,
    route::SettingsSection as Section,
    theme::{Preference, paint_scope},
};
use w2g_studio_settings::{SettingsPane, test_support::*};

use crate::root::StudioRoot;

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(crate) fn focus_search(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    let focused = cx.update(|window, app| {
        let root = window.root::<gpui_component::Root>().flatten()?;
        let studio = StudioRoot::entity(root.read(app))?;
        let pane = studio.read(app).settings.as_ref()?.read(app);
        pane.test_settings_state()
            .focus_handle(app)
            .focus(window, app);
        Some(())
    });
    assert_eq!(focused, Some(()), "Settings should be mounted");
    cx.run_until_parked();
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(crate) fn select_page(cx: &mut VisualTestContext, section: Section) {
    focus_search(cx);
    cx.simulate_keystrokes("ctrl-a backspace tab home");
    for _ in 0..section_index(section).page_ix {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn settings_spans_the_workspace_and_keeps_search_focus_when_resized(cx: &mut TestAppContext) {
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;

    let tmp = tempfile::tempdir().expect("create a disposable Settings home");
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        tmp.path().join("config.toml"),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |kit, _| StudioRoot::entity(kit))
        .expect("mount Studio");
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    focus_search(cx);
    let focus = studio.read_with(cx, |studio, cx| {
        studio
            .settings
            .as_ref()
            .unwrap()
            .read(cx)
            .settings
            .focus_handle(cx)
    });
    cx.update(|window, _| assert!(focus.is_focused(window)));

    for (width, height, size) in [(1602., 932., 14), (960., 560., 18), (1602., 932., 18)] {
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                let mut style = Style::current(cx);
                style.size = size;
                style.reduce_motion = true;
                studio.change_style(style, window, cx);
            });
        });
        cx.run_until_parked();
        let workspace_width = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            assert!(focus.is_focused(window));
            let viewport = content_viewport(window);
            viewport.width
                - if viewport.width < px(COMPACT_RAIL_BREAKPOINT) {
                    gpui_component::sidebar::COLLAPSED_WIDTH
                } else {
                    px(STUDIO_RAIL_WIDTH)
                }
        });
        let layout = cx
            .debug_bounds("settings-workspace")
            .expect("measure Settings");
        assert!(
            f32::from(layout.size.width - workspace_width).abs() <= 2.,
            "{width}px Settings should span {workspace_width:?}, got {:?}",
            layout.size.width
        );
        let accounts = cx.debug_bounds("settings-connections-content").unwrap();
        assert!(accounts.left() > layout.left() && accounts.right() <= layout.right());
        assert!(accounts.size.width > layout.size.width / 2.);
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn fixture() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        db_exists: true,
        db_path: "fixture/state.sqlite3".to_owned(),
        config_path: "fixture/config.toml".to_owned(),
        config_error: None,
        auth: AuthStatusDto::default(),
        schedule: ScheduleDto::default(),
        live_watch: LiveWatchStatusDto::default(),
        album_count: 0,
        rev: 0,
        db_version: String::new(),
    }
}

const SCHEDULE: (&str, &str) = ("studio-notice-schedule", "dismiss-studio-notice-schedule");
const CREDENTIALS: (&str, &str) = (
    "studio-notice-credentials",
    "dismiss-studio-notice-credentials",
);
const WATCH: (&str, &str) = ("studio-notice-watch", "dismiss-studio-notice-watch");
const APPEARANCE: (&str, &str) = (
    "studio-notice-appearance",
    "dismiss-studio-notice-appearance",
);
const SYNC: (&str, &str) = ("studio-notice-sync", "dismiss-studio-notice-sync");

#[gpui::test]
fn settings_search_keeps_drafts_and_resets_the_kit_list_when_the_query_changes(
    cx: &mut TestAppContext,
) {
    for scale in [1.25, 1.5] {
        assert_eq!(check_search_scroll(cx, scale), Some(()));
    }
}

fn check_search_scroll(cx: &mut TestAppContext, scale: f32) -> Option<()> {
    let (studio, cx, temp) =
        scaled_compact_settings(cx, Language::En, scale).expect("scaled fixture");
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Schedule);
    click(cx, "timer-0").expect("click watch interval");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("73");
    redraw(cx);
    let top = cx.debug_bounds("timer-0").expect("first timer");
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1500.);
    assert!(
        cx.debug_bounds("timer-0")
            .expect("timer after scrolling")
            .top()
            < top.top()
    );
    focus_search(cx);
    cx.simulate_input("dong bo");
    redraw(cx);
    assert_eq!(cx.debug_bounds("timer-0"), Some(top));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("no-such-setting");
    redraw(cx);
    assert!(cx.debug_bounds("settings-no-results").is_some());
    cx.simulate_keystrokes("ctrl-s");
    redraw(cx);
    assert!(!temp.path().join("config.toml").exists());
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert_eq!(cx.debug_bounds("timer-0"), Some(top));
    assert!(pane.read_with(cx, |pane, app| pane.schedule_dirty
        && pane.timers[0].read(app).value() == "73"));
    Some(())
}

fn scaled_compact_settings(
    cx: &mut TestAppContext,
    language: Language,
    scale: f32,
) -> Option<(
    Entity<StudioRoot>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let (studio, cx, temp) = compact_settings(cx, language)?;
    cx.simulate_scale_factor_change(scale);
    redraw(cx);
    let (viewport, actual_scale) =
        cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
    assert_eq!(viewport, size(px(960.), px(560.)));
    assert_eq!(actual_scale, scale);
    assert_eq!(cx.update(|_, app| Style::current(app).size), 18);
    Some((studio, cx, temp))
}

#[gpui::test]
fn settings_notices_park_and_redact_a_late_credential_completion(cx: &mut TestAppContext) {
    assert!(
        check_routes(cx).is_some(),
        "use the actual Settings route and notice controls"
    );
}

#[gpui::test]
fn settings_notice_overflow_keeps_the_form_available(cx: &mut TestAppContext) {
    assert!(
        check_overflow(cx).is_some(),
        "scroll and dismiss five notices without blocking Reset"
    );
}

#[gpui::test]
fn rejected_schedule_save_clears_only_that_success(cx: &mut TestAppContext) {
    assert!(
        check_rejected_schedule(cx).is_some(),
        "use the real Settings save shortcut"
    );
}

#[gpui::test]
fn storage_diagnostics_waits_for_status_and_uses_the_activity_report(cx: &mut TestAppContext) {
    assert_eq!(check_storage_diagnostics(cx), Some(()));
}

const DIAGNOSTICS_SENTINEL: &str = "clipboard before diagnostics";
const DIAGNOSTICS_DB: &str = "fixture-private-db/state.sqlite3";
const DIAGNOSTICS_CONFIG: &str = "fixture-private-config/config.toml";

fn check_storage_diagnostics(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    check_storage_menu(cx)?;
    check_pending_storage_diagnostics(&pane, cx)?;
    let mut app = diagnostics_snapshot();
    app.db_path = DIAGNOSTICS_DB.into();
    app.config_path = DIAGNOSTICS_CONFIG.into();
    pane.update(cx, |pane, cx| {
        pane.app = Some(app.clone());
        // Preserve a usable loaded snapshot during an ongoing refresh.
        cx.notify();
    });
    redraw(cx);
    let storage = tree(cx)?;
    assert!(storage.contains(DIAGNOSTICS_DB) && storage.contains(DIAGNOSTICS_CONFIG));
    assert!(storage.contains("Quit Studio before editing it."));
    assert!(storage.contains("Excludes names, paths, IDs and raw errors."));
    assert!(cx.debug_bounds("settings-db-path-pending").is_none());
    assert!(cx.debug_bounds("settings-config-path-pending").is_none());
    assert!(cx.debug_bounds("settings-save-schedule").is_none());
    assert!(cx.debug_bounds("settings-save-general").is_none());
    click(cx, "settings-copy-diagnostics")?;
    let report = cx.update(|_, app| app.read_from_clipboard()?.text())?;
    assert!(
        report
            .contains("Sync · uploading · preview=false · stopping=false · rejected=2 · failed=1")
    );
    assert!(!report.contains("fixture-private") && !report.contains("987654321"));
    assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
    assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));
    check_activity_copy_parity(&studio, cx, app, report)
}

fn check_storage_menu(cx: &mut VisualTestContext) -> Option<()> {
    let rendered: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
    for section in Section::ALL {
        assert!(
            rendered["nodes"].as_object()?.values().any(|node| {
                node["aria"]["role"] == "TreeItem" && node["aria"]["label"] == section.label_key()
            }),
            "missing {section:?} in native Settings navigation"
        );
    }
    Some(())
}

fn check_pending_storage_diagnostics(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    pane.update(cx, |pane, cx| {
        pane.app = None;
        pane.refreshing = true;
        cx.notify();
    });
    redraw(cx);
    select_page(cx, Section::Storage);
    assert!(cx.debug_bounds("settings-db-path-pending").is_some());
    assert!(cx.debug_bounds("settings-config-path-pending").is_some());
    let pending = tree(cx)?;
    assert!(pending.contains("Checking Studio status…"));
    assert!(!pending.contains(DIAGNOSTICS_DB) && !pending.contains(DIAGNOSTICS_CONFIG));
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string(DIAGNOSTICS_SENTINEL.into()));
    });
    click(cx, "settings-copy-diagnostics")?;
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard()?.text())
            .as_deref(),
        Some(DIAGNOSTICS_SENTINEL)
    );
    assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());

    Some(())
}

fn check_activity_copy_parity(
    studio: &Entity<StudioRoot>,
    cx: &mut VisualTestContext,
    app: AppStateDto,
    report: String,
) -> Option<()> {
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    dashboard.update(cx, |pane, cx| {
        pane.app = Some(app);
        cx.notify();
    });
    redraw(cx);
    let active_viewport = cx.debug_bounds("scrollbar-overlay")?;
    scroll_at(cx, active_viewport.center(), -1_500.);
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string(DIAGNOSTICS_SENTINEL.into()));
    });
    click(cx, "copy-diagnostics")?;
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard()?.text()),
        Some(report)
    );
    assert!(studio.read_with(cx, |studio, _| studio.copied_activity));
    assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());
    assert!(cx.debug_bounds("activity-copy-notice").is_some());
    assert!(tree(cx)?.contains("Diagnostics copied."));
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
    Some(())
}

fn diagnostics_snapshot() -> AppStateDto {
    use w2g_desktop::types::{ActiveJobDto, JobKind, JobPhase, JobProgressDto};
    let mut app = fixture();
    app.auth.gp_auth_detail = "fixture-private-token".into();
    app.auth.weibo_detail = "fixture-private-cookie".into();
    app.active_jobs.push(ActiveJobDto {
        id: 987_654_321,
        kind: JobKind::Sync,
        started_at: "fixture-private-time".into(),
        stop_requested: false,
        dry_run: false,
        scope: Some("fixture-private-scope".into()),
        progress: JobProgressDto {
            phase: JobPhase::Uploading,
            message: "fixture-private-error".into(),
            album: Some("Album Mẫu fixture-private".into()),
            uid: Some("fixture-private-uid".into()),
            photos_rejected: 2,
            photos_failed: 1,
            ..JobProgressDto::default()
        },
    });
    app.active_job = app.active_jobs.first().cloned();
    app
}

#[gpui::test]
fn readonly_settings_routes_preserve_hidden_drafts_and_save_scope(cx: &mut TestAppContext) {
    assert_eq!(check_readonly_routes(cx), Some(()));
}

fn check_readonly_routes(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let config = temp.path().join("config.toml");
    let original = "[desktop]\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
    std::fs::write(&config, original).ok()?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_interval_minutes = 60;
        app.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.flags.close_to_tray = true;
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        let mut style = Style::current(cx);
        style.color_scheme = if style.color_scheme == Preference::Light {
            Preference::Dark
        } else {
            Preference::Light
        };
        pane.preview(style, cx);
        assert!(pane.general_dirty_for_test() && pane.schedule_dirty && pane.previewing());
    });
    redraw(cx);
    let preview = cx.update(|_, app| Style::current(app));
    focus_search(cx);
    cx.simulate_input("chan doan");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(cx.debug_bounds("settings-advanced-content").is_none());
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for (query, label, visible, hidden) in [
        (
            "tep cau hinh",
            "Cài đặt · Lưu trữ và chẩn đoán",
            "settings-storage-content",
            "settings-connections-content",
        ),
        (
            "local database",
            "Cài đặt · Lưu trữ và chẩn đoán",
            "settings-storage-content",
            "settings-connections-content",
        ),
        (
            "ket noi",
            "Cài đặt · Tài khoản",
            "settings-connections-content",
            "settings-storage-content",
        ),
    ] {
        cx.simulate_keystrokes(launcher);
        redraw(cx);
        cx.simulate_input(query);
        assert!(tree(cx)?.contains(label), "Launcher must find {query}");
        cx.simulate_keystrokes("enter");
        redraw(cx);
        assert!(cx.debug_bounds(visible).is_some() && cx.debug_bounds(hidden).is_none());
        cx.simulate_keystrokes(save);
        redraw(cx);
        assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
        assert!(pane.read_with(cx, |pane, app| {
            pane.general_dirty_for_test()
                && pane.schedule_dirty
                && pane.previewing()
                && pane.settings.read(app).query(app).is_empty()
                && pane.timers[TimerField::WatchMinutes as usize]
                    .read(app)
                    .value()
                    == "73"
        }));
        assert_eq!(cx.update(|_, app| Style::current(app)), preview);
    }
    Some(())
}

#[gpui::test]
fn clearing_settings_search_keeps_the_matching_page_and_search_focus(cx: &mut TestAppContext) {
    assert_eq!(check_clear_result_focus(cx), Some(()));
}

fn check_clear_result_focus(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    select_page(cx, Section::General);
    focus_search(cx);
    cx.simulate_input("watch");
    redraw(cx);
    click(cx, "settings-watch-switch")?;
    click(cx, "settings-watch-switch")?;
    assert!(!cx.update(|window, _| focus.is_focused(window)));
    focus_search(cx);
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("settings-watch-switch").is_some());
    assert!(
        cx.update(|window, _| focus.is_focused(window)),
        "clearing search must focus the persistent search input"
    );
    Some(())
}

#[gpui::test]
fn section_navigation_replaces_unmounted_switch_focus_for_the_save_shortcut(
    cx: &mut TestAppContext,
) {
    assert_eq!(check_section_switch_focus(cx), Some(()));
}

fn check_section_switch_focus(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n",
    )
    .ok()?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Schedule);
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    click(cx, "settings-watch-switch")?;
    assert!(pane.read_with(cx, |pane, _| pane.flags.watch));
    click(cx, "settings-watch-switch")?;
    assert!(!pane.read_with(cx, |pane, _| pane.flags.watch));
    let switch = cx.update(|window, app| window.focused(app))?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    cx.simulate_click(form.origin + point(px(80.), px(80.)), Modifiers::default());
    redraw(cx);
    assert!(
        pane.read_with(cx, |pane, app| pane.settings.read(app).selected_index()
            == section_index(Section::General))
    );
    assert!(
        cx.update(|window, app| window.focused(app).is_some() && !switch.is_focused(window)),
        "section navigation must replace the unmounted switch focus"
    );
    select_page(cx, Section::Schedule);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    });
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 73);
    assert!(!saved.live_watch_enabled);
    Some(())
}

#[gpui::test]
fn general_partial_save_does_not_accept_an_unreadable_config_fallback(cx: &mut TestAppContext) {
    let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
        panic!("mount actual Settings");
    };
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    pane.update_in(cx, |pane, window, cx| {
        let mut initial = fixture();
        initial.schedule.run_at_login = false;
        initial.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&initial.schedule));
        pane.bind_schedule_for_test(&initial.schedule, window, cx);
        pane.app = Some(initial.clone());
        pane.flags.start_at_login = true;
        pane.flags.close_to_tray = true;
        assert!(pane.general_dirty_for_test());
        pane.general_error = Some(
            "Run at login changed, but the general settings were not saved: fixture failure"
                .to_owned(),
        );

        // Registry now reflects the actual successful startup change,
        // but the unreadable config reports the default tray value.
        let mut invalid = initial.clone();
        invalid.schedule.run_at_login = true;
        invalid.schedule.close_to_tray = true;
        invalid.config_error = Some("fixture config unreadable".to_owned());
        pane.reconcile_schedule_for_test(&invalid.schedule, false, window, cx);
        pane.app = Some(invalid);
        pane.refresh_dirty_for_test(cx);
        assert!(
            pane.general_dirty_for_test(),
            "unsaved tray must not look saved after a partial write"
        );
        assert!(!pane.general_flags_editable_for_test());
        assert_eq!(
            pane.general_request_for_test(),
            Some(GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true)
            })
        );

        let mut restored = initial;
        restored.schedule.run_at_login = true;
        pane.reconcile_schedule_for_test(&restored.schedule, true, window, cx);
        pane.app = Some(restored);
        pane.refresh_dirty_for_test(cx);
        assert!(pane.general_dirty_for_test() && pane.general_flags_editable_for_test());
        assert_eq!(
            pane.general_request_for_test(),
            Some(GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true)
            })
        );
        pane.revert_general_for_test(cx);
        assert!(!pane.general_dirty_for_test());
        assert!(pane.flags.start_at_login);
        assert!(!pane.flags.close_to_tray);
        assert!(pane.general_error.is_none());

        // A first snapshot from an unreadable config is not an editable baseline.
        pane.app = None;
        pane.last_valid_tray = None;
        let mut unreadable = fixture();
        unreadable.schedule.close_to_tray = true;
        unreadable.config_error = Some("fixture initial unreadable config".to_owned());
        pane.reconcile_schedule_for_test(&unreadable.schedule, false, window, cx);
        pane.app = Some(unreadable);
        assert!(pane.saved_general_for_test().is_none());
        assert!(!pane.general_flags_editable_for_test());
        assert!(!pane.general_dirty_for_test());
    });
}

#[gpui::test]
fn discarding_settings_reverts_the_unsent_group_during_another_save(cx: &mut TestAppContext) {
    let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
        panic!("mount actual Settings");
    };
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    for saving in [Section::Schedule, Section::General] {
        pane.update_in(cx, |pane, window, cx| {
            let mut app = fixture();
            app.schedule.close_to_tray = false;
            pane.flags
                .bind_general(GeneralSettings::from(&app.schedule));
            pane.bind_schedule_for_test(&app.schedule, window, cx);
            pane.app = Some(app);
            pane.flags.close_to_tray = true;
            pane.timers[TimerField::WatchMinutes as usize]
                .update(cx, |input, cx| input.set_value("73", window, cx));
            pane.refresh_dirty_for_test(cx);
            assert!(pane.general_dirty_for_test() && pane.schedule_dirty);
            pane.begin_settings_save_for_test(saving, cx);
            // The Studio discard confirmation calls this same handler.
            pane.revert(window, cx);
            assert_eq!(pane.saving_settings, Some(saving));
            assert_eq!(pane.general_dirty_for_test(), saving == Section::General);
            assert_eq!(pane.schedule_dirty, saving == Section::Schedule);
            pane.finish_settings_save_for_test(cx);
        });
    }
}

#[gpui::test]
fn discard_smoke_reaches_both_timers_from_the_settings_tree(cx: &mut TestAppContext) {
    assert_eq!(check_discard_navigation(cx), Some(()));
}

fn check_discard_navigation(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        cx.notify();
    });
    // The native Windows and Linux discard journeys follow this tree focus.
    focus_search(cx);
    for (key, title) in [("tab", "Accounts"), ("down", "Sync & schedules")] {
        cx.simulate_keystrokes(key);
        let view: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
        let active = &view["nodes"][view["active_descendant_focus"].as_str()?]["aria"];
        assert_eq!(active["role"], "TreeItem");
        assert_eq!(active["label"], title);
    }
    cx.simulate_keystrokes("enter");
    for field in [TimerField::WatchMinutes, TimerField::SyncTimes] {
        let focus = pane.read_with(cx, |pane, app| {
            pane.timers[field as usize].focus_handle(app)
        });
        tab_to_focus(cx, &focus, "tab")?;
        let view: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
        let active = &view["nodes"][view["gpui_focus"].as_str()?]["aria"];
        assert_eq!(active["label"], field.name());
    }
    Some(())
}

#[gpui::test]
fn general_settings_is_separate_from_the_schedule_draft(cx: &mut TestAppContext) {
    assert_eq!(check_general_settings(cx), Some(()));
}

fn check_general_settings(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    let original = "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
    std::fs::write(&config, original).ok()?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Schedule);
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        app.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert!(tree(cx)?.contains("• Sync & schedules · Unsaved changes"));
    assert!(cx.debug_bounds("settings-close-to-tray").is_none());
    select_page(cx, Section::General);
    assert!(cx.debug_bounds("timer-0").is_none());
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read_to_string(&config).ok()?, original);
    select_page(cx, Section::Schedule);
    assert!(pane.read_with(cx, |pane, app| {
        pane.schedule_dirty
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                == "73"
    }));
    // Dirty General and Schedule must each survive saving the other.
    // Only Windows exposes the real startup/window form; never alter
    // a real startup registration during the test.
    select_page(cx, Section::General);
    if cfg!(windows) {
        check_windows_general_draft(cx, &pane, &config, save)?;
    } else {
        assert!(cx.debug_bounds("settings-save-general").is_none());
        assert!(tree(cx)?.contains("Linux Studio has no tray"));
        // An external General preference may change while this
        // platform's hidden setting remains unavailable.
        let updated = original.replace("close_to_tray = false", "close_to_tray = true");
        std::fs::write(&config, updated).ok()?;
        select_page(cx, Section::Schedule);
        cx.simulate_keystrokes(save);
        redraw(cx);
        let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
        assert!(saved.close_to_tray);
        assert_eq!(saved.live_watch_interval_minutes, 73);
    }

    // Search in unaccented Vietnamese opens the General group.
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    cx.simulate_input("khoi dong");
    assert!(tree(cx)?.contains("Settings · General"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("timer-0").is_none());
    Some(())
}

fn check_windows_general_draft(
    cx: &mut VisualTestContext,
    pane: &Entity<SettingsPane>,
    config: &std::path::Path,
    save: &str,
) -> Option<()> {
    click(cx, "settings-close-to-tray")?;
    assert!(pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));
    select_page(cx, Section::Schedule);
    assert!(
        pane.read_with(cx, |pane, app| {
            pane.settings.read(app).selected_index() == section_index(Section::Schedule)
                && pane.schedule_dirty
                && pane
                    .schedule_request_for_test(app)
                    .is_ok_and(|req| req.live_watch_interval_minutes == 73)
        }),
        "the visible Schedule draft must still be ready"
    );
    assert!(cx.update(|window, app| window.focused(app).is_some()));
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert!(
        pane.read_with(cx, |pane, _| pane.schedule_error.is_none()
            && !pane.schedule_dirty),
        "the actual Schedule save must complete"
    );
    let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 73);
    assert!(!saved.close_to_tray);
    assert!(pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));

    // A malformed hidden Schedule draft must not block a General save.
    pane.update_in(cx, |pane, window, cx| {
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("bad draft", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    select_page(cx, Section::General);
    cx.simulate_keystrokes(save);
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
    assert!(saved.close_to_tray);
    assert_eq!(saved.live_watch_interval_minutes, 73);
    assert!(pane.read_with(cx, |pane, app| {
        !pane.general_dirty_for_test()
            && pane.schedule_dirty
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                == "bad draft"
    }));
    click(cx, "settings-close-to-tray")?;
    click(cx, "settings-revert-general")?;
    assert!(!pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert!(
        w2g_core::config::load_config_doc(config)
            .ok()?
            .desktop
            .close_to_tray
    );
    Some(())
}

#[gpui::test]
fn settings_save_shortcut_leaves_a_hidden_schedule_draft_untouched(cx: &mut TestAppContext) {
    assert_eq!(check_save_visible_settings(cx), Some(()));
}

fn check_save_visible_settings(cx: &mut TestAppContext) -> Option<()> {
    const ORIGINAL: &str =
        "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n";
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let path = temp.path().join("config.toml");
    std::fs::write(&path, ORIGINAL).ok()?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));

    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-color-scheme").is_some());
    assert!(cx.debug_bounds("timer-0").is_none());
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read(&path).ok()?.as_slice(), ORIGINAL.as_bytes());
    assert!(pane.read_with(cx, |pane, app| {
        pane.schedule_dirty
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                == "73"
    }));

    // A unique visible result, not the underlying Appearance tab,
    // determines the handler while Settings search is active.
    focus_search(cx);
    cx.simulate_input("watch");
    redraw(cx);
    assert!(cx.debug_bounds("timer-0").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_none());
    cx.simulate_keystrokes(save);
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&path).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 73);
    assert!(!saved.live_watch_enabled);
    assert!(!pane.read_with(cx, |pane, _| pane.schedule_dirty));
    Some(())
}

#[gpui::test]
fn schedule_feedback_preserves_draft_scope_and_action_layout(cx: &mut TestAppContext) {
    assert!(
        check_schedule_feedback_layout(cx).is_some(),
        "mount the compact Schedule and exercise its real draft and Save controls"
    );
}

#[gpui::test]
fn watch_timer_edit_follows_an_external_cleanup_update(cx: &mut TestAppContext) {
    assert!(check_unedited_cleanup_refresh(cx).is_some());
}

fn check_unedited_cleanup_refresh(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            archive_allowed: true,
            ..CleanupScopeDto::default()
        });
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app.clone());
        pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
            input.set_value("61", window, cx);
        });
        pane.refresh_dirty_for_test(cx);
        assert!(pane.schedule_dirty);
        let scope = app.schedule.cleanup_scope.as_mut();
        if let Some(scope) = scope {
            scope.configured_mode = ScheduledCleanup::SearchAndTrash;
            scope.archive_allowed = false;
        }
        app.schedule.auto_sync_enabled = true;
        app.schedule.auto_sync_times = vec!["06:25".to_owned()];
        app.schedule.auto_sync_interval_hours = 8;
        app.schedule.run_at_login = true;
        app.schedule.close_to_tray = true;
        app.schedule.auto_trash_interval_hours = 24;
        app.schedule.auto_trash_times = vec!["05:00".to_owned()];
        pane.reconcile_schedule_for_test(&app.schedule, true, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        assert_eq!(pane.cleanup_mode_choice, ScheduledCleanup::SearchAndTrash);
        assert!(pane.schedule_dirty);
        let request = pane.schedule_request_for_test(cx).ok()?;
        assert_eq!(request.cleanup_change, None);
        assert_eq!(request.run_at_login, None);
        assert_eq!(request.close_to_tray, None);
        assert_eq!(
            pane.flags.general(),
            GeneralSettings {
                run_at_login: true,
                close_to_tray: true
            }
        );
        assert!(!pane.general_dirty_for_test());
        assert!(request.auto_sync_enabled);
        assert_eq!(request.auto_sync_times, ["06:25"]);
        assert_eq!(request.auto_sync_interval_hours, 8);
        assert_eq!(request.live_watch_interval_minutes, 61);
        assert_eq!(request.auto_trash_interval_hours, 24);
        assert_eq!(request.auto_trash_times, ["05:00"]);
        Some(())
    })
}

#[gpui::test]
fn blocked_archive_needs_an_explicit_picker_confirmation(cx: &mut TestAppContext) {
    assert!(check_same_mode_archive_consent(cx).is_some());
}

fn check_same_mode_archive_consent(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n[search_trash]\nscheduled_cleanup = \"archive_to_trash\"\n",
    ).ok()?;
    w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    assert!(tree(cx)?.contains("Archive to Trash is blocked."));
    assert!(!tree(cx)?.contains("Sweeps tracked uploads"));

    let choose = |cx: &mut VisualTestContext| {
        let form = cx.debug_bounds("settings-form-viewport")?;
        scroll_at(cx, form.center(), -1_500.);
        click(cx, "settings-cleanup-mode")?;
        click(cx, "cleanup-mode-option-archive_to_trash")
    };
    choose(cx)?;
    let pending = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert_eq!(
        pending.cleanup_change.and_then(|change| change.mode),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    assert!(tree(cx)?.contains("Sweeps tracked uploads"));
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-revert-schedule")?;
    assert!(tree(cx)?.contains("Archive to Trash is blocked."));

    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    redraw(cx);
    assert!(tree(cx)?.contains("Chưa cho phép chuyển ảnh lưu trữ vào thùng rác."));
    let reverted = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert!(reverted.cleanup_change.is_none());
    assert!(
        !w2g_core::config::load_config_doc(&config)
            .ok()?
            .search_trash
            .scheduled_archive_allow_all_albums
    );

    choose(cx)?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-save-schedule")?;
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&config)
        .ok()?
        .search_trash;
    assert_eq!(saved.scheduled_cleanup, ScheduledCleanup::ArchiveToTrash);
    assert!(saved.scheduled_archive_allow_all_albums);
    assert!(!saved.scheduled_search_allow_all_albums);
    Some(())
}

#[gpui::test]
fn cleanup_mode_select_updates_draft_warning_request_and_revert(cx: &mut TestAppContext) {
    assert!(
        check_cleanup_mode_select_and_revert(cx).is_some(),
        "select a cleanup mode in Studio, preview the warning, verify the typed save request, and revert"
    );
}

fn check_cleanup_mode_select_and_revert(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let cfg_path = temp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n\n[search_trash]\nscheduled_search_allow_all_albums = true\n[search_trash.keywords]\nposter = \"all\"\n",
    )
    .ok()?;
    w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;

    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    assert!(
        tree(cx)?.contains("1 search source active across all tracked albums."),
        "initial scope summary should report the active source"
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_none()
    );

    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-cleanup-mode")?;
    click(cx, "cleanup-mode-option-both")?;

    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
        ScheduledCleanup::Both
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_some(),
        "selecting Both must show the Archive warning before saving"
    );
    let req = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert_eq!(
        req.cleanup_change.and_then(|change| change.mode),
        Some(ScheduledCleanup::Both)
    );

    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-revert-schedule")?;
    assert!(
        !pane.read_with(cx, |pane, _| pane.schedule_dirty),
        "Revert Draft must clear dirty state"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
        ScheduledCleanup::SearchAndTrash
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_none(),
        "reverting to Search & Trash must hide the Archive warning"
    );

    // Switching Studio language refreshes Cleanup mode option labels live.
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    redraw(cx);
    assert!(
        tree(cx)?.contains("1 nguồn tìm kiếm đang hoạt động trên mọi album đang theo dõi."),
        "Vietnamese scope summary should update after language switch"
    );
    assert!(
        pane.read_with(cx, |pane, app| {
            pane.cleanup_mode_select.read(app).selected_value()
                == Some(&ScheduledCleanup::SearchAndTrash)
                && pane.cleanup_mode_language == Language::Vi
        }),
        "cleanup mode picker must preserve selection and update language"
    );
    Some(())
}

fn check_schedule_feedback_layout(cx: &mut TestAppContext) -> Option<()> {
    const INTERVAL: &str = "timer-4";
    let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
    // Platform activation is distinct from simulated focus and a11y.
    // GPUI suppresses focus listeners while a test window is inactive.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::ArchiveToTrash,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
            archive_allowed: true,
            ..CleanupScopeDto::default()
        });
        app.schedule.auto_trash_enabled = true;
        app.schedule.live_watch_enabled = true;
        app.live_watch.enabled = true;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    let timer = cx.debug_bounds(INTERVAL)?;
    if !form.contains(&timer.center()) {
        scroll_at(
            cx,
            form.center(),
            f32::from(form.center().y - timer.center().y),
        );
    }
    let geometry = schedule_anchors(cx)?;
    assert!(form.contains(&cx.debug_bounds(INTERVAL)?.center()));
    click(cx, INTERVAL)?;
    let focus = pane.read_with(cx, |pane, app| {
        Focusable::focus_handle(
            pane.timers[TimerField::CleanupHours as usize].read(app),
            app,
        )
    });
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("x");
    redraw(cx);
    assert_eq!(schedule_anchors(cx)?, geometry);
    assert!(tree(cx)?.contains("Thay đổi dọn dẹp chưa lưu."));
    assert!(cx.update(|window, _| focus.is_focused(window)));

    check_invalid_cleanup_hours(cx, &geometry, &focus)?;
    check_watch_feedback_layout(&pane, cx, &geometry)?;
    assert!(cx.update(|window, _| focus.is_focused(window)));
    check_schedule_status_keyboard(&pane, cx)?;
    check_fitting_watch_status_wheel(&pane, cx)?;
    assert!(
        pane.read_with(cx, |pane, _| pane.app.as_ref().is_some_and(|app| {
            app.schedule
                .cleanup_scope
                .is_some_and(|scope| scope.configured_mode == ScheduledCleanup::ArchiveToTrash)
        }))
    );
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
    Some(())
}

fn check_invalid_cleanup_hours(
    cx: &mut VisualTestContext,
    geometry: &[gpui::Bounds<Pixels>; 8],
    focus: &gpui::FocusHandle,
) -> Option<()> {
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    let invalid = tree(cx)?;
    assert!(invalid.contains("Khoảng dọn dẹp phải là số nguyên."));
    assert!(!invalid.contains("must be a whole number"));
    let archive_warning = cx.update(|_, app| {
        let _palette = paint_scope(app);
        tr(ARCHIVE_WARNING)
    });
    assert!(invalid.contains(archive_warning));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    Some(())
}

fn check_watch_feedback_layout(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
    geometry: &[gpui::Bounds<Pixels>; 8],
) -> Option<()> {
    const FAIL: &str = "Dữ liệu thử: không thể kiểm tra bảng tin.";
    // Exercise the real viewport with synthetic task states; do not
    // schedule a write or dispatch Live Feed Watch to a provider.
    pane.update(cx, |pane, cx| {
        pane.checking = true;
        pane.saving_settings = Some(Section::Schedule);
        pane.schedule_error = None;
        cx.notify();
    });
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    let pending = tree(cx)?;
    assert!(pending.contains("Đang lưu…"));

    pane.update(cx, |pane, cx| {
        pane.checking = false;
        pane.saving_settings = None;
        pane.watch_error = Some(FAIL.repeat(20));
        cx.notify();
    });
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    scroll_at(cx, geometry[0].center(), 1_500.);
    let watch = cx.debug_bounds("settings-watch-status")?;
    assert!(geometry[0].contains(&watch.center()));
    assert!(tree(cx)?.contains(FAIL));
    let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
    scroll_at(cx, watch.center(), -2_000.);
    let end = scroll.offset().y;
    assert!(end < px(0.) && end == -scroll.max_offset().y);
    assert_eq!(cx.debug_bounds("settings-watch-status"), Some(watch));
    // At the lower edge, the next wheel step belongs to the form.
    scroll_at(cx, watch.center(), -32.);
    assert_eq!(scroll.offset().y, end);
    assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
    Some(())
}

fn check_schedule_status_keyboard(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    let (schedule_focus, schedule_scroll, watch_focus, watch_scroll) =
        pane.read_with(cx, |pane, _| {
            (
                pane.schedule_status_focus.clone(),
                pane.schedule_status_scroll.clone(),
                pane.watch_status_focus.clone(),
                pane.watch_status_scroll.clone(),
            )
        });
    pane.update(cx, |pane, cx| {
        pane.schedule_error = Some(ScheduleProblem::Backend(
            "Dữ liệu thử: lịch phải dùng số nguyên. ".repeat(20),
        ));
        pane.schedule_status_scroll.set_offset(Point::default());
        pane.watch_status_scroll.set_offset(Point::default());
        cx.notify();
    });
    redraw(cx);
    // Leave the actual focused cleanup interval; do not directly focus
    // either status region. Shift-Tab exercises the reverse route.
    tab_to_focus(cx, &schedule_focus, "tab")?;
    assert_status_reveal(cx, "settings-schedule-status", &schedule_focus, "tab")?;
    assert_status_paging(cx, "settings-schedule-status", &schedule_scroll)?;
    tab_to_focus(cx, &watch_focus, "shift-tab")?;
    assert_status_reveal(cx, "settings-watch-status", &watch_focus, "shift-tab")?;
    assert_status_paging(cx, "settings-watch-status", &watch_scroll)?;
    Some(())
}

fn tab_to_focus(cx: &mut VisualTestContext, target: &gpui::FocusHandle, key: &str) -> Option<()> {
    assert!(!cx.update(|window, _| target.is_focused(window)));
    // Bound traversal even if the compact form adds another control.
    for _ in 0..16 {
        cx.simulate_keystrokes(key);
        redraw(cx);
        if cx.update(|window, _| target.is_focused(window)) {
            return Some(());
        }
    }
    None
}

fn assert_status_reveal(
    cx: &mut VisualTestContext,
    id: &'static str,
    focus: &gpui::FocusHandle,
    navigation: &str,
) -> Option<()> {
    let forward = navigation == "tab";
    cx.simulate_keystrokes(if forward { "shift-tab" } else { "tab" });
    redraw(cx);
    assert!(!cx.update(|window, _| focus.is_focused(window)));

    // Deliberately put the next tab stop entirely outside the scroll
    // viewport without changing the current focus.
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), if forward { 1_500. } else { -1_500. });
    let hidden = cx.debug_bounds(id)?;
    assert!(
        if forward {
            hidden.top() >= form.bottom()
        } else {
            hidden.bottom() <= form.top()
        },
        "{id} was not offscreen before {navigation}: {hidden:?} in {form:?}"
    );

    cx.simulate_keystrokes(navigation);
    redraw(cx);
    assert!(cx.update(|window, _| focus.is_focused(window)));
    let shown = cx.debug_bounds(id)?;
    assert_eq!(cx.debug_bounds("settings-form-viewport"), Some(form));
    assert!(
        shown.top() >= form.top() && shown.bottom() <= form.bottom(),
        "{navigation} must reveal {id}: {shown:?} in {form:?}"
    );
    Some(())
}

fn assert_status_paging(
    cx: &mut VisualTestContext,
    id: &'static str,
    scroll: &gpui::ScrollHandle,
) -> Option<()> {
    let viewport = cx.debug_bounds(id)?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    assert!(form.contains(&viewport.center()));
    let anchors = schedule_anchors(cx)?;
    assert_eq!(scroll.offset().y, px(0.));
    cx.simulate_keystrokes("pagedown");
    redraw(cx);
    assert!(
        scroll.offset().y < px(0.),
        "Page Down must scroll the focused {id}"
    );
    assert_eq!(cx.debug_bounds(id), Some(viewport));
    assert_eq!(schedule_anchors(cx)?, anchors);
    cx.simulate_keystrokes("pageup");
    redraw(cx);
    assert_eq!(scroll.offset().y, px(0.));
    assert_eq!(schedule_anchors(cx)?, anchors);
    Some(())
}

fn check_fitting_watch_status_wheel(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    pane.update(cx, |pane, cx| {
        if let Some(app) = pane.app.as_mut() {
            app.live_watch.enabled = false;
            app.live_watch.last_error = None;
        }
        pane.flags.watch = false;
        pane.watch_error = None;
        cx.notify();
    });
    redraw(cx);
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), 1_500.);
    let watch = cx.debug_bounds("settings-watch-status")?;
    assert!(form.contains(&watch.center()));
    let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
    assert_eq!(scroll.max_offset().y, px(0.));
    scroll_at(cx, watch.center(), -32.);
    assert_eq!(scroll.offset().y, px(0.));
    assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
    Some(())
}

fn schedule_anchors(cx: &mut VisualTestContext) -> Option<[gpui::Bounds<Pixels>; 8]> {
    Some([
        cx.debug_bounds("settings-form-viewport")?,
        cx.debug_bounds("watch-check")?,
        cx.debug_bounds("settings-watch-status")?,
        cx.debug_bounds("settings-cleanup-mode")?,
        cx.debug_bounds("settings-cleanup-effective-scope")?,
        cx.debug_bounds("settings-cleanup-archive-warning")?,
        cx.debug_bounds("settings-save-schedule")?,
        cx.debug_bounds("settings-revert-schedule")?,
    ])
}

#[gpui::test]
fn settings_search_routes_visible_english_and_vietnamese_labels(cx: &mut TestAppContext) {
    assert_eq!(
        check_localized_settings_search(cx),
        Some(()),
        "search Settings in English and Vietnamese"
    );
}

fn check_localized_settings_search(cx: &mut TestAppContext) -> Option<()> {
    use Section::{Appearance, Connections, Schedule};

    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    focus_search(cx);
    for (query, page) in [
        ("dong bo", Schedule),
        ("Đồng bộ", Schedule),
        ("syn", Schedule),
        ("sch", Schedule),
        ("Check Now", Schedule),
        ("Kiểm tra ngay", Schedule),
        ("Cleanup mode", Schedule),
        ("Chế độ dọn dẹp", Schedule),
        ("Ayu Dark", Appearance),
        ("color sch", Appearance),
        ("Chế độ màu", Appearance),
        ("Solarized", Appearance),
        ("Default font", Appearance),
        ("Phông chữ mặc định", Appearance),
        ("phong chu mac dinh", Appearance),
        ("Reset to defaults", Appearance),
        ("appearance accessibility", Appearance),
        ("sync times", Schedule),
        ("Sync interval in hours", Schedule),
        ("cleanup interval", Schedule),
        ("Giờ dọn dẹp mỗi ngày", Schedule),
        ("gio dong bo moi ngay", Schedule),
        ("Weibo cookie", Connections),
        ("Google Photos token", Connections),
        ("Đăng nhập bằng QR", Connections),
        ("Connect Google Photos", Connections),
        ("Kết nối Google Photos", Connections),
        ("ket noi google photos", Connections),
    ] {
        // Use the real Search input with the test platform's Unicode clipboard.
        cx.update(|_, app| {
            app.write_to_clipboard(gpui::ClipboardItem::new_string(query.into()));
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        redraw(cx);
        assert!(cx.update(|window, _| focus.is_focused(window)), "{query}");
        for (section, selector) in [
            (Schedule, "timer-0"),
            (Appearance, "style-light-theme-picker"),
            (Connections, "settings-connections-content"),
        ] {
            assert_eq!(
                cx.debug_bounds(selector).is_some(),
                page == section,
                "{query}: {section:?}"
            );
        }
    }
    Some(())
}

#[gpui::test]
fn launcher_opens_matching_settings_group_without_discarding_drafts(cx: &mut TestAppContext) {
    assert_eq!(check_launcher_settings_route(cx), Some(()));
}

fn check_launcher_settings_route(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme")?;
    click(cx, "style-option-Sáng")?;
    focus_search(cx);
    cx.simulate_input("theme");
    redraw(cx);
    assert!(cx.debug_bounds("style-light-theme-picker").is_some());
    assert!(cx.debug_bounds("style-dark-theme-picker").is_some());
    let center = cx.debug_bounds("settings-form-viewport")?.center();
    scroll_at(cx, center, -1_500.);
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("reset-style")?.center())
    );

    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    cx.simulate_input("don dep");
    assert!(tree(cx)?.contains("Cài đặt · Đồng bộ và lịch chạy"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("studio-launcher").is_none());
    assert!(cx.debug_bounds("timer-0").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_none());
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("timer-0")?.center())
    );
    assert!(pane.read_with(cx, |pane, app| {
        pane.previewing() && pane.settings.read(app).query(app).is_empty()
    }));

    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    cx.simulate_input("ngon ngu");
    assert!(tree(cx)?.contains("Cài đặt · Giao diện và trợ năng"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("style-language-picker").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_some());
    assert!(pane.read_with(cx, |pane, _| pane.previewing()));
    Some(())
}

#[gpui::test]
fn empty_settings_search_keeps_focus_and_appearance_draft(cx: &mut TestAppContext) {
    assert_eq!(
        check_empty_settings_search(cx),
        Some(()),
        "use Settings search, clear it, and cancel an existing appearance draft"
    );
}

fn check_empty_settings_search(cx: &mut TestAppContext) -> Option<()> {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    let original = cx.update(|_, app| Style::current(app).color_scheme);
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme")?;
    click(cx, "style-option-Sáng")?;
    let apply = cx.debug_bounds("apply-style")?;
    let cancel = cx.debug_bounds("cancel-style")?;
    assert!(cx.debug_bounds("settings-no-results").is_none());

    focus_search(cx);
    cx.simulate_input("qzxqzx");
    let results = tree(cx)?;
    let empty = cx.debug_bounds("settings-no-results")?;
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    assert!(viewport.contains(&empty.center()));
    assert!(results.contains("Tìm kiếm…"));
    assert!(results.contains("Không có cài đặt phù hợp"));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
    assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));

    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("settings-no-results").is_none());
    assert!(!tree(cx)?.contains("Không có cài đặt phù hợp"));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_input("cỡ chữ");
    redraw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, app| pane.settings.read(app).query(app)),
        "cỡ chữ"
    );
    assert!(cx.debug_bounds("style-light-theme-picker").is_some());
    assert!(cx.debug_bounds("style-dark-theme-picker").is_some());
    assert!(cx.debug_bounds("settings-no-results").is_none());
    assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
    assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        Preference::Light
    );

    click(cx, "cancel-style")?;
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        original
    );
    Some(())
}

fn compact_settings(
    cx: &mut TestAppContext,
    language: Language,
) -> Option<(
    Entity<StudioRoot>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let temp = tempfile::tempdir().ok()?;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit))?;
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = language;
            style.size = 18;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
        });
    });
    cx.simulate_keystrokes("6");
    redraw(cx);
    Some((studio, cx, temp))
}

fn check_routes(cx: &mut TestAppContext) -> Option<()> {
    const EARLY: &str = "Schedule completion fixture";
    const SAVED: &str = "Saved Google Photos credential.";
    const CANARY: &str = "fixture-private@example.invalid";
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update(cx, |_, cx| show_notice(NoticeSource::Schedule, EARLY, cx));
    assert_notice(cx, SCHEDULE.0, EARLY, true)?;

    cx.simulate_keystrokes("ctrl-j");
    assert_notice(cx, SCHEDULE.0, EARLY, false)?;
    cx.simulate_keystrokes("ctrl-j");
    assert_notice(cx, SCHEDULE.0, EARLY, true)?;

    cx.simulate_keystrokes("1");
    assert_notice(cx, SCHEDULE.0, EARLY, false)?;
    pane.update_in(cx, |pane, window, cx| {
        // Deliver a synthetic response at the real completion boundary:
        // no credential request, keyring write, or provider call.
        pane.credentials = Some(CredentialsForm {
            inputs: Service::ALL.map(|svc| {
                let draft = if matches!(svc, Service::GooglePhotos) {
                    "fixture"
                } else {
                    ""
                };
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(draft)
                        .placeholder(tr(svc.placeholder()))
                        .masked(true)
                })
            }),
            dirty: true,
            saving: true,
            error: None,
        });
        pane.credentials_saved_for_test(
            CredentialEdit::Save(Service::GooglePhotos),
            Ok(CredentialsUpdateResp {
                summary: format!("Saved Google Photos auth data for {CANARY}."),
                auth: AuthStatusDto::default(),
                updated_gp_auth: true,
                updated_weibo_cookie: false,
            }),
            window,
            cx,
        );
    });
    assert_notice(cx, CREDENTIALS.0, SAVED, false)?;

    cx.simulate_keystrokes("6");
    assert_notice(cx, SCHEDULE.0, EARLY, true)?;
    assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
    assert!(!tree(cx)?.contains(CANARY));
    // Hover the front receipt to expand Kit's stack before clicking the older one.
    expand_stack(cx, CREDENTIALS.0)?;
    dismiss(cx, SCHEDULE)?;
    assert_notice(cx, CREDENTIALS.0, SAVED, true)?;

    cx.simulate_keystrokes("1");
    assert_notice(cx, CREDENTIALS.0, SAVED, false)?;
    cx.simulate_keystrokes("6");
    assert_notice(cx, SCHEDULE.0, EARLY, false)?;
    assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
    // Keep the same completion; no keyring request or backend success message is replayed.
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    assert_notice(
        cx,
        CREDENTIALS.0,
        "Đã lưu thông tin đăng nhập Google Photos.",
        true,
    )?;
    assert!(!tree(cx)?.contains(CANARY));
    Some(())
}

fn check_rejected_schedule(cx: &mut TestAppContext) -> Option<()> {
    const SAVED: &str = "Schedule saved.";
    const WATCH_SENT: &str = "Live Feed Watch check requested.";
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        show_notice(NoticeSource::Schedule, SAVED, cx);
        show_notice(NoticeSource::Watch, WATCH_SENT, cx);
    });

    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    assert_notice(cx, SCHEDULE.0, SAVED, true)?;
    assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
    pane.update_in(cx, |pane, window, cx| {
        // Set a snapshot directly to isolate the Save path from InputEvent::Change.
        pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
            input.set_value("invalid fixture", window, cx);
        });
        pane.refresh_dirty_for_test(cx);
    });
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    cx.simulate_keystrokes(save);
    assert_notice(cx, SCHEDULE.0, SAVED, false)?;
    assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
    assert!(pane.read_with(cx, |pane, _| {
        pane.schedule_error
            .as_ref()
            .is_some_and(|error| error.display().contains("must be a whole number"))
    }));
    assert!(!temp.path().join("config.toml").exists());
    Some(())
}

fn check_overflow(cx: &mut TestAppContext) -> Option<()> {
    let sync_error = "The sync job could not be cancelled because the current request timed out. Wait for the job to stop before trying again. ".repeat(8);
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        assert!(pane.schedule_dirty);
        cx.notify();
    });
    select_page(cx, Section::Appearance);
    pane.update(cx, |pane, cx| {
        let mut style = Style::current(cx);
        style.dark_theme = DarkTheme::AyuDark;
        pane.preview(style, cx);
    });
    redraw(cx);
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));

    let notices = studio.read_with(cx, |studio, _| studio.notices.clone());
    seed_overflow_notices(&notices, &sync_error, cx);
    redraw(cx);
    check_compact_page_navigation(cx);

    let form = cx.debug_bounds("settings-form-viewport")?;
    let scroll = notices.read_with(cx, |notices, _| {
        notices.test_message_scroll(NoticeSource::Sync)
    })?;
    check_priority_text(cx, &notices, &scroll, &sync_error)?;
    scroll_at(cx, form.center(), -1500.);
    click(cx, "reset-style")?;
    assert_eq!(
        cx.update(|_, app| Style::current(app).dark_theme),
        DarkTheme::Default,
        "the Settings button remains operable with five notices"
    );
    assert!(!tree(cx)?.contains("Appearance completion fixture"));
    // Resetting restores the default 16px text size; recapture the
    // steady button bounds so subsequent notice scrolling and
    // dismissal still prove the form does not move.
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));
    project_notice(
        &notices,
        NoticeSource::Appearance,
        NoticeLevel::Success,
        "Appearance reset fixture",
        cx,
    );
    assert_notice(cx, APPEARANCE.0, "Appearance reset fixture", true)?;
    let oldest = notices.read_with(cx, |notices, _| {
        notices.test_dismiss_focus(NoticeSource::Schedule)
    })?;
    focus_search(cx);
    focus_by_tab(cx, &oldest);
    // Recapture after Tab traversal settles the Settings scroll position
    // so notice dismissal still proves notifications never shift the form.
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));
    press_enter(cx)?;
    assert!(cx.debug_bounds(SCHEDULE.0).is_none());
    assert!(cx.update(|window, app| window.focused(app).is_some() && !oldest.is_focused(window)));
    assert_notice(cx, APPEARANCE.0, "Appearance reset fixture", true)?;
    dismiss(cx, SYNC)?;
    for (ids, label) in [
        (APPEARANCE, "Appearance reset fixture"),
        (WATCH, "Watch completion fixture"),
        (CREDENTIALS, "Credentials completion fixture"),
    ] {
        assert_notice(cx, ids.0, label, true)?;
        dismiss(cx, ids)?;
        assert_eq!(cx.debug_bounds("reset-style"), Some(reset));
    }
    for ids in [SCHEDULE, SYNC, APPEARANCE, WATCH, CREDENTIALS] {
        assert!(cx.debug_bounds(ids.0).is_none());
    }
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("reset-style")?.center())
    );
    Some(())
}

// A preview and notices must leave the whole page tree reachable.
fn check_compact_page_navigation(cx: &mut VisualTestContext) {
    focus_search(cx);
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    select_page(cx, Section::Appearance);
}

fn seed_overflow_notices(notices: &Entity<Notices>, sync_error: &str, cx: &mut VisualTestContext) {
    // The oldest (global) error keeps its separate anchor while the newer
    // Settings successes share a Kit stack and retain independent actions.
    project_notice(
        notices,
        NoticeSource::Sync,
        NoticeLevel::Error,
        sync_error,
        cx,
    );
    for (source, label) in [
        (NoticeSource::Schedule, "Schedule completion fixture"),
        (NoticeSource::Credentials, "Credentials completion fixture"),
        (NoticeSource::Watch, "Watch completion fixture"),
        (NoticeSource::Appearance, "Appearance completion fixture"),
    ] {
        project_notice(notices, source, NoticeLevel::Success, label, cx);
    }
}

fn project_notice(
    notices: &Entity<Notices>,
    source: NoticeSource,
    level: NoticeLevel,
    text: &str,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, app| {
        notices.update(app, |notices, cx| {
            notices.update(&NoticeEvent::Show(source, level, text.into()), window, cx);
        });
    });
    redraw(cx);
}

fn check_priority_text(
    cx: &mut VisualTestContext,
    notices: &Entity<Notices>,
    scroll: &gpui::ScrollHandle,
    label: &str,
) -> Option<()> {
    let message = cx.debug_bounds("studio-notice-message-sync")?;
    let dismiss = cx.debug_bounds(SYNC.1)?;
    let viewport = cx.update(|window, _| window.fully_visible_bounds());
    assert!(viewport.contains(&message.origin) && viewport.contains(&message.bottom_right()));
    assert!(
        viewport.contains(&dismiss.center()),
        "priority Dismiss stays reachable"
    );
    assert!(tree(cx)?.contains(label));
    let max = scroll.max_offset().y;
    assert!(max > px(0.), "the fixture must exceed the message viewport");
    scroll_at(cx, message.center(), -f32::from(max + px(1.)));
    assert_eq!(
        scroll.offset().y,
        -max,
        "the final line is reachable by wheel"
    );
    // Tab back from the real Dismiss control to the receipt body; a
    // keyboard-only user can page in both directions without moving the form.
    let button = notices.read_with(cx, |notices, _| {
        notices.test_dismiss_focus(NoticeSource::Sync)
    })?;
    focus_by_tab(cx, &button);
    cx.simulate_keystrokes("shift-tab");
    let pages = (f32::from(max) / f32::from(message.size.height)).ceil() as usize;
    for _ in 0..=pages {
        cx.simulate_keystrokes("pageup");
        redraw(cx);
    }
    assert_eq!(scroll.offset().y, px(0.));
    cx.simulate_keystrokes("pagedown");
    redraw(cx);
    assert!(
        scroll.offset().y < px(0.),
        "the focused message takes Page Down"
    );
    Some(())
}

fn expand_stack(cx: &mut VisualTestContext, front: &'static str) -> Option<()> {
    let bounds = cx.debug_bounds(front)?;
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    redraw(cx);
    Some(())
}

fn focus_by_tab(cx: &mut VisualTestContext, target: &gpui::FocusHandle) {
    for _ in 0..100 {
        if cx.update(|window, _| target.is_focused(window)) {
            return;
        }
        cx.simulate_keystrokes("tab");
        redraw(cx);
    }
    panic!("The mounted Kit dismissal must be reachable by Tab");
}

fn press_enter(cx: &mut VisualTestContext) -> Option<()> {
    let enter = gpui::Keystroke::parse("enter").ok()?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    redraw(cx);
    Some(())
}

fn assert_notice(
    cx: &mut VisualTestContext,
    id: &'static str,
    label: &str,
    visible: bool,
) -> Option<()> {
    assert_eq!(tree(cx)?.contains(label), visible);
    assert_eq!(cx.debug_bounds(id).is_some(), visible);
    Some(())
}

fn dismiss(cx: &mut VisualTestContext, (id, button): (&'static str, &'static str)) -> Option<()> {
    let control = cx.debug_bounds(button)?;
    let host = cx.update(|window, _| window.fully_visible_bounds());
    assert!(
        host.contains(&control.center()),
        "{button} must be reachable: control={control:?}, viewport={host:?}"
    );
    click(cx, button)?;
    assert!(cx.debug_bounds(id).is_none(), "{id} remains after Dismiss");
    // Prove redaction before allowing Kit's actual exit/reflow to settle.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(400));
    redraw(cx);
    cx.update(Window::simulate_next_frame);
    redraw(cx);
    Some(())
}

fn click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    let bounds = cx.debug_bounds(selector)?;
    cx.simulate_click(bounds.center(), Modifiers::default());
    redraw(cx);
    Some(())
}

fn scroll_at(cx: &mut VisualTestContext, position: Point<Pixels>, delta_y: f32) {
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(delta_y))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    redraw(cx);
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn tree(cx: &mut VisualTestContext) -> Option<String> {
    redraw(cx);
    cx.update(|window, _| window.debug_a11y_tree_json())
}
