#[cfg(debug_assertions)]
fn populate_grid(
    pane: &mut PhotosPane,
    fixture: &PhotoItem,
) -> Result<(), std::num::TryFromIntError> {
    use image::{Frame, Rgba, RgbaImage};

    let per_page = pane.filters.per_page;
    // The actual test window renders a normal page with in-memory pixels
    // instead of asking the CDN to resolve any of the synthetic item keys.
    let items: Vec<_> = [(120, 180), (150, 200), (180, 120)]
        .into_iter()
        .cycle()
        .take(usize::try_from(per_page)?)
        .enumerate()
        .map(|(i, (width, height))| {
            let mut photo = fixture.clone();
            photo.pid = format!("fixture-{i}");
            photo.filename = Some(format!("Ảnh mùa đông 微博精选 {i}.jpg"));
            photo.album_name = Some("Mùa thu Hà Nội 微博精选".to_owned());
            photo.width = Some(i64::from(width));
            photo.height = Some(i64::from(height));
            let image = RgbaImage::from_pixel(width, height, Rgba([60, 90, 130, 255]));
            pane.thumbnails.insert(
                photo_key(&photo),
                Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
            );
            photo
        })
        .collect();
    pane.page = Some(PhotosPage {
        items,
        total: per_page * 3,
        page: 1,
        per_page,
        pages: 3,
    });
    Ok(())
}

