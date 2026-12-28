use super::*;
use WindowSizePreset::{Compact, Large, Standard};

fn bounds(width: f32, height: f32) -> Bounds<Pixels> {
    // Includes a negative monitor origin and a taskbar at the top.
    Bounds::new(point(px(-1850.), px(36.)), size(px(width), px(height)))
}

#[test]
fn three_named_sizes_use_the_same_logical_geometry_as_the_studio_layout_suites() {
    assert_eq!(logical(Compact), size(px(960.), px(560.)));
    assert_eq!(logical(Standard), size(px(1280.), px(720.)));
    assert_eq!(logical(Large), size(px(1600.), px(900.)));
    assert_eq!(WindowSizePreset::default(), Standard);
}

#[test]
fn chooses_the_preferred_or_next_smaller_complete_preset_and_centers_it() {
    for (requested, work, expected) in [
        (Large, bounds(1920., 1040.), Large),
        (Standard, bounds(1920., 1040.), Standard),
        (Compact, bounds(1920., 1040.), Compact),
        (Large, bounds(1920. / 1.25, 1040. / 1.25), Standard),
        (Large, bounds(1920. / 1.5, 1040. / 1.5), Compact),
        (Standard, bounds(1366., 728.), Compact),
    ] {
        let b = startup_bounds(Some(work), requested).get_bounds();
        assert_eq!(b.size, logical(expected));
        assert_eq!(b.center(), work.center());
    }
    // Exactly fitting the budget is valid; a one-pixel height deficit
    // chooses a smaller whole preset instead of retaining only one axis.
    assert_eq!(fitted(Large, Some(logical(Large))), logical(Large));
    assert_eq!(
        fitted(Large, Some(size(px(1920.), px(899.)))),
        logical(Standard)
    );
    assert_eq!(
        fitted(Large, Some(size(px(1279.), px(1000.)))),
        logical(Compact)
    );
}

#[test]
fn actual_frame_is_subtracted_in_physical_pixels_before_fractional_dpi_rounding() {
    for (dpi, frame) in [(120, 84), (144, 97), (168, 114)] {
        let physical = 960 * dpi as i32 / 96;
        assert_eq!(from_physical(physical + frame, frame, dpi), px(960.));
        assert_eq!(from_physical(physical + frame - 1, frame, dpi), px(959.));
    }
}

#[test]
fn tiny_or_unknown_monitor_cannot_force_the_window_to_be_larger_than_the_screen() {
    let small = bounds(1366. / 1.5, 728. / 1.5);
    let actual = startup_bounds(Some(small), Standard).get_bounds().size;
    assert_eq!(actual, size(px(894.), px(437.)));
    for preference in [Compact, Standard, Large] {
        assert_eq!(fitted(preference, None), logical(Compact));
        assert_eq!(
            fitted(
                preference,
                Some(client_budget(size(px(1.), px(1.)), FRAME_ALLOWANCE))
            ),
            size(px(1.), px(1.))
        );
        // A short screen need not stretch Compact horizontally to arbitrary widths.
        assert_eq!(
            fitted(preference, Some(size(px(1400.), px(450.)))),
            size(px(960.), px(450.))
        );
    }
    // The preferred enum is not mutated, so returning to this monitor restores it.
    assert_eq!(
        startup_bounds(Some(bounds(2560., 1400.)), Large)
            .get_bounds()
            .size,
        logical(Large)
    );
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn active_previews_and_tray_restore_reapply_the_preference_without_claiming_free_resize(
    cx: &mut gpui::TestAppContext,
) {
    use crate::root::StudioRoot;
    use gpui::WindowVisibility;
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_desktop::runtime::DesktopRuntime;
    let home = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(StudioRoot::init_kit);
    let (_, visual) = cx.add_window_view(|window, cx| {
        observe_presets(window, cx, true);
        StudioRoot::in_kit(runtime, true, window, cx)
    });
    let actual = |v: &mut gpui::VisualTestContext| v.update(|w, _| w.bounds().size);
    assert_eq!(actual(visual), logical(Standard));
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = Compact;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(Compact));
    visual.simulate_visibility_change(WindowVisibility::Hidden);
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = Large;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(
        actual(visual),
        logical(Compact),
        "hidden window is not resized/shown"
    );
    visual.simulate_visibility_change(WindowVisibility::Visible);
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(Large));
    // Change only the usable area on the same GPUI window at the same DPI:
    // without a bounds/display event the taskbar broadcast must still refit.
    let before = visual.update(|window, _| (window.window_handle(), window.scale_factor()));
    for (work, expected) in [
        (bounds(1920., 930.), Standard),
        (bounds(1920., 1040.), Large),
    ] {
        visual.update(|_, app| {
            app.set_global(TestWorkArea(work));
            notify_work_area_changed(app);
        });
        visual.run_until_parked();
        assert_eq!(actual(visual), logical(expected));
        assert_eq!(
            visual.update(|_, app| Style::current(app).window_size),
            Large
        );
    }
    assert_eq!(
        visual.update(|window, _| (window.window_handle(), window.scale_factor())),
        before
    );
    visual.simulate_resize(size(px(1100.), px(680.)));
    visual.run_until_parked();
    assert_eq!(
        visual.update(|_, app| Style::current(app).window_size),
        Large
    );
    assert!(!home.path().join("studio-window-size.json").exists());
    assert!(
        !home.path().join("studio-preferences.json").exists(),
        "preview does not save"
    );
}

#[cfg(feature = "gpui-ui-test")]
#[gpui::test]
fn compositor_geometry_is_authoritative_until_the_user_changes_the_preset(
    cx: &mut gpui::TestAppContext,
) {
    use crate::root::StudioRoot;
    use gpui::WindowVisibility;
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_desktop::runtime::DesktopRuntime;

    let home = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(StudioRoot::init_kit);
    let (_, visual) = cx.add_window_view(|window, cx| {
        observe_with_reflow(window, cx, true, Reflow::CompositorManaged);
        StudioRoot::in_kit(runtime, true, window, cx)
    });

    let compositor_size = size(px(1024.), px(640.));
    visual.simulate_resize(compositor_size);
    visual.run_until_parked();
    let actual = |v: &mut gpui::VisualTestContext| v.update(|w, _| w.bounds().size);
    assert_eq!(actual(visual), compositor_size);

    // The same preference must not override a compositor's geometry when the
    // usable display area changes, focus remaps, or another style is previewed.
    visual.update(|_, app| {
        app.set_global(TestWorkArea(bounds(1920., 1040.)));
        notify_work_area_changed(app);
        let mut style = Style::current(app);
        style.size = 18;
        app.set_global(style);
    });
    visual.simulate_visibility_change(WindowVisibility::Hidden);
    visual.simulate_visibility_change(WindowVisibility::Visible);
    visual.run_until_parked();
    assert_eq!(actual(visual), compositor_size);
    assert_eq!(
        visual.update(|_, app| Style::current(app).window_size),
        Standard
    );

    for preference in [Compact, Standard] {
        visual.update(|_, app| {
            let mut style = Style::current(app);
            style.window_size = preference;
            app.set_global(style);
        });
        visual.run_until_parked();
        assert_eq!(actual(visual), logical(preference));
    }
    assert!(!home.path().join("studio-preferences.json").exists());
}
