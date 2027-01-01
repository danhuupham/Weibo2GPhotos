#[gpui::test]
fn saved_profile_keeps_destination_draft_and_focus_through_refresh(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use w2g_studio_core::preferences::{Language, Style};
    const ALBUM: &str = "Binding fixture";
    const DESTINATION: &str = "fixture-destination";
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("open unbound Profile");
    cx.simulate_resize(size(px(960.), px(560.)));
    click_cover_control(cx, "album-stage-1");
    cx.simulate_accessibility_activation();
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), -scroll.max_offset().y));
    draw_album_frame(cx);
    let destination_focus =
        albums.read_with(cx, |pane, app| pane.destination.read(app).focus_handle(app));
    cx.update(|window, app| destination_focus.focus(window, app));
    cx.simulate_input(DESTINATION);
    draw_album_frame(cx);
    let before = (scroll.offset(), scroll.max_offset());
    assert!(before.0.y < px(0.), "scrolled Profile binding form");
    albums.read_with(cx, |pane, app| {
        assert_eq!(
            pane.destination.read(app).value(),
            DESTINATION,
            "typed into the visible field"
        );
    });
    assert!(cx.update(|window, _| destination_focus.is_focused(window)));
    let db_token = w2g_db::db_version_token(&db_path);

    albums.update_in(cx, AlbumsPane::refresh);
    draw_album_frame(cx);
    let mut saw_roster_read = false;
    let mut saw_binding_read = false;
    for _ in 0..256 {
        let (roster_pending, binding_pending) = albums.read_with(cx, |pane, app| {
            assert_eq!(pane.selected.as_deref(), Some(ALBUM));
            assert_eq!(pane.destination.read(app).value(), DESTINATION);
            assert!(pane.confirmation.is_none() && !pane.writing);
            assert!(pane.covers.focused.primary_id.is_none());
            (pane.loading, pane.covers.loading)
        });
        let tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("Profile accessibility tree");
        let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse tree");
        let nodes = tree["nodes"].as_object().expect("accessibility nodes");
        assert!(
            nodes.values().any(|node| {
                node["aria"]["role"] == "TextInput"
                    && node["aria"]["label"] == "Google Photos album ID"
                    && node["aria"]["value"] == DESTINATION
            }),
            "retain rendered destination input and unsaved text (roster_pending={roster_pending}, binding_pending={binding_pending})"
        );
        let review_id = format!("{:?}", ElementId::from("review-binding"));
        let review = nodes
            .values()
            .find(|node| node["element_id"] == review_id && node["aria"]["role"] == "Button")
            .expect("retain Review destination control");
        let refreshing = roster_pending || binding_pending;
        assert_eq!(
            review["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "Click")),
            !refreshing,
            "enable review only when both reads finish"
        );
        let status_id = format!("{:?}", ElementId::from("album-binding-refresh"));
        assert_eq!(
            nodes.values().any(|node| {
                node["element_id"] == status_id
                    && node["aria"]["role"] == "Status"
                    && node["aria"]["label"] == "Reading saved destination…"
            }),
            refreshing,
            "announce the local read without moving controls"
        );
        assert_eq!((scroll.offset(), scroll.max_offset()), before);
        assert!(cx.update(|window, _| destination_focus.is_focused(window)));
        saw_roster_read |= roster_pending;
        saw_binding_read |= binding_pending;
        if !roster_pending && !binding_pending {
            break;
        }
        assert!(clock.tick(), "refresh must still be runnable");
        draw_album_frame(cx);
    }
    assert!(saw_roster_read && saw_binding_read, "sample both reads");
    albums.read_with(cx, |pane, _| {
        assert!(!pane.loading && !pane.covers.loading, "refresh settled");
        assert!(pane.covers.focus_error.is_none());
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    press_enter(cx, &Keystroke::parse("enter").expect("enter"));
    albums.read_with(cx, |pane, _| {
        assert!(
            matches!(
                &pane.confirmation,
                Some(Confirmation::Bind { name, destination, .. })
                    if name == ALBUM && destination == DESTINATION
            ),
            "the retained draft still opens the exact local review"
        );
    });
    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, app| {
        assert!(pane.confirmation.is_none() && !pane.writing);
        assert_eq!(pane.destination.read(app).value(), DESTINATION);
    });
    assert!(cx.update(|window, app| albums.read(app).bind_focus.is_focused(window)));
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn copying_album_title_confirms_in_place_without_changing_selection_or_binding(
    cx: &mut TestAppContext,
) {
    const ALBUM: &str = "Tên album thử nghiệm";
    let (_home, db, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("isolated profile");
    click_cover_control(cx, "album-stage-1");
    cx.simulate_resize(size(px(1600.), px(1200.)));
    cx.run_until_parked();
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), -scroll.max_offset().y));
    draw_album_frame(cx);
    let token = w2g_db::db_version_token(&db);
    click_cover_control(cx, "copy-cover-album-name");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard()?.text())
            .as_deref(),
        Some(ALBUM)
    );
    assert!(cx.debug_bounds("studio-notice-albums").is_some());
    assert!(cx.debug_bounds("album-profile-notice").is_none());
    assert_eq!(
        albums
            .read_with(cx, |pane, _| pane.selected.clone())
            .as_deref(),
        Some(ALBUM)
    );
    assert_eq!(w2g_db::db_version_token(&db), token);
}

