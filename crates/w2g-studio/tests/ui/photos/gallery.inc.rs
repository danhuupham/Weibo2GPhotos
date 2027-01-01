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
        total: per_page,
        page: 1,
        per_page,
        pages: 1,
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
    // Closing the pickers hides the contextual marker. Re-enter the tile and
    // require its click target to return to exactly the same position.
    let revealed = photo_control_bounds(cx, "photos-select-2")?;
    assert_eq!(revealed.center(), select);
    cx.simulate_click(revealed.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("photos-selection-actions").is_some());
    assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_photo_grid_preserves_aspects_and_first_row_actions(cx: &mut TestAppContext) {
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
    for (width, height, client, compact) in [
        (960., 560., false, true),
        (1024., 768., false, true),
        (1100., 660., false, true),
        (1280., 720., false, false),
        (1440., 900., false, false),
        (1600., 900., false, false),
        (960., 560., true, true),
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
        let middle = bounds("photos-media-1");
        let last = bounds("photos-media-2");
        let body = bounds("photos-body");
        let gallery = bounds("photos-gallery");
        let tools = bounds("photos-query-tools");
        let select = photo_control_bounds(cx, "photos-select-2").unwrap();
        let (actual_viewport, scale) =
            cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
        assert_eq!(actual_viewport, size(px(width), px(height)));
        assert!(
            cx.debug_bounds("photos-status").is_some() && cx.debug_bounds("photos-sort").is_some(),
            "unified status and sort pickers should stay visible at {width}x{height}, scale {scale}"
        );
        for (tile, ratio) in [(first, 2. / 3.), (middle, 0.75), (last, 1.5)] {
            assert!(
                (tile.size.width - tile.size.height * ratio).abs() <= px(2.),
                "{width}×{height}: {tile:?}"
            );
            assert_eq!(tile.size.width, first.size.width);
        }
        assert_eq!(middle.left() - first.right(), px(4.));
        assert_eq!(last.left() - middle.right(), px(4.));
        assert_eq!(first.origin.y, last.origin.y);
        assert!(first.origin.x < last.origin.x && last.right() <= body.right());
        assert_eq!(last.intersect(&select), select);
        assert_eq!(select.right(), last.right());
        assert_eq!(select.bottom(), last.bottom());
        assert!(select.size.width >= px(28.) && select.size.height >= px(28.));
        assert!(
            select.bottom() <= body.bottom() && select.bottom() <= gallery.bottom(),
            "{width}x{height}, scale {scale}, client {client}, compact {compact}: Select {select:?} is clipped; media {last:?}, gallery {gallery:?}, body {body:?}, query tools {tools:?}"
        );
        assert!(
            select.origin.x >= last.origin.x && select.right() <= last.right(),
            "{width}x{height}, scale {scale}: Select {select:?} extends outside its card width {last:?}"
        );
        assert!(tools.bottom() <= body.top());
        // Kit's client border is one pixel plus its 20px Linux shadow.
        let frame_bottom = if client {
            if cfg!(target_os = "linux") { 21. } else { 1. }
        } else {
            0.
        };
        let status = cx
            .debug_bounds("studio-status-bar")
            .expect("workspace status");
        assert_eq!(status.bottom(), px(height - frame_bottom));
        assert_eq!(body.bottom(), status.top() - px(12.));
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
fn gallery_tracks_toolbar_inset_and_keeps_metadata_meaningful(cx: &mut TestAppContext) {
    use w2g_db::queries::PhotoSortOrder;
    use w2g_studio_core::preferences::{FontCatalog, Typeface};

    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let mut fixture = make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).unwrap();
    fixture.photo_score = 100.0;
    fixture.is_favorite = 1;
    fixture.live_video_url = Some("https://example.invalid/live".to_owned());
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let mono = cx.update(|app| {
        app.text_system()
            .add_fonts(vec![std::borrow::Cow::Borrowed(
                w2g_studio_core::assets::MONO_FONT_TTF,
            )])
            .unwrap();
        FontCatalog::get(app)
            .choices()
            .find(|font| font.family() == "Space Mono")
            .unwrap()
    });
    for (text_size, language, scheme, font) in [
        (14, Language::En, theme::Preference::Light, Typeface::System),
        (18, Language::Vi, theme::Preference::Dark, Typeface::System),
        (18, Language::En, theme::Preference::Light, mono),
    ] {
        cx.update(|app| {
            let mut style = Style::default().with_language(language);
            style.size = text_size;
            style.font = font;
            style.color_scheme = scheme;
            style.reduce_motion = true;
            app.set_global(style);
        });
        let runtime = runtime.clone();
        let (root, visual) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        visual.simulate_accessibility_activation();
        let studio = root
            .read_with(visual, |root, _| StudioRoot::entity(root))
            .unwrap();
        visual.update(|window, app| {
            studio.update(app, |studio, cx| {
                studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
            });
        });
        visual.run_until_parked();
        let pane = studio.read_with(visual, |studio, _| studio.photos.as_ref().unwrap().clone());
        let tree = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json().unwrap()
            })
        };
        for (width, height) in [(960., 560.), (1600., 900.)] {
            visual.simulate_resize(size(px(width), px(height)));
            visual.run_until_parked();
            pane.update(visual, |pane, cx| {
                pane.filters.order = PhotoSortOrder::Newest;
                pane.selection.clear();
                populate_grid(pane, &fixture).unwrap();
                let page = pane.page.as_mut().unwrap();
                page.items[1].status = "failed".to_owned();
                page.items[2].status = "multi_face".to_owned();
                pane.thumbnails.insert(
                    photo_key(&page.items[1]),
                    Err("synthetic thumbnail failure".to_owned()),
                );
                cx.notify();
            });
            settle_gallery_layout(visual);
            let toolbar = visual.debug_bounds("studio-toolbar").unwrap();
            let heading = visual.debug_bounds("workspace-heading").unwrap();
            let body = visual.debug_bounds("photos-body").unwrap();
            let media = visual.debug_bounds("photos-media-0").unwrap();
            let (rem, scale) =
                visual.update(|window, _| (window.rem_size(), window.scale_factor()));
            assert_eq!(rem, px(f32::from(text_size)));
            let inset = rem * 1.25;
            let close = |a, b| (f32::from(a - b) * scale).abs() <= 1.;
            assert!(close(body.left() - toolbar.left(), inset));
            assert!(close(toolbar.right() - body.right(), inset));
            assert!(close(heading.left(), body.left()));
            assert!(media.size.width < media.size.height);
            assert!(visual.debug_bounds("photos-caption-0").is_none());
            assert!(visual.debug_bounds("photos-score-0").is_none());
            visual.simulate_mouse_move(media.center(), None, gpui::Modifiers::none());
            visual.run_until_parked();
            let caption = visual.debug_bounds("photos-caption-0").unwrap();
            assert_eq!(media.intersect(&caption), caption);
            assert_eq!(visual.debug_bounds("photos-media-0"), Some(media));
            visual.simulate_mouse_move(heading.center(), None, gpui::Modifiers::none());
            visual.run_until_parked();
            assert!(visual.debug_bounds("photos-caption-0").is_none());
            let labels = tree(visual);
            assert!(!labels.contains("100.0"));
            assert!(labels.contains(language.translate("Uploaded")));
            assert!(labels.contains("★") && labels.contains("Live"));
            assert!(labels.contains("Mùa thu Hà Nội 微博精选"));
            assert!(visual.debug_bounds("photos-select-0").is_none());
            let select = photo_control_bounds(visual, "photos-select-0").unwrap();
            visual.simulate_click(select.center(), gpui::Modifiers::none());
            visual.run_until_parked();
            assert_eq!(
                pane.read_with(visual, |pane, _| pane.selection.selected.len()),
                1
            );
            assert_eq!(visual.debug_bounds("photos-media-0"), Some(media));

            // The same visible result and selection should have exactly the
            // same tile controls, caption and status regardless of sort mode.
            let before_select = photo_control_bounds(visual, "photos-select-0").unwrap();
            let before = inspect_summaries(&tree(visual));
            let before_caption = visual.debug_bounds("photos-caption-0").unwrap();
            pane.update(visual, |pane, cx| {
                pane.filters.order = PhotoSortOrder::Uploads;
                cx.notify();
            });
            settle_gallery_layout(visual);
            let after_select = photo_control_bounds(visual, "photos-select-0").unwrap();
            let labels = tree(visual);
            assert_eq!(inspect_summaries(&labels), before);
            assert_eq!(visual.debug_bounds("photos-media-0"), Some(media));
            assert_eq!(
                visual.debug_bounds("photos-caption-0"),
                Some(before_caption)
            );
            assert_eq!(after_select, before_select);
            assert_score_absent_and_failure_fits(visual, language, &labels);
            assert_eq!(
                pane.read_with(visual, |pane, _| pane.selection.selected.len()),
                1
            );
        }
        // On a narrow screen the failed marker and selection target still fit.
        visual.simulate_resize(size(px(640.), px(480.)));
        visual.run_until_parked();
        pane.update(visual, |pane, cx| {
            pane.selection.clear();
            pane.filters.order = PhotoSortOrder::Uploads;
            populate_grid(pane, &fixture).unwrap();
            let page = pane.page.as_mut().unwrap();
            page.items[1].status = "failed".to_owned();
            page.items[2].status = "multi_face".to_owned();
            pane.thumbnails.insert(
                photo_key(&page.items[1]),
                Err("synthetic thumbnail failure".to_owned()),
            );
            cx.notify();
        });
        settle_gallery_layout(visual);
        let labels = tree(visual);
        assert_score_absent_and_failure_fits(visual, language, &labels);
    }
}

