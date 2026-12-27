use super::*;
use crate::credentials::{CredentialEdit, Service, credential_req};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use crate::search::SectionExt;
use crate::search::search_sections;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use crate::state::Toggle;
use crate::state::{SettingsFlags, timer_req};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use crate::view::button;
use crate::view::schedule::{cleanup_search_state, cleanup_view, watch_check_summary};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use gpui::prelude::*;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use gpui::{IntoElement, Render, Window, div, px};
use w2g_core::text::vietnamese_fold;
use w2g_desktop::types::CleanupScopeDto;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use w2g_desktop::types::ConnectionStatus;
use w2g_desktop::types::{AuthStatusDto, CredentialsUpdateReq, LiveWatchStatusDto, ScheduleDto};
use w2g_studio_core::appearance::all_variant_names;
use w2g_studio_core::route::SettingsSection as Section;

#[test]
fn search_finds_group_titles_and_controls_in_either_language() {
    for (section, terms) in [
        (
            Section::Connections,
            &["Accounts", "tai khoan", "Connections", "ket noi"][..],
        ),
        (
            Section::General,
            &[
                "General",
                "Chung",
                "Startup and window",
                "khoi dong",
                "close to tray",
            ],
        ),
        (
            Section::Appearance,
            &[
                "Appearance & accessibility",
                "Giao diện và trợ năng",
                "Language",
                "English",
                "Vietnamese",
                "ngon ngu",
                "Tiếng Việt",
                "tieng Anh",
                "Color scheme",
                "che do mau",
                "Default font",
                "Reduce motion",
                "Giảm chuyển động",
            ],
        ),
        (
            Section::Schedule,
            &[
                "Sync & schedules",
                "Đồng bộ và lịch chạy",
                "theo doi bang tin",
            ],
        ),
        (
            Section::Storage,
            &[
                "Storage & diagnostics",
                "Dữ liệu trên máy",
                "chan doan",
                "Advanced",
                "Nâng cao",
                "Configuration file",
            ],
        ),
    ] {
        for query in terms {
            assert!(
                search_sections(&vietnamese_fold(query)).any(|hit| hit == section),
                "{query}"
            );
        }
    }
    assert!(search_sections("unknown fixture").next().is_none());
}

#[test]
fn storage_advanced_and_accounts_search_are_distinct() {
    for (query, expected) in [
        ("storage & diagnostics", "Storage & diagnostics"),
        ("local database", "Storage & diagnostics"),
        ("SQLite", "Storage & diagnostics"),
        ("chan doan", "Storage & diagnostics"),
        ("Dữ liệu trên máy", "Storage & diagnostics"),
        ("Lưu trữ và chẩn đoán", "Storage & diagnostics"),
        ("Copy diagnostics", "Storage & diagnostics"),
        ("configuration file", "Storage & diagnostics"),
        ("config.toml", "Storage & diagnostics"),
        ("tệp cấu hình", "Storage & diagnostics"),
        ("nang cao", "Storage & diagnostics"),
        ("Nâng cao", "Storage & diagnostics"),
        ("giao dien va tro nang", "Appearance & accessibility"),
        ("Language", "Appearance & accessibility"),
        ("ngon ngu", "Appearance & accessibility"),
        ("Accounts", "Accounts"),
        ("Tài khoản", "Accounts"),
        ("Connections", "Accounts"),
        ("ket noi", "Accounts"),
    ] {
        assert!(
            search_sections(&vietnamese_fold(query))
                .map(Section::label_key)
                .eq([expected]),
            "{query} must open only {expected}"
        );
    }
}

#[test]
fn search_matches_rendered_labels_in_both_languages_without_substring_noise() {
    for (section, label) in [
        (Section::Schedule, WATCH_CHECK_LABEL),
        (Section::Appearance, DEFAULT_FONT_LABEL),
        (Section::Appearance, RESET_STYLE_LABEL),
    ]
    .into_iter()
    .chain(all_variant_names().map(|name| (Section::Appearance, name)))
    {
        for language in [Language::En, Language::Vi] {
            let label = language.translate(label);
            let query = vietnamese_fold(label);
            assert!(search_sections(&query).eq([section]), "{label}");
        }
    }
    assert!(search_sections("…").next().is_none());
}

