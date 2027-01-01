use super::*;
use gpui::{Modifiers, px, size};

fn draw(cx: &mut gpui::VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, app| window.simulate_next_frame(app));
    }
    cx.run_until_parked();
}

#[gpui::test]
fn feed_scrolls_both_ways_with_bounded_batches_and_an_evicted_range_anchor(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let keys = seed_cleanup_pages_with_faces(&path, 239, true).unwrap();
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    let first = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    pane.read_with(cx, |pane, _| {
        assert!(
            pane.page_items()
                .iter()
                .all(|p| p.has_faces && p.face_box_norm.is_none())
        );
    });
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    cx.simulate_click(select.center(), Modifiers::none());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..28 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        let start = pane.read_with(cx, |pane, _| {
            let page = pane.page.as_ref().unwrap();
            assert!(page.items.len() as i64 <= 4 * page.per_page);
            assert_eq!(pane.layout.tiles.len(), page.items.len());
            assert!(pane.thumbnails.len() <= MAX_THUMB_CACHE);
            let unique: HashSet<_> = page.items.iter().map(photo_key).collect();
            assert_eq!(unique.len(), page.items.len());
            page.page
        });
        if start >= 3 {
            break;
        }
    }
    let gallery = cx.debug_bounds("photos-gallery").expect("gallery viewport");
    let (start, target) = pane.read_with(cx, |pane, _| {
        let page = pane.page.as_ref().unwrap();
        assert!(page.page >= 3);
        assert!(!page.items.iter().any(|item| photo_key(item) == first));
        assert!(pane.selection.selected.contains_key(&first));
        let top = -pane.gallery_scroll.offset().y;
        let end = top + pane.gallery_scroll.bounds().size.height;
        let tile = pane
            .layout
            .tiles
            .iter()
            .find(|tile| tile.top() >= top && tile.top() + px(32.) < end)
            .expect("a reachable selection control");
        (
            page.page,
            gpui::point(
                gallery.left() + tile.right() - px(16.),
                gallery.top() + tile.top() - top + px(16.),
            ),
        )
    });
    cx.simulate_click(
        target,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(
            pane.selection.selected.len(),
            2,
            "never synthesize an unloaded Shift range"
        );
        assert!(pane.selection.selected.contains_key(&first));
    });
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..32 {
        cx.simulate_keystrokes("pageup");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page < start) {
            break;
        }
    }
    pane.read_with(cx, |pane, _| {
        assert!(
            pane.page.as_ref().unwrap().page < start,
            "scrolling up prepended a retained batch"
        );
        assert_eq!(pane.selection.selected.len(), 2);
        assert_eq!(pane.page.as_ref().unwrap().total as usize, keys.len());
    });
    assert_eq!(
        w2g_db::db_version_token(&path),
        version,
        "scrolling photos, including legacy face metadata without boxes, must never write the library"
    );
}

#[gpui::test]
fn gallery_arrows_reveal_the_same_column_through_eviction_and_prepend(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 95).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    let (release, gate) = async_channel::bounded(1);
    let (columns, batch, loaded) = pane.update_in(cx, |pane, window, cx| {
        let first = pane.page_items()[0].clone();
        pane.selection.toggle(&first);
        pane.focus.focus(window, cx);
        pane.page_gate = Some(gate);
        cx.notify();
        (
            pane.visible_columns,
            pane.filters.per_page as usize,
            pane.page_items().len(),
        )
    });
    let check = |cx: &mut gpui::VisualTestContext, rank: usize| {
        draw(cx);
        cx.update(|window, app| {
            let pane = pane.read(app);
            let i = pane
                .tile_focus
                .iter()
                .position(|pair| pair[0].is_focused(window))
                .expect("focused Inspect tile");
            let page = pane.page.as_ref().unwrap();
            assert_eq!((page.page as usize - 1) * batch + i, rank);
            assert_eq!(pane.selection.selected.len(), 1);
            let tile = pane.layout.tiles[i];
            let top = -pane.gallery_scroll.offset().y;
            assert!(tile.top() >= top - px(1.));
            assert!(tile.bottom() <= top + pane.gallery_scroll.bounds().size.height + px(1.));
            page.page
        })
    };
    cx.simulate_keystrokes("down");
    check(cx, 0);
    // A short initial batch can already have triggered an automatic read.
    for rank in (columns..loaded).step_by(columns) {
        cx.simulate_keystrokes("down");
        check(cx, rank);
    }
    cx.simulate_keystrokes("down");
    check(cx, loaded - columns);
    assert!(pane.read_with(cx, |pane, _| pane.pending_arrow.is_some()));
    release.try_send(()).unwrap();
    check(cx, loaded);
    let mut rank = loaded;
    while rank < 4 * batch {
        rank += columns;
        cx.simulate_keystrokes("down");
        check(cx, rank);
    }
    assert!(pane.read_with(cx, |pane, _| pane.filters.page > 1));
    while rank > 0 {
        rank -= columns;
        cx.simulate_keystrokes("up");
        check(cx, rank);
    }
    cx.simulate_keystrokes("up left");
    assert_eq!(check(cx, 0), 1);
}