#[cfg(debug_assertions)]
fn check_grid_position(
    cx: &mut VisualTestContext,
    select: gpui::Point<gpui::Pixels>,
) -> Option<()> {
    let before = cx.debug_bounds("photos-media-0")?;
    for id in ["photos-album", "photos-account"] {
        let trigger = cx.debug_bounds(id)?;
        cx.simulate_click(trigger.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let picker = cx.debug_bounds("photos-picker-all")?;
        assert!(picker.top() >= trigger.bottom() || picker.bottom() <= trigger.top());
        assert!(picker.left() < trigger.right() && picker.right() >= trigger.left());
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("photos-picker-all").is_none());
    }
    assert!(cx.debug_bounds("photos-selection-actions").is_none());
    cx.simulate_click(select, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("photos-selection-actions").is_some());
    assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_photo_grid_renders_square_media_and_first_row_actions(cx: &mut TestAppContext) {
    use gpui::{Decorations, Tiling, px, size};

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let fixture =
        make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).expect("seed the grid photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let platform = cx.clone();
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts the typed Studio view");
    let handle = cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
        window.window_handle()
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, cx| {
        assert!(studio.dashboard.read(cx).has_loaded_state());
        studio.photos.as_ref().unwrap().clone()
    });
    let four = ("photos-media-3", "photos-select-3");
    let five = ("photos-media-4", "photos-select-4");
    let six = ("photos-media-5", "photos-select-5");
    let seven = ("photos-media-6", "photos-select-6");
    for (width, height, client, compact, (last_tile, last_select)) in [
        (960., 560., false, true, four),
        (1024., 768., false, true, five),
        (1100., 660., false, true, four),
        (1280., 720., false, false, five),
        (1440., 900., false, false, six),
        (1600., 900., false, false, seven),
        (960., 560., true, true, four),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        platform.simulate_window_decorations_change(
            handle,
            if client {
                Decorations::Client {
                    tiling: Tiling::default(),
                }
            } else {
                Decorations::Server
            },
        );
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            assert!(!pane.loading && pane.error.is_none());
            populate_grid(pane, &fixture).expect("valid fixture page size");
            cx.notify();
        });
        cx.run_until_parked();
        let mut bounds = |id| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{width}x{height}: missing rendered {id}"))
        };
        let first = bounds("photos-media-0");
        let last = bounds(last_tile);
        let select = bounds(last_select);
        let body = bounds("photos-body");
        let gallery = bounds("photos-gallery");
        let footer = bounds("photos-pagination");
        let (actual_viewport, scale) =
            cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
        assert_eq!(actual_viewport, size(px(width), px(height)));
        assert!(
            cx.debug_bounds("photos-status").is_some() && cx.debug_bounds("photos-sort").is_some(),
            "unified status and sort pickers should stay visible at {width}x{height}, scale {scale}"
        );
        assert_eq!(first.size.width, first.size.height);
        assert_eq!(first.size, last.size);
        assert_eq!(first.origin.y, last.origin.y);
        assert!(first.origin.x < last.origin.x && last.right() <= body.right());
        assert!(
            select.origin.y >= last.bottom(),
            "{width}x{height}, scale {scale}: Select {select:?} overlaps square media {last:?}"
        );
        assert!(
            select.bottom() <= body.bottom() && select.bottom() <= gallery.bottom(),
            "{width}x{height}, scale {scale}, client {client}, compact {compact}: Select {select:?} is clipped; media {last:?}, gallery {gallery:?}, body {body:?}, footer {footer:?}"
        );
        assert!(
            select.origin.x >= last.origin.x && select.right() <= last.right(),
            "{width}x{height}, scale {scale}: Select {select:?} extends outside its card width {last:?}"
        );
        assert!(footer.origin.y >= body.bottom());
        // Kit's client border is one pixel plus its 20px Linux shadow.
        let frame_bottom = if client {
            if cfg!(target_os = "linux") { 21. } else { 1. }
        } else {
            0.
        };
        assert_eq!(footer.bottom(), px(height - 12. - frame_bottom));
        check_grid_position(cx, select.center())
            .expect("open and close both filters before selecting a photo");
        pane.update(cx, |pane, cx| {
            assert_eq!(pane.selection.selected.len(), 1);
            pane.selection.clear();
            cx.notify();
        });
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn photos_gallery_fills_viewport_height_without_bottom_void(cx: &mut TestAppContext) {
    use gpui::{px, size};

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let fixture =
        make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).expect("seed the grid photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts the typed Studio view");
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    check_compact_selection_first_overflow(cx, &pane, &fixture);
    for (width, height) in [
        (960., 560.),
        (1024., 768.),
        (1100., 720.),
        (1280., 720.),
        (1440., 900.),
        (1600., 900.),
        (1920., 1080.),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let (count, query) = pane.update(cx, |pane, cx| {
            populate_grid(pane, &fixture).expect("valid fixture page size");
            cx.notify();
            (pane.page_items().len(), pane.query_id)
        });
        settle_gallery_layout(cx);
        let body = cx.debug_bounds("photos-body").expect("photos body");
        let gallery = cx.debug_bounds("photos-gallery").expect("photos gallery");
        let last_tile = cx
            .debug_bounds("photos-tile-last")
            .expect("last photo tile");
        let (_, _, _, compact) = gallery_metrics(width, height);
        let container_bottom = if compact {
            body.bottom()
        } else {
            gallery.bottom()
        };
        let slack = container_bottom - last_tile.bottom();
        if compact {
            assert!(
                slack <= px(12.),
                "{width}x{height}: gallery {gallery:?}, body {body:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
            );
            pane.update(cx, |pane, cx| {
                pane.body_scroll.scroll_to_bottom();
                cx.notify();
            });
            settle_gallery_layout(cx);
            let last = cx.debug_bounds("photos-tile-last").unwrap();
            cx.simulate_click(
                last.center(),
                gpui::Modifiers {
                    control: true,
                    ..Default::default()
                },
            );
        } else {
            assert!(
                last_tile.bottom() <= gallery.bottom(),
                "{width}x{height}: last tile {last_tile:?} overflows gallery {gallery:?} (per_page={count})"
            );
            assert!(
                slack <= px(64.),
                "{width}x{height}: gallery {gallery:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
            );
            let viewport_height = cx.update(|window, _| content_viewport(window).height);
            pane.read_with(cx, |pane, _| {
                assert_eq!(
                    pane.wide_gallery_chrome
                        .map(|chrome| viewport_height - chrome),
                    Some(gallery.size.height),
                    "{width}x{height}: fit the rendered gallery instead of estimated chrome"
                );
                assert_eq!(
                    pane.query_id, query,
                    "fitting chrome must not query another page"
                );
                assert_eq!(pane.page_items().len(), count);
                assert_eq!(
                    pane.gallery_scroll.max_offset().y,
                    px(0.),
                    "{width}x{height}: wide gallery should fit without vertical scroll"
                );
            });
            click_cleanup_control(cx, "photos-select-0").expect("select a photo");
        }
        settle_gallery_layout(cx);
        let container = if compact {
            "photos-body"
        } else {
            "photos-gallery"
        };
        let visible = cx.debug_bounds(container).unwrap();
        let selected_last = cx.debug_bounds("photos-tile-last").unwrap();
        let actions = cx.debug_bounds("photos-selection-actions").unwrap();
        assert!(
            selected_last.bottom() <= visible.bottom() && visible.bottom() <= actions.top(),
            "{width}x{height}: last tile {selected_last:?} clipped by selection in {visible:?}"
        );
        pane.read_with(cx, |pane, _| {
            if !compact {
                assert_eq!(pane.gallery_scroll.max_offset().y, px(0.));
            }
            assert_eq!(pane.query_id, query);
            assert_eq!(pane.page_items().len(), count);
            assert_eq!(pane.selection.selected.len(), 1);
        });
        click_cleanup_control(cx, "photos-clear").expect("clear selection");
        settle_gallery_layout(cx);
        if !compact {
            assert_eq!(cx.debug_bounds("photos-tile-last"), Some(last_tile));
        }
    }
    check_photo_notice(cx, &pane, &fixture);
    assert!(
        check_mixed_notice_scrolling(cx, &studio, &pane, &fixture).is_some(),
        "both notices and the compact viewport must be rendered"
    );
}

