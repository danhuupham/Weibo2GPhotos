//! GPUI UI tests for Settings pending placeholders and schedule controls.

mod anchor;

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    Focusable, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, VisualTestContext, Window, div,
    point, prelude::*, px,
};
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::types::{
    AppStateDto, AuthStatusDto, ConnectionStatus, LiveWatchStatusDto, ScheduleDto,
};
use w2g_studio_core::preferences::{Language, Style};

use crate::search::SectionExt;
use crate::state::Toggle;
use crate::view::button;
use crate::*;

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

#[gpui::test]
fn pending_local_settings_only_replace_unknown_values(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().expect("create a disposable Settings home");
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        tmp.path().join("config.toml"),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (settings, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    // Keep the advanced Schedule controls in view as well.
    cx.simulate_resize(gpui::size(px(960.), px(840.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    for (section, id, status, loaded) in [
        (
            Section::Connections,
            "settings-weibo-pending",
            "Reading saved credentials…",
            "Fixture Weibo connection error",
        ),
        (
            Section::Schedule,
            "settings-cleanup-scope-pending",
            "Checking saved cleanup scope…",
            "Saved cleanup scope is unavailable.",
        ),
        (
            Section::Storage,
            "settings-db-path-pending",
            "Checking Studio status…",
            "fixture/state.sqlite3",
        ),
        (
            Section::Storage,
            "settings-config-path-pending",
            "Checking Studio status…",
            "fixture/config.toml",
        ),
    ] {
        settings.update(cx, |pane, cx| {
            pane.settings.update(cx, |state, cx| {
                state.set_selected_index(section.index(), cx);
            });
            pane.app = None;
            pane.refreshing = true;
            cx.notify();
        });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(id).is_some(), "missing {id}");
        let before = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("collect the pending Settings tree");
        assert!(before.contains(status));
        assert!(!before.contains(loaded));

        settings.update(cx, |pane, cx| {
            let mut snapshot = fixture();
            snapshot.auth.weibo_status = ConnectionStatus::ReadError;
            snapshot.auth.weibo_detail = "Fixture Weibo connection error".to_owned();
            pane.app = Some(snapshot);
            // A refresh does not hide a previously loaded value or error.
            cx.notify();
        });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(id).is_none(), "stale {id}");
        let after = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("collect the refreshed Settings tree");
        assert!(after.contains(loaded), "missing {loaded} after {id}");
        assert!(!after.contains(status));
    }
}

struct ScheduleControl {
    pane: Entity<SettingsPane>,
    saves: Rc<Cell<usize>>,
}

impl Render for ScheduleControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let saves = Rc::clone(&self.saves);
        self.pane.update(cx, |pane, cx| {
            div()
                .id("schedule-fixture")
                .tab_group()
                .p_4()
                .flex()
                .flex_col()
                .items_start()
                .child(
                    div()
                        .debug_selector(|| "watch-switch-fixture".to_owned())
                        .child(pane.toggle_control(
                            "watch-toggle",
                            "Live Feed Watch",
                            Toggle::Watch,
                            window,
                            cx,
                        )),
                )
                .child(button(
                    "schedule-save",
                    "Save changes",
                    pane.schedule_dirty && pane.saving_settings.is_none(),
                    move |_, _, _| saves.set(saves.get() + 1),
                ))
        })
    }
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn click_watch(cx: &mut VisualTestContext) -> Option<()> {
    redraw(cx);
    let bounds = cx.debug_bounds("watch-switch-fixture")?;
    cx.simulate_click(
        point(bounds.left() + px(10.), bounds.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    Some(())
}

fn press(cx: &mut VisualTestContext, key: &str) -> Option<()> {
    redraw(cx);
    let keystroke = cx
        .update(|_, cx| Keystroke::parse_with_os(key, cx.platform_info().os))
        .ok()?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
    Some(())
}

#[gpui::test]
fn schedule_input_names_stay_distinct_when_values_change(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().expect("create a disposable Settings home");
    let config = tmp.path().join("config.toml");
    let database = tmp.path().join("state.sqlite3");
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        config.clone(),
        database.clone(),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    pane.update(cx, |pane, cx| {
        pane.settings.update(cx, |state, cx| {
            state.set_selected_index(Section::Schedule.index(), cx);
        });
        cx.notify();
    });

    let mut app = fixture();
    app.schedule.auto_sync_times = vec!["09:15".into(), "20:45".into()];
    app.schedule.auto_sync_interval_hours = 6;
    // Distinct rules can have the same clock time, and legacy TOML can repeat it.
    app.schedule.auto_trash_times = vec!["09:15".into(), "09:15".into()];
    let anchor: jiff::Timestamp = "2027-01-01T20:45:00Z".parse().unwrap();
    let local = anchor.to_zoned_datetime(w2g_core::datetime::local_time_zone());
    let with_offset = local.strftime("%Y-%m-%d %H:%M %:z").to_string();
    let now = w2g_core::datetime::local_now();
    let relative = |raw| crate::view::schedule::time_label::relative_stamp(raw, &now, Language::En);
    let next_check = "2027-01-01 09:07:38";
    let upcoming = ["2027-01-01 09:15", "2027-01-01 15:15", with_offset.as_str()];
    app.live_watch.enabled = true;
    app.live_watch.next_check_at = Some(next_check.into());
    app.live_watch.last_check_at = Some("schedule status not yet available".into());
    app.schedule.upcoming_sync_at = upcoming.map(str::to_owned).to_vec();
    app.schedule.upcoming_trash_at = vec!["2027-01-01 09:15".into()];
    pane.update_in(cx, |pane, window, cx| {
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    let rendered = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    assert!(rendered.contains("Existing schedule"));
    assert!(rendered.contains("Saved upcoming runs"));
    assert!(rendered.contains(&upcoming.map(relative).join(" · ")));
    assert!(!rendered.contains("2027-01-01 09:15"));
    assert!(!rendered.contains(&with_offset));
    assert!(rendered.contains(&format!(
        "Local time: Last schedule status not yet available · Next {}",
        relative(next_check)
    )));
    assert!(!rendered.contains("2027-01-01 09:07"));
    assert!(rendered.contains("sync-toggle-upcoming"));
    assert!(rendered.contains("cleanup-toggle-upcoming"));
    assert!(!pane.read_with(cx, |pane, _| pane.schedule_dirty));
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        redraw(cx);
        let mut bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        let clip = cx
            .debug_bounds("scrollbar-overlay")
            .expect("Settings scroll region");
        if !id.starts_with("schedule-clock-") && bounds.intersect(&clip) != bounds {
            cx.simulate_event(gpui::ScrollEvent {
                position: clip.center(),
                delta: gpui::ScrollDelta::Pixels(point(
                    px(0.),
                    clip.center().y - bounds.center().y,
                )),
                modifiers: Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            cx.run_until_parked();
            redraw(cx);
            bounds = cx.debug_bounds(id).expect("revealed schedule control");
            assert_eq!(bounds.intersect(&clip), bounds, "{id}");
        }
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    };
    // Focus a saved daily list, select only the hour of the first time and
    // receive the normal runtime snapshot before typing. Exercise both clean
    // rebinding and the untouched cleanup lane while another draft is dirty.
    for other_dirty in [false, true] {
        pane.update_in(cx, |pane, window, app| {
            pane.revert_schedule(window, app);
            if other_dirty {
                pane.set_schedule_flag(Toggle::Watch, true, app);
            }
            let input = &pane.timers[TimerField::CleanupTimes as usize];
            input.focus_handle(app).focus(window, app);
        });
        cx.simulate_keystrokes("home shift-right shift-right");
        pane.update_in(cx, |pane, window, app| {
            let snapshot = pane.app.as_ref().unwrap().schedule.clone();
            assert_eq!(pane.schedule_dirty, other_dirty);
            pane.reconcile_schedule_for_test(&snapshot, true, window, app);
        });
        cx.simulate_input("12");
        pane.read_with(cx, |pane, app| {
            assert_eq!(
                pane.timers[TimerField::CleanupTimes as usize]
                    .read(app)
                    .value(),
                "12:15, 09:15"
            );
        });
    }
    pane.update_in(cx, |pane, window, app| pane.revert_schedule(window, app));
    let frequency = |cx: &mut VisualTestContext, choice| {
        click(cx, "sync-toggle-frequency");
        click(cx, choice);
    };
    frequency(cx, "schedule-clock-daily");
    pane.read_with(cx, |pane, app| {
        let req = pane.schedule_request_for_test(app).unwrap();
        assert_eq!(req.auto_sync_interval_hours, 0);
        assert_eq!(req.auto_sync_times, ["09:15", "20:45"]);
        assert!(req.auto_sync_interval_start.is_none());
    });
    redraw(cx);
    let rendered = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    assert!(rendered.contains("Daily sync times"));
    assert!(rendered.contains("Daily cleanup times"));
    assert!(rendered.contains("sync-toggle-daily-note"));
    assert!(rendered.contains("cleanup-toggle-daily-note"));
    click(cx, "sync-toggle-add-time");
    pane.read_with(cx, |pane, app| {
        let req = pane.schedule_request_for_test(app).unwrap();
        assert_eq!(req.auto_sync_times, ["00:00", "09:15", "20:45"]);
    });
    // A daily list is editable as one field: removing an entry needs no separate
    // button. Partial/invalid values remain drafts and cannot reach storage.
    click(cx, "sync-toggle-daily-list");
    let replace = |cx: &mut VisualTestContext, value: &str| {
        cx.update(|_, app| app.write_to_clipboard(gpui::ClipboardItem::new_string(value.into())));
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
    };
    replace(cx, "09:15, 24:99");
    assert!(
        pane.read_with(cx, SettingsPane::schedule_request_for_test)
            .is_err()
    );
    assert!(!config.exists());
    replace(cx, "12:34, 01:56, 12:34");
    let request = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .unwrap();
    assert_eq!(request.auto_sync_times, ["12:34", "01:56"]);
    frequency(cx, "schedule-clock-interval");
    pane.read_with(cx, |pane, app| {
        let req = pane.schedule_request_for_test(app).unwrap();
        assert!(req.auto_sync_times.is_empty());
        assert_eq!(req.auto_sync_interval_hours, 1);
        assert!(req.auto_sync_interval_start.is_some());
    });
    // The bounded NumberInput rejects an out-of-range paste atomically.
    click(cx, "timer-2");
    let hours_focus = pane.read_with(cx, |pane, app| {
        pane.timers[TimerField::SyncHours as usize].focus_handle(app)
    });
    assert!(cx.update(|window, _| hours_focus.is_focused(window)));
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("999".into()));
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(
            pane.timers[TimerField::SyncHours as usize]
                .read(app)
                .value(),
            "1"
        );
    });
    // Editing a segment cannot clear the anchor or change clock modes.
    let picker_focus = pane.read_with(cx, |pane, app| pane.anchors[0].clock.focus_handle(app));
    cx.update(|window, app| picker_focus.focus(window, app));
    cx.simulate_keystrokes("1 2 3 4");
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert!(pane.schedule_dirty);
        assert!(
            pane.schedule_request_for_test(app)
                .unwrap()
                .auto_sync_interval_start
                .is_some()
        );
    });
    redraw(cx);
    let rendered = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    assert!(rendered.contains("HH:mm") && !rendered.contains("YYYY-MM-DD"));
    assert!(!rendered.contains("Existing schedule"));
    pane.update_in(cx, |pane, window, cx| pane.revert_schedule(window, cx));
    pane.read_with(cx, |pane, app| {
        let req = pane.schedule_request_for_test(app).unwrap();
        assert_eq!(req.auto_sync_interval_hours, 6);
        assert_eq!(req.auto_sync_times, ["09:15", "20:45"]);
        assert!(req.auto_sync_interval_start.is_none());
        assert!(!pane.schedule_dirty);
    });

    // Reverting a focused interval to a saved Daily schedule must not let
    // NumberInput's later blur clamp the hidden zero-hours sentinel to one.
    pane.update_in(cx, |pane, window, cx| {
        let mut app = pane.app.clone().unwrap();
        app.schedule.auto_sync_interval_hours = 0;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    frequency(cx, "schedule-clock-interval");
    click(cx, "timer-2");
    assert!(cx.update(|window, _| hours_focus.is_focused(window)));
    pane.update_in(cx, |pane, window, cx| pane.revert_schedule(window, cx));
    let watch_focus = pane.read_with(cx, |pane, app| {
        pane.timers[TimerField::WatchMinutes as usize].focus_handle(app)
    });
    cx.update(|window, app| watch_focus.focus(window, app));
    cx.run_until_parked();
    assert!(cx.update(|window, _| watch_focus.is_focused(window)));
    pane.read_with(cx, |pane, app| {
        let req = pane.schedule_request_for_test(app).unwrap();
        assert_eq!(req.auto_sync_interval_hours, 0);
        assert_eq!(req.auto_sync_times, ["09:15", "20:45"]);
        assert!(req.auto_sync_interval_start.is_none());
        assert!(!pane.schedule_dirty);
    });
    assert!(!config.exists() && !database.exists());
}

#[gpui::test]
fn schedule_switch_keeps_keyboard_edits_in_the_draft(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().expect("create a disposable Settings home");
    let config = tmp.path().join("config.toml");
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        config.clone(),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let saves = Rc::new(Cell::new(0));
    let observed_saves = Rc::clone(&saves);
    let (control, cx) = cx.add_window_view(move |window, cx| ScheduleControl {
        pane: cx.new(|cx| SettingsPane::new(runtime, window, cx)),
        saves: observed_saves,
    });
    let pane = control.read_with(cx, |control, _| control.pane.clone());
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule(&app.schedule, window, cx);
        pane.app = Some(app);
        // Keep Save enabled while both keyboard activations change Watch.
        pane.set_schedule_flag(Toggle::Sync, true, cx);
    });

    redraw(cx);
    let watch_focus = cx.update(|window, cx| {
        window.focus_next(cx);
        window
            .focused(cx)
            .expect("tab to the Live Feed Watch switch")
    });
    cx.update(|window, cx| {
        window.focus_next(cx);
        assert!(!watch_focus.is_focused(window), "tab from Watch to Save");
    });
    assert_eq!(press(cx, "space"), Some(()));
    assert_eq!(
        saves.replace(0),
        1,
        "the previously focused Save button is keyboard-active"
    );

    assert_eq!(click_watch(cx), Some(()));
    cx.update(|window, _| assert!(watch_focus.is_focused(window)));
    pane.read_with(cx, |pane, _| assert!(pane.flags.watch));
    for (key, checked) in [("space", false), ("enter", true)] {
        assert_eq!(press(cx, key), Some(()));
        cx.update(|window, _| assert!(watch_focus.is_focused(window)));
        pane.read_with(cx, |pane, _| {
            assert_eq!((pane.flags.watch, pane.schedule_dirty), (checked, true));
            assert_eq!(
                pane.app.as_ref().map(|app| app.schedule.live_watch_enabled),
                Some(false)
            );
        });
        assert_eq!(saves.get(), 0, "{key} must not activate Save");
    }

    pane.update(cx, |pane, cx| {
        pane.set_schedule_flag(Toggle::Watch, true, cx);
        assert!(
            pane.flags.watch,
            "a repeat of the same value does not invert it"
        );
        pane.saving_settings = Some(Section::Schedule);
    });
    assert_eq!(click_watch(cx), Some(()));
    assert_eq!(press(cx, "space"), Some(()));
    pane.update_in(cx, |pane, window, cx| {
        pane.set_schedule_flag(Toggle::Watch, false, cx);
        assert!(
            pane.flags.watch,
            "a callback arriving during Save is ignored"
        );
        pane.saving_settings = None;
        pane.revert_schedule(window, cx);
        assert_eq!((pane.flags.watch, pane.schedule_dirty), (false, false));
        pane.app = None;
    });
    assert_eq!(click_watch(cx), Some(()));
    pane.update(cx, |pane, cx| {
        pane.set_schedule_flag(Toggle::Watch, true, cx);
        assert_eq!((pane.flags.watch, pane.schedule_dirty), (false, false));
    });
    assert_eq!(saves.get(), 0);
    assert!(
        !config.exists(),
        "editing, rejecting, and reverting never saves"
    );
}