#[gpui::test]
fn down_in_a_short_column_reveals_the_eviction_boundary_before_loading(cx: &mut TestAppContext) {
    check_short_column(cx, &[4, 14, 28], 14, 40, 0);
}

#[gpui::test]
fn retry_reissues_a_failed_arrow_read_away_from_the_preload_edge(cx: &mut TestAppContext) {
    check_short_column(cx, &[4, 14, 28], 14, 40, 2);
}

#[gpui::test]
fn down_at_the_scroll_limit_can_reveal_the_next_batch(cx: &mut TestAppContext) {
    check_short_column(cx, &[4], 28, 40, 0);
}

#[gpui::test]
fn down_into_one_final_photo_keeps_the_evicted_batch_out_of_view(cx: &mut TestAppContext) {
    check_short_column(cx, &[4], 28, 33, 0);
}

#[gpui::test]
fn retry_into_one_final_photo_keeps_the_evicted_batch_out_of_view(cx: &mut TestAppContext) {
    check_short_column(cx, &[4], 28, 33, 1);
}

fn check_short_column(
    cx: &mut TestAppContext,
    portraits: &[usize],
    index: usize,
    total: i64,
    retries: usize,
) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), total - 1).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    // The focused column ends while rank 4 from the oldest batch is still visible.
    let origin = pane.update(cx, |pane, cx| {
        assert_eq!((pane.visible_columns, pane.filters.per_page), (4, 8));
        let mut page = crate::feed::read_window(&pane.data, &pane.filters, Some((1, 4))).unwrap();
        for (i, item) in page.items.iter_mut().enumerate() {
            item.width = Some(6);
            item.height = Some(if portraits.contains(&i) { 20 } else { 3 });
        }
        let key = photo_key(&page.items[index]);
        pane.selection.toggle(&page.items[index]);
        pane.page = Some(page);
        pane.layout = Default::default();
        cx.notify();
        key
    });
    draw(cx);
    let (mut release, gate) = async_channel::bounded(1);
    let (limit, safe_top) = pane.update_in(cx, |pane, window, cx| {
        let tiles = &pane.layout.tiles;
        assert_eq!(tiles.len(), 32);
        let max = pane.gallery_scroll.max_offset().y;
        let boundary = tiles[4].bottom();
        assert_eq!(boundary > max, portraits.len() == 1);
        let start = tiles[index].top().min(max);
        assert!(start < boundary && boundary < tiles[index].bottom());
        pane.gallery_scroll.set_offset(gpui::point(px(0.), -start));
        pane.tile_focus[index][0].focus(window, cx);
        pane.page_gate = Some(gate);
        cx.notify();
        let shift = tiles[8..].iter().map(gpui::Bounds::top).min().unwrap();
        (boundary.min(max), boundary - shift)
    });
    draw(cx);
    cx.simulate_keystrokes("down");
    draw(cx);
    cx.update(|window, app| {
        let pane = pane.read(app);
        assert_eq!(pane.extending, Some(5));
        assert_eq!(-pane.gallery_scroll.offset().y, limit);
        assert!(pane.tile_focus[index][0].is_focused(window));
        assert!(pane.selection.selected.contains_key(&origin));
    });
    for _ in 0..retries {
        drop(release);
        draw(cx);
        let button = cx
            .debug_bounds("photos-retry-feed")
            .expect("retry an explicit batch");
        let gate;
        (release, gate) = async_channel::bounded(1);
        pane.update_in(cx, |pane, window, cx| {
            if portraits.len() > 1 {
                assert!(
                    pane.gallery_scroll.max_offset().y - limit
                        > pane.gallery_scroll.bounds().size.height * 0.75
                );
            }
            pane.focus.focus(window, cx);
            pane.page_gate = Some(gate);
        });
        cx.simulate_click(button.center(), Modifiers::none());
        draw(cx);
        pane.read_with(cx, |pane, _| {
            assert_eq!(
                pane.extending,
                Some(5),
                "Retry must dispatch the failed batch"
            );
            assert_eq!(pane.filters.page, 1);
            assert_eq!(-pane.gallery_scroll.offset().y, limit);
        });
    }
    release.try_send(()).unwrap();
    draw(cx);
    cx.update(|window, app| {
        let pane = pane.read(app);
        assert_eq!(pane.filters.page, 2);
        assert!(pane.extension_failure.is_none());
        // Retry loads the missing batch without replaying a stale focus move.
        assert_eq!(pane.tile_focus[24][0].is_focused(window), retries == 0);
        let top = -pane.gallery_scroll.offset().y;
        assert!(
            top >= safe_top,
            "viewport {top} precedes safe boundary {safe_top}"
        );
        if total == 33 {
            assert_eq!(pane.gallery_scroll.max_offset().y, safe_top);
        }
        let target = pane.layout.tiles[24];
        let bottom = top + pane.gallery_scroll.bounds().size.height;
        assert!(target.top() >= top && target.top() < bottom);
        if retries == 0 {
            assert!(target.bottom() <= bottom);
        }
        assert!(pane.selection.selected.contains_key(&origin));
        assert_eq!(pane.selection.selected.len(), 1);
    });
}