#[cfg(debug_assertions)]
fn check_compact_selection_first_overflow(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) {
    use gpui::{px, size};

    // Four columns and a partial second row fit until the selection bar appears.
    cx.simulate_resize(size(px(960.), px(730.)));
    cx.run_until_parked();
    let scroll = pane.update(cx, |pane, cx| {
        populate_grid(pane, fixture).expect("valid fixture page size");
        let page = pane.page.as_mut().unwrap();
        page.items.truncate(5);
        page.total = 5;
        page.pages = 1;
        cx.notify();
        pane.body_scroll.clone()
    });
    settle_gallery_layout(cx);
    for selector in ["photos-select-0", "photos-select-4"] {
        assert_eq!(scroll.offset().y, px(0.));
        assert_eq!(scroll.max_offset().y, px(0.));
        click_cleanup_control(cx, selector).expect("select a visible photo");
        settle_gallery_layout(cx);
        assert!(scroll.max_offset().y > px(0.));
        if selector == "photos-select-0" {
            assert_eq!(scroll.offset().y, px(0.), "keep the first row in place");
        } else {
            let last = cx.debug_bounds("photos-tile-last").unwrap();
            let body = cx.debug_bounds("photos-body").unwrap();
            assert!(
                last.bottom() <= body.bottom(),
                "{last:?} clipped in {body:?}"
            );
        }
        click_cleanup_control(cx, "photos-clear").expect("clear selection");
        settle_gallery_layout(cx);
    }
}

#[cfg(debug_assertions)]
fn settle_gallery_layout(cx: &mut VisualTestContext) {
    // TestWindow has no platform frame loop. A resize can already have
    // queued a sample before populated results mounted their selection bar.
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.simulate_next_frame(app);
        });
    }
    cx.run_until_parked();
}

#[cfg(debug_assertions)]
fn check_photo_notice(cx: &mut VisualTestContext, pane: &Entity<PhotosPane>, fixture: &PhotoItem) {
    use gpui::{px, size};

    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    let populated = pane.update(cx, |pane, cx| {
        let result = populate_grid(pane, fixture);
        cx.notify();
        result
    });
    assert!(populated.is_ok(), "{populated:?}");
    settle_gallery_layout(cx);
    let geometry = |cx: &mut VisualTestContext| {
        ["photos-gallery", "photos-body", "photos-tile-last"].map(|name| cx.debug_bounds(name))
    };
    let before = geometry(cx);
    assert!(before.iter().all(Option::is_some));
    pane.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            "Ảnh chưa được chuyển vì thao tác dọn dẹp cần kiểm tra lại. "
                .repeat(8)
                .into(),
        ));
    });
    cx.run_until_parked();
    let notice = cx.debug_bounds("studio-notice-photos");
    assert!(notice.is_some_and(|notice| notice.size.height > px(80.)));
    assert_eq!(
        geometry(cx),
        before,
        "the wrapped toast must not move the gallery"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y),
        px(0.)
    );

    let dismiss = cx.debug_bounds("dismiss-studio-notice-photos");
    assert!(dismiss.is_some());
    if let Some(dismiss) = dismiss {
        cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
    assert_eq!(geometry(cx), before);

    check_gallery_page_reset_when_scrolled(cx, pane);
    check_photo_pager_with_notice(cx, pane, fixture);
}

#[cfg(debug_assertions)]
fn check_gallery_page_reset_when_scrolled(cx: &mut VisualTestContext, pane: &Entity<PhotosPane>) {
    use gpui::{point, px};

    // Add another set of rendered tiles with distinct keys and existing
    // in-memory thumbnails. The overflow must come from content, not a toast.
    pane.update(cx, |pane, cx| {
        add_fixture_overflow(pane);
        cx.notify();
    });
    cx.run_until_parked();
    let max_scroll = pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y);
    assert!(
        max_scroll > px(0.),
        "extra rendered rows must overflow the gallery"
    );
    pane.update(cx, |pane, cx| {
        pane.gallery_scroll
            .set_offset(point(px(0.), -max_scroll.min(px(120.))));
        cx.notify();
    });
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        assert!(
            pane.gallery_scroll.offset().y < px(0.),
            "a painted frame must be scrolled"
        );
        pane.set_page_for_test(2, window, cx);
        assert_eq!(pane.filters.page, 2);
        assert_eq!(pane.gallery_scroll.offset().y, px(0.));
    });
}