#[cfg(debug_assertions)]
fn inspect_summaries(tree: &str) -> std::collections::BTreeMap<String, String> {
    let tree: serde_json::Value = serde_json::from_str(tree).expect("valid accessibility tree");
    let summaries: std::collections::BTreeMap<_, _> = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|node| {
            let aria = &node["aria"];
            let summary = aria["description"].as_str()?;
            let title = aria["label"].as_str()?;
            (aria["role"] == "Button"
                && title.contains("Mùa thu Hà Nội 微博精选")
                && title.contains(".jpg")
                && !summary.is_empty())
            .then(|| (title.to_owned(), summary.to_owned()))
        })
        .collect();
    assert!(!summaries.is_empty(), "expected rendered tile descriptions");
    summaries
}

#[cfg(debug_assertions)]
fn assert_score_absent_and_failure_fits(
    cx: &mut VisualTestContext,
    language: Language,
    tree: &str,
) {
    assert!(!tree.contains(language.translate("Photo score")) && !tree.contains("100.0"));
    assert!(tree.contains(language.translate("Failed")));
    assert!(tree.contains(language.translate("Thumbnail unavailable")));
    assert!(cx.debug_bounds("photos-score-0").is_none());
    let media = cx.debug_bounds("photos-media-0").unwrap();
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    assert_eq!(media.intersect(&select), select);
    let failed = cx.debug_bounds("photos-failed-1").unwrap();
    let tile = cx.debug_bounds("photos-media-1").unwrap();
    assert_eq!(tile.intersect(&failed), failed);
    let select = photo_control_bounds(cx, "photos-select-1").unwrap();
    assert!(!failed.intersects(&select));
    assert!(cx.debug_bounds("photos-failed-2").is_none());
}

