use super::*;
use WindowSizePreset::{ExtraLarge, Large, Standard};

fn bounds(width: f32, height: f32) -> Bounds<Pixels> {
    // Includes a negative monitor origin and a taskbar at the top.
    Bounds::new(point(px(-1850.), px(36.)), size(px(width), px(height)))
}

#[test]
fn three_named_sizes_and_internal_fallback_use_expected_logical_geometry() {
    assert_eq!(SCREEN_FALLBACK, size(px(960.), px(560.)));
    assert_eq!(logical(Standard), size(px(1280.), px(720.)));
    assert_eq!(logical(Large), size(px(1600.), px(900.)));
    assert_eq!(logical(ExtraLarge), size(px(1920.), px(1080.)));
    assert_eq!(WindowSizePreset::default(), Large);
    for preset in WindowSizePreset::ALL {
        let (width, height) = preset.dimensions();
        assert_eq!(u32::from(width) * 9, u32::from(height) * 16);
    }
}

#[test]
fn chooses_the_preferred_or_next_smaller_complete_preset_and_centers_it() {
    for (requested, work, expected) in [
        (Large, bounds(1920., 1040.), logical(Large)),
        (Standard, bounds(1920., 1040.), logical(Standard)),
        (Large, bounds(1920. / 1.25, 1040. / 1.25), logical(Standard)),
        (Large, bounds(1920. / 1.5, 1040. / 1.5), SCREEN_FALLBACK),
        (Standard, bounds(1366., 728.), SCREEN_FALLBACK),
        (Standard, bounds(1024., 768.), SCREEN_FALLBACK),
        (ExtraLarge, bounds(1920., 1040.), logical(Large)),
        (ExtraLarge, bounds(2560., 1400.), logical(ExtraLarge)),
        (ExtraLarge, bounds(3840. / 2., 2160. / 2.), logical(Large)),
        (
            ExtraLarge,
            bounds(3840. / 1.5, 2160. / 1.5),
            logical(ExtraLarge),
        ),
    ] {
        let b = startup_bounds(Some(work), requested).get_bounds();
        assert_eq!(b.size, expected);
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
        SCREEN_FALLBACK
    );
}

#[test]
fn actual_frame_is_subtracted_in_physical_pixels_before_fractional_dpi_rounding() {
    for (dpi, frame) in [(120, 84), (144, 97), (168, 114)] {
        let physical = 960 * dpi as i32 / 96;
        assert_eq!(from_physical(physical + frame, frame, dpi), px(960.));
        assert_eq!(from_physical(physical + frame - 1, frame, dpi), px(959.));
        let width = 1920 * dpi as i32 / 96;
        let height = 1080 * dpi as i32 / 96;
        let budget = |dx, dy| {
            Some(size(
                from_physical(width + frame + dx, frame, dpi),
                from_physical(height + frame + dy, frame, dpi),
            ))
        };
        assert!(WindowSizeAvailability::from_client_budget(budget(0, 0)).fits(ExtraLarge));
        assert!(!WindowSizeAvailability::from_client_budget(budget(-1, 0)).offers(ExtraLarge));
        assert!(!WindowSizeAvailability::from_client_budget(budget(0, -1)).offers(ExtraLarge));
    }
}

#[test]
fn tiny_or_unknown_monitor_cannot_force_the_window_to_be_larger_than_the_screen() {
    let small = bounds(1366. / 1.5, 728. / 1.5);
    let actual = startup_bounds(Some(small), Standard).get_bounds().size;
    assert_eq!(actual, size(px(894.), px(437.)));
    for preference in WindowSizePreset::ALL {
        assert_eq!(fitted(preference, None), SCREEN_FALLBACK);
        assert_eq!(
            fitted(
                preference,
                Some(client_budget(size(px(1.), px(1.)), FRAME_ALLOWANCE))
            ),
            size(px(1.), px(1.))
        );
        // A short screen need not stretch the fallback horizontally to arbitrary widths.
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
    cx.update(|app| {
        StudioRoot::init_kit(app);
        let mut style = Style::current(app);
        style.window_size = Standard;
        app.set_global(style);
        app.set_global(TestWorkArea(bounds(2560., 1440.)));
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        observe_presets(window, cx, true);
        StudioRoot::in_kit(runtime, true, window, cx)
    });
    let actual = |v: &mut gpui::VisualTestContext| v.update(|w, _| w.bounds().size);
    assert_eq!(actual(visual), logical(Standard));
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = Large;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(Large));
    visual.simulate_visibility_change(WindowVisibility::Hidden);
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = Standard;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(
        actual(visual),
        logical(Large),
        "hidden window is not resized/shown"
    );
    visual.simulate_visibility_change(WindowVisibility::Visible);
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(Standard));
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = Large;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(Large));
    // Change only the usable area on the same GPUI window at the same DPI:
    // without a bounds/display event the taskbar broadcast must still refit.
    let before = visual.update(|window, _| (window.window_handle(), window.scale_factor()));
    visual.update(|_, app| {
        let mut style = Style::current(app);
        style.window_size = ExtraLarge;
        app.set_global(style);
    });
    visual.run_until_parked();
    assert_eq!(actual(visual), logical(ExtraLarge));
    for (work, expected, available) in [
        (
            bounds(1920., 1040.),
            logical(Large),
            WindowSizeAvailability::Fits(Large),
        ),
        (
            bounds(1600., 900.),
            logical(Standard),
            WindowSizeAvailability::Fits(Standard),
        ),
        (
            bounds(1024., 768.),
            SCREEN_FALLBACK,
            WindowSizeAvailability::BelowStandard,
        ),
        (
            bounds(2560., 1440.),
            logical(ExtraLarge),
            WindowSizeAvailability::Fits(ExtraLarge),
        ),
    ] {
        visual.update(|_, app| {
            app.set_global(TestWorkArea(work));
            notify_work_area_changed(app);
        });
        visual.run_until_parked();
        assert_eq!(actual(visual), expected);
        assert_eq!(
            visual.update(|_, app| Style::current(app).window_size),
            ExtraLarge
        );
        assert_eq!(
            visual.update(|_, app| WindowSizeAvailability::current(app)),
            available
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
        ExtraLarge
    );
    // Losing the measured work area must not advertise fit from an estimated
    // GPUI display. The user's preferred size is still unchanged.
    visual.update(|_, app| {
        app.remove_global::<TestWorkArea>();
        notify_work_area_changed(app);
    });
    visual.run_until_parked();
    assert_eq!(
        visual.update(|_, app| WindowSizeAvailability::current(app)),
        WindowSizeAvailability::Unknown
    );
    assert_eq!(
        visual.update(|_, app| Style::current(app).window_size),
        ExtraLarge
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
    cx.update(|app| {
        StudioRoot::init_kit(app);
        let mut style = Style::current(app);
        style.window_size = Standard;
        app.set_global(style);
    });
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
        app.set_global(TestWorkArea(bounds(2560., 1440.)));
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

    assert_eq!(
        visual.update(|_, app| WindowSizeAvailability::current(app)),
        WindowSizeAvailability::Fits(ExtraLarge)
    );
    for preference in [ExtraLarge, Large, Standard] {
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