#[gpui::test]
fn failed_feed_read_keeps_results_retryable_and_old_completions_cannot_restore_a_filter(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 127).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    let hold_next = |pane: &Entity<PhotosPane>, cx: &mut gpui::VisualTestContext| {
        let (hold, gate) = async_channel::bounded(1);
        pane.update_in(cx, |pane, window, cx| {
            pane.page_gate = Some(gate);
            pane.focus.focus(window, cx);
        });
        for _ in 0..8 {
            cx.simulate_keystrokes("pagedown");
            draw(cx);
            if pane.read_with(cx, |pane, _| pane.extending.is_some()) {
                break;
            }
        }
        assert!(pane.read_with(cx, |pane, _| pane.extending.is_some()));
        hold
    };
    drop(hold_next(&pane, cx));
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert!(pane.extension_failure.is_some());
        assert!(!pane.page_items().is_empty());
    });
    let retry = cx
        .debug_bounds("photos-retry-feed")
        .expect("retry feed control");
    cx.simulate_click(retry.center(), Modifiers::none());
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.extension_failure.is_none()));
    let hold = hold_next(&pane, cx);
    pane.update_in(cx, |pane, window, cx| {
        pane.show_status("trashed".into(), window, cx)
    });
    draw(cx);
    hold.try_send(()).unwrap();
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.status, "trashed");
        assert_eq!(pane.filters.page, 1);
        assert!(pane.page_items().is_empty());
        assert!(pane.extending.is_none() && pane.extension_failure.is_none());
    });
}

#[gpui::test]
fn focused_tile_shift_space_selects_the_loaded_range_without_opening_the_loupe(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 9).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(1280.), px(720.)));
    cx.run_until_parked();
    let third = cx.debug_bounds("photos-media-2").unwrap();
    cx.simulate_click(third.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // Keep focus on the third tile and seed the same first-tile range anchor.
    // An ordinary pointer click with an active selection now toggles instead
    // of opening the Loupe; Shift+Space still selects the full loaded range.
    pane.update(cx, |pane, cx| {
        let first = pane.page_items()[0].clone();
        pane.selection.toggle(&first);
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-space");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.dialog_is_open());
        let expected: HashSet<_> = pane.page_items().iter().take(3).map(photo_key).collect();
        assert_eq!(
            pane.selection
                .selected
                .keys()
                .cloned()
                .collect::<HashSet<_>>(),
            expected
        );
    });
}

#[gpui::test]
fn compact_landscapes_can_continue_after_widening_a_full_four_batch_window(
    cx: &mut TestAppContext,
) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let items = (0..400)
        .map(|n| {
            let mut photo =
                PhotoRecord::new(format!("concert-{n:03}"), "post", PhotoStatus::Pending);
            photo.width = Some(1200);
            photo.height = Some(600);
            photo
        })
        .collect::<Vec<_>>();
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post"],
            &items,
            None,
            &[PostRecord::new("post")],
        )
        .unwrap();
    drop(db);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        PhotosPane::new(offline_runtime(runtime), window, cx)
    })
    .unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..24 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    let (anchor, last_small, small_batch) = pane.read_with(cx, |pane, _| {
        let page = pane.page.as_ref().unwrap();
        assert!(page.page >= 4);
        assert_eq!(page.items.len() as i64, page.per_page * 4);
        let start = -pane.gallery_scroll.offset().y;
        let (item, _) = page
            .items
            .iter()
            .zip(&pane.layout.tiles)
            .find(|(_, tile)| tile.bottom() > start)
            .unwrap();
        (
            photo_key(item),
            page.page * page.per_page + page.items.len() as i64 - page.per_page,
            page.per_page,
        )
    });

    // A real resize overtakes this held read. Keep old data non-interactive until
    // the matching wider geometry is ready; the selected photo remains on screen.
    let (hold, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.page_gate = Some(gate));
    cx.simulate_resize(size(px(1600.), px(900.)));
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading);
        assert!(pane.filters.per_page > small_batch);
        assert_eq!(pane.page.as_ref().unwrap().per_page, small_batch);
    });
    hold.try_send(()).unwrap();
    draw(cx);
    pane.read_with(cx, |pane, _| {
        let page = pane.page.as_ref().unwrap();
        assert_eq!(page.per_page, pane.filters.per_page);
        let index = page
            .items
            .iter()
            .position(|item| photo_key(item) == anchor)
            .unwrap();
        let tile = pane.layout.tiles[index];
        let top = -pane.gallery_scroll.offset().y;
        let bottom = top + pane.gallery_scroll.bounds().size.height;
        assert!(
            tile.bottom() > top && tile.top() < bottom,
            "anchor {tile:?} outside {top}..{bottom}"
        );
    });
    for _ in 0..32 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| {
            let page = pane.page.as_ref().unwrap();
            (page.page - 1) * page.per_page + page.items.len() as i64
                > last_small + page.per_page * 3
        }) {
            return;
        }
    }
    panic!("a large viewport must reach beyond the old four compact batches");
}

