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
        assert_eq!(last.intersect(&select), select);
        assert_eq!(select.right(), last.right());
        assert_eq!(select.top(), last.top());
        assert!(select.size.width >= px(28.) && select.size.height >= px(28.));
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
        let status = cx
            .debug_bounds("studio-status-bar")
            .expect("workspace status");
        assert_eq!(status.bottom(), px(height - frame_bottom));
        assert_eq!(footer.bottom(), status.top() - px(12.));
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
            assert_eq!(media.size.width, media.size.height);
            let labels = tree(visual);
            assert!(!labels.contains("100.0"));
            assert!(labels.contains(language.translate("Uploaded")));
            assert!(labels.contains("★") && labels.contains("Live"));
            assert!(labels.contains("Mùa thu Hà Nội 微博精选"));
            let select = visual.debug_bounds("photos-select-0").unwrap();
            visual.simulate_click(select.center(), gpui::Modifiers::none());
            visual.run_until_parked();
            assert_eq!(
                pane.read_with(visual, |pane, _| pane.selection.selected.len()),
                1
            );
            assert_eq!(visual.debug_bounds("photos-media-0"), Some(media));

            let before = footer_text_node_ids(&tree(visual));
            pane.update(visual, |pane, cx| {
                pane.filters.order = PhotoSortOrder::Score;
                let page = pane.page.as_mut().unwrap();
                page.items[1].status = "no_face".to_owned();
                page.items[2].status = "multi_face".to_owned();
                cx.notify();
            });
            settle_gallery_layout(visual);
            let labels = tree(visual);
            assert!(labels.contains(language.translate("Uploaded")));
            assert!(labels.contains("★") && labels.contains("Live"));
            assert!(labels.contains("Mùa thu Hà Nội 微博精选"));
            assert!(!labels.contains("score-summary"));
            assert_eq!(footer_text_node_ids(&labels), before);
            assert_score_footer_fit(visual, language, &labels);
            for (selector, status) in [
                ("photos-footer-heading-1", "No face found"),
                ("photos-footer-heading-2", "Many faces"),
            ] {
                assert_score_status_fit(visual, selector, language.translate(status));
            }
            assert_eq!(
                pane.read_with(visual, |pane, _| pane.selection.selected.len()),
                1
            );
        }
        // Moving the selection control frees the entire footer for the score.
        visual.simulate_resize(size(px(640.), px(480.)));
        visual.run_until_parked();
        pane.update(visual, |pane, cx| {
            pane.selection.clear();
            pane.filters.order = PhotoSortOrder::Score;
            populate_grid(pane, &fixture).unwrap();
            let page = pane.page.as_mut().unwrap();
            page.items[1].status = "no_face".to_owned();
            page.items[2].status = "multi_face".to_owned();
            cx.notify();
        });
        settle_gallery_layout(visual);
        let media = visual.debug_bounds("photos-media-0").unwrap();
        assert_eq!(media.size.width, px(128.));
        let labels = tree(visual);
        assert_score_footer_fit(visual, language, &labels);
        assert_score_status_fit(
            visual,
            "photos-footer-heading-1",
            language.translate("No face found"),
        );
        assert_score_status_fit(
            visual,
            "photos-footer-heading-2",
            language.translate("Many faces"),
        );
    }
}

#[cfg(debug_assertions)]
fn footer_text_node_ids(tree: &str) -> std::collections::BTreeSet<String> {
    let tree: serde_json::Value = serde_json::from_str(tree).unwrap();
    let element_ids =
        ["tile-heading", "tile-details"].map(|id| format!("{:?}", gpui::ElementId::from(id)));
    let ids: std::collections::BTreeSet<_> = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|node| {
            element_ids
                .iter()
                .any(|element| node["element_id"].as_str() == Some(element))
        })
        .map(|node| {
            assert_eq!(node["aria"]["role"], "Label");
            // The JSON object's short keys are ephemeral traversal aliases.
            // Compare the actual platform accessibility node IDs instead.
            node["accesskit_id"].as_str().unwrap().to_owned()
        })
        .collect();
    assert!(ids.len() >= 2);
    ids
}

#[cfg(debug_assertions)]
fn assert_score_footer_fit(cx: &mut VisualTestContext, language: Language, tree: &str) {
    let details = cx.debug_bounds("photos-footer-details-0").unwrap();
    let select = cx.debug_bounds("photos-select-0").unwrap();
    assert!(select.bottom() <= details.top());
    // AccessKit keeps the full string, so apply GPUI's ellipsis to the actual text slot.
    let tree: serde_json::Value = serde_json::from_str(tree).unwrap();
    let id = format!("{:?}", gpui::ElementId::from("tile-details"));
    let score = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .find(|node| node["element_id"] == id)
        .and_then(|node| node["aria"]["value"].as_str())
        .unwrap();
    let label = language.translate("Score");
    assert!(score == format!("{label} 100.0") || score == format!("100.0 {label}"));
    let visible = cx.update(|window, app| {
        let family = gpui_component::Theme::global(app).font_family.clone();
        app.text_system()
            .line_wrapper(gpui::font(family), window.rem_size() * 0.75)
            .truncate_line(
                score.to_owned().into(),
                details.size.width,
                "…",
                &[],
                gpui::TruncateFrom::End,
            )
            .0
    });
    assert_eq!(visible, score, "{score} in {details:?}");
    assert_footer_text_fits(cx, details, &visible);
    assert_score_status_fit(
        cx,
        "photos-footer-heading-0",
        language.translate("Uploaded"),
    );
}