#[test]
fn search_continues_to_match_partial_words_within_the_same_section() {
    for (query, expected) in [
        ("syn", Section::Schedule),
        ("sch", Section::Schedule),
        ("goo", Section::Connections),
        ("eng", Section::Appearance),
        ("sched clean", Section::Schedule),
        ("syn hou", Section::Schedule),
        ("goo tok", Section::Connections),
        ("viet lan", Section::Appearance),
        ("eng fon", Section::Appearance),
    ] {
        assert!(search_sections(query).eq([expected]), "{query}");
    }
    assert!(search_sections("syn goo").next().is_none());
    for (query, other) in [("s", Section::Appearance), ("ti", Section::Appearance)] {
        let short = search_sections(query).collect::<Vec<_>>();
        assert!(
            short.contains(&Section::Schedule) && short.contains(&other),
            "{query}"
        );
    }
}

#[test]
fn search_distinguishes_schedule_prefixes_from_color_scheme() {
    for (query, expected) in [
        ("schedu", Section::Schedule),
        ("lịc", Section::Schedule),
        ("scheme", Section::Appearance),
        ("color sch", Section::Appearance),
        ("chế độ màu", Section::Appearance),
        ("che do mau", Section::Appearance),
    ] {
        let query = vietnamese_fold(query);
        assert!(search_sections(&query).eq([expected]), "{query}");
    }
    // "Cao" matches "Nâng cao" (folded into Storage & diagnostics).
    assert!(search_sections("cao").eq([Section::Storage]));
}

#[test]
fn cleanup_view_reports_mode_sources_and_blockers() {
    let mut app = fixture();
    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::Both,
        allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
        configured_search_sources: 2,
        active_search_sources: 0,
        skipped_search_sources: 2,
        unrestricted_search_sources: 0,
        restricted_albums: false,
        archive_allowed: true,
    });
    let off = cleanup_view(Some(&app), ScheduledCleanup::Both, false, false);
    assert_eq!(off.state, "Saved schedule: Off");
    assert!(!off.state_warning && off.archive_warning);

    app.schedule.auto_trash_enabled = true;
    let all_excluded = cleanup_view(Some(&app), ScheduledCleanup::Both, true, false);
    assert!(all_excluded.state.contains("Archive to Trash only"));
    assert!(all_excluded.state_warning && all_excluded.archive_warning);

    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::SearchAndTrash,
        allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
        configured_search_sources: 17,
        active_search_sources: 16,
        skipped_search_sources: 1,
        unrestricted_search_sources: 0,
        restricted_albums: true,
        archive_allowed: false,
    });
    let partial = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert!(partial.state.contains("16 of 17 search sources active"));
    assert!(partial.state_warning && !partial.archive_warning);

    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::SearchAndTrash,
        allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
        configured_search_sources: 17,
        active_search_sources: 17,
        skipped_search_sources: 0,
        unrestricted_search_sources: 17,
        restricted_albums: false,
        archive_allowed: false,
    });
    let all_active = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert_eq!(
        all_active.state,
        "17 search sources active across all tracked albums."
    );
    assert!(!all_active.state_warning && !all_active.archive_warning);

    if let Some(scope) = &mut app.schedule.cleanup_scope {
        scope.restricted_albums = true;
        scope.unrestricted_search_sources = 5;
    }
    let mixed = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert!(mixed.state.contains("5 span all tracked albums"));
    assert!(mixed.state_warning);
    let scope = app.schedule.cleanup_scope.as_mut().unwrap();
    scope.unrestricted_search_sources = 1;
    let (one, warning) = cleanup_search_state(scope, false);
    assert!(one.contains("1 spans all tracked albums") && warning);

    if let Some(scope) = &mut app.schedule.cleanup_scope {
        scope.configured_mode = ScheduledCleanup::ArchiveToTrash;
        scope.archive_allowed = false;
        scope.allowed_mode = None;
    }
    let blocked = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, false);
    assert!(blocked.state.contains("Archive to Trash is blocked."));
    assert!(!blocked.state.contains("Sweeps"));
    assert!(blocked.state_warning);
    let preview = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, true);
    assert!(preview.state.contains("Sweeps"));
    assert!(!preview.state.contains("blocked"));

    app.db_exists = false;
    assert!(
        cleanup_view(Some(&app), ScheduledCleanup::Both, true, false)
            .state
            .contains("no local library")
    );
}

#[test]
fn watch_summary_distinguishes_one_new_post_and_never_truncates_a_label_as_a_timestamp() {
    let mut watch = fixture().live_watch;
    watch.last_check_at = None;
    for (count, expected) in [
        (0, "0 new posts"),
        (1, "1 new post this"),
        (2, "2 new posts"),
    ] {
        watch.total_new_posts = count;
        let text = watch_check_summary(&watch);
        assert!(
            text.contains(expected) && text.contains("Pending"),
            "{text}"
        );
    }
}