#[gpui::test]
fn held_failed_cleanup_receipt_preserves_the_latest_deep_viewport_and_selection(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 159).unwrap();
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        PhotosPane::new(offline_runtime(runtime), window, cx)
    })
    .unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    cx.simulate_click(select.center(), Modifiers::none());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..32 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    let (hold, gate) = async_channel::bounded(1);
    pane.update_in(cx, |pane, window, cx| {
        assert!(pane.page.as_ref().unwrap().page >= 4);
        pane.action_gate = Some(gate);
        pane.run_action_for_test(PhotoActionKind::Archive, window, cx, |_, _| {
            Err("synthetic receipt".into())
        });
    });
    cx.simulate_keystrokes("pageup");
    draw(cx);
    let (key, y, selected) = pane.read_with(cx, |pane, _| {
        assert!(pane.busy);
        let top = -pane.gallery_scroll.offset().y;
        let (item, tile) = pane
            .page_items()
            .iter()
            .zip(&pane.layout.tiles)
            .find(|(_, t)| t.bottom() > top)
            .unwrap();
        (
            photo_key(item),
            tile.top() - top,
            pane.selection.selected.clone(),
        )
    });
    hold.try_send(()).unwrap();
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && !pane.loading);
        assert_eq!(pane.selection.selected, selected);
        let index = pane
            .page_items()
            .iter()
            .position(|p| photo_key(p) == key)
            .expect("retain receipt-time anchor");
        assert!(
            (pane.layout.tiles[index].top() + pane.gallery_scroll.offset().y - y).abs() < px(1.)
        );
    });
    assert_eq!(w2g_db::db_version_token(&path), version);
}

#[gpui::test]
fn back_to_top_returns_to_the_filtered_origin_even_with_an_evicted_first_batch(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::{locale, preferences::Language};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 299).unwrap();
    let notes = (0..300)
        .step_by(2)
        .map(|n| (format!("dedup-{n}"), "stage portrait".into()))
        .collect();
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    assert_eq!(db.photos.mark_trashed_by_dedup_keys(&notes).unwrap(), 150);
    drop(db);
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails(&home);
    let _locale = locale::lock_component_locale_for_test();
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(offline_runtime(runtime), window, cx);
        pane.filters.album = "Album A".into();
        pane.filters.uid = "100".into();
        pane.filters.status = "uploaded".into();
        pane.filters.order = w2g_db::queries::PhotoSortOrder::Oldest;
        pane.change_filter(window, cx);
        pane
    })
    .unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    draw(cx);
    assert!(cx.debug_bounds("photos-back-to-top").is_none());
    let (filters, first) = pane.read_with(cx, |pane, _| {
        assert_eq!(pane.page.as_ref().unwrap().total, 150);
        (pane.filters.clone(), photo_key(&pane.page_items()[0]))
    });
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    cx.simulate_click(select.center(), Modifiers::none());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..28 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page > 1) {
            break;
        }
    }
    assert!(pane.read_with(cx, |pane, _| {
        !pane.page_items().iter().any(|p| photo_key(p) == first)
    }));

    // A pending append launched from the old end cannot repopulate this new window.
    let (hold, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.page_gate = Some(gate));
    for _ in 0..8 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.extending.is_some()) {
            break;
        }
    }
    let deep_query = pane.read_with(cx, |pane, _| {
        assert!(pane.extending.is_some());
        pane.query_id
    });
    let trigger = cx
        .debug_bounds("photos-account")
        .expect("existing account picker");
    cx.simulate_click(trigger.center(), Modifiers::none());
    draw(cx);
    // Navigation keys inside the searchable picker belong to its list, not the gallery.
    assert!(cx.debug_bounds("photos-picker-all").is_some());
    cx.simulate_keystrokes("home");
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page > 1));
    cx.simulate_keystrokes("escape");
    draw(cx);
    for (language, label) in [
        (Language::En, "Back to top"),
        (Language::Vi, "Lên đầu danh sách"),
    ] {
        let tree = photo_accessibility(cx, language).unwrap();
        assert!(
            tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == label)
        );
    }
    let button = cx.debug_bounds("photos-back-to-top").unwrap();
    let viewport = cx.debug_bounds("photos-body").unwrap();
    let actions = cx.debug_bounds("photos-selection-bar").unwrap();
    assert_eq!(button.size, size(px(44.), px(44.)));
    assert_eq!(viewport.intersect(&button), button);
    assert!(actions.right() <= button.left());
    cx.simulate_click(button.center(), Modifiers::none());
    draw(cx);
    hold.try_send(()).unwrap();
    draw(cx);
    let top_query = pane.read_with(cx, |pane, _| {
        assert_ne!(pane.query_id, deep_query);
        assert_eq!(pane.filters, filters);
        assert_eq!(photo_key(&pane.page_items()[0]), first);
        assert_eq!(pane.gallery_scroll.offset().y, px(0.));
        assert!(pane.selection.selected.contains_key(&first));
        assert!(!pane.dialog_is_open());
        pane.query_id
    });
    assert!(cx.debug_bounds("photos-back-to-top").is_none());
    assert!(cx.update(|window, app| pane.read(app).focus.is_focused(window)));

    // When the first batch is retained the keyboard path moves in-place.
    cx.simulate_keystrokes("pagedown");
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.gallery_scroll.offset().y < px(0.)));
    cx.simulate_keystrokes("home");
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert_eq!(
            pane.query_id, top_query,
            "no reread for a retained first batch"
        );
        assert_eq!(pane.gallery_scroll.offset().y, px(0.));
        assert_eq!(photo_key(&pane.page_items()[0]), first);
        assert!(pane.selection.selected.contains_key(&first));
    });
    assert_eq!(w2g_db::db_version_token(&path), version);
}