#[cfg(debug_assertions)]
fn assert_score_status_fit(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    let status = cx.debug_bounds(selector).unwrap();
    assert_footer_text_fits(cx, status, text);
}

#[cfg(debug_assertions)]
fn assert_footer_text_fits(
    cx: &mut VisualTestContext,
    bounds: gpui::Bounds<gpui::Pixels>,
    text: &str,
) {
    let measured = cx.update(|window, app| {
        let run = gpui::TextRun {
            len: text.len(),
            font: gpui::font(gpui_component::Theme::global(app).font_family.clone()),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(
                text.to_owned().into(),
                window.rem_size() * 0.75,
                &[run],
                None,
            )
            .width
    });
    assert!(
        bounds.size.width + px(1.) >= measured,
        "{text} bounds {bounds:?} are narrower than shaped text {measured:?}"
    );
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
        let last_tile = cx
            .debug_bounds("photos-tile-last")
            .expect("last photo tile");
        let (_, _, _, compact) = gallery_metrics(width, height, 16.);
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
        if !compact {
            assert_eq!(
                selected_last, last_tile,
                "selection resized the grid at {width}x{height}"
            );
        }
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
#[gpui::test]
fn selection_keeps_summary_and_pager_on_one_fixed_row(cx: &mut TestAppContext) {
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
            page.pages = 20;
            page.total = page.per_page * page.pages;
            page.items[1].face_box_norm = Some((0.4, 0.7, 0.2, 0.2));
            pane.thumbnails
                .insert(photo_key(&page.items[0]), Err("offline".into()));
            cx.notify();
            pane.query_id
        });
        settle_gallery_layout(cx);
        let tile = cx.debug_bounds("photos-media-0").unwrap();
        let footer = cx.debug_bounds("photos-pagination").unwrap();
        let go = cx.debug_bounds("photos-page-go").unwrap();
        click_cleanup_control(cx, "photos-select-page").unwrap();
        settle_gallery_layout(cx);
        let [body, strip, summary, retry, pager, status] = [
            "photos-body",
            "photos-selection-bar",
            "photos-page-summary",
            "photos-retry",
            "photos-pager",
            "studio-status-bar",
        ]
        .map(|id| cx.debug_bounds(id).unwrap());
        assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
        assert_eq!(cx.debug_bounds("photos-page-go"), Some(go));
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(tile));
        assert!(body.bottom() <= strip.top());
        assert_eq!(footer.intersect(&strip), strip);
        assert!(strip.right() <= summary.left());
        assert!(footer.bottom() < status.top());
        assert!(summary.size.width > px(0.) && summary.right() <= retry.left());
        assert!(retry.right() <= pager.left());
        assert_eq!(pager.right(), footer.right());
        for control in [summary, retry, pager, go] {
            assert_eq!(footer.intersect(&control), control, "{width}×{height}");
            assert!(control.top() <= go.center().y && control.bottom() >= go.center().y);
        }
        let actions = cx.debug_bounds("photos-selection-actions").unwrap();
        assert_eq!(strip.intersect(&actions), actions);
        if width >= 1280. {
            let gallery = cx.debug_bounds("photos-gallery").unwrap();
            let last = cx.debug_bounds("photos-tile-last").unwrap();
            assert_eq!(gallery.intersect(&last), last);
            assert!(gallery.bottom() <= body.bottom());
            assert_eq!(
                pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y),
                px(0.)
            );
        }
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, query);
            assert_eq!(pane.selection.selected.len(), pane.page_items().len());
        });
        // Mixed selections show all four commands and both page scopes.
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
        let pager = cx.debug_bounds("photos-pager").unwrap();
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(tile));
        assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
        assert!(
            mixed.right() <= retry.left()
                && retry.right() <= pager.left()
                && pager.right() <= footer.right(),
            "{width}×{height}: {mixed:?}, {retry:?}, {pager:?}, {footer:?}"
        );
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
        pane.body_scroll.clone()
    });
    settle_gallery_layout(cx);
    for selector in ["photos-select-0", "photos-select-4"] {
        assert_eq!(scroll.offset().y, px(0.));
        assert_eq!(scroll.max_offset().y, px(0.));
        let before = cx.debug_bounds(selector).unwrap();
        click_cleanup_control(cx, selector).expect("select a visible photo");
        settle_gallery_layout(cx);
        assert_eq!(scroll.max_offset().y, px(0.));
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
    assert!(notice.bottom() < cx.debug_bounds("photos-pagination").unwrap().top());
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
