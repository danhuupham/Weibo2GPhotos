use std::{cell::RefCell, rc::Rc, sync::Arc};

#[cfg(debug_assertions)]
use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, size};
use gpui::{TestAppContext, VisualTestContext};
use w2g_core::credentials::MemoryCredentialStore;

use super::*;
use w2g_desktop::types::{AlbumOverrides, AlbumUpsertReq};

#[gpui::test]
fn studio_commands_match_both_languages_in_vietnamese(cx: &mut TestAppContext) {
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    cx.update(|cx| {
        gpui_component::init(cx);
        let _palette = theme::paint_scope(cx);
        let mut style = Style::current(cx);
        style.language = Language::Vi;
        theme::update(cx, style, gpui::WindowAppearance::Dark);

        let scheme = "Chuyển chế độ màu";
        for (query, label, action) in [
            ("refresh studio", "Làm mới Studio", LauncherAction::Refresh),
            ("lam moi studio", "Làm mới Studio", LauncherAction::Refresh),
            ("activity", "Hoạt động", LauncherAction::Activity),
            ("hoat dong", "Hoạt động", LauncherAction::Activity),
            ("toggle color scheme", scheme, LauncherAction::ToggleTheme),
            ("toggle theme", scheme, LauncherAction::ToggleTheme),
            ("cycle color scheme", scheme, LauncherAction::ToggleTheme),
            ("chuyen che do mau", scheme, LauncherAction::ToggleTheme),
            (
                "cycle appearance theme",
                scheme,
                LauncherAction::ToggleTheme,
            ),
            (
                "doi giao dien sang toi",
                scheme,
                LauncherAction::ToggleTheme,
            ),
        ] {
            let entries = matching_entries(query, Some(&[]), None);
            assert_eq!(entries.len(), 1, "{query}");
            assert_eq!(entries[0].action, action);
            assert_eq!(entries[0].text.as_ref(), label);
        }

        let all = matching_entries("", Some(&[]), None);
        let expected = [
            Workspace::Dashboard,
            Workspace::Photos,
            Workspace::Albums,
            Workspace::Issues,
            Workspace::History,
            Workspace::Settings,
        ]
        .map(|workspace| LauncherAction::Navigate(StudioRoute::Workspace(workspace)));
        assert_eq!(
            all.iter()
                .take(expected.len())
                .map(|row| row.action.clone())
                .collect::<Vec<_>>(),
            expected
        );
        for action in [
            LauncherAction::Activity,
            LauncherAction::ToggleTheme,
            LauncherAction::Refresh,
        ] {
            assert!(all.iter().any(|entry| entry.action == action));
        }
        assert!(matching_entries("unmatched fixture query", Some(&[]), None).is_empty());
    });
}

