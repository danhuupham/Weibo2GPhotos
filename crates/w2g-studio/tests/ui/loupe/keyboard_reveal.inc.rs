#[gpui::test]
fn loupe_keyboard_reveals_clipped_copy_buttons_without_scrolling_visible_rows(
    cx: &mut TestAppContext,
) {
    use w2g_studio_photos::test_support::{
        LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR, LOUPE_DETAILS_SELECTOR,
    };

    use w2g_studio_core::preferences::Style;

    // This fixture deliberately leaves the preview pending. Its skeleton pulse also
    // queues frames, which would obscure the focus listener's follow-up request.
    cx.update(|app| {
        let mut style = Style::current(app);
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    assert!(cx.update(|_, app| app.reduce_motion()));
    open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
    let panel = cx
        .debug_bounds(LOUPE_DETAILS_SELECTOR)
        .expect("compact scroll viewport");
    assert!(
        cx.debug_bounds(LOUPE_COPY_SELECTORS[0]).is_none(),
        "collapsed by default"
    );
    let (action, technical, copies) = pane.read_with(cx, |pane, _| {
        (
            pane.loupe_details_scroll.actions[1].clone(),
            pane.loupe_details_scroll.actions[2].clone(),
            pane.loupe_details_scroll.copies.clone(),
        )
    });
    let scroll = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.handle.clone());
    let initial_offset = scroll.offset();
    // This fixture has no cover slot: View album, Next, Close, then Open on Weibo.
    cx.simulate_keystrokes("tab tab tab tab");
    assert_focus_after_reveal_frame(cx, &action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR).expect("rendered detail control");
    assert_eq!(
        scroll.offset(),
        initial_offset,
        "already visible: do not scroll"
    );
    cx.simulate_keystrokes("tab");
    assert_focus_after_reveal_frame(cx, &technical);
    activate_focused_control(cx).unwrap();
    // Expansion now reveals the diagnostics. Scroll back to the post before
    // tabbing, so the first copy control really is outside the viewport.
    cx.simulate_event(gpui::ScrollEvent {
        position: panel.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), scroll.max_offset().y)),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    cx.run_until_parked();
    assert_eq!(scroll.offset(), initial_offset);
    let first = cx
        .debug_bounds(LOUPE_COPY_SELECTORS[0])
        .expect("expanded PID copy row");
    assert!(
        first.bottom() > panel.bottom(),
        "fixture must have a clipped copy row"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies) {
        cx.simulate_keystrokes("tab");
        assert_focus_after_reveal_frame(cx, expected);
        assert_detail_visible(cx, selector).expect("rendered detail control");
    }
    assert!(
        scroll.offset().y < initial_offset.y,
        "real arrow-free reveal scrolled the pane"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies).rev().skip(1) {
        cx.simulate_keystrokes("shift-tab");
        assert_focus_after_reveal_frame(cx, expected);
        assert_detail_visible(cx, selector).expect("rendered detail control");
    }
    cx.simulate_keystrokes("shift-tab");
    assert_focus_after_reveal_frame(cx, &technical);
    cx.simulate_keystrokes("shift-tab");
    assert_focus_after_reveal_frame(cx, &action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR).expect("rendered detail control");
    let revealed = scroll.offset();
    cx.simulate_keystrokes("shift-tab tab");
    assert_focus_after_reveal_frame(cx, &action);
    assert_eq!(
        scroll.offset(),
        revealed,
        "do not jump returning to a visible action"
    );
}

#[gpui::test]
fn loupe_step_from_copy_keeps_escape_live_when_new_detail_is_missing(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    let opener = open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
    let (dialog, media_key) = pane.read_with(cx, |pane, _| {
        (
            pane.loupe_focus.clone(),
            pane.loupe_details_scroll.copies[2].clone(),
        )
    });
    let [previous, next, close] = ["kbd:←", "kbd:→", "photos-loupe-close"]
        .map(|id| cx.debug_bounds(id).expect("compact Loupe navigation"));
    assert!(previous.right() < next.left() && next.right() < close.left());
    assert_eq!(previous.top(), next.top());
    // View album, Next, Close, Open on Weibo, Technical details, then all three Copy controls.
    cx.simulate_keystrokes("tab tab tab tab tab");
    activate_focused_control(cx).unwrap();
    cx.simulate_keystrokes("tab tab tab");
    assert_eq!(focused(cx).as_ref(), Some(&media_key));
    assert_detail_visible(cx, LOUPE_COPY_SELECTORS[2]).expect("rendered detail control");
    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&media_key),
        "a nonwrapping step cannot move focus"
    );
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    pane.read_with(cx, |pane, _| assert!(pane.loupe.detail.is_none()));
    assert_eq!(
        focused(cx).as_ref(),
        Some(&dialog),
        "unmounted copy control must not orphan focus"
    );
    cx.simulate_keystrokes("escape");
    pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
    assert_eq!(focused(cx).as_ref(), Some(&opener));
}

#[gpui::test]
fn loupe_busy_cover_keeps_escape_and_tab_without_applying_a_cover(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    let photo_db = temp.path().join("photo-fixture.sqlite3");
    let db = w2g_db::ReadOnlyPool::with_actor(&photo_db, "studio-loupe-cover-fixture");
    let (detail, slot) = db
        .query_photo_detail_with_cover_slot("100", "current-page")
        .expect("offline photo/cover query")
        .expect("persisted fixture photo");
    let slot = slot.expect("fixture has a locally eligible cover");
    let before = w2g_db::db_version_token(&photo_db);
    for tab_while_busy in [false, true] {
        let opener = open_first_tile(cx).expect("open first Inspect tile");
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.loupe.error = None;
            pane.loupe.detail = Some(detail.clone());
            pane.loupe.cover_slot = Some(slot.clone());
            cx.notify();
        });
        cx.run_until_parked();
        let (dialog, cover, weibo) = pane.read_with(cx, |pane, _| {
            (
                pane.loupe_focus.clone(),
                pane.loupe_details_scroll.actions[0].clone(),
                pane.loupe_details_scroll.actions[1].clone(),
            )
        });
        cx.simulate_keystrokes("tab tab tab tab");
        assert_eq!(focused(cx).as_ref(), Some(&cover));
        // Model the in-flight rendering transition, without activating the action.
        pane.update(cx, |pane, cx| {
            pane.loupe.cover_busy = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(focused(cx).as_ref(), Some(&cover));
        cx.update(|window, cx| {
            assert!(cover.is_rendered(window));
            assert!(dialog.contains_focused(window, cx));
        });
        if tab_while_busy {
            cx.simulate_keystrokes("tab");
            assert_eq!(
                focused(cx).as_ref(),
                Some(&weibo),
                "busy Cover is not a Tab stop"
            );
        }
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
        assert_eq!(focused(cx).as_ref(), Some(&opener));
    }
    assert_eq!(w2g_db::db_version_token(&photo_db), before);
}