#[gpui::test]
fn manual_scroll_back_to_the_first_photos_restores_the_original_aligned_columns(
    cx: &mut TestAppContext,
) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    let home = tempfile::tempdir().unwrap();
    let db = w2g_db::SyncDatabase::open(home.path().join("state.sqlite3")).unwrap();
    let widths = [175, 50, 100, 200, 75, 125, 60];
    let photos = (0..300)
        .map(|i| {
            let mut p = PhotoRecord::new(format!("concert-{i:03}"), "stage", PhotoStatus::Pending);
            p.width = Some(widths[i % widths.len()]);
            p.height = Some(100);
            p
        })
        .collect::<Vec<_>>();
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["stage"],
            &photos,
            None,
            &[PostRecord::new("stage")],
        )
        .unwrap();
    drop(db);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        PhotosPane::new(offline_runtime(runtime), window, cx)
    })
    .unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    let origin = pane.update_in(cx, |pane, window, cx| {
        pane.focus.focus(window, cx);
        let cols = pane.visible_columns;
        assert!(cols > 1);
        assert!(pane.layout.tiles[..cols].iter().all(|t| t.top() == px(0.)));
        pane.layout.tiles[..cols].to_vec()
    });
    let gallery = cx.debug_bounds("photos-gallery").unwrap();
    let wheel = |cx: &mut gpui::VisualTestContext, direction: f32| {
        cx.simulate_event(gpui::ScrollEvent {
            position: gallery.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), gallery.size.height * direction)),
            ..Default::default()
        });
    };
    cx.simulate_mouse_move(gallery.center(), None, Modifiers::none());
    for _ in 0..48 {
        wheel(cx, -0.8);
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    assert!(pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4));
    let query = pane.read_with(cx, |pane, _| pane.query_id);
    // Ordinary reverse scrolling, never Home, a page jump, or the footer button.
    for _ in 0..64 {
        wheel(cx, 0.8);
        draw(cx);
        if pane.read_with(cx, |pane, _| {
            pane.page.as_ref().unwrap().page == 1 && pane.gallery_scroll.offset().y == px(0.)
        }) {
            break;
        }
    }
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.page.as_ref().unwrap().page, 1);
        assert_eq!(pane.gallery_scroll.offset().y, px(0.));
        assert_eq!(
            pane.query_id, query,
            "manual return does not reload the feed"
        );
        assert_eq!(
            pane.layout.tiles[..origin.len()],
            origin,
            "all first-row photos start at their original zero-height line"
        );
    });
}

