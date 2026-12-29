// The veil covers only the outgoing rail and canvas, not the dialog layer.
fn veil_alpha(
    cx: &mut gpui::VisualTestContext,
    background: gpui::Hsla,
    rail: gpui::Hsla,
) -> [f32; 2] {
    let frame = cx.debug_bounds("studio-frame").unwrap();
    let sidebar = cx.debug_bounds("studio-rail").unwrap();
    let mut canvas = frame;
    canvas.origin.x = sidebar.right();
    canvas.size.width -= sidebar.size.width;
    cx.update(|window, _| {
        let quads = window.painted_quads();
        [(canvas, background), (sidebar, rail)].map(|(area, previous)| {
            let bounds = area.scale(window.scale_factor());
            quads
                .iter()
                .filter(|quad| quad.bounds == bounds)
                .filter_map(|quad| quad.background.as_solid())
                .find(|color| color.a < 1. && previous.opacity(color.a) == *color)
                .map_or(0., |color| color.a)
        })
    })
}

#[gpui::test]
fn theme_motion_picker_preview_enters_once_and_cancel_restores_the_palette(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    advance_motion(cx, 600);
    let original = cx.update(|_, app| Theme::global(app).theme_name().clone());
    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Tokyo Night");
    click(cx, "style-option-Tokyo Night");
    assert_eq!(
        cx.update(|_, app| theme::active_palette(app).to_owned()),
        "Tokyo Night"
    );
    assert!(cx.debug_bounds("studio-theme-crossfade").is_some());
    let top = |cx: &mut gpui::VisualTestContext| cx.debug_bounds("apply-style").unwrap().top();
    let start = top(cx);
    advance_motion(cx, 32);
    let halfway = top(cx);
    advance_motion(cx, 148);
    assert!(start > halfway && halfway > top(cx));
    assert!(cx.debug_bounds("studio-theme-crossfade").is_none());
    click(cx, "cancel-style");
    assert!(cx.debug_bounds("apply-style").is_none());
    cx.update(|_, app| assert_eq!(Theme::global(app).theme_name(), &original));
    assert!(cx.debug_bounds("studio-theme-crossfade").is_some());
    advance_motion(cx, 180);
    assert!(cx.debug_bounds("studio-theme-crossfade").is_none());
}

#[gpui::test]
fn theme_motion_updates_the_palette_before_fading_the_previous_surfaces(cx: &mut TestAppContext) {
    use appearance::DarkTheme;
    use gpui_component::ThemeMode;
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    cx.update(|app| app.set_global(Style::default().with_language(Language::En)));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    advance_motion(cx, 1100);
    assert!(cx.debug_bounds("studio-theme-crossfade").is_none());
    for reduced in [false, true] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.reduce_motion = reduced;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        for (mode, palette) in [
            (ThemeMode::Light, None),
            (ThemeMode::Dark, None),
            (ThemeMode::Dark, Some(DarkTheme::EverforestDark)),
            (ThemeMode::Dark, Some(DarkTheme::TokyoNight)),
            (ThemeMode::Dark, Some(DarkTheme::FlexokiDark)),
        ] {
            let (background, rail) =
                cx.update(|_, app| (app.theme().background, theme::rail_surface(app)));
            if let Some(palette) = palette {
                // Isolate the veil from the picker popup's own animation and focus callbacks.
                studio.update_in(cx, |studio, window, app| {
                    let mut style = Style::current(app);
                    style.dark_theme = palette;
                    studio.change_style(style, window, app);
                });
                cx.run_until_parked();
            } else {
                click(cx, "studio-theme");
            }
            cx.update(|_, app| {
                assert_eq!(Theme::global(app).mode, mode);
                assert_eq!(app.reduce_motion(), reduced);
                if let Some(palette) = palette {
                    let name = palette.theme_name().unwrap();
                    assert_eq!(Theme::global(app).theme_name().as_ref(), name);
                    assert_eq!(theme::active_palette(app), name);
                    assert_eq!(Style::current(app).dark_theme.theme_name(), Some(name));
                }
            });
            if !reduced {
                assert_eq!(
                    cx.debug_bounds("studio-theme-crossfade"),
                    cx.debug_bounds("studio-frame")
                );
                let start = veil_alpha(cx, background, rail);
                assert_eq!(start, [0.85; 2]);
                assert!(advance_motion(cx, 90) > 0);
                let moving = veil_alpha(cx, background, rail);
                assert!(moving[0] > 0. && moving[0] < start[0]);
                assert_eq!(moving[0], moving[1]);
                advance_motion(cx, 90);
            }
            assert!(cx.debug_bounds("studio-theme-crossfade").is_none());
            assert_eq!(veil_alpha(cx, background, rail), [0.; 2]);
            assert_eq!(
                advance_motion(cx, 32),
                0,
                "{mode:?}: {palette:?}, reduced={reduced}"
            );
        }
    }
}
