#[gpui::test]
fn keyboard_first_sync_runs_real_worker_and_persists_only_reviewed_profile(
    cx: &mut TestAppContext,
) {
    let result = keyboard_first_sync(cx, false);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn keyboard_save_shortcut_keeps_first_sync_journey_reachable(cx: &mut TestAppContext) {
    let result = keyboard_first_sync(cx, true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_preserves_roster_search_focus(cx: &mut TestAppContext) {
    let result =
        save_shortcut_from_control(cx, "TextInput", "Search titles, Han or Weibo UID", true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_preserves_stage_tab_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "Tab", "Profile", true);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_transfers_disabled_profile_action_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "Button", "Save profile", false);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn save_shortcut_transfers_disabled_roster_focus(cx: &mut TestAppContext) {
    let result = save_shortcut_from_control(cx, "List", "", false);
    assert!(result.is_ok(), "{result:?}");
}

fn save_shortcut_from_control(
    cx: &mut TestAppContext,
    role: &str,
    label: &str,
    keep_original: bool,
) -> TestResult {
    let _locale = locale::lock_component_locale_for_test();
    let fixture = JourneyFixture::new()?;
    let (root, cx) = cx.add_window_view(|window, cx| {
        StudioRoot::in_kit(fixture.runtime.clone(), true, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(1200.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("Studio root must be mounted")?;
    cx.simulate_keystrokes("alt-3");
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.albums.clone())
        .ok_or("Albums did not open with Alt+3")?;

    activate(cx, "New")?;
    tab_to(cx, "TextInput", "Album name")?;
    cx.simulate_input(FIRST);
    tab_to(
        cx,
        "TextInput",
        "Weibo UIDs (comma-separated, primary first)",
    )?;
    cx.simulate_input(SOURCE);
    if role == "List" {
        let focus = pane.read_with(cx, |pane, app| pane.roster.read(app).focus_handle(app));
        for _ in 0..96 {
            if cx.update(|window, _| focus.is_focused(window)) {
                break;
            }
            cx.simulate_keystrokes("tab");
        }
        if !cx.update(|window, _| focus.is_focused(window)) {
            return Err("Tab did not reach the mounted album roster".into());
        }
    } else {
        tab_to(cx, role, label)?;
    }
    let focus = pending_action_focus(cx, &pane, "ctrl-s", |pane| pane.writing, keep_original)?;
    wait_until(cx, "saved profile via shortcut", |cx| {
        Ok(pane.read_with(cx, |pane, _| {
            !pane.creating && !pane.writing && !pane.loading
        }))
    })?;
    require(
        cx.update(|window, _| focus.is_focused(window) && focus.is_rendered(window)),
        "Settled Save stole keyboard focus",
    )?;
    require(
        fixture.db.albums.album_num_for_name(FIRST)?.is_some(),
        "Shortcut must persist the new profile",
    )?;
    fixture.remote.assert_reads(&[]);
    fixture.remote.assert_sync_calls(&[])?;
    Ok(())
}