#[gpui::test]
fn same_batch_size_resize_preserves_the_deep_viewport_without_reading_again(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 299).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        PhotosPane::new(offline_runtime(runtime), window, cx)
    })
    .unwrap();
    cx.simulate_resize(size(px(1280.), px(720.)));
    draw(cx);
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    cx.simulate_click(select.center(), Modifiers::none());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..32 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    // Center the retained window away from both query boundaries, partly through
    // a row. Resizing must maintain the same normalized position in that row.
    pane.update(cx, |pane, cx| {
        let page = pane.page.as_ref().unwrap();
        assert!(page.page >= 4);
        assert_eq!(page.items.len() as i64, 4 * page.per_page);
        assert_eq!(pane.visible_columns, 5);
        let tile = pane.layout.tiles[page.items.len() / 2];
        pane.gallery_scroll
            .set_offset(gpui::point(px(0.), -tile.top() - px(17.)));
        cx.notify();
    });
    draw(cx);
    let snapshot = |cx: &mut gpui::VisualTestContext| {
        pane.read_with(cx, |pane, _| {
            let page = pane.page.as_ref().unwrap();
            let top = -pane.gallery_scroll.offset().y;
            let (item, tile) = page
                .items
                .iter()
                .zip(&pane.layout.tiles)
                .find(|(_, tile)| tile.bottom() > top)
                .unwrap();
            (
                photo_key(item),
                (tile.top() - top) / tile.size.height,
                tile.size.width,
                pane.query_id,
                page.page,
                page.per_page,
                page.items.iter().map(photo_key).collect::<Vec<_>>(),
                pane.selection.selected.clone(),
            )
        })
    };
    let (key, fraction, old_width, query, first, batch, keys, selected) = snapshot(cx);
    assert!(fraction < 0. && fraction > -1.);
    assert!(!selected.is_empty());
    let (_hold, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.page_gate = Some(gate));
    cx.simulate_resize(size(px(1360.), px(720.)));
    draw(cx);
    let (current, new_fraction, new_width, new_query, new_first, new_batch, new_keys, new_selected) =
        snapshot(cx);
    assert!(new_width > old_width);
    assert_eq!(current, key);
    assert!((new_fraction - fraction).abs() * f32::from(new_width) < 1.);
    assert_eq!((new_query, new_first, new_batch), (query, first, batch));
    assert_eq!(new_keys, keys);
    assert_eq!(new_selected, selected);
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading && pane.extending.is_none() && pane.page_gate.is_some());
        assert!(pane.viewport_anchor.is_none());
    });
}

