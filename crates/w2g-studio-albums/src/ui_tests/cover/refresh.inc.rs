#[gpui::test]
fn cover_workers_pause_off_workspace_and_resume_the_same_queue(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_home, _db, pane, cx) = open_cover_fixture(cx, &[("Synthetic album", "300001")]).unwrap();
    cx.run_until_parked();
    let requested = Arc::new(AtomicUsize::new(0));
    pane.update(cx, |pane, cx| {
        let count = Arc::clone(&requested);
        pane.covers.thumbnail_stub = Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Some(border_fixture(300, 300))
        }));
        pane.covers.thumbnail_queue = (0..18)
            .map(|cell| ThumbnailSource::new(&format!("synthetic-{cell}"), ".png"))
            .collect();
        pane.next_thumbnail(cx);
        assert_eq!(pane.covers.thumbnails_running.len(), 4);
        pane.leave_workspace(cx);
    });
    cx.run_until_parked();
    let retained = pane.read_with(cx, |pane, _| {
        pane.covers
            .thumbnails
            .values()
            .filter_map(|image| image.as_ref()?.as_bytes(0))
            .map(<[u8]>::len)
            .sum::<usize>()
    });
    assert_eq!(
        (requested.load(Ordering::Relaxed), retained),
        (4, 4 * 300 * 300 * 4),
        "leaving Albums must not drain the remaining cover queue"
    );
    pane.update_in(cx, |pane, window, cx| {
        pane.enter_workspace();
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(requested.load(Ordering::Relaxed), 18);
}

#[gpui::test]
fn cover_slots_reuse_only_the_same_thumbnail_source(cx: &mut TestAppContext) {
    let (_home, _db, albums, cx) = open_cover_fixture(cx, &[("Sources", "222222")]).unwrap();
    let png = border_fixture(24, 48);
    albums.update(cx, |pane, cx| {
        let main = pane.covers.current().expect("main slot").clone();
        for (year, ext) in [(2020, ".jpg"), (2021, " PNG "), (2022, ".png")] {
            pane.covers.focused.picker.albums.push(PickerAlbum {
                start_year: year,
                end_year: year,
                cells: vec![PickerCell {
                    cell: 1,
                    uid: format!("22{year}"),
                    pid: "same-pid".to_owned(),
                    ext: ext.to_owned(),
                    media_key: Some(format!("media-{year}")),
                }],
                ..main.clone()
            });
        }
        pane.covers.thumbnail_stub = Some(Arc::new(|_| None));
        pane.set_cover_target(2020, cx);
        let image = Arc::clone(&png);
        pane.covers.thumbnail_stub = Some(Arc::new(move |_| Some(Arc::clone(&image))));
    });
    // Keep the failed JPG request in flight across both PNG selections.
    draw_album_frame(cx);
    click_before_cover_tasks(cx, "cover-target-2");
    click_before_cover_tasks(cx, "cover-target-3");
    albums.update(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(2022));
        assert_eq!(pane.covers.thumbnails_running.len(), 2, "one JPG, one PNG");
        pane.covers.thumbnail_stub = Some(Arc::new(|_| None));
    });
    cx.run_until_parked();
    let assert_png = |pane: &AlbumsPane, _: &gpui::App| {
        assert_eq!(pane.covers.thumbnails.len(), 1);
        let slot = pane.covers.current().expect("PNG slot");
        let image = pane
            .covers
            .thumbnail(&slot.cells[0])
            .and_then(Option::as_ref)
            .expect("the old JPG failure must not replace the PNG");
        assert!(Arc::ptr_eq(image, &png));
    };
    albums.read_with(cx, assert_png);
    assert!(cx.debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR).is_some());
    assert!(cx.debug_bounds("cover-thumbnails-loading").is_none());
    click_cover_control(cx, "cover-target-2");
    albums.read_with(cx, assert_png);
    click_cover_control(cx, "cover-target-1");
    assert!(cx.debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR).is_none());
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.thumbnails.len(), 1);
        assert!(pane.covers.thumbnails.values().all(Option::is_none));
    });
}

fn draw_album_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

// Sample both actual reads (roster, then focused candidates) instead of
// draining the executor before the loading and retained state can be drawn.
fn check_cover_refresh_interval(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    clock: &gpui::BackgroundExecutor,
    mut check: impl FnMut(&mut VisualTestContext),
) {
    let generation_before = albums.read_with(cx, |pane, _| pane.covers.generation);
    albums.update_in(cx, AlbumsPane::refresh);
    draw_album_frame(cx);
    let mut saw_roster_read = false;
    let mut saw_candidate_read = false;
    for _ in 0..256 {
        check(cx);
        let (roster_pending, candidates_pending) =
            albums.read_with(cx, |pane, _| (pane.loading, pane.covers.loading));
        saw_roster_read |= roster_pending;
        saw_candidate_read |= candidates_pending;
        assert_eq!(
            cx.debug_bounds("cover-refresh-loading").is_some(),
            roster_pending || candidates_pending,
        );
        if !roster_pending && !candidates_pending {
            break;
        }
        assert!(clock.tick(), "refresh task must still be runnable");
        draw_album_frame(cx);
    }
    assert!(saw_roster_read && saw_candidate_read, "sample both reads");
    albums.read_with(cx, |pane, _| {
        assert!(!pane.loading && !pane.covers.loading, "refresh settled");
        assert_eq!(pane.covers.generation, generation_before + 1);
        assert!(pane.covers.focus_error.is_none());
    });
    cx.run_until_parked();
    check(cx);
}