#[gpui::test]
fn cover_apply_and_refresh_feedback_keep_gallery_geometry(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    for (language, text_size) in [(Language::En, 14), (Language::Vi, 18)] {
        cx.update(|app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = text_size;
            style.reduce_motion = true;
            app.set_global(style);
        });
        assert!(
            check_cover_apply_geometry(cx, text_size).is_some(),
            "{language:?} {text_size}px fixture"
        );
    }
}

#[gpui::test]
fn local_cover_pick_uses_floating_receipt_without_moving_gallery_or_footer(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::preferences::{Language, Style};

    const ALBUM: &str = "Bộ ảnh kiểm thử chọn bìa";
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (_home, db, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("isolated Albums pane");
    seed_cover_sheet_candidates(&db, ALBUM, &albums, cx).expect("synthetic cover candidates");
    cx.simulate_resize(size(px(640.), px(480.)));
    cx.run_until_parked();
    assert_eq!(cx.update(|window, _| window.rem_size()), px(18.));

    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("cover viewport");
    let tile = cx
        .debug_bounds("cover-candidate-1")
        .expect("first candidate");
    assert_eq!(tile.intersect(&stage), tile, "the pick must be visible");
    let selectors = [
        "album-stage-content",
        "album-cover-actions",
        "cover-this-album",
        "apply-covers",
        "cover-candidate-12",
    ];
    let before = selectors.map(|id| cx.debug_bounds(id).expect("layout before pick"));
    assert!(cx.debug_bounds("cover-feedback-body").is_none());
    click_cover_control(cx, "cover-candidate-1");
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    assert!(
        cx.debug_bounds("cover-feedback-body").is_none(),
        "a saved pick is not a permanent footer message"
    );
    let receipt = cx
        .debug_bounds("studio-notice-cover")
        .expect("floating local pick receipt");
    let apply = cx.debug_bounds("apply-covers").expect("Apply action");
    let viewport = cx
        .debug_bounds("studio-notice-viewport")
        .expect("notice viewport");
    assert_eq!(
        receipt.intersect(&viewport),
        receipt,
        "entire receipt fits: {receipt:?} in {viewport:?}"
    );
    let pager = cover_page_button(cx, "next").bounds();
    assert!(
        pager.bottom() <= viewport.top(),
        "pager stays outside the receipt hit-test area"
    );
    assert!(receipt.bottom() < apply.top());
    for (id, old) in selectors.into_iter().zip(before) {
        assert_eq!(cx.debug_bounds(id), Some(old), "receipt shifted {id}");
    }
}

type CoverGeometry = (
    Vec<gpui::Bounds<gpui::Pixels>>,
    gpui::Point<gpui::Pixels>,
    usize,
    Option<i32>,
);

fn cover_geometry(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
) -> Option<CoverGeometry> {
    let bounds = [
        "album-roster-row-0",
        "album-stage-content",
        "cover-candidate-19",
        "cover-candidate-24",
        "cover-binding",
        "cover-this-album",
        "apply-covers",
        "cover-feedback-zone",
    ]
    .into_iter()
    .map(|selector| cx.debug_bounds(selector))
    .collect::<Option<Vec<_>>>()?;
    let (scroll, page, target) = albums.read_with(cx, |pane, _| {
        (
            pane.stage_scroll.offset(),
            pane.covers.page,
            pane.covers.target,
        )
    });
    Some((bounds, scroll, page, target))
}

fn check_cover_apply_geometry(cx: &mut TestAppContext, text_size: u8) -> Option<()> {
    const ALBUM: &str = "Bộ ảnh kiểm thử chọn bìa";
    let (_home, db_path, albums, cx) = open_cover_fixture(cx, &[(ALBUM, "222222")]).ok()?;
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).ok()?;
    let db = w2g_db::SyncDatabase::open(&db_path).ok()?;
    db.albums.set_cover_pick("222222", "cover-pid-01").ok()?;
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let rem = cx.update(|window, _| window.rem_size());
    assert_eq!(rem, px(f32::from(text_size)), "actual Kit text scale");
    click_cover_page(cx, "next");
    let gallery_focus = cover_test_focus(
        cx,
        &[
            "cover-target-0",
            "prev",
            "cover-jump-saved",
            "cover-candidate-19",
        ],
    )?;
    let footer_focus = cover_test_focus(cx, &["cover-force", "apply-covers"])?;
    // Keep the destination-specific accessible name even with the compact label.
    let expected = cx.update(|_, app| {
        w2g_studio_core::preferences::Style::current(app)
            .language
            .translate("Apply to Google Photos…")
    });
    let tree = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
    assert!(
        tree["nodes"].as_object()?.values().any(|node| {
            node["aria"]["role"] == "Button"
                && node["aria"]["label"] == expected
                && node["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("apply-covers"))
        }),
        "the Apply button names its Google Photos destination"
    );
    assert!(accessibility_gallery_buttons(cx)? >= 4);
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), -scroll.max_offset().y.min(px(12.))));
    draw_album_frame(cx);
    let before = cover_geometry(&albums, cx)?;
    let first_album = cx.debug_bounds("album-roster-row-0")?;
    let roster_footer = cx.debug_bounds("album-roster-footer")?;
    let stage_content = cx.debug_bounds("album-stage-content")?;
    let feedback = cx.debug_bounds("cover-feedback-zone")?;
    assert!(
        cx.debug_bounds("add-album")?.right() <= stage_content.left(),
        "keep the New button inside the roster"
    );
    assert!(
        first_album.bottom() <= roster_footer.top(),
        "keep the roster usable"
    );
    assert!(
        stage_content.bottom() <= feedback.top(),
        "keep cover feedback below the stage viewport"
    );
    assert_eq!(before.2, 1);
    let db_token = w2g_db::db_version_token(&db_path);
    let apply = albums.read_with(cx, |pane, _| pane.apply_cover_focus.clone());

    click_cover_control(cx, "apply-covers");
    assert!(cx.debug_bounds("album-confirm").is_some());
    assert_eq!(cover_geometry(&albums, cx)?, before, "opening Apply review");
    click_under_cover_review(cx)?;
    assert!(cx.update(|window, _| apply.is_focused(window)));
    assert_eq!(cover_geometry(&albums, cx)?, before, "backdrop cancel");
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
    click_cover_control(cx, "apply-covers");
    assert_eq!(accessibility_gallery_buttons(cx)?, 0);
    traverse_cover_review(cx, &albums, &gallery_focus, &footer_focus)?;
    reject_stale_gallery_actions(cx, &albums)?;
    assert_eq!(
        w2g_db::db_version_token(&db_path),
        db_token,
        "the overlay blocks picks"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    settle_closed_review(cx);
    assert!(cx.debug_bounds("album-confirm").is_none());
    assert!(
        cx.update(|window, _| apply.is_focused(window)),
        "Escape returns to Apply"
    );
    assert_eq!(cover_geometry(&albums, cx)?, before, "keyboard cancel");
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);

    check_cover_dispatch_outcomes(&albums, cx, &before)?;
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);

    check_cached_cover_warning(&albums, cx, &before)?;
    Some(())
}