#[gpui::test]
fn marquee_drag_selects_visible_tiles_and_keeps_hidden_selection(cx: &mut TestAppContext) {
    use gpui::{MouseButton, point};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let keys = seed_cleanup_pages(&path, 239).unwrap();
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.update(|_, app| app.set_reduce_motion(true));
    cx.simulate_accessibility_activation();

    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        draw(cx);
        pane.update(cx, |pane, cx| {
            pane.selection.clear();
            let hidden = keys
                .iter()
                .find(|key| !pane.page_items().iter().any(|p| photo_key(p) == **key))
                .unwrap()
                .clone();
            pane.selection.selected.insert(hidden, "uploaded".into());
            cx.notify();
        });
        draw(cx);

        let first = cx.debug_bounds("photos-media-0").unwrap();
        let second = cx.debug_bounds("photos-media-1").unwrap();
        let start = point(first.left() + px(8.), first.top() + px(48.));
        let end = point(second.right() - px(8.), second.top() + px(80.));
        let baseline = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
        let expected = pane.read_with(cx, |pane, _| {
            let rectangle = gpui::Bounds::new(start, size(end.x - start.x, end.y - start.y));
            let viewport = pane.gallery_scroll.bounds();
            let offset = pane.gallery_scroll.offset();
            let mut selected = baseline.clone();
            for (photo, tile) in pane.page_items().iter().zip(&pane.layout.tiles) {
                let mut tile = *tile;
                tile.origin += viewport.origin + offset;
                if tile.intersects(&rectangle) {
                    selected.insert(photo_key(photo), photo.status.clone());
                }
            }
            selected
        });
        assert_eq!(
            expected.len(),
            baseline.len() + 2,
            "fixture rectangle covers two real rendered tiles"
        );
        let marker_label = pane.read_with(cx, |pane, _| {
            let photo = &pane.page_items()[0];
            format!(
                "{} {}",
                tr("Deselect"),
                photo.filename.as_deref().unwrap_or(&photo.pid)
            )
        });
        let marker_clickable = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                window.draw(app).clear(app);
                let tree: serde_json::Value =
                    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                let marker = tree["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .find(|node| {
                        node["aria"]["role"] == "Button" && node["aria"]["label"] == marker_label
                    })
                    .expect("selected photo keeps its visible selection control");
                marker["aria"]["on_action"]
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|action| action == "Click"))
            })
        };
        let before_drag = pane.update(cx, |pane, cx| {
            let third = pane.page_items()[2].clone();
            assert!(!expected.contains_key(&photo_key(&third)));
            pane.selection.toggle(&third);
            cx.notify();
            pane.selection.selected.clone()
        });
        draw(cx);
        let (hold, gate) = async_channel::bounded(1);
        pane.update(cx, |pane, _| pane.action_gate = Some(gate));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        draw(cx);
        pane.update_in(cx, |pane, window, cx| {
            assert!(!pane.selection_action_ready());
            // Even a stale callback or direct keyboard command is refused.
            for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
                pane.request_action(kind, window, cx);
            }
            assert!(pane.action_gate.is_some() && !pane.busy && !pane.dialog_is_open());
        });
        pane.read_with(cx, |pane, _| {
            assert!(pane.marquee.active());
            assert_eq!(
                pane.selection.selected, before_drag,
                "preview does not commit the selection early"
            );
        });
        assert!(
            !marker_clickable(cx),
            "Select is disabled during a marquee preview"
        );
        cx.update(|window, app| {
            use gpui_component::ActiveTheme as _;
            let expected_fill = app.theme().primary.opacity(0.16);
            let middle = ((start + end) * 0.5).scale(window.scale_factor());
            assert!(
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.background.as_solid() == Some(expected_fill)
                        && quad.bounds.contains(&middle)),
                "the real drag paints its theme-colored rectangle"
            );
        });
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        draw(cx);
        pane.update(cx, |pane, _| {
            assert!(!pane.marquee.active() && !pane.dialog_is_open());
            assert_eq!(pane.selection.selected, expected);
            assert!(pane.selection_action_ready());
            assert!(pane.action_gate.take().is_some(), "no cleanup job ran");
        });
        assert!(
            marker_clickable(cx),
            "Select is actionable after marquee release"
        );
        drop(hold);

        // Ctrl toggles intersected tiles against the previous baseline.
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::none()
        };
        cx.simulate_mouse_down(start, MouseButton::Left, ctrl);
        cx.simulate_mouse_move(end, MouseButton::Left, ctrl);
        cx.simulate_mouse_up(end, MouseButton::Left, ctrl);
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            baseline
        );

        // Crossing the threshold is sticky: returning to the origin cannot
        // turn the release into an ordinary click on the first photo.
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
        draw(cx);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.selection.selected, baseline);
            assert!(!pane.loupe_is_open());
        });

        // Shift adds and Escape cancels without clearing previously selected photos.
        let shift = Modifiers::shift();
        cx.simulate_mouse_down(start, MouseButton::Left, shift);
        cx.simulate_mouse_move(end, MouseButton::Left, shift);
        draw(cx);
        cx.simulate_keystrokes("escape");
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.simulate_mouse_up(start, MouseButton::Left, shift);
        // Key repeat can outlive the pointer release too.
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: true,
            prefer_character_input: false,
        });
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            baseline
        );
        assert!(!pane.read_with(cx, |pane, _| pane.dialog_is_open()));
        cx.simulate_mouse_down(start, MouseButton::Left, shift);
        cx.simulate_mouse_move(end, MouseButton::Left, shift);
        cx.simulate_mouse_up(end, MouseButton::Left, shift);
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            expected
        );

        // An accessible Inspect route can open and dismiss the Loupe before
        // the pointer is released. The stale Ctrl drag must not deselect the
        // two original photos after the overlay disappears.
        cx.simulate_mouse_down(start, MouseButton::Left, ctrl);
        cx.simulate_mouse_move(end, MouseButton::Left, ctrl);
        pane.update_in(cx, |pane, window, cx| {
            let key = photo_key(&pane.page_items()[0]);
            pane.open_photo(key.0, key.1, window, cx);
        });
        draw(cx);
        assert!(pane.read_with(cx, |pane, _| pane.loupe_is_open()));
        cx.simulate_keystrokes("escape");
        draw(cx);
        cx.simulate_mouse_up(end, MouseButton::Left, ctrl);
        draw(cx);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.selection.selected, expected);
            assert!(!pane.dialog_is_open());
        });

        // Resize during a drag cancels rather than applying obsolete geometry.
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_resize(size(px(width + 20.), px(height)));
        draw(cx);
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            expected
        );
        assert!(!pane.read_with(cx, |pane, _| pane.dialog_is_open()));

        let first = cx.debug_bounds("photos-media-0").unwrap();
        let start = point(first.left() + px(8.), first.top() + px(48.));
        let end = point(first.right() - px(8.), first.top() + px(80.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        cx.simulate_event(gpui::ScrollEvent {
            position: end,
            delta: gpui::ScrollDelta::Pixels(point(px(0.), -px(70.))),
            ..Default::default()
        });
        draw(cx);
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            expected
        );

        pane.update_in(cx, |pane, window, cx| pane.back_to_top(window, cx));
        draw(cx);
        let first = cx.debug_bounds("photos-media-0").unwrap();
        let start = point(first.left() + px(8.), first.top() + px(48.));
        let end = point(first.right() - px(8.), first.top() + px(80.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
        pane.update_in(cx, |pane, window, cx| {
            pane.filters.status = "trashed".into();
            pane.change_filter(window, cx);
        });
        draw(cx);
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        draw(cx);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.selection.selected, expected);
            assert!(!pane.dialog_is_open());
        });
        pane.update_in(cx, |pane, window, cx| {
            pane.filters.status.clear();
            pane.change_filter(window, cx);
        });
        draw(cx);
    }
    assert_eq!(w2g_db::db_version_token(&path), version);
}

