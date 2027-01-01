// Navigate by the actual Kit controls instead of invoking application setters.
fn focus_named_control(
    cx: &mut VisualTestContext,
    role: &str,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..128 {
        let tree = cx
            .update(|window, app| {
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .ok_or("active accessibility tree")?;
        let tree: serde_json::Value = serde_json::from_str(&tree)?;
        if let Some(id) = tree["gpui_focus"].as_str()
            && tree["nodes"][id]["aria"]["role"] == role
            && tree["nodes"][id]["aria"]["label"] == label
        {
            return Ok(());
        }
        cx.simulate_keystrokes("tab");
    }
    Err(format!("Kit {role} {label} not reachable from keyboard").into())
}

fn activate_focused_control(cx: &mut VisualTestContext) -> Result<(), Box<dyn std::error::Error>> {
    let keystroke = gpui::Keystroke::parse("enter")?;
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

#[gpui::test]
fn loupe_view_album_opens_its_photos_and_returns_focus_to_the_gallery(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        app.set_global(w2g_studio_core::preferences::Style::default().with_language(Language::En));
    });
    let (temp, _studio, pane, cx) = fixture(cx, [1600., 900.]).unwrap();
    seed_cleanup_pages(&temp.path().join("empty.sqlite3"), 2).unwrap();
    cx.simulate_accessibility_activation();
    for keyboard in [false, true] {
        pane.update_in(cx, |pane, window, cx| {
            pane.show_status("uploaded".into(), window, cx)
        });
        cx.run_until_parked();
        open_first_tile(cx).unwrap();
        cx.run_until_parked();
        crate::settle_dialog_motion(cx);
        assert!(loupe_has_status(cx, "Heading", "Album A"));
        if keyboard {
            focus_named_control(cx, "Button", "View album").unwrap();
            activate_focused_control(cx).unwrap();
        } else {
            let button = cx.debug_bounds("photos-loupe-album").unwrap();
            cx.simulate_click(button.center(), Modifiers::none());
        }
        cx.run_until_parked();
        crate::settle_dialog_motion(cx);
        cx.update(|window, app| {
            let pane = pane.read(app);
            assert!(!pane.loupe_is_open());
            assert!(pane.focus.is_focused(window));
            assert_eq!(pane.filters.album, "Album A");
            assert!(pane.filters.status.is_empty());
            assert_eq!(pane.filters.page, 1);
            assert_eq!(pane.page_items().len(), 3);
        });
    }
}

#[gpui::test]
fn gallery_arrows_move_between_tiles_and_loupe_arrows_cross_batches(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, [1600., 900.]).unwrap();
    let db = temp.path().join("empty.sqlite3");
    let per_page = pane.read_with(cx, |pane, _| pane.filters.per_page);
    seed_cleanup_pages(&db, per_page).unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    let first_page_end = pane.read_with(cx, |pane, _| {
        assert_eq!(pane.page_items().len() as i64, per_page);
        photo_key(pane.page_items().last().unwrap())
    });
    cx.simulate_keystrokes("left left right down up");
    activate_focused_control(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.page, 1);
        assert_eq!(pane.loupe.target, Some(photo_key(&pane.page_items()[1])));
    });
    cx.simulate_keystrokes("escape");
    crate::settle_dialog_motion(cx);
    assert!(cx.debug_bounds("photos-focus-ring-1").is_some());
    pane.update_in(cx, |pane, window, cx| {
        pane.open_photo(
            first_page_end.0.clone(),
            first_page_end.1.clone(),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let last = pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.page, 2);
        assert_eq!(pane.page_items().len(), 1);
        photo_key(&pane.page_items()[0])
    });
    let assert_target = |cx: &mut VisualTestContext, page, expected: &PhotoKey| {
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.page, page);
            assert_eq!(pane.loupe.target.as_ref(), Some(expected));
            assert!(pane.has_loupe_detail(&expected.0, &expected.1));
        });
    };
    cx.simulate_keystrokes("right");
    assert_target(cx, 2, &last);
    cx.simulate_keystrokes("left");
    assert_target(cx, 1, &first_page_end);
    cx.simulate_keystrokes("right");
    assert_target(cx, 2, &last);
    let previous = cx.debug_bounds("kbd:←").unwrap();
    cx.simulate_click(previous.center(), Modifiers::none());
    assert_target(cx, 1, &first_page_end);
    cx.simulate_keystrokes("escape ctrl-f enter right");
    cx.run_until_parked();
    cx.update(|window, app| {
        let pane = pane.read(app);
        let scope = &pane.pickers.scopes[Picker::Album.index()];
        assert!(scope.contains_focused(window, app));
        assert_eq!(pane.filters.page, 1);
        assert!(!pane.dialog_is_open());
    });
}