#[cfg(debug_assertions)]
#[gpui::test]
fn masonry_scroll_viewport_and_selection_bar_do_not_displace_each_other(cx: &mut TestAppContext) {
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
    check_compact_selection_stays_put(cx, &pane, &fixture);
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
        assert_eq!(body, gallery, "the gallery is the single scroll viewport");
        let first = cx.debug_bounds("photos-media-0").unwrap();
        let select = photo_control_bounds(cx, "photos-select-0").unwrap();
        assert_eq!(select.intersect(&gallery), select);
        click_cleanup_control(cx, "photos-select-0").unwrap();
        settle_gallery_layout(cx);
        let actions = cx.debug_bounds("photos-selection-actions").unwrap();
        assert_eq!(gallery.intersect(&actions), actions);
        assert_eq!(cx.debug_bounds("photos-gallery"), Some(gallery));
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(first));
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, query, "selection doesn't refetch the feed");
            assert_eq!(pane.page_items().len(), count);
            assert_eq!(pane.selection.selected.len(), 1);
        });
        click_cleanup_control(cx, "photos-clear").unwrap();
        settle_gallery_layout(cx);
        assert_eq!(cx.debug_bounds("photos-gallery"), Some(gallery));
    }
    check_photo_notice(cx, &pane, &fixture);
    assert!(
        check_mixed_notice_scrolling(cx, &studio, &pane, &fixture).is_some(),
        "both notices and the compact viewport must be rendered"
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn selection_floats_without_displacing_query_tools_or_photos(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let mut fixture = make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).unwrap();
    // No uploaded photos: Archive and Trash must remain disabled.
    fixture.status = "pending".to_owned();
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
        .unwrap();
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    for (width, height, language, font_size) in [
        (1600., 900., Language::En, 16),
        (1280., 720., Language::Vi, 18),
        (960., 560., Language::Vi, 18),
        (640., 480., Language::Vi, 18),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        studio.update_in(cx, |studio, window, cx| {
            let mut style = Style::current(cx);
            style.language = language;
            style.size = font_size;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
        });
        cx.run_until_parked();
        let query = pane.update(cx, |pane, cx| {
            populate_grid(pane, &fixture).unwrap();
            let page = pane.page.as_mut().unwrap();
            page.items[1].face_box_norm = Some((0.4, 0.7, 0.2, 0.2));
            pane.thumbnails
                .insert(photo_key(&page.items[0]), Err("offline".into()));
            cx.notify();
            pane.query_id
        });
        settle_gallery_layout(cx);
        let tile = cx.debug_bounds("photos-media-0").unwrap();
        assert!(cx.debug_bounds("photos-footer").is_none());
        let tools = cx.debug_bounds("photos-query-tools").unwrap();
        let viewport = cx.debug_bounds("photos-body").unwrap();
        let marker = photo_control_bounds(cx, "photos-select-0").unwrap();
        if viewport.intersect(&marker) == marker {
            cx.simulate_click(marker.center(), gpui::Modifiers::none());
        } else {
            // At the smallest viewport the portrait extends below the visible
            // wall. Ctrl-click selects the actual visible photo without scrolling
            // to its lower-right circle, preserving the view under test.
            assert_eq!(width, 640.);
            let visible = viewport.intersect(&tile);
            assert!(visible.size.height > px(0.));
            cx.simulate_click(
                visible.center(),
                gpui::Modifiers {
                    control: true,
                    ..gpui::Modifiers::none()
                },
            );
        }
        settle_gallery_layout(cx);
        assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
        let [body, strip, summary, retry, status] = [
            "photos-body",
            "photos-selection-bar",
            "photos-summary",
            "photos-retry",
            "studio-status-bar",
        ]
        .map(|id| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{width}x{height}: missing {id}"))
        });
        assert_eq!(cx.debug_bounds("photos-query-tools"), Some(tools));
        assert_eq!(cx.debug_bounds("photos-body"), Some(viewport));
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(tile));
        assert_eq!(body.intersect(&strip), strip);
        assert!(tools.bottom() <= body.top() && strip.bottom() < status.top());
        assert!(summary.right() <= retry.left());
        for control in [summary, retry] {
            assert_eq!(tools.intersect(&control), control, "{width}×{height}");
        }
        let clear = cx.debug_bounds("photos-clear").unwrap();
        assert!(
            clear.size.width > clear.size.height * 1.5,
            "{width}×{height}: {clear:?}"
        );
        assert_eq!(strip.intersect(&clear), clear);
        let actions = cx.debug_bounds("photos-selection-actions").unwrap();
        assert_eq!(strip.intersect(&actions), actions);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, query);
            assert_eq!(pane.selection.selected.len(), 1);
        });
        // The same footer also fits actions for a selected photo outside this batch.
        pane.update(cx, |pane, cx| {
            let photo = &mut pane.page.as_mut().unwrap().items[0];
            photo.status = "uploaded".into();
            pane.selection
                .selected
                .insert(photo_key(photo), photo.status.clone());
            pane.selection
                .selected
                .insert(("other".into(), "off-page".into()), "trashed".into());
            cx.notify();
        });
        settle_gallery_layout(cx);
        let mixed = cx.debug_bounds("photos-selection-bar").unwrap();
        let retry = cx.debug_bounds("photos-retry").unwrap();
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(tile));
        assert_eq!(cx.debug_bounds("photos-query-tools"), Some(tools));
        assert_eq!(cx.debug_bounds("photos-body"), Some(viewport));
        assert_eq!(body.intersect(&mixed), mixed);
        assert!(retry.bottom() <= mixed.top());
        if width == 640. {
            pane.update(cx, |pane, cx| {
                add_fixture_overflow(pane);
                let page = pane.page.as_mut().unwrap();
                page.total = i64::try_from(page.items.len()).unwrap();
                cx.notify();
            });
            settle_gallery_layout(cx);
            pane.update(cx, |pane, cx| {
                let h = pane.gallery_scroll.bounds().size.height;
                assert!(pane.gallery_scroll.max_offset().y >= h * 0.5);
                pane.gallery_scroll
                    .set_offset(gpui::point(px(0.), -(h * 0.6)));
                cx.notify();
            });
            settle_gallery_layout(cx);
            let back = cx.debug_bounds("photos-back-to-top").unwrap();
            let strip = cx.debug_bounds("photos-selection-bar").unwrap();
            assert_eq!(back.size, size(px(44.), px(44.)));
            assert_eq!(body.intersect(&back), back);
            assert_eq!(body.intersect(&strip), strip);
            assert!(strip.right() + px(4.) <= back.left() || strip.bottom() + px(4.) <= back.top());
            pane.update(cx, |_, cx| {
                cx.emit(NoticeEvent::Show(
                    NoticeSource::Photos,
                    NoticeLevel::Warning,
                    "Ảnh kiểm thử cần được xem xét trước khi cập nhật. "
                        .repeat(24)
                        .into(),
                ));
            });
            settle_gallery_layout(cx);
            let notice = cx.debug_bounds("studio-notice-photos").unwrap();
            assert!(
                !notice.intersects(&back) && !notice.intersects(&strip),
                "notice={notice:?} back={back:?} strip={strip:?} body={body:?} tools={tools:?}"
            );
            assert!(notice.top() >= cx.debug_bounds("studio-toolbar").unwrap().bottom());
            assert_eq!(cx.debug_bounds("photos-back-to-top"), Some(back));
            assert_eq!(cx.debug_bounds("photos-selection-bar"), Some(strip));
            let safe = cx.debug_bounds("studio-notice-viewport").unwrap();
            assert_eq!(
                notice.intersect(&safe),
                notice,
                "whole receipt remains usable"
            );
            assert!(
                cx.debug_bounds("studio-notice-message-photos")
                    .unwrap()
                    .size
                    .height
                    >= px(36.)
            );
            click_cleanup_control(cx, "photos-back-to-top").unwrap();
            settle_gallery_layout(cx);
            assert_eq!(
                pane.read_with(cx, |pane, _| pane.gallery_scroll.offset().y),
                px(0.)
            );
            assert!(cx.debug_bounds("studio-notice-photos").is_some());
            click_cleanup_control(cx, "dismiss-studio-notice-photos").unwrap();
            settle_gallery_layout(cx);
        }
        click_cleanup_control(cx, "photos-clear").unwrap();
        settle_gallery_layout(cx);
        assert!(cx.debug_bounds("photos-selection-bar").is_none());
    }
}