fn check_cover_dispatch_outcomes(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
) -> Option<()> {
    let failure = "Synthetic maintenance lock is held. ".repeat(24);
    check_cover_dispatch_geometry(albums, cx, before, Err(failure))?;
    albums.update(cx, |pane, cx| {
        pane.covers.focus_error = Some("Synthetic candidate read error. ".repeat(24));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(&cover_geometry(albums, cx)?, before, "cached read failure");
    check_cover_dispatch_geometry(albums, cx, before, Ok("Started Apply Covers".into()))?;
    Some(())
}

fn cover_test_focus(
    cx: &mut VisualTestContext,
    selectors: &[&'static str],
) -> Option<Vec<gpui::FocusHandle>> {
    let handles: Vec<_> = selectors
        .iter()
        .map(|selector| {
            focus_control_without_click(cx, selector)?;
            cx.update(|window, app| window.focused(app))
        })
        .collect::<Option<_>>()?;
    assert!(
        handles
            .iter()
            .enumerate()
            .all(|(i, focus)| !handles[..i].contains(focus))
    );
    Some(handles)
}

fn accessibility_gallery_buttons(cx: &mut VisualTestContext) -> Option<usize> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
    Some(
        tree["nodes"]
            .as_object()?
            .values()
            .filter(|node| {
                node["aria"]["role"] == "Button"
                    && node["aria"]["on_action"]
                        .as_array()
                        .is_some_and(|actions| actions.iter().any(|action| action == "Click"))
                    && node["element_id"].as_str().is_some_and(|id| {
                        [
                            "cover-candidate:",
                            "cover-target",
                            "\"prev\"",
                            "\"next\"",
                            "cover-jump-saved",
                        ]
                        .iter()
                        .any(|kind| id.contains(kind))
                    })
            })
            .count(),
    )
}

fn traverse_cover_review(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
    gallery: &[gpui::FocusHandle],
    footer: &[gpui::FocusHandle],
) -> Option<()> {
    let cancel = albums.read_with(cx, |pane, _| pane.cancel_focus.clone());
    // The Kit modal owns both Tab directions, not just the gallery.
    let controls = cover_test_focus(cx, &["album-confirm-cancel", "album-confirm"])?;
    assert_eq!(controls[0], cancel);
    cx.simulate_keystrokes("tab");
    assert!(cx.update(|window, _| cancel.is_focused(window)));
    cx.simulate_keystrokes("shift-tab");
    assert!(cx.update(|window, _| controls[1].is_focused(window)));
    for _ in 0..8 {
        cx.simulate_keystrokes("tab");
        let focus = cx.update(|window, app| window.focused(app))?;
        assert!(controls.contains(&focus), "Tab remains inside the modal");
        assert!(
            !gallery.contains(&focus) && !footer.contains(&focus),
            "no underlying action receives focus"
        );
    }
    Some(())
}

fn reject_stale_gallery_actions(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
) -> Option<()> {
    albums.update_in(cx, |pane, window, cx| {
        let review = pane.confirmation.as_ref().map(Confirmation::review_id)?;
        let album = pane.covers.current()?;
        let cell = pane.covers.page_slice(album).2.first()?.clone();
        let slot = CoverSlotKey {
            album_num: album.album_num,
            start_year: album.start_year,
        };
        let target = pane.covers.target;
        pane.set_cover_page(0, cx);
        pane.set_cover_target(slot.start_year.saturating_add(1), cx);
        pane.pick_cover(cell, slot, window, cx);
        assert!(!pane.covers.picking);
        assert_eq!(pane.covers.page, 1);
        assert_eq!(pane.covers.target, target);
        assert_eq!(
            pane.confirmation.as_ref().map(Confirmation::review_id),
            Some(review)
        );
        Some(())
    })
}

fn settle_closed_review(cx: &mut VisualTestContext) {
    use gpui_component::WindowExt as _;
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    motion::tick(cx, 220);
}

fn click_under_cover_review(cx: &mut VisualTestContext) -> Option<()> {
    let dialog = cx.debug_bounds("dialog-0")?;
    let stage = cx.debug_bounds("album-stage-content")?;
    let mut points = [
        "cover-candidate-19",
        "cover-candidate-20",
        "cover-candidate-24",
        "cover-candidate-25",
        "cover-candidate-28",
    ]
    .into_iter()
    .filter_map(|tile| cx.debug_bounds(tile).map(|bounds| bounds.center()));
    let position = points.find(|point| stage.contains(point) && !dialog.contains(point))?;
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
    settle_closed_review(cx);
    assert!(
        cx.debug_bounds("album-confirm").is_none(),
        "the backdrop cancels Apply without picking the underlying tile"
    );
    Some(())
}

fn check_cover_dispatch_geometry(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
    result: Result<String, String>,
) -> Option<()> {
    let diagnostic = result.as_ref().err().cloned();
    let cached_warning = cx.debug_bounds("cover-cached-error").is_some();
    let apply = albums.read_with(cx, |pane, _| pane.apply_cover_focus.clone());
    let (send, receive) = async_channel::bounded(1);
    albums.update(cx, |pane, _| pane.covers.job_result = Some(receive));
    click_cover_control(cx, "apply-covers");
    click_cover_control(cx, "album-confirm");
    assert!(albums.read_with(cx, |pane, _| pane.covers.applying));
    assert!(
        !cx.update(|window, _| apply.is_focused(window)),
        "do not focus disabled Apply"
    );
    let pending = cx.debug_bounds("cover-job-pending")?;
    if cached_warning {
        let warning = cx.debug_bounds("cover-cached-error")?;
        let viewport = cx.debug_bounds("cover-feedback-viewport")?;
        let min_line_height = cx.update(|window, _| window.rem_size() * 1.25 + px(2.));
        assert!(
            viewport.size.height >= min_line_height,
            "single-line feedback must not clip while busy: {viewport:?} < {min_line_height:?}"
        );
        assert!(
            pending.bottom() <= warning.top(),
            "progress stays above the retained warning"
        );
    }
    assert_eq!(&cover_geometry(albums, cx)?, before, "dispatch pending");

    assert!(
        send.try_send(result).is_ok(),
        "provide the offline dispatch result"
    );
    cx.run_until_parked();
    assert!(!albums.read_with(cx, |pane, _| pane.covers.applying));
    assert!(cx.debug_bounds("cover-job-pending").is_none());
    assert_eq!(&cover_geometry(albums, cx)?, before, "settled result");
    assert!(
        cx.debug_bounds("studio-notice-cover").is_some(),
        "Google Photos command outcome is floating"
    );
    assert!(
        cx.debug_bounds("cover-job-notice").is_none(),
        "no duplicate footer receipt"
    );
    assert_eq!(
        cx.debug_bounds("cover-feedback-body").is_some(),
        cached_warning
    );
    check_cover_receipt_languages(cx, diagnostic.as_deref())?;
    if cached_warning {
        let scroll = albums.read_with(cx, |pane, _| pane.covers.feedback_scroll.clone());
        let viewport = cx.debug_bounds("cover-feedback-viewport")?;
        assert_eq!(scroll.bounds(), viewport);
        assert!(
            scroll.max_offset().y > px(0.),
            "long cached read error remains scrollable"
        );
        check_cover_feedback_scroll(albums, cx, before, &scroll, viewport)?;
    }
    click_cover_control(cx, "dismiss-studio-notice-cover");
    assert!(cx.debug_bounds("studio-notice-cover").is_none());
    Some(())
}

fn check_cover_receipt_languages(
    cx: &mut VisualTestContext,
    diagnostic: Option<&str>,
) -> Option<()> {
    use w2g_studio_core::preferences::{Language, Style};
    use w2g_studio_core::theme;

    let original = cx.update(|_, app| Style::current(app).language);
    let other = if original == Language::Vi {
        Language::En
    } else {
        Language::Vi
    };
    for language in [original, other, original] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
        });
        draw_album_frame(cx);
        let expected = diagnostic.unwrap_or(if language == Language::Vi {
            "Đã bắt đầu tác vụ cập nhật ảnh bìa trên Google Photos."
        } else {
            "Google Photos cover update started."
        });
        check_cover_feedback_announcement(cx, expected)?;
    }
    Some(())
}