#[gpui::test]
fn loupe_keeps_the_requested_photo_when_resize_replaces_a_pending_page(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, [860., 760.]).unwrap();
    // The fixture seeds one extra item beyond the given page size.
    seed_cleanup_pages(&temp.path().join("empty.sqlite3"), 24 - 1).unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    let twelfth = pane.update_in(cx, |pane, window, cx| {
        assert_eq!(pane.filters.per_page, 12);
        let key = photo_key(&pane.page_items()[11]);
        pane.open_photo(key.0.clone(), key.1.clone(), window, cx);
        key
    });
    cx.run_until_parked();

    let turn_and_resize = |cx: &mut VisualTestContext, key: &'static str, width| {
        // Dispatch without draining the executor: the new layout must queue a
        // replacement query before the original page read can finish.
        let turn = cx.update(|window, app| {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), app);
            assert!(pane.read(app).loading);
            pane.read(app).query_id
        });
        cx.simulate_resize(size(px(width), px(560.)));
        cx.update(|window, app| {
            window.draw(app).clear(app);
            assert!(pane.read(app).loading);
            assert_ne!(pane.read(app).query_id, turn);
        });
    };
    turn_and_resize(cx, "right", 708.);
    cx.run_until_parked();
    let thirteenth = pane.read_with(cx, |pane, _| {
        assert_eq!((pane.filters.page, pane.filters.per_page), (3, 6));
        let key = photo_key(&pane.page_items()[0]);
        assert!(pane.has_loupe_detail(&key.0, &key.1));
        key
    });

    // With eight per page, photo 12 is in the middle, not at either edge.
    turn_and_resize(cx, "left", 860.);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!((pane.filters.page, pane.filters.per_page), (2, 8));
        assert_eq!(photo_key(&pane.page_items()[3]), twelfth);
        assert!(pane.has_loupe_detail(&twelfth.0, &twelfth.1));
    });
    cx.simulate_keystrokes("right");
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&thirteenth));
    });

    cx.simulate_keystrokes("right right right");
    turn_and_resize(cx, "right", 708.);
    cx.simulate_keystrokes("escape");
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading);
        assert!(!pane.loupe_is_open());
    });
}

#[gpui::test]
fn kit_filters_and_gallery_shortcuts_preserve_selection(cx: &mut TestAppContext) {
    use w2g_db::queries::PhotoSortOrder;
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
    };
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, [1440., 900.]).unwrap();
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
        });
    });
    let db_path = temp.path().join("empty.sqlite3");
    seed_cleanup_pages(&db_path, 64).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    cx.update(|window, app| pane.update(app, |pane, cx| pane.refresh(window, cx)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    for (trigger, option, sort, status) in [
        (
            "photos-sort",
            "photos-sort-option-oldest",
            PhotoSortOrder::Oldest,
            "",
        ),
        (
            "photos-status",
            "photos-status-option-uploaded",
            PhotoSortOrder::Oldest,
            "uploaded",
        ),
    ] {
        let trigger_bounds = cx.debug_bounds(trigger).expect("mounted Kit select");
        cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        let option_bounds = cx.debug_bounds(option).expect("opened Kit select option");
        cx.simulate_click(option_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.order, sort);
            assert_eq!(pane.filters.status, status);
            assert_eq!(pane.filters.page, 1);
        });
    }
    let query_id = pane.read_with(cx, |pane, _| pane.query_id);
    let status_trigger = cx.debug_bounds("photos-status").expect("status select");
    cx.simulate_click(status_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    // Tab discards the pending Failed choice and moves through the toolbar
    // in its visible order: Status → Clear filters → Sort.
    cx.simulate_keystrokes("f a tab");
    cx.run_until_parked();
    let focused_label = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            window.draw(app).clear(app);
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let id = tree["gpui_focus"].as_str().unwrap();
            tree["nodes"][id]["aria"]["label"]
                .as_str()
                .unwrap()
                .to_owned()
        })
    };
    assert_eq!(focused_label(cx), "Clear filters");
    assert!(cx.debug_bounds("photos-status-option-uploaded").is_none());
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, query_id);
        assert_eq!(pane.filters.status, "uploaded");
    });
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(focused_label(cx), "Sort");
    cx.simulate_keystrokes("enter n e");
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(cx.debug_bounds("photos-status-option-uploaded").is_none());
    assert!(cx.debug_bounds("photos-sort-option-newest").is_some());
    // Typeahead only highlights Newest; the query waits for confirmation.
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, query_id);
        assert_eq!(pane.filters.status, "uploaded");
        assert_eq!(pane.filters.order, PhotoSortOrder::Oldest);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.order, PhotoSortOrder::Newest);
    });
    let status_trigger = cx.debug_bounds("photos-status").expect("status select");
    cx.simulate_click(status_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "uploaded"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, ""));
    let status_trigger = cx.debug_bounds("photos-status").expect("status select");
    cx.simulate_click(status_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "uploaded"));
    check_gallery_selection(cx, &pane).unwrap();
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

