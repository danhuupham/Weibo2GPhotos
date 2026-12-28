use super::*;

#[test]
fn size_file_accepts_only_bounded_dimensions_and_no_other_state() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("studio-window-size.json");
    assert_eq!(RememberedSize::read(&path), None);
    RememberedSize::save(&path, None);
    assert!(!path.exists());
    for invalid in [
        r#"{"width":959,"height":560}"#,
        r#"{"width":960,"height":559}"#,
        r#"{"width":8193,"height":900}"#,
        r#"{"width":1600,"height":8193}"#,
        r#"{"width":-200,"height":900}"#,
        r#"{"width":1600,"height":900,"album":"synthetic"}"#,
        "{",
    ] {
        std::fs::write(&path, invalid).unwrap();
        assert_eq!(RememberedSize::read(&path), None, "{invalid}");
        RememberedSize::save(&path, None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    }
    for expected in [
        RememberedSize {
            width: 960.,
            height: 560.,
        },
        RememberedSize {
            width: 8192.,
            height: 8192.,
        },
    ] {
        RememberedSize::save(&path, Some(expected));
        assert_eq!(RememberedSize::read(&path), Some(expected));
    }
    let mut oversized = std::fs::read(&path).unwrap();
    oversized.resize(257, b' ');
    std::fs::write(&path, oversized).unwrap();
    assert_eq!(RememberedSize::read(&path), None);
}

#[test]
fn startup_size_leaves_room_at_fractional_dpi_and_caps_large_displays() {
    // Example physical work area (1920×1040); GPUI already converts it
    // to logical coordinates before Studio chooses initial client bounds.
    for (scale, expected) in [
        (1.25, size(px(1228.), px(665.))),
        (1.5, size(px(1024.), px(560.))),
    ] {
        let area = Bounds::new(
            gpui::point(px(0.), px(0.)),
            size(px(1920. / scale), px(1040. / scale)),
        );
        assert_eq!(
            startup_bounds(Some(area), None),
            WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
        );
        assert!(expected.width < area.size.width && expected.height < area.size.height);
    }

    let wide = Bounds::new(gpui::point(px(-1700.), px(48.)), size(px(3440.), px(1340.)));
    assert_eq!(
        startup_bounds(Some(wide), None),
        WindowBounds::Windowed(Bounds::centered_at(wide.center(), DEFAULT_WINDOW_SIZE))
    );
}

#[test]
fn startup_size_respects_compact_layout_and_requests_no_more_than_small_work_area() {
    for (available, expected) in [
        (size(px(1080.), px(640.)), MIN_WINDOW_SIZE),
        (size(px(1200.), px(561.)), MIN_WINDOW_SIZE),
        (size(px(800.), px(500.)), size(px(800.), px(500.))),
    ] {
        let area = Bounds::new(gpui::point(px(0.), px(0.)), available);
        // When available is below the native minimum, the layout's
        // existing minimum size may prevent full containment.
        assert_eq!(
            startup_bounds(Some(area), None),
            WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
        );
    }
    assert_eq!(
        startup_bounds(None, None),
        WindowBounds::Windowed(Bounds::new(gpui::point(px(0.), px(0.)), MIN_WINDOW_SIZE))
    );
}

#[test]
fn startup_size_preserves_valid_saved_axes_and_recovers_saturated_axes() {
    let area = Bounds::new(gpui::point(px(-1540.), px(30.)), size(px(1536.), px(832.)));
    for (saved, expected) in [
        (
            RememberedSize {
                width: 1300.,
                height: 760.,
            },
            size(px(1300.), px(760.)),
        ),
        (
            RememberedSize {
                width: 1535.,
                height: 760.,
            },
            size(px(1535.), px(760.)),
        ),
        (
            RememberedSize {
                width: 1536.,
                height: 760.,
            },
            size(px(1228.), px(760.)),
        ),
        (
            RememberedSize {
                width: 1537.,
                height: 760.,
            },
            size(px(1228.), px(760.)),
        ),
        (
            RememberedSize {
                width: 1600.,
                height: 760.,
            },
            size(px(1228.), px(760.)),
        ),
        (
            RememberedSize {
                width: 1300.,
                height: 832.,
            },
            size(px(1300.), px(665.)),
        ),
        (
            RememberedSize {
                width: 1600.,
                height: 900.,
            },
            size(px(1228.), px(665.)),
        ),
    ] {
        assert_eq!(
            startup_bounds(Some(area), Some(saved)),
            WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
        );
    }
    let saved = RememberedSize {
        width: 1300.,
        height: 760.,
    };
    assert_eq!(
        startup_bounds(None, Some(saved)),
        WindowBounds::Windowed(Bounds::new(
            gpui::point(px(0.), px(0.)),
            size(px(saved.width), px(saved.height))
        ))
    );
}

