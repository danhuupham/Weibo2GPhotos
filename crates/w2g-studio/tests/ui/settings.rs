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

use w2g_studio::StudioRoot;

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
        sync_start_blocked: None,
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
    cx.simulate_input("37");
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
        && pane.timers[0].read(app).value() == "37"));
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
fn settings_notices_do_not_replay_but_show_a_late_completion_once(cx: &mut TestAppContext) {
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

include!("settings/diagnostics.inc.rs");

include!("settings/draft_navigation.inc.rs");

include!("settings/form_layout.inc.rs");

include!("settings/schedule_feedback.inc.rs");
include!("settings/schedule_layout.inc.rs");

include!("settings/search_and_launcher.inc.rs");

include!("settings/notice_projection.inc.rs");
include!("settings/page_sizes.inc.rs");