#[gpui::test]
fn active_selection_toggles_clicks_but_keyboard_can_inspect(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 9).unwrap();
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(1280.), px(720.)));
    cx.update(|_, app| app.set_reduce_motion(true));
    draw(cx);
    let first = photo_control_bounds(cx, "photos-select-0")
        .unwrap()
        .center();
    cx.simulate_click(first, Modifiers::none());
    draw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.selection.selected.len()),
        1
    );
    let second = cx.debug_bounds("photos-media-1").unwrap().center();
    cx.simulate_click(second, Modifiers::none());
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.selection.selected.len(), 2);
        assert!(!pane.loupe_is_open());
    });
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    cx.simulate_keystrokes("escape");
    draw(cx);
    cx.simulate_click(second, Modifiers::none());
    draw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.selection.selected.len()),
        1
    );
    let first_tile = cx.debug_bounds("photos-media-0").unwrap().center();
    cx.simulate_click(first_tile, Modifiers::none());
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert!(pane.selection.selected.is_empty());
        assert!(!pane.loupe_is_open());
    });
    cx.simulate_click(first_tile, Modifiers::none());
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    assert_eq!(w2g_db::db_version_token(&path), version);
}

#[gpui::test]
fn delayed_fullscreen_requests_serialize_and_reverse_the_latest_intent(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 20).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(960.), px(560.)));
    draw(cx);
    // Simulate an enter that has been requested but not confirmed by a compositor.
    pane.update_in(cx, |pane, window, cx| {
        assert!(!window.is_fullscreen());
        pane.fullscreen_epoch = 1;
        pane.fullscreen_request = Some(GalleryFullscreenRequest {
            pending: true,
            desired: true,
            id: 1,
            unconfirmed: false,
        });
        pane.watch_fullscreen_confirmation(window, cx, 1);
        pane.request_gallery_fullscreen(true, window, cx);
        assert!(
            !window.is_fullscreen(),
            "duplicate enter must not toggle the platform"
        );
        pane.focus.focus(window, cx);
    });
    cx.background_executor.advance_clock(Duration::from_secs(3));
    draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.fullscreen_change_unconfirmed()));
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    cx.simulate_keystrokes("escape");
    draw(cx);
    pane.update_in(cx, |pane, window, cx| {
        assert_eq!(
            pane.fullscreen_request,
            Some(GalleryFullscreenRequest {
                pending: true,
                desired: false,
                id: 1,
                unconfirmed: true
            })
        );
        pane.leave_workspace(window, cx);
        pane.enter_workspace(cx);
        assert_eq!(
            pane.fullscreen_request,
            Some(GalleryFullscreenRequest {
                pending: true,
                desired: false,
                id: 1,
                unconfirmed: true
            })
        );
        // The delayed platform enter must be corrected once, even after route reentry.
        window.toggle_fullscreen();
    });
    draw(cx);
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    assert!(pane.read_with(cx, |pane, _| pane.fullscreen_request.is_none()));

    // A refused or delayed exit cannot cause repeated toggles. The normal
    // chrome may return immediately, allowing navigation and window controls.
    cx.update(|window, _| window.toggle_fullscreen());
    draw(cx);
    pane.update_in(cx, |pane, window, cx| {
        crate::test_support::hold_fullscreen_exit(pane, window, cx);
        pane.request_gallery_fullscreen(false, window, cx);
        pane.leave_workspace(window, cx);
        assert!(
            window.is_fullscreen(),
            "duplicate exit must not toggle the platform"
        );
        assert!(pane.waiting_to_exit_fullscreen(window));
        assert!(!pane.immersive_gallery(window));
    });
    cx.background_executor.advance_clock(Duration::from_secs(3));
    draw(cx);
    pane.update_in(cx, |pane, window, _| {
        assert!(
            window.is_fullscreen(),
            "no acknowledgement must never authorize a second toggle"
        );
        assert!(pane.fullscreen_change_unconfirmed());
        window.toggle_fullscreen();
    });
    draw(cx);
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    assert!(pane.read_with(cx, |pane, _| pane.fullscreen_request.is_none()));
}