#[gpui::test]
async fn album_keyboard_actions_preserve_exact_title_and_default_to_photos(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().expect("create an isolated Studio profile for the launcher");
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        tmp.path().join("config.toml"),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let title = "Ảnh Đà Lạt, 2026";
    for (name, uid) in [(title, "1000000001"), ("Ảnh Hà Nội", "1000000002")] {
        runtime
            .upsert_album_sync(AlbumUpsertReq {
                original_name: None,
                name: name.into(),
                han: None,
                uids: vec![uid.to_owned()],
                overrides: AlbumOverrides::default(),
            })
            .expect("seed the exact local album profile");
    }

    let window = cx
        .update(move |cx| {
            gpui_component::init(cx);
            Launcher::bind_keys(cx);
            cx.open_window(gpui::WindowOptions::default(), |w, cx| {
                let launcher = cx.new(|cx| {
                    Launcher::new(runtime, Some(LauncherJob::StopSync { job_id: 7 }), w, cx)
                });
                launcher.update(cx, |launcher, cx| launcher.focus(w, cx));
                launcher
            })
        })
        .await
        .expect("open the headless launcher window");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let launcher = window
        .root(&mut cx)
        .expect("mount the launcher root entity");
    let actions = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&actions);
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&launcher, move |_, event, _| {
            observed.borrow_mut().push(event.clone());
        })
    });
    assert_old_stop_is_rejected(&launcher, &actions, &mut cx);
    #[cfg(debug_assertions)]
    assert_eq!(
        assert_old_mouse_press_is_rejected(&launcher, &actions, &mut cx, title),
        Some(()),
        "paint the palette and retain its focused control"
    );
    #[cfg(not(debug_assertions))]
    cx.update(|window, cx| {
        let command = launcher.read(cx).command.clone();
        command.update(cx, |command, cx| command.set_query("da lat", window, cx));
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *actions.borrow_mut()),
        [LauncherAction::Navigate(StudioRoute::PhotosAlbum(
            title.into()
        ))]
    );
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *actions.borrow_mut()),
        [LauncherAction::Navigate(StudioRoute::SelectAlbum(
            title.into()
        ))]
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(*actions.borrow(), [LauncherAction::Close]);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn clear_launcher_query_keeps_the_palette_and_focus(cx: &mut TestAppContext) {
    let (_home, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");
    launcher.update_in(cx, |launcher, window, cx| launcher.focus(window, cx));
    cx.simulate_input("xyz");
    cx.run_until_parked();
    launcher.read_with(cx, |launcher, _| assert_eq!(launcher.query.as_ref(), "xyz"));
    let clear = cx
        .debug_bounds("launcher-clear-query")
        .expect("clear action");
    cx.simulate_click(clear.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    launcher.read_with(cx, |launcher, app| {
        assert!(launcher.query.is_empty());
        assert!(launcher.command.read(app).query(app).is_empty());
        assert!(!launcher.entries.is_empty());
    });
    cx.simulate_input("photos");
    cx.run_until_parked();
    launcher.read_with(cx, |launcher, _| {
        assert_eq!(launcher.query.as_ref(), "photos")
    });
    let clear = cx.debug_bounds("launcher-clear-query").expect("still open");
    launcher.update(cx, |launcher, _| launcher.dismiss());
    cx.simulate_click(clear.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    launcher.read_with(cx, |launcher, app| {
        assert_eq!(launcher.command.read(app).query(app).as_ref(), "photos");
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn launcher_fits_whole_result_rows_at_each_text_size(cx: &mut TestAppContext) {
    let (_temp, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");
    launcher.update(cx, |palette, cx| {
        palette.albums.push(AlbumConfigDto {
            name: "Fixture album".into(),
            han: None,
            uids: Vec::new(),
            overrides: AlbumOverrides::default(),
        });
        palette.refresh_entries();
        assert!(palette.entries.len() > 11);
        cx.notify();
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    for scale in [1., 1.25, 1.5] {
        cx.simulate_scale_factor_change(scale);
        for rem in [px(14.), px(16.), px(18.)] {
            cx.update(|window, _| {
                window.set_rem_size(rem);
                window.refresh();
            });
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
            // Measure the row pitch from rendered shortcuts, not the layout formula.
            let first = cx.debug_bounds("kbd:Alt+1").unwrap().center().y;
            let sixth = cx.debug_bounds("kbd:Alt+6").unwrap().center().y;
            let pitch = (sixth - first) / 5.;
            let bottom = cx.debug_bounds("launcher-command-box").unwrap().bottom();
            let inset = bottom - (first + pitch * 10.5);
            assert!(
                inset > px(0.) && inset <= rem * 0.5,
                "{rem:?} at {scale}x: expected only the list inset after 11 rows, got {inset:?} (pitch {pitch:?})"
            );
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn pending_album_lookup_keeps_static_commands_without_claiming_no_matches(cx: &mut TestAppContext) {
    let (_temp, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");
    let actions = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&actions);
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&launcher, move |_, action, _| {
            observed.borrow_mut().push(action.clone());
        })
    });

    // Hold the local configuration response without doing any online lookups.
    launcher.update(cx, |palette, cx| {
        palette.loading_albums = true;
        palette.refresh_entries();
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    assert_eq!(
        std::mem::take(&mut *actions.borrow_mut()),
        [LauncherAction::Navigate(StudioRoute::Workspace(
            Workspace::Dashboard
        ))]
    );
    cx.update(|window, cx| {
        let command = launcher.read(cx).command.clone();
        command.update(cx, |command, cx| {
            command.set_query("cleanup mode", window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(!launcher.read(cx).command.read(cx).is_loading());
        assert!(launcher.read(cx).entries.is_empty());
    });
    assert!(cx.debug_bounds("launcher-loading-albums").is_some());
    let pending = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("collect the pending launcher tree");
    assert!(pending.contains("Loading saved album titles…"));
    assert!(!pending.contains("No matching command or album."));
    assert!(actions.borrow().is_empty());
    let pending_shell = launcher_geometry(cx).expect("measure the pending album lookup");

    launcher.update(cx, |palette, cx| {
        palette.loading_albums = false;
        palette.refresh_entries();
        cx.notify();
    });
    launcher.read_with(cx, |palette, _| {
        assert_eq!(palette.entries.len(), 1);
        assert_eq!(
            palette.entries[0].action,
            LauncherAction::Navigate(StudioRoute::Settings(
                w2g_studio_core::route::SettingsSection::Schedule
            ))
        );
    });
    cx.update(|window, cx| {
        let command = launcher.read(cx).command.clone();
        command.update(cx, |command, cx| {
            command.set_query("fixture absence", window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("launcher-loading-albums").is_none());
    let settled = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("collect the completed launcher tree");
    assert!(settled.contains("No matching command or album."));
    assert!(!settled.contains("Loading saved album titles…"));
    assert!(actions.borrow().is_empty());
    assert_eq!(
        launcher_geometry(cx).expect("measure the completed album lookup"),
        pending_shell
    );

    launcher.update(cx, |palette, cx| {
        palette.config_warning = Some("Fixture invalid configuration detail.\n".repeat(40));
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        launcher_geometry(cx).expect("measure the configuration warning"),
        pending_shell
    );
    let warning = cx
        .debug_bounds("launcher-config-status")
        .expect("bounded warning");
    assert!(warning.bottom() <= pending_shell[2].top());
    let tree = cx.update(|window, _| window.debug_a11y_tree_json());
    assert!(tree.is_some_and(|tree| tree.contains("Fixture invalid configuration detail.")));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn han_viet_lookup_keeps_results_and_copy_in_place(cx: &mut TestAppContext) {
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let (_temp, launcher, cx) = mount_offline_launcher(cx).expect("mount an offline launcher");

    // Model provider replies locally; never start an external lookup in this fixture.
    for (lookup, text, pending) in [
        (Lookup::Loading, "Looking up Hán–Việt…", true),
        (
            Lookup::Failed("Fixture lookup error".into()),
            "Fixture lookup error",
            false,
        ),
        (
            Lookup::Ready("No reading found.".into()),
            "No reading found.",
            false,
        ),
    ] {
        launcher.update(cx, |palette, cx| {
            palette.query = "hv:山".into();
            palette.refresh_entries();
            palette.lookup = lookup;
            assert!(palette.translation_task.is_none());
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.debug_bounds("launcher-han-viet-pending").is_some(),
            pending
        );
        let result = cx.update(|window, _| window.debug_a11y_tree_json());
        assert!(result.is_some_and(|tree| tree.contains(text)));
    }

    let long = "Fixture Hán–Việt reading for an offline result.\n".repeat(40);
    for (width, height, language, text_size, query) in [
        (960., 560., Language::Vi, 18, "hv:"),
        (1440., 900., Language::En, 14, "HV:"),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = text_size;
            theme::update(app, style, window.appearance());
            // This mounted Launcher has no Kit Root to apply the theme's rem size.
            window.set_rem_size(px(f32::from(text_size)));
            let command = launcher.read(app).command.clone();
            // Empty hv: terms exercise Kit's query wiring without any provider call.
            command.update(app, |command, cx| command.set_query(query, window, cx));
        });
        cx.run_until_parked();
        launcher.read_with(cx, |palette, _| {
            assert_eq!(palette.query.as_ref(), query);
            assert!(palette.translation_task.is_none());
            assert!(matches!(palette.lookup, Lookup::Idle));
        });
        set_fixture_lookup(&launcher, cx, Lookup::Loading);
        let shell = launcher_geometry(cx).expect("measure the pending lookup");
        let viewport = cx
            .debug_bounds("launcher-lookup-viewport")
            .expect("pending result viewport");
        assert!(cx.debug_bounds("launcher-han-viet-pending").is_some());
        assert!(cx.debug_bounds("copy-han-viet").is_none());
        assert!(viewport.bottom() <= shell[2].top());
        assert!(shell[2].bottom() <= px(height));
        for selector in ["kbd:↑/↓", "kbd:Enter", "kbd:Esc"] {
            let key = cx.debug_bounds(selector).expect("launcher keycap");
            assert_eq!(shell[2].intersect(&key), key);
            cx.update(|window, _| {
                let bounds = key.scale(window.scale_factor());
                assert!(window.painted_quads().iter().any(|quad| {
                    quad.bounds == bounds && quad.border_widths.top > gpui::ScaledPixels(0.)
                }));
            });
        }

        set_fixture_lookup(&launcher, cx, Lookup::Failed(long.clone()));
        assert_eq!(
            launcher_geometry(cx).expect("measure the failed lookup"),
            shell
        );
        assert_eq!(cx.debug_bounds("launcher-lookup-viewport"), Some(viewport));
        assert!(cx.debug_bounds("copy-han-viet").is_none());

        set_fixture_lookup(&launcher, cx, Lookup::Ready(long.clone()));
        assert_eq!(
            launcher_geometry(cx).expect("measure the completed lookup"),
            shell
        );
        assert_eq!(cx.debug_bounds("launcher-lookup-viewport"), Some(viewport));
        assert!(cx.debug_bounds("launcher-han-viet-pending").is_none());
        let copy = cx.debug_bounds("copy-han-viet").expect("ready Copy");
        assert!(viewport.bottom() <= copy.top() && copy.bottom() <= shell[2].top());

        cx.simulate_click(viewport.center(), Modifiers::default());
        let focus = launcher.read_with(cx, |palette, _| palette.lookup_focus.clone());
        assert!(cx.update(|window, _| focus.is_focused(window)));
        cx.simulate_keystrokes("pagedown");
        let scroll = launcher.read_with(cx, |palette, _| palette.lookup_scroll.offset().y);
        assert!(scroll < px(0.), "keyboard reaches overflowing results");

        cx.simulate_click(copy.center(), Modifiers::default());
        let copied = cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some(long.as_str()));
        let receipt = if language == Language::Vi {
            "Đã sao chép"
        } else {
            "Copied"
        };
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.update(|window, _| {
            window
                .debug_a11y_tree_json()
                .is_some_and(|tree| tree.contains(receipt))
        }));
        assert_eq!(cx.debug_bounds("copy-han-viet"), Some(copy));
        assert_eq!(launcher_geometry(cx).unwrap(), shell);
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(3));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!cx.update(|window, _| {
            window
                .debug_a11y_tree_json()
                .is_some_and(|tree| tree.contains(receipt))
        }));
    }

    // An old press must not copy the next result merely because it occupies
    // the same button bounds. The empty term is deliberately offline.
    let before = cx.debug_bounds("copy-han-viet").unwrap().center();
    cx.simulate_mouse_down(before, MouseButton::Left, Modifiers::none());
    cx.update(|window, app| {
        let command = launcher.read(app).command.clone();
        command.update(app, |command, cx| command.set_query("hv:", window, cx));
    });
    cx.run_until_parked();
    let new_result = "Second synthetic result";
    set_fixture_lookup(&launcher, cx, Lookup::Ready(new_result.into()));
    let after = cx.debug_bounds("copy-han-viet").unwrap().center();
    assert_eq!(before, after);
    cx.simulate_mouse_up(after, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let clipboard = |cx: &mut VisualTestContext| {
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
    };
    assert_eq!(clipboard(cx).as_deref(), Some(long.as_str()));
    cx.simulate_click(after, Modifiers::none());
    assert_eq!(clipboard(cx).as_deref(), Some(new_result));
}

#[cfg(debug_assertions)]
fn mount_offline_launcher(
    cx: &mut TestAppContext,
) -> std::io::Result<(tempfile::TempDir, Entity<Launcher>, &mut VisualTestContext)> {
    let tmp = tempfile::tempdir()?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        tmp.path().join("config.toml"),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(|app| {
        gpui_component::init(app);
        Launcher::bind_keys(app);
    });
    let (launcher, cx) = cx.add_window_view(|window, cx| {
        let mut style = w2g_studio_core::preferences::Style::current(cx);
        style.language = w2g_studio_core::preferences::Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        Launcher::new(runtime, None, window, cx)
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.update(|window, app| {
        launcher.update(app, |launcher, cx| launcher.focus(window, cx));
    });
    cx.run_until_parked();
    Ok((tmp, launcher, cx))
}

#[cfg(debug_assertions)]
fn launcher_geometry(cx: &mut VisualTestContext) -> Result<[Bounds<Pixels>; 3], &'static str> {
    let [shell, command, footer] = [
        "studio-launcher",
        "launcher-command-box",
        "launcher-shortcut-footer",
    ]
    .map(|selector| cx.debug_bounds(selector).ok_or(selector));
    Ok([shell?, command?, footer?])
}

#[cfg(debug_assertions)]
fn mount_studio_launcher(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    Entity<crate::StudioRoot>,
    &mut VisualTestContext,
) {
    use crate::root::StudioRoot;

    let temp = tempfile::tempdir().expect("isolated Studio launcher fixture");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_owned(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(StudioRoot::init_kit);
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mounted Studio");
    let previous_focus = studio.read_with(cx, |studio, _| studio.focus.clone());
    cx.update(|window, app| {
        window.activate_window();
        previous_focus.focus(window, app);
        studio.update(app, |studio, cx| {
            studio.toggle_launcher(window, cx);
        });
    });
    cx.run_until_parked();
    (temp, studio, cx)
}

#[cfg(debug_assertions)]
#[gpui::test]
fn launcher_and_active_workspace_fit_both_rails_at_large_text(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::default().with_language(Language::Vi);
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (_temp, studio, cx) = mount_studio_launcher(cx);
    for (width, height) in [(960., 560.), (1100., 640.), (1440., 900.)] {
        cx.simulate_keystrokes("escape");
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let row = cx.debug_bounds("kbd:1").unwrap();
        let rail = cx.debug_bounds("studio-rail").unwrap();
        assert!(cx.debug_bounds("kbd:6").unwrap().bottom() <= rail.bottom());
        let search = cx.debug_bounds("studio-search").unwrap();
        let actions = cx.debug_bounds("studio-theme").unwrap();
        assert_eq!(search.center().y, actions.center().y);
        assert!(search.right() < actions.left());
        cx.update(|window, app| {
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            for bounds in [row, search] {
                let bounds = bounds.scale(scale);
                let radius = app.theme().radius.scale(scale).0;
                assert!(
                    quads.iter().any(|quad| {
                        quad.bounds == bounds
                            && !quad.content_mask.bounds.is_empty()
                            && (quad.corner_radii.top_left.0 - radius).abs() < 0.5
                            && (quad.corner_radii.top_right.0 - radius).abs() < 0.5
                    }),
                    "missing theme-rounded surface at {bounds:?}"
                );
            }
            assert!(quads.iter().any(|quad| {
                quad.bounds == row.scale(scale)
                    && quad.background.as_solid() == Some(app.theme().sidebar_accent)
            }));
        });
        cx.simulate_click(search.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, _| root.launcher_open()));
    }
}

#[gpui::test]
fn launcher_rows_settle_once_and_ignore_a_previous_openings_command(cx: &mut TestAppContext) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (_temp, studio, cx) = mount_studio_launcher(cx);
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    let tick = |ms, cx: &mut VisualTestContext| {
        cx.background_executor
            .advance_clock(Duration::from_millis(ms));
        cx.update(Window::simulate_next_frame);
        cx.run_until_parked();
    };
    let pitch = |cx: &mut VisualTestContext| {
        cx.debug_bounds("kbd:Alt+6").unwrap().center().y
            - cx.debug_bounds("kbd:Alt+1").unwrap().center().y
    };
    let second_fill = |cx: &mut VisualTestContext| {
        let center = point(
            cx.debug_bounds("launcher-command-box").unwrap().center().x,
            cx.debug_bounds("kbd:Alt+2").unwrap().center().y,
        );
        cx.update(|window, _| {
            let center = center.scale(window.scale_factor());
            window
                .painted_quads()
                .into_iter()
                .filter(|quad| {
                    quad.bounds.contains(&center)
                        && quad.content_mask.bounds.contains(&center)
                        && !quad.background.is_transparent()
                })
                .max_by_key(|quad| quad.order)
                .unwrap()
                .background
                .as_solid()
                .unwrap()
        })
    };
    let initial = pitch(cx);
    tick(35, cx);
    assert!(
        pitch(cx) > initial,
        "the first shortcut rises before the sixth"
    );
    tick(300, cx);
    let resting = pitch(cx);
    let unselected = second_fill(cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let first = studio.read_with(cx, |studio, _| studio.launcher.as_ref().unwrap().0.clone());
    assert_eq!(
        first.read_with(cx, |launcher, app| launcher
            .command
            .read(app)
            .selected_index()),
        Some(IndexPath::new(1))
    );
    assert_eq!(
        second_fill(cx),
        unselected,
        "selection precedes the highlight"
    );
    tick(40, cx);
    let mid = second_fill(cx);
    assert_ne!(mid, unselected);
    assert_eq!(
        pitch(cx),
        resting,
        "arrow navigation must not replay the stagger"
    );
    tick(160, cx);
    assert_ne!(second_fill(cx), mid);
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    cx.run_until_parked();
    let next = studio.read_with(cx, |studio, _| studio.launcher.as_ref().unwrap().0.clone());
    assert_ne!(first, next);
    cx.dispatch_action(ChooseEntry {
        open_epoch: first.entity_id(),
        generation: next.read_with(cx, |launcher, _| launcher.generation),
        action: LauncherAction::Navigate(StudioRoute::Workspace(Workspace::History)),
    });
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.launcher_open()
        && root.page == Workspace::Dashboard));
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| !root.launcher_open()
        && root.page == Workspace::Photos));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn lookup_tab_and_escape_work_in_studio(cx: &mut TestAppContext) {
    let (_temp, studio, cx) = mount_studio_launcher(cx);
    let previous_focus = studio.read_with(cx, |studio, _| studio.focus.clone());
    let launcher = studio.read_with(cx, |studio, _| {
        studio.launcher.as_ref().expect("open launcher").0.clone()
    });
    cx.update(|window, app| {
        let command = launcher.read(app).command.clone();
        command.update(app, |command, cx| command.set_query("hv:", window, cx));
    });
    cx.run_until_parked();
    set_fixture_lookup(&launcher, cx, Lookup::Ready("Fixture result".to_owned()));
    let result_focus = launcher.read_with(cx, |palette, _| palette.lookup_focus.clone());
    let query_focus = launcher.read_with(cx, |palette, app| palette.command.focus_handle(app));
    assert!(cx.update(|window, _| query_focus.is_focused(window)));
    cx.simulate_keystrokes("tab");
    assert!(cx.update(|window, _| result_focus.is_focused(window)));
    let label = cx.update(|_, app| {
        let _palette = w2g_studio_core::theme::paint_scope(app);
        tr("Hán–Việt name lookup")
    });
    let tree = cx.update(|window, _| window.debug_a11y_tree_json());
    assert!(tree.is_some_and(|tree| tree.contains(label)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    studio.read_with(cx, |studio, _| assert!(studio.launcher.is_none()));
    assert!(cx.update(|window, _| previous_focus.is_focused(window)));
}

#[cfg(debug_assertions)]
fn set_fixture_lookup(launcher: &Entity<Launcher>, cx: &mut VisualTestContext, lookup: Lookup) {
    launcher.update(cx, |palette, cx| {
        assert!(palette.translation_task.is_none());
        palette.lookup = lookup;
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn assert_old_stop_is_rejected(
    launcher: &Entity<Launcher>,
    actions: &RefCell<Vec<LauncherAction>>,
    cx: &mut VisualTestContext,
) {
    let stop = LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 });
    let generation = launcher.read_with(cx, |launcher, _| {
        assert!(launcher.entries.iter().any(|entry| entry.action == stop));
        launcher.generation
    });
    let abandoned = ChooseEntry {
        open_epoch: launcher.entity_id(),
        generation,
        action: stop.clone(),
    };
    cx.simulate_input("stop");
    cx.run_until_parked();
    launcher.read_with(cx, |launcher, _| {
        // The exact action still matches, so membership alone cannot make
        // the stale activation test pass.
        assert_eq!(launcher.entries.len(), 1);
        assert_eq!(launcher.entries[0].action, stop);
        assert_ne!(launcher.generation, generation);
    });
    cx.update(|window, cx| window.dispatch_action(Box::new(abandoned), cx));
    cx.run_until_parked();
    assert!(
        actions.borrow().is_empty(),
        "reject the earlier result generation"
    );
}

#[cfg(debug_assertions)]
fn assert_old_mouse_press_is_rejected(
    launcher: &Entity<Launcher>,
    actions: &RefCell<Vec<LauncherAction>>,
    cx: &mut VisualTestContext,
    album_title: &str,
) -> Option<()> {
    let stop = LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 });
    let command = launcher.read_with(cx, |launcher, _| launcher.command.clone());
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    let command_box = cx.debug_bounds("launcher-command-box")?;
    // Only one result is listed: take a point inside the bottom row.
    // The fresh click below first proves that it is the actual Stop hitbox.
    let row_point = point(
        command_box.origin.x + px(80.),
        command_box.bottom() - px(16.),
    );
    let modifiers = Modifiers::default();
    cx.simulate_click(row_point, modifiers);
    cx.run_until_parked();
    assert_eq!(std::mem::take(&mut *actions.borrow_mut()), [stop]);

    cx.simulate_mouse_down(row_point, MouseButton::Left, modifiers);
    // MouseDown moves focus to the stock Command frame, not the search input.
    let focus = cx.update(|window, cx| window.focused(cx))?;
    cx.update(|window, cx| {
        command.update(cx, |command, cx| command.set_query("da lat", window, cx));
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(
            focus.is_focused(window),
            "requery preserves the Kit palette focus after a pointer press"
        );
    });
    let album_route = LauncherAction::Navigate(StudioRoute::PhotosAlbum(album_title.into()));
    launcher.read_with(cx, |launcher, _| {
        assert_eq!(launcher.entries[0].action, album_route);
    });
    cx.simulate_mouse_up(row_point, MouseButton::Left, modifiers);
    cx.run_until_parked();
    assert!(
        actions.borrow().is_empty(),
        "do not release an old press onto a different row"
    );

    // An ordinary fresh click at the exact same physical slot still works.
    cx.simulate_click(row_point, modifiers);
    cx.run_until_parked();
    assert_eq!(std::mem::take(&mut *actions.borrow_mut()), [album_route]);
    Some(())
}