#[test]
fn maximized_and_fullscreen_bounds_are_not_normal_size() {
    let bounds = Bounds::new(gpui::point(px(500.), px(200.)), size(px(1400.), px(800.)));
    assert_eq!(
        RememberedSize::from_bounds(WindowBounds::Windowed(bounds)),
        Some(RememberedSize {
            width: 1400.,
            height: 800.
        })
    );
    assert_eq!(
        RememberedSize::from_bounds(WindowBounds::Maximized(bounds)),
        None
    );
    assert_eq!(
        RememberedSize::from_bounds(WindowBounds::Fullscreen(bounds)),
        None
    );
}

#[cfg(feature = "gpui-ui-test")]
fn size_fixture_runtime(home: &Path) -> DesktopRuntime {
    use w2g_core::credentials::MemoryCredentialStore;

    DesktopRuntime::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        home.join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn pending_normal_resize_is_saved_when_close_precedes_frame(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = size_fixture_runtime(temp.path());
    let path = runtime.window_size_path();
    let latest = Rc::new(SizeObservation::default());
    let observed = Rc::clone(&latest);
    cx.update(StudioRoot::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
    let previous = RememberedSize {
        width: 1200.,
        height: 700.,
    };
    cx.simulate_resize(size(px(previous.width), px(previous.height)));
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
    });
    assert_eq!(latest.latest.get(), Some(previous));

    let final_size = RememberedSize {
        width: 1400.,
        height: 800.,
    };
    cx.simulate_resize(size(px(final_size.width), px(final_size.height)));
    assert!(latest.pending.get(), "the final native resize is queued");
    assert_eq!(latest.latest.get(), Some(previous));
    assert!(!path.exists(), "resize must not write to disk");

    // The close guard runs before the next frame; TestWindow exposes its
    // decision separately from removal. Match the native accepted close.
    assert!(cx.simulate_close());
    cx.update(|window, _| window.remove_window());
    assert!(latest.pending.get(), "close did not need the queued frame");
    RememberedSize::save(&path, latest.latest.get());
    assert_eq!(RememberedSize::read(&path), Some(final_size));
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn pending_normal_resize_is_saved_on_explicit_quit(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = size_fixture_runtime(temp.path());
    let path = runtime.window_size_path();
    let latest = Rc::new(SizeObservation::default());
    let observed = Rc::clone(&latest);
    cx.update(StudioRoot::init_kit);
    let (_, visual) =
        cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
    let final_size = RememberedSize {
        width: 1300.,
        height: 720.,
    };
    visual.simulate_resize(size(px(final_size.width), px(final_size.height)));
    assert!(latest.pending.get());
    assert_eq!(latest.latest.get(), None);
    cx.update(App::shutdown);
    assert!(latest.pending.get());
    RememberedSize::save(&path, latest.latest.get());
    assert_eq!(RememberedSize::read(&path), Some(final_size));
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn pending_normal_resize_is_retained_before_hiding(cx: &mut gpui::TestAppContext) {
    use gpui::WindowVisibility;

    let temp = tempfile::tempdir().unwrap();
    let runtime = size_fixture_runtime(temp.path());
    let path = runtime.window_size_path();
    let latest = Rc::new(SizeObservation::default());
    let observed = Rc::clone(&latest);
    cx.update(StudioRoot::init_kit);
    let (root, visual) =
        cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
    let studio = root.read_with(visual, |root, _| StudioRoot::entity(root).unwrap());
    let normal = RememberedSize {
        width: 1250.,
        height: 730.,
    };
    visual.simulate_resize(size(px(normal.width), px(normal.height)));
    assert!(latest.pending.get());
    assert_eq!(latest.latest.get(), None);

    // The same successful tray-hide guard used on Windows, without
    // touching a real native tray or window.
    visual.update(|window, app| StudioRoot::install_close_guard(&studio, window, app, |_| true));
    assert!(!visual.simulate_close());
    assert_eq!(latest.latest.get(), Some(normal));
    assert!(!path.exists());

    visual.simulate_visibility_change(WindowVisibility::Hidden);
    visual.simulate_resize(size(px(1600.), px(900.)));
    assert!(latest.pending.get());
    cx.update(App::shutdown);
    RememberedSize::save(&path, latest.latest.get());
    assert_eq!(RememberedSize::read(&path), Some(normal));
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn pending_normal_resize_is_saved_after_dirty_close_confirmation(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = size_fixture_runtime(temp.path());
    let path = runtime.window_size_path();
    let latest = Rc::new(SizeObservation::default());
    let observed = Rc::clone(&latest);
    cx.update(StudioRoot::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
    let previous = RememberedSize {
        width: 1440.,
        height: 900.,
    };
    cx.simulate_resize(size(px(previous.width), px(previous.height)));
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    cx.run_until_parked();
    cx.simulate_input("cleanup mode");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let times = cx.debug_bounds("timer-1").expect("daily sync times");
    cx.simulate_click(times.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:34");
    let handle = cx.update(|window, _| window.window_handle());
    cx.simulate_resize(size(px(1390.), px(840.)));
    assert!(latest.pending.get());
    assert!(!cx.simulate_close(), "dirty close requires confirmation");
    assert_eq!(
        latest.latest.get(),
        Some(previous),
        "a refused close must not accept the pending sample"
    );
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");

    let final_size = RememberedSize {
        width: 1350.,
        height: 810.,
    };
    cx.simulate_resize(size(px(final_size.width), px(final_size.height)));
    assert!(latest.pending.get());
    assert_eq!(latest.latest.get(), Some(previous));
    let enter = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    assert!(!cx.windows().contains(&handle), "explicit discard closes");
    assert!(latest.pending.get(), "discard did not wait for a frame");
    RememberedSize::save(&path, latest.latest.get());
    assert_eq!(RememberedSize::read(&path), Some(final_size));
    assert!(
        !temp.path().join("config.toml").exists(),
        "discard does not save edits"
    );
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn samples_only_stable_visible_normal_bounds(cx: &mut gpui::TestAppContext) {
    use gpui::WindowVisibility;

    let temp = tempfile::tempdir().unwrap();
    let runtime = size_fixture_runtime(temp.path());
    let path = runtime.window_size_path();
    let latest = Rc::new(SizeObservation::default());
    let observed = Rc::clone(&latest);
    cx.update(StudioRoot::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| observed.open_studio(runtime, false, window, cx));
    let expected = RememberedSize {
        width: 1200.,
        height: 700.,
    };
    cx.simulate_resize(size(px(expected.width), px(expected.height)));
    assert!(latest.pending.get());
    assert_eq!(latest.latest.get(), None);
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
    });
    cx.run_until_parked();
    assert_eq!(latest.latest.get(), Some(expected));
    assert!(!path.exists(), "resize must not write to disk");

    // Geometry can arrive before the fullscreen state notification.
    cx.simulate_resize(size(px(1500.), px(800.)));
    assert!(latest.pending.get());
    assert_eq!(latest.latest.get(), Some(expected));
    cx.update(|window, _| {
        window.toggle_fullscreen();
        assert!(window.is_fullscreen());
    });
    // A Close before the frame must not retain fullscreen geometry.
    assert!(cx.simulate_close());
    assert_eq!(latest.latest.get(), Some(expected));
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
        window.toggle_fullscreen();
    });
    cx.run_until_parked();
    assert_eq!(latest.latest.get(), Some(expected));

    cx.simulate_visibility_change(WindowVisibility::Hidden);
    cx.run_until_parked();
    cx.simulate_resize(size(px(1500.), px(800.)));
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
    });
    cx.run_until_parked();
    assert_eq!(latest.latest.get(), Some(expected));

    RememberedSize::save(&path, latest.latest.get());
    let saved = RememberedSize::read(&path).expect("restore the last visible size");
    assert_eq!(saved, expected);
    cx.update(|_, app| {
        let requested = size(px(expected.width), px(expected.height));
        let display = app
            .primary_display()
            .expect("test display")
            .visible_bounds();
        let restored = startup_bounds(Some(display), Some(saved)).get_bounds();
        assert_eq!(restored.size, requested);
        assert_eq!(restored.center(), display.center());
    });
    assert!(!temp.path().join("studio-preferences.json").exists());

    // Windows can deliver a restored resize before it reports visibility.
    cx.simulate_visibility_change(WindowVisibility::Visible);
    assert!(latest.pending.get());
    cx.update(|window, app| {
        assert!(window.simulate_next_frame(app) > 0);
    });
    assert_eq!(
        latest.latest.get(),
        Some(RememberedSize {
            width: 1500.,
            height: 800.
        })
    );
}