#[gpui::test]
fn settled_empty_cover_sheet_stays_visible_through_refresh(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Empty fixture", "222222")]).expect("open empty Cover");
    cx.simulate_accessibility_activation();
    let db_token = w2g_db::db_version_token(&db_path);
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let target = cx.debug_bounds("cover-target-0").expect("known Main slot");
        let scope = cx.debug_bounds("cover-this-album").expect("scope selector");
        let stage = cx.debug_bounds("album-stage-content").expect("cover stage");
        check_cover_refresh_interval(&albums, cx, &clock, |cx| {
            assert_eq!(cx.debug_bounds("cover-target-0"), Some(target));
            assert_eq!(cx.debug_bounds("cover-this-album"), Some(scope));
            assert_eq!(cx.debug_bounds("album-stage-content"), Some(stage));
            assert!(
                cx.debug_bounds("cover-candidates-loading").is_none(),
                "settled empty gallery must not become a first-load skeleton"
            );
            let tree = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .expect("accessibility tree for Cover");
            let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse tree");
            let nodes = tree["nodes"].as_object().expect("accessibility nodes");
            let empty_id = format!("{:?}", ElementId::from("album-cover-status"));
            assert!(
                nodes.values().any(|node| {
                    node["element_id"] == empty_id && node["aria"]["role"] == "Status"
                }),
                "retain the settled empty card"
            );
            let refresh_id = format!("{:?}", ElementId::from("cover-refresh-loading"));
            assert_eq!(
                nodes.values().any(|node| {
                    node["element_id"] == refresh_id
                        && node["aria"]["role"] == "Status"
                        && node["aria"]["label"] == "Loading cover candidates…"
                }),
                albums.read_with(cx, |pane, _| pane.loading || pane.covers.loading),
                "announce the read without a skeleton"
            );
            albums.read_with(cx, |pane, _| {
                assert_eq!(pane.selected.as_deref(), Some("Empty fixture"));
                assert!(
                    pane.covers
                        .current()
                        .is_some_and(|album| album.cells.is_empty())
                );
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn pending_cover_tiles_keep_reviewed_identity_without_activation(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    const ALBUM: &str = "Synthetic pending tiles";
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("mount offline cover");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed covers");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("fixture database");
    db.albums
        .set_cover_pick("222222", "cover-pid-01")
        .expect("seed first pick");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    cx.simulate_accessibility_activation();
    focus_control_without_click(cx, "cover-candidate-2").expect("focus second cover");
    let focus = cx
        .update(|window, app| window.focused(app))
        .expect("cover focus");
    let initial_token = w2g_db::db_version_token(&db_path);

    albums.update(cx, |pane, cx| {
        pane.covers.applying = true;
        cx.notify();
    });
    cx.run_until_parked();
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("cover tree");
    let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse cover tree");
    let nodes = tree["nodes"].as_object().expect("nodes");
    for (label, toggled) in [
        ("Cover candidate 1: selected", "True"),
        ("Cover candidate 2: select as cover", "False"),
    ] {
        let mut matches = nodes
            .values()
            .filter(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == label);
        let node = matches
            .next()
            .expect("pending visible candidate retains its exact accessible name");
        assert!(matches.next().is_none());
        assert_eq!(node["aria"]["toggled"], toggled);
        assert!(
            !node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| { actions.iter().any(|action| action == "Click") })
        );
    }
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_keystrokes("enter");
    click_cover_control(cx, "cover-candidate-2");
    assert_eq!(w2g_db::db_version_token(&db_path), initial_token);
    assert!(!albums.read_with(cx, |pane, _| pane.covers.picking));
    albums.update(cx, |pane, cx| {
        pane.covers.applying = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(focus_control_without_click(cx, "cover-candidate-2").is_some());
}

#[gpui::test]
fn loaded_cover_sheet_retains_second_page_through_refresh(cx: &mut TestAppContext) {
    const ALBUM: &str = "Cover refresh fixture";
    // Kit's localized pager shares a row with the measured destination status.
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("open Cover");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed local candidates");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open fixture database");
    db.albums
        .set_cover_pick("222222", "cover-pid-01")
        .expect("seed saved cover");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    click_cover_page(cx, "next");
    let db_token = w2g_db::db_version_token(&db_path);

    // Only the constrained work-area fallback should need to scroll.
    for (width, height, must_scroll) in [
        (640., 360., true),
        (960., 560., false),
        (1280., 720., false),
        (1600., 900., false),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y.min(px(12.))));
        draw_album_frame(cx);
        let before = cover_geometry(&albums, cx).expect("loaded second-page geometry");
        assert_eq!(before.2, 1);
        assert_eq!(before.1.y < px(0.), must_scroll, "{width}x{height}");
        let thumbnail_generation = albums.read_with(cx, |pane, _| pane.covers.tile_generation);
        let saved_cover = cx.debug_bounds("cover-jump-saved").expect("off-page cover");
        check_cover_refresh_interval(&albums, cx, &clock, |cx| {
            assert_eq!(cover_geometry(&albums, cx).as_ref(), Some(&before));
            assert_eq!(cx.debug_bounds("cover-jump-saved"), Some(saved_cover));
            assert!(cx.debug_bounds("cover-candidates-loading").is_none());
            assert!(cx.debug_bounds("cover-thumbnails-loading").is_none());
            albums.read_with(cx, |pane, _| {
                assert_eq!(pane.selected.as_deref(), Some(ALBUM));
                assert_eq!(pane.covers.tile_generation, thumbnail_generation);
                let current = pane.covers.current().expect("retain target");
                assert_eq!(
                    current.cover_cell.as_ref().map(|cell| cell.pid.as_str()),
                    Some("cover-pid-01")
                );
                let (_, _, visible) = pane.covers.page_slice(current);
                let page_size = pane.covers.page_size;
                assert_eq!(visible.len(), page_size);
                assert_eq!(visible[0].pid, format!("cover-pid-{:02}", page_size + 1));
                assert!(
                    visible
                        .iter()
                        .all(|cell| pane.covers.thumbnail(cell).is_some_and(Option::is_some))
                );
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn album_skeletons_only_replace_missing_content_and_leave_controls_in_place(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::preferences::{Language, Style};
    cx.update(|cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        cx.set_global(style);
    });
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Album", "500001")]).expect("open an offline album fixture");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    seed_album_photos(&db_path, "Album", "500001", "local", 2).expect("seed local candidates");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    draw_album_frame(cx);
    let tile = cx.debug_bounds("cover-candidate-1").expect("ready tile");
    let action = cx
        .debug_bounds("cover-this-album")
        .expect("fixed scope control");

    let (roster, focused, thumbs) = albums.update(cx, |pane, cx| {
        pane.loading = true;
        pane.covers.loading = true;
        cx.notify();
        (
            std::mem::take(&mut pane.albums),
            std::mem::take(&mut pane.covers.focused),
            std::mem::take(&mut pane.covers.thumbnails),
        )
    });
    draw_album_frame(cx);
    for selector in [
        "album-roster-loading",
        "cover-candidates-loading",
        "cover-binding-loading",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(cx.debug_bounds("cover-candidate-1").is_none());
    assert_eq!(
        cx.debug_bounds("cover-candidates-loading")
            .expect("pending row")
            .top(),
        tile.top(),
        "the first row must stay put when the target buttons arrive"
    );
    assert_eq!(cx.debug_bounds("cover-this-album"), Some(action));
    let a11y = cx.update(|window, _| {
        window
            .debug_a11y_tree_json()
            .expect("pending accessibility tree")
    });
    let tree: serde_json::Value =
        serde_json::from_str(&a11y).expect("parse Album accessibility tree");
    let nodes = tree["nodes"].as_object().expect("accessibility node map");
    assert!(
        !nodes
            .values()
            .any(|node| { node["aria"]["role"] == "Button" && node["aria"]["label"] == "Main" }),
        "unloaded targets must not appear as buttons"
    );
    for (id, label) in [
        ("album-roster-loading", "Loading albums…"),
        ("cover-candidates-loading", "Loading cover candidates…"),
        ("cover-binding-loading", "Reading saved destination…"),
    ] {
        let element = format!("{:?}", ElementId::from(id));
        assert!(
            nodes.values().any(|node| node["element_id"] == element
                && node["aria"]["role"] == "Status"
                && node["aria"]["label"] == label),
            "missing semantic status: {id}"
        );
    }

    albums.update(cx, |pane, cx| {
        pane.albums = roster;
        pane.covers.focused = focused;
        cx.notify();
    });
    draw_album_frame(cx);
    for selector in [
        "album-roster-loading",
        "cover-candidates-loading",
        "cover-binding-loading",
    ] {
        assert!(
            cx.debug_bounds(selector).is_none(),
            "refresh retains data: {selector}"
        );
    }
    assert!(cx.debug_bounds("album-roster-row-0").is_some());
    assert!(cx.debug_bounds("cover-thumbnails-loading").is_some());
    assert!(cx.debug_bounds("cover-thumbnail-pulse").is_some());
    assert_eq!(cx.debug_bounds("cover-candidate-1"), Some(tile));

    albums.update(cx, |pane, cx| {
        pane.loading = false;
        pane.covers.loading = false;
        pane.covers.thumbnails = thumbs;
        pane.covers
            .thumbnails
            .insert(ThumbnailSource::new("local-pid-01", ".jpg"), None);
        cx.notify();
    });
    draw_album_frame(cx);
    assert!(cx.debug_bounds("cover-thumbnails-loading").is_none());
    assert!(cx.debug_bounds("cover-thumbnail-pulse").is_none());
    assert_eq!(cx.debug_bounds("cover-candidate-1"), Some(tile));
    assert_eq!(cx.debug_bounds("cover-this-album"), Some(action));
}