#[cfg(debug_assertions)]
fn check_compact_selection_stays_put(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) {
    use gpui::{px, size};

    // A partial second row that fits before selection must still fit afterwards.
    cx.simulate_resize(size(px(960.), px(730.)));
    cx.run_until_parked();
    let scroll = pane.update(cx, |pane, cx| {
        populate_grid(pane, fixture).expect("valid fixture page size");
        let page = pane.page.as_mut().unwrap();
        page.items.truncate(5);
        page.total = 5;
        page.pages = 1;
        cx.notify();
        pane.gallery_scroll.clone()
    });
    settle_gallery_layout(cx);
    for selector in ["photos-select-0", "photos-select-1"] {
        assert_eq!(scroll.offset().y, px(0.));
        let extent = scroll.max_offset().y;
        let before = photo_control_bounds(cx, selector).unwrap();
        click_cleanup_control(cx, selector).expect("select a visible photo");
        settle_gallery_layout(cx);
        assert_eq!(scroll.max_offset().y, extent);
        assert_eq!(cx.debug_bounds(selector), Some(before));
        click_cleanup_control(cx, "photos-clear").expect("clear selection");
        settle_gallery_layout(cx);
    }
}

#[cfg(debug_assertions)]
fn settle_gallery_layout(cx: &mut VisualTestContext) {
    // TestWindow has no platform frame loop. A resize can already have
    // queued a sample before populated results were painted.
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
    // Compare settled frames, not the workspace slide against the toast entrance.
    crate::advance_motion(cx, 450);
    let geometry = |cx: &mut VisualTestContext| {
        ["photos-gallery", "photos-body", "photos-tile-last"].map(|name| cx.debug_bounds(name))
    };
    let before = geometry(cx);
    let extent = pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y);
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
    crate::advance_motion(cx, 450);
    let notice = cx.debug_bounds("studio-notice-photos").unwrap();
    assert!(notice.size.height > px(80.));
    assert!(notice.top() > cx.debug_bounds("photos-fullscreen").unwrap().bottom());
    assert!(notice.bottom() < cx.debug_bounds("studio-status-bar").unwrap().top());
    assert_eq!(
        geometry(cx),
        before,
        "the wrapped toast must not move the gallery"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y),
        extent
    );

    let dismiss = cx.debug_bounds("dismiss-studio-notice-photos");
    assert!(dismiss.is_some());
    if let Some(dismiss) = dismiss {
        cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
    assert_eq!(geometry(cx), before);

    check_gallery_filter_reset_when_scrolled(cx, pane);
    check_photo_scroll_with_notice(cx, pane, fixture);
}