fn check_cover_feedback_announcement(
    cx: &mut VisualTestContext,
    expected_message: &str,
) -> Option<()> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
    let nodes = tree["nodes"].as_object()?;
    assert_eq!(
        nodes
            .values()
            .filter(|node| {
                node["aria"]["role"] == "Status" && node["aria"]["label"] == expected_message
            })
            .count(),
        1,
        "show the complete and actionable result exactly once",
    );
    Some(())
}

fn check_cover_feedback_scroll(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
    scroll: &gpui::ScrollHandle,
    viewport: gpui::Bounds<gpui::Pixels>,
) -> Option<()> {
    let first_top = cx.debug_bounds("cover-cached-error")?.top();
    click_cover_control(cx, "cover-feedback");
    cx.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-12.))),
        ..Default::default()
    });
    draw_album_frame(cx);
    let wheel_top = cx.debug_bounds("cover-cached-error")?.top();
    assert!(wheel_top < first_top && scroll.offset().y < px(0.));
    assert_eq!(scroll.bounds(), viewport);
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "wheel stays in feedback"
    );

    cx.simulate_keystrokes("pagedown");
    draw_album_frame(cx);
    assert!(cx.debug_bounds("cover-cached-error")?.top() < wheel_top);
    assert_eq!(scroll.bounds(), viewport);
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "keys stay in feedback"
    );
    Some(())
}

fn check_cached_cover_warning(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
) -> Option<()> {
    assert!(cx.debug_bounds("cover-cached-error").is_some());
    let retry = albums.read_with(cx, |pane, _| pane.retry_cover_focus.clone());
    click_cover_control(cx, "cover-feedback");
    cx.simulate_keystrokes("tab");
    assert!(
        cx.update(|window, _| retry.is_focused(window)),
        "Tab reaches cached Retry"
    );
    press_enter(cx, &Keystroke::parse("enter").ok()?);
    assert!(cx.debug_bounds("cover-cached-error").is_none());
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "successful read-only retry"
    );
    Some(())
}

fn click_cover_control(cx: &mut VisualTestContext, selector: &'static str) {
    let clicked = cx
        .debug_bounds(selector)
        .map(|bounds| cx.simulate_click(bounds.center(), Modifiers::none()));
    assert!(clicked.is_some(), "expected visible {selector}");
    cx.run_until_parked();
}

fn press_enter(cx: &mut VisualTestContext, keystroke: &Keystroke) {
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent {
        keystroke: keystroke.clone(),
    });
    cx.run_until_parked();
}