fn check_gallery_selection(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
) -> Result<(), Box<dyn std::error::Error>> {
    let key = pane.update(cx, |pane, cx| {
        let key = photo_key(&pane.page_items()[0]);
        pane.selection
            .selected
            .insert(key.clone(), "uploaded".to_owned());
        cx.notify();
        key
    });
    cx.run_until_parked();
    // Pressing Escape on an open Status or Sort popup closes it without clearing selection.
    for (trigger, option) in [
        ("photos-status", "photos-status-option-uploaded"),
        ("photos-sort", "photos-sort-option-newest"),
    ] {
        let bounds = cx.debug_bounds(trigger).ok_or(trigger)?;
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        require(cx.debug_bounds(option).is_some(), option)?;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        require(cx.debug_bounds(option).is_none(), "Escape closes the popup")?;
        require(
            pane.read_with(cx, |pane, _| pane.selection.selected.contains_key(&key)),
            "Escape keeps the selection",
        )?;
    }
    for viewport in [[1440., 900.], COMPACT_VIEWPORT] {
        cx.simulate_resize(size(px(viewport[0]), px(viewport[1])));
        cx.run_until_parked();
        let gallery = cx
            .debug_bounds("photos-gallery")
            .ok_or("gallery viewport")?;
        let scroll = pane.read_with(cx, |pane, _| pane.gallery_scroll.clone());
        // Removing the permanent footer gives the gallery more space. When its
        // first SQL batch fits entirely, prepaint requests the next batch on a
        // native frame. Drive that callback before exercising a real wheel.
        for _ in 0..4 {
            if scroll.max_offset().y > px(0.) {
                break;
            }
            cx.update(|window, app| window.simulate_next_frame(app));
            cx.run_until_parked();
        }
        require(
            scroll.max_offset().y > px(0.),
            "gallery fills forward until its results can scroll",
        )?;
        cx.update(|window, app| {
            let focus = pane.read(app).focus.clone();
            focus.focus(window, app);
        });
        // Exercise an actual wheel input over the gallery, not the removed pager buttons.
        cx.simulate_event(gpui::ScrollEvent {
            position: gallery.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -gallery.size.height)),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        require(scroll.offset().y < px(0.), "wheel scrolls the gallery")?;
        pane.read_with(cx, |pane, _| {
            require(
                pane.selection.selected.contains_key(&key),
                "scroll keeps selection",
            )?;
            require_equal(&pane.filters.status, "uploaded")
        })?;
        cx.simulate_keystrokes("pageup");
        cx.run_until_parked();
        require(scroll.offset().y == px(0.), "Page Up returns to the top")?;
    }
    // Clear unmounts; Reset stays in the same location and becomes inert.
    // In both cases, keyboard focus must stay on Photos.
    for (selector, status) in [("photos-clear", "uploaded"), ("photos-reset-filters", "")] {
        let button = cx.debug_bounds(selector).ok_or(selector)?;
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        if selector == "photos-clear" {
            require(cx.debug_bounds(selector).is_none(), "Clear unmounted")?;
        } else {
            require_equal(&cx.debug_bounds(selector), &Some(button))?;
            let query = pane.read_with(cx, |pane, _| pane.query_id);
            cx.simulate_click(button.center(), Modifiers::none());
            cx.run_until_parked();
            require_equal(&pane.read_with(cx, |pane, _| pane.query_id), &query)?;
            require_equal(&cx.debug_bounds(selector), &Some(button))?;
        }
        let focus = focused(cx);
        pane.read_with(cx, |pane, _| {
            require(pane.selection.selected.is_empty(), "selection cleared")?;
            require_equal(&pane.filters.status, status)?;
            require_equal(&focus.as_ref(), &Some(&pane.focus))
        })?;
    }
    Ok(())
}

#[gpui::test]
fn dashboard_unknown_status_route_never_selects_all_statuses(cx: &mut TestAppContext) {
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
    };

    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, [1440., 900.]).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    seed_cleanup_pages(&db_path, 2).unwrap();
    // The on-disk status is a string: Dashboard deliberately routes unfamiliar
    // values returned by SQLite without discarding them.
    assert_eq!(
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute(
                "UPDATE photos SET status = ?1 WHERE pid = ?2",
                ["future_status", "fixture-0"]
            )
            .unwrap(),
        1
    );
    let version = w2g_db::db_version_token(&db_path);
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
            studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
        });
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    focus_named_control(cx, "Button", "future_status: 1 (33.3%)").unwrap();
    activate_focused_control(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.status, "future_status");
        assert!(
            !pane.loading && pane.error.is_none(),
            "unsupported filter settles normally"
        );
        assert!(
            pane.page_items().is_empty(),
            "unsupported scope must not fall back to all photos"
        );
    });
    let tree = cx
        .update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .expect("Photos status controls are exposed");
    assert!(
        !tree.contains("All statuses"),
        "unknown status must not be presented as All statuses"
    );
    assert!(
        tree.contains("future status"),
        "unknown status should keep its formatted label in the status selector"
    );
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}