#[cfg(debug_assertions)]
fn check_gallery_filter_reset_when_scrolled(cx: &mut VisualTestContext, pane: &Entity<PhotosPane>) {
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
        pane.show_status("uploaded".into(), window, cx);
        assert_eq!(pane.filters.page, 1);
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
fn check_photo_scroll_with_notice(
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
    let populated = pane.update(cx, |pane, cx| {
        let result = populate_grid(pane, fixture);
        add_fixture_overflow(pane);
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
    let footer = cx.debug_bounds("studio-status-bar");
    assert!(
        notice
            .zip(footer)
            .is_some_and(|(n, f)| n.bottom() < f.top())
    );
    let (query, top) = pane.read_with(cx, |pane, _| {
        (pane.query_id, pane.gallery_scroll.offset().y)
    });
    assert_eq!(top, px(0.));
    cx.simulate_keystrokes("pagedown");
    settle_gallery_layout(cx);
    pane.read_with(cx, |pane, _| {
        assert!(pane.gallery_scroll.offset().y < top);
        assert_eq!(pane.query_id, query, "scrolling the batch needs no reload");
    });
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

    // The compact scroll check leaves its photo notice showing at 960×560.
    // Emit an older Sync result, then replace the photo result with a
    // longer warning so it takes priority over the retained Sync receipt.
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
        Some(pane.gallery_scroll.clone())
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

    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    assert!(cx.debug_bounds("studio-notice-waiting").is_some());
    let dismiss = cx.debug_bounds("dismiss-studio-notice-photos")?.center();
    assert!(cx.update(|window, _| window.fully_visible_bounds().contains(&dismiss)));
    cx.simulate_click(dismiss, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
    let dismiss = cx.debug_bounds("dismiss-studio-notice-sync")?.center();
    assert_eq!(body.offset(), old_body_offset);
    cx.simulate_click(dismiss, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    Some(())
}
