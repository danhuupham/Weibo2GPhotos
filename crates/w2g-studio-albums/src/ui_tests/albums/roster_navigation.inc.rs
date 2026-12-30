#[gpui::test]
fn roster_keyboard_highlight_and_confirmation_keep_the_dirty_profile(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    cx.update(|app| app.set_reduce_motion(true));
    let (_home, runtime) =
        preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.run_until_parked();
    let surface = cx.debug_bounds("album-roster-surface").unwrap();
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let bounds = surface.scale(window.scale_factor());
        let background = gpui_component::Theme::global(app).background;
        assert!(window.painted_quads().iter().any(|quad| {
            quad.bounds == bounds && quad.background.as_solid() == Some(background)
        }));
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("A synthetic".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved title", window, cx);
        pane.sync_roster(window, cx);
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
    let row = cx.debug_bounds("album-roster-row-0").unwrap();
    let content = cx.debug_bounds("album-roster-content-0").unwrap();
    assert_eq!(
        row.right() - content.right(),
        content.left() - row.left(),
        "the active row should not reserve a trailing checkmark slot"
    );
    for (key, row) in [("end", 1), ("home", 0), ("down", 1)] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        pane.read_with(cx, |pane, app| {
            assert_eq!(
                pane.roster.read(app).selected_index().map(|ix| ix.row),
                Some(row)
            );
            assert_eq!(pane.draft.name, "Unsaved title");
        });
    }
    assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
        == Some("A synthetic")
        && pane.is_dirty()));
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let active = row.scale(window.scale_factor());
        let tint = gpui_component::Theme::global(app).sidebar_accent;
        // GPUI splits a rounded fill into a square interior and corner strips
        // sharing the same bounds and color. Check the painted edge, not the
        // first matching quad (which can be the square interior).
        let shape = gpui_component::Theme::global(app).radius_full();
        assert!(
            window.painted_quads().iter().any(|quad| {
                quad.bounds == active
                    && quad.background.as_solid() == Some(tint)
                    && if shape == px(0.) {
                        quad.corner_radii.top_left.0 == 0.
                    } else {
                        quad.corner_radii.top_left.0 >= active.size.height.0 / 2.
                    }
            }),
            "the open album must retain its theme-shaped tint when the keyboard cursor moves"
        );
    });
    press_keyboard_key(cx, "enter").expect("review roster selection");
    assert!(pane.read_with(cx, |pane, _| matches!(
        pane.confirmation,
        Some(Confirmation::Discard { .. })
    )));
    let cancel = pane.read_with(cx, |pane, _| pane.cancel_focus.clone());
    assert!(cx.update(|window, _| cancel.is_focused(window)));
    press_keyboard_key(cx, "enter").expect("default Cancel");
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.draft.name == "Unsaved title"));

    let pressed = cx
        .debug_bounds("album-roster-row-0")
        .expect("original roster row")
        .center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.search
            .update(cx, |input, cx| input.set_value("987654", window, cx));
        pane.sync_roster(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("album-roster-row-0").is_none());
    assert!(cx.debug_bounds("album-roster-row-1").is_some());
    let replacement = cx
        .debug_bounds("album-roster-row-1")
        .expect("filtered replacement");
    assert!(
        replacement.contains(&pressed),
        "replacement occupies the pressed row"
    );
    cx.simulate_event(gpui::MouseUpEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("A synthetic")
        && pane.draft.name == "Unsaved title"));
    pane.update_in(cx, |pane, window, cx| {
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.simulate_keystrokes("down");
    press_keyboard_key(cx, "enter").expect("review filtered UID match");
    click_album_action(cx, "album-confirm").expect("discard only after confirmation");
    assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
        == Some("B synthetic")
        && !pane.is_dirty()));
    assert_eq!(observed.get_config_sync(), before);
}

fn assert_roster_draft_retained(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("A synthetic")
        && pane.is_dirty()
        && pane.draft.name == "Unsaved title"));
}

fn focus_second_roster_row(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    pane.update_in(cx, |pane, window, cx| {
        pane.sync_roster(window, cx);
        pane.roster.update(cx, |state, cx| {
            state.set_selected_index(Some(gpui_component::IndexPath::new(1)), window, cx);
            cx.notify();
        });
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
}

// Deliver the real List action without parking the app between the
// keyboard event and a route/overlay transition.
fn dispatch_roster_enter(window: &mut Window, app: &mut gpui::App) -> Option<()> {
    let keystroke = gpui::Keystroke::parse("enter").ok()?;
    let down = window.dispatch_event(
        gpui::PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }),
        app,
    );
    let up = window.dispatch_event(
        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
        app,
    );
    assert!(
        !down.propagate || !up.propagate,
        "actual roster confirmation was dispatched"
    );
    Some(())
}