#[test]
fn schedule_validation_and_hidden_tray_values_are_preserved() {
    let flags = SettingsFlags {
        cleanup: true,
        ..Default::default()
    };
    let req = timer_req(flags, None, ["5", "", "0", "03:00, 03:00", "6"])
        .expect("validate the fixture schedule");
    assert_eq!(req.auto_trash_times, ["03:00"]);
    assert_eq!(req.cleanup_change, None);
    assert_eq!(req.close_to_tray, None);
    assert_eq!(req.run_at_login, None);
    for (field, label) in [
        (0, "Watch interval"),
        (2, "Sync interval"),
        (4, "Cleanup interval"),
    ] {
        let mut draft = ["5", "", "0", "03:00", "6"];
        draft[field] = "not an integer";
        assert_eq!(
            timer_req(flags, None, draft).unwrap_err().display(),
            format!("{label} must be a whole number.")
        );
    }
    let invalid = timer_req(flags, None, ["5", "", "0", "25:00", "6"])
        .unwrap_err()
        .display();
    assert!(invalid.contains("HH:MM") && invalid.contains("25:00"));
}

#[test]
fn read_only_auth_never_produces_writes_and_clear_targets_only_one_key() {
    let auth = AuthStatusDto {
        weibo_keyring_configured: true,
        gp_auth_keyring_configured: true,
        ..Default::default()
    };
    let drafts = ["fixture-weibo", "fixture-gp"];
    for edit in [
        CredentialEdit::Save(Service::Weibo),
        CredentialEdit::Clear(Service::GooglePhotos),
        CredentialEdit::Save(Service::GooglePhotos),
    ] {
        assert!(credential_req(false, edit, Some(&auth), drafts).is_none());
    }
    assert_eq!(
        credential_req(
            true,
            CredentialEdit::Clear(Service::GooglePhotos),
            Some(&auth),
            drafts
        ),
        Some(CredentialsUpdateReq {
            gp_auth_data: Some(String::new()),
            weibo_cookie: None,
        })
    );
    assert!(
        credential_req(
            true,
            CredentialEdit::Clear(Service::GooglePhotos),
            None,
            drafts
        )
        .is_none()
    );
    for (service, weibo_cookie, gp_auth_data) in [
        (Service::Weibo, Some("fixture-weibo".to_owned()), None),
        (Service::GooglePhotos, None, Some("fixture-gp".to_owned())),
    ] {
        let req = credential_req(true, CredentialEdit::Save(service), Some(&auth), drafts)
            .expect("save exactly one credential");
        assert_eq!(
            req,
            CredentialsUpdateReq {
                gp_auth_data,
                weibo_cookie,
            }
        );
        assert!(!format!("{req:?}").contains("fixture"));
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn pending_local_settings_only_replace_unknown_values(cx: &mut gpui::TestAppContext) {
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;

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
            "Checking local settings…",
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

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
mod schedule_focus {
    use std::{cell::Cell, rc::Rc, sync::Arc};

    use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, VisualTestContext, point};
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;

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
                        "Save Schedule",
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
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.settings.update(cx, |state, cx| {
                state.set_selected_index(Section::Schedule.index(), cx);
            });
            cx.notify();
        });

        let names = [
            "Live Feed Watch interval in minutes",
            "Daily sync times",
            "Sync interval in hours",
            "Daily cleanup times",
            "Cleanup interval in hours",
        ];
        for values in [[""; 5], ["45", "09:15, 20:45", "6", "04:20", "12"]] {
            pane.update_in(cx, |pane, window, cx| {
                for (input, value) in pane.timers.iter().zip(values) {
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
                cx.notify();
            });
            cx.run_until_parked();
            redraw(cx);
            let tree = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .expect("capture the rendered schedule accessibility tree");
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let nodes = tree["nodes"].as_object().expect("find AccessKit nodes");
            for (name, expected) in names.into_iter().zip(values) {
                let present: Vec<_> = nodes
                    .values()
                    .filter_map(|node| node.get("aria"))
                    .filter(|aria| {
                        aria["role"].as_str() == Some("TextInput")
                            && aria["label"].as_str() == Some(name)
                    })
                    .map(|aria| aria["value"].as_str().unwrap_or_default())
                    .collect();
                assert_eq!(present, [expected], "{name}");
            }
        }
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
}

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
