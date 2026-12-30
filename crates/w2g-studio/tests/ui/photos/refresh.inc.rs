#[cfg(debug_assertions)]
#[gpui::test]
fn first_scoped_entry_queries_only_the_requested_album_and_viewport(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_core::config_profiles::AlbumEntry;

    let home = tempfile::tempdir().expect("create synthetic Studio home");
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).expect("create synthetic library");
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Bảo Lam", vec!["31000".to_owned()]))
        .expect("seed the scoped route");
    drop(db);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(StudioRoot::init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mount Studio inside Kit");
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::PhotosAlbum("Bảo Lam".to_owned()), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.album, "Bảo Lam");
        assert_eq!(pane.picker_choices, PickerChoices::Ready);
        assert_eq!(pane.page.as_ref().unwrap().per_page, pane.filters.per_page);
        assert_eq!(
            pane.query_id, 1,
            "one load generation for first scoped navigation"
        );
    });
}

#[cfg(debug_assertions)]
fn check_photos_refresh_interval(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    clock: &gpui::BackgroundExecutor,
    refresh_key: &gpui::Keystroke,
    mut check: impl FnMut(&mut VisualTestContext, bool),
) {
    let previous = pane.read_with(cx, |pane, _| pane.query_id);
    cx.update(|window, app| window.dispatch_keystroke(refresh_key.clone(), app));
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading);
        assert_eq!(pane.query_id, previous.wrapping_add(1));
    });
    for _ in 0..256 {
        let pending = pane.read_with(cx, |pane, _| pane.loading);
        check(cx, pending);
        assert_eq!(
            cx.debug_bounds("photos-refresh-loading")
                .is_some_and(|bounds| {
                    bounds.size.width > px(0.) && bounds.size.height > px(0.)
                }),
            pending,
            "show a visible progress indicator without replacing the settled count"
        );
        if !pending {
            break;
        }
        assert!(
            clock.tick(),
            "the real Photos refresh must still be runnable"
        );
    }
    pane.read_with(cx, |pane, _| {
        assert!(
            !pane.loading && pane.error.is_none(),
            "sample the entire refresh"
        );
        assert_eq!(pane.query_id, previous.wrapping_add(1));
    });
    cx.run_until_parked();
    check(cx, false);
    assert!(cx.debug_bounds("photos-refresh-loading").is_none());
}

#[cfg(debug_assertions)]
fn photos_refresh_summary(
    cx: &mut VisualTestContext,
) -> Result<String, Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("render Photos")?;
    let tree: serde_json::Value = serde_json::from_str(&tree)?;
    let id = format!("{:?}", gpui::ElementId::from("photos-page-summary"));
    let nodes = tree["nodes"]
        .as_object()
        .ok_or("find the accessibility node map")?;
    let label = nodes
        .values()
        .find(|node| node["element_id"] == id && node["aria"]["role"] == "Status")
        .and_then(|node| node["aria"]["label"].as_str())
        .ok_or("announce the rendered photo summary")?;
    if cx.debug_bounds("photos-pending-summary").is_some() {
        return Err("retain the settled summary".into());
    }
    Ok(label.to_owned())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_refresh_keeps_settled_empty_and_populated_photos_visible(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_studio_core::preferences::{Language, Style};

    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let clock = cx.executor();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("2");
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .unwrap();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());

    let refresh_key = gpui::Keystroke::parse(if cfg!(target_os = "macos") {
        "cmd-r"
    } else {
        "ctrl-r"
    })
    .expect("parse Studio refresh shortcut");
    let sizes = [(960., 560.), (1440., 900.)];
    for (width, height) in sizes {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let settled = note_search_status(cx).expect("render the settled empty Photos view");
        assert_eq!(settled.0, ["No photos yet", "0 photos · Page 1 of 1"]);
        let gallery = cx.debug_bounds("photos-gallery").unwrap();
        let footer = cx.debug_bounds("photos-pagination").unwrap();
        check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
            let labels = note_search_status(cx).expect("keep the settled empty Photos view");
            assert_eq!(labels.0[0], "No photos yet");
            assert_eq!(
                labels.0[1],
                if pending {
                    "0 photos · Page 1 of 1 · Loading photos…"
                } else {
                    "0 photos · Page 1 of 1"
                }
            );
            assert_eq!(cx.debug_bounds("photos-gallery"), Some(gallery));
            assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
        });
    }

    let key = photo_key(&make_cleanup_fixture(&db_path).expect("seed one real photo"));
    pane.update(cx, |pane, _| {
        let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([60, 90, 130, 255]));
        pane.thumbnails.insert(
            key.clone(),
            Ok(Arc::new(RenderImage::new([image::Frame::new(image)]))),
        );
    });
    let token = w2g_db::db_version_token(&db_path);
    check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
        if pending {
            let labels = note_search_status(cx)
                .expect("the previous empty page remains until the new DB read settles");
            assert_eq!(
                labels.0,
                ["No photos yet", "0 photos · Page 1 of 1 · Loading photos…"]
            );
        } else {
            assert_eq!(
                photos_refresh_summary(cx).expect("retain the rendered page summary"),
                "1 photo · Page 1 of 1"
            );
            assert!(cx.debug_bounds("photos-media-0").is_some());
        }
    });
    click_cleanup_control(cx, "photos-select-0").expect("select the real fixture tile");

    for (width, height) in sizes {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        assert_eq!(
            photos_refresh_summary(cx).expect("retain the rendered page summary"),
            "1 photo · Page 1 of 1"
        );
        let media = cx.debug_bounds("photos-media-0").unwrap();
        let footer = cx.debug_bounds("photos-pagination").unwrap();
        check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
            assert_eq!(
                photos_refresh_summary(cx).expect("retain the rendered page summary"),
                if pending {
                    "1 photo · Page 1 of 1 · Loading photos…"
                } else {
                    "1 photo · Page 1 of 1"
                }
            );
            assert_eq!(cx.debug_bounds("photos-media-0"), Some(media));
            assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
                assert!(pane.selection.selected.contains_key(&key));
                assert!(pane.thumbnails.get(&key).is_some_and(Result::is_ok));
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), token);
}