#[cfg(debug_assertions)]
fn add_fixture_overflow(pane: &mut PhotosPane) {
    if let Some(page) = &mut pane.page {
        let first_rows = page.items.clone();
        for mut photo in first_rows {
            let thumbnail = pane.thumbnails.get(&photo_key(&photo)).cloned();
            photo.pid += "-overflow";
            if let Some(thumbnail) = thumbnail {
                pane.thumbnails.insert(photo_key(&photo), thumbnail);
            }
            page.items.push(photo);
        }
    }
}

#[cfg(debug_assertions)]
fn check_photo_pager_with_notice(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) {
    use gpui::{px, size};

    cx.simulate_resize(size(px(960.), px(560.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.size = 18;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    let populated = pane.update_in(cx, |pane, window, cx| {
        pane.filters.page = 1;
        let result = populate_grid(pane, fixture);
        pane.jump
            .update(cx, |jump, cx| jump.set_value("2", window, cx));
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Success,
            "Photos checked and updated.".into(),
        ));
        cx.notify();
        result
    });
    assert!(populated.is_ok(), "{populated:?}");
    cx.run_until_parked();
    let notice = cx.debug_bounds("studio-notice-photos");
    let pager = cx.debug_bounds("photos-pagination");
    assert!(
        notice
            .zip(pager)
            .is_some_and(|(n, p)| n.bottom() < p.origin.y)
    );
    let before = pane.read_with(cx, |pane, cx| {
        assert_eq!(pane.filters.page, 1);
        assert_eq!(pane.jump.read(cx).value(), "2");
        pane.query_id
    });
    let go = cx.debug_bounds("photos-page-go");
    assert!(go.is_some());
    if let Some(go) = go {
        cx.simulate_click(go.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    // The empty SQLite fixture can clamp a settled page 2 back to 1,
    // but the clickable Go button must still dispatch a new page query.
    assert_ne!(pane.read_with(cx, |pane, _| pane.query_id), before);
    assert!(cx.debug_bounds("studio-notice-photos").is_some());
}

#[cfg(debug_assertions)]
fn check_mixed_notice_scrolling(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) -> Option<()> {
    use gpui::px;

    // The compact pager check leaves its photo notice showing at 960×560.
    // Emit an older Sync result, then replace the photo result with a
    // longer one so the scrollable receipt and an older dismissal coexist.
    let (dashboard, notices) = studio.read_with(cx, |studio, _| {
        (studio.dashboard.clone(), studio.notices.clone())
    });
    dashboard.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Global Sync fixture finished.".into(),
        ));
    });
    let body = pane.update(cx, |pane, cx| {
        pane.filters.page = 1;
        populate_grid(pane, fixture).ok()?;
        add_fixture_overflow(pane);
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            "Photo review found an item that needs a closer look before changing the library. "
                .repeat(24)
                .into(),
        ));
        cx.notify();
        Some(pane.body_scroll.clone())
    })?;
    settle_gallery_layout(cx);
    let scroll = notices.read_with(cx, |notices, _| {
        notices.test_message_scroll(NoticeSource::Photos)
    })?;
    let position = cx.debug_bounds("studio-notice-message-photos")?.center();
    cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    let position = cx.debug_bounds("studio-notice-message-photos")?.center();
    let max_scroll = scroll.max_offset().y;
    assert!(max_scroll > px(0.), "the full receipt exceeds its viewport");
    assert_eq!(scroll.offset().y, px(0.));
    assert!(body.max_offset().y > px(0.), "Photos can also scroll");
    let old_body_offset = body.offset();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -max_scroll)),
        modifiers: gpui::Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    settle_gallery_layout(cx);
    assert_eq!(
        scroll.offset().y,
        -max_scroll,
        "the final line is reachable"
    );
    assert_eq!(
        body.offset(),
        old_body_offset,
        "Photos did not take the wheel"
    );

    let dismiss = cx.debug_bounds("dismiss-studio-notice-sync")?.center();
    assert!(cx.update(|window, _| window.fully_visible_bounds().contains(&dismiss)));
    cx.simulate_click(dismiss, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    assert!(cx.debug_bounds("studio-notice-photos").is_some());
    Some(())
}