#[gpui::test]
fn roster_held_and_deferred_actions_cannot_cross_workspace_or_modal_boundaries(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("A synthetic".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved title", window, cx);
    });
    focus_second_roster_row(&pane, cx);

    // Even the same title at the same physical row belongs to a new
    // visit after leaving and entering the workspace.
    let pressed = cx.debug_bounds("album-roster-row-1").unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    cx.update(|window, app| {
        let keystroke = gpui::Keystroke::parse("alt-1").expect("valid route key");
        window.dispatch_event(
            gpui::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        );
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            app,
        );
        assert!(window.last_input_was_keyboard());
        pane.update(app, |pane, cx| {
            pane.leave_workspace(cx);
            pane.enter_workspace();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("album-roster-row-1")
            .unwrap()
            .contains(&pressed)
    );
    cx.simulate_event(gpui::MouseUpEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    assert_roster_draft_retained(&pane, cx);

    focus_second_roster_row(&pane, cx);
    cx.update(|window, app| {
        dispatch_roster_enter(window, app).expect("actual roster confirmation");
        assert!(
            pane.read(app).confirmation.is_none(),
            "activation is deferred"
        );
        pane.update(app, |pane, cx| {
            pane.leave_workspace(cx);
            pane.enter_workspace();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert_roster_draft_retained(&pane, cx);

    focus_second_roster_row(&pane, cx);
    let before_review = pane.read_with(cx, |pane, _| pane.review_id);
    let overlay = cx.update(|window, app| {
        dispatch_roster_enter(window, app).expect("actual roster confirmation");
        assert!(
            pane.read(app).confirmation.is_none(),
            "activation is deferred"
        );
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Synthetic unrelated review")
                .entrance(DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    assert_roster_draft_retained(&pane, cx);
    assert_eq!(pane.read_with(cx, |pane, _| pane.review_id), before_review);
    assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
    cx.update(|window, app| window.close_dialog_by_id(overlay, app));
    cx.run_until_parked();

    // A new actual keyboard activation on this visit still works.
    focus_second_roster_row(&pane, cx);
    press_keyboard_key(cx, "enter").expect("fresh roster confirmation");
    assert!(pane.read_with(cx, |pane, _| matches!(
        pane.confirmation,
        Some(Confirmation::Discard { .. })
    )));
    click_album_action(cx, "album-roster-row-1").expect("dismiss over the requested row");
    assert!(cx.update(|window, app| pane.read(app).pane_focus.is_focused(window)));
    assert_roster_draft_retained(&pane, cx);
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
fn buried_same_domain_review_cannot_answer_until_it_owns_focus(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("Original profile", "123456"), ("Second profile", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Original profile".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved profile", window, cx);
        pane.show_album("Second profile".to_owned(), window, cx);
    });
    cx.run_until_parked();
    let review_id = pane.read_with(cx, |pane, _| {
        pane.confirmation.as_ref().unwrap().review_id()
    });
    let overlay = cx.update(|window, app| {
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Synthetic unrelated decision")
                .entrance(DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    let overlay_focus = cx.update(|window, app| window.focused(app));
    let overlay_focus = overlay_focus.expect("top dialog has focus");
    pane.update_in(cx, |pane, window, cx| {
        // Even a late focus transfer must not authorize a buried decision.
        pane.cancel_focus.focus(window, cx);
        assert!(pane.cancel_focus.is_focused(window));
        for accepted in [true, false] {
            pane.answer_rendered(review_id, accepted, window, cx);
            assert_eq!(
                pane.confirmation.as_ref().map(Confirmation::review_id),
                Some(review_id)
            );
            assert_eq!(pane.selected.as_deref(), Some("Original profile"));
            assert!(pane.is_dirty());
        }
        overlay_focus.focus(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| window.focused(app)),
        Some(overlay_focus)
    );
    cx.update(|window, app| window.close_dialog_by_id(overlay, app));
    cx.run_until_parked();
    click_album_action(cx, "album-confirm").expect("active review confirmation");
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("Second profile")
        && !pane.is_dirty()));
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
fn stale_discard_review_cannot_confirm_a_replacement(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) = preview_test_runtime(&[
        ("Original profile", "123456"),
        ("Second profile", "123457"),
        ("Third profile", "123458"),
    ])
    .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Original profile".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved profile", window, cx);
        pane.show_album("Second profile".to_owned(), window, cx);
        let old = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");
        pane.show_album("Third profile".to_owned(), window, cx);
        let replacement = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");

        assert_ne!(old, replacement);
        pane.answer_rendered(old, true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Original profile"));
        assert_eq!(pane.draft.name, "Unsaved profile");
        assert!(pane.is_dirty());
        assert!(pane.confirmation.is_some());

        pane.answer_rendered(replacement, false, window, cx);
        assert!(pane.confirmation.is_none());
        assert!(pane.is_dirty());

        pane.show_album("Third profile".to_owned(), window, cx);
        let current = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");
        pane.answer_rendered(current, true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Third profile"));
        assert!(!pane.is_dirty());
    });
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
async fn typed_album_edits_guard_navigation_and_preserve_original_values(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let result = check_edit_navigation(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

async fn check_edit_navigation(cx: &mut TestAppContext) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::TempDir::new()?;
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");
    save_config_doc(&cfg, &ConfigDocument::default())?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        cfg,
        db,
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    for (name, uid) in [("Bảo Lam", "123456"), ("Sora Lin", "987654")] {
        let draft = AlbumDraft {
            name: name.to_owned(),
            uids_text: uid.to_owned(),
            ..AlbumDraft::default()
        };
        runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    }
    let window = cx
        .update(|cx| {
            cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                cx.new(|cx| {
                    mount_album(window, cx, |window, cx| {
                        AlbumsPane::new(runtime, window, cx)
                    })
                })
            })
        })
        .await?;
    let window = TestAlbumWindow(window);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&cx)?;
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Bảo Lam".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.fields[Field::Name as usize]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    })?;
    cx.run_until_parked();
    cx.simulate_keystrokes("end x");
    assert!(view.read_with(&cx, |pane, _| pane.is_dirty()));
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Sora Lin".to_owned(), window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Bảo Lam"));
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::Discard { .. })
        ));
        pane.answer(false, window, cx);
        assert!(pane.is_dirty());
        pane.show_album("Sora Lin".to_owned(), window, cx);
        pane.answer(true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Sora Lin"));
        assert!(!pane.is_dirty());
        pane.show_album("Bảo Lam".to_owned(), window, cx);
        assert_eq!(pane.draft.name, "Bảo Lam");
    })?;
    Ok(())
}

#[gpui::test]
fn roster_cover_badges_and_filter_agree_across_year_shards(cx: &mut TestAppContext) {
    use w2g_desktop::types::AlbumOverrides;
    use w2g_sync::maint::cover_picker::PickerAlbum;

    cx.update(gpui_component::init);
    let (_home, runtime) = preview_test_runtime(&[]).unwrap();
    let (pane, cx) = add_album_view(cx, |window, cx| AlbumsPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        pane.albums = (1..=1_000)
            .map(|n| AlbumConfigDto {
                name: format!("Fixture {n}"),
                han: None,
                uids: vec![n.to_string()],
                overrides: AlbumOverrides::default(),
            })
            .collect();
        pane.albums[1].name = "Fixture 1 2024".into();
        assert!(
            pane.roster_snapshot(cx)
                .rows
                .iter()
                .all(|row| row.cover_needs.is_none())
        );

        let targets = &mut pane.covers.roster.albums;
        for (album_num, album) in (1..=999).zip(&pane.albums) {
            targets.push(PickerAlbum {
                album_num,
                album_name: album.name.clone(),
                start_year: i32::MIN,
                end_year: i32::MAX,
                cells: vec![],
                cover: None,
                cover_cell: None,
                picked: true,
            });
        }
        targets.push(PickerAlbum {
            album_name: pane.albums[1].name.clone(),
            start_year: 2024,
            picked: false,
            ..targets[0].clone()
        });
        let rows = pane.roster_snapshot(cx).rows;
        assert_eq!(rows.len(), 1_000);
        assert_eq!(rows[0].cover_needs, Some(true));
        assert!(
            rows[1..999]
                .iter()
                .all(|row| row.cover_needs == Some(false))
        );
        assert_eq!(rows[999].cover_needs, Some(true));
        pane.filter = RailFilter::NeedsCover;
        assert_eq!(
            pane.roster_snapshot(cx).rows,
            [rows[0].clone(), rows[999].clone()]
        );
    });
}
