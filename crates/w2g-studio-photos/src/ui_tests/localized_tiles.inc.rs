fn photo_accessibility(
    cx: &mut gpui::VisualTestContext,
    language: w2g_studio_core::preferences::Language,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    use w2g_studio_core::{preferences::Style, theme};

    let text = cx
        .update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("render Photos accessibility tree")?;
    Ok(serde_json::from_str(&text).map_err(|err| format!("parse accessibility tree: {err}"))?)
}

fn photo_text_values(
    cx: &mut gpui::VisualTestContext,
    language: w2g_studio_core::preferences::Language,
    preview_heading: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let tree = photo_accessibility(cx, language)?;
    let nodes = tree["nodes"].as_object().ok_or("accessibility node map")?;
    if !nodes
        .values()
        .any(|node| node["aria"]["role"] == "Heading" && node["aria"]["label"] == preview_heading)
    {
        return Err(format!("missing accessible preview heading: {preview_heading}").into());
    }
    Ok(nodes
        .values()
        .filter_map(|node| node["aria"]["value"].as_str().map(str::to_owned))
        .collect())
}

fn localized_photo_detail(
    path: &std::path::Path,
) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
    let mut detail = make_cleanup_detail_fixture(path)?;
    "shared-pid".clone_into(&mut detail.item.pid);
    detail.item.filename = Some("synthetic-preview.jpg".to_owned());
    detail.item.album_name = Some("Album Alpha".to_owned());
    "no_face".clone_into(&mut detail.item.status);
    detail.screen_name = None;
    "applied".clone_into(&mut detail.item.caption_status);
    detail.caption_attempts = 1;
    Ok(detail)
}

#[gpui::test]
fn photos_tiles_and_loupe_localize_status_without_changing_photo_keys(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_core::{locale, preferences::Language};

    // These are user/provider values, not templates: interpolation must not rescan them.
    const ALBUM_CANARY: &str = "Đặng %{detail} {}";
    const PROVIDER_CANARY: &str = "sample %{album}";

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).expect("create empty db"));
    let detail = localized_photo_detail(&temp.path().join("fixture.sqlite3"))
        .expect("seed an offline photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let _locale = locale::lock_component_locale_for_test();
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    pane.update(cx, |pane, cx| {
        let first = detail.item.clone();
        let mut second = first.clone();
        second.uid = "200".to_owned();
        second.album_name = Some("Album Beta".to_owned());
        second.status = "future_status".to_owned();
        for item in [&first, &second] {
            let image = RgbaImage::from_pixel(32, 32, Rgba([60, 90, 130, 255]));
            pane.thumbnails.insert(
                photo_key(item),
                Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
            );
        }
        pane.page = Some(PhotosPage {
            items: vec![first, second],
            total: 2,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
    });
    cx.run_until_parked();

    let languages = [
        (Language::En, "No face"),
        (Language::Vi, "Không thấy khuôn mặt"),
    ];
    for (language, known) in languages {
        for (tile, caption, album, status) in [
            ("photos-media-0", "photos-caption-0", "Album Alpha", known),
            (
                "photos-media-1",
                "photos-caption-1",
                "Album Beta",
                "future status",
            ),
        ] {
            let target = cx.debug_bounds(tile).unwrap();
            cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::none());
            cx.run_until_parked();
            let tree = photo_accessibility(cx, language).expect("read hovered tile accessibility");
            let nodes = tree["nodes"].as_object().unwrap();
            assert!(cx.debug_bounds(caption).is_some());
            // Inspect is now a single semantic button. Its accessible label and
            // description expose album/title and status even without hover; GPUI
            // does not expose separate text nodes for the caption inside it.
            let inspect = if language == Language::Vi {
                "Xem"
            } else {
                "Inspect"
            };
            let label = format!("{inspect} synthetic-preview.jpg {album}");
            assert!(
                nodes.values().any(|node| {
                    let aria = &node["aria"];
                    aria["role"] == "Button"
                        && aria["label"] == label
                        && aria["description"] == status
                }),
                "missing {label}: {status}"
            );
            assert!(
                !nodes
                    .values()
                    .any(|node| node["aria"]["description"] == "no face")
            );
        }
    }

    // Render the loaded Loupe without starting a network preview.
    cx.update(|window, app| {
        pane.update(app, |pane, cx| {
            pane.loupe.target = Some(photo_key(&detail.item));
            pane.loupe.detail = Some(detail);
            pane.open_loupe_dialog(window, cx);
            // One completed asynchronous result, painted in both locales.
            pane.loupe.technical_expanded = true;
            pane.loupe.cover_result = Some(CoverPickResult::ApplyFailed {
                album: ALBUM_CANARY.to_owned(),
                detail: PROVIDER_CANARY.to_owned(),
            });
            cx.notify();
        });
    });
    for (language, known) in languages {
        let values =
            photo_text_values(cx, language, "Album Alpha").expect("read rendered Loupe text");
        let expected = format!("{known} · Album Alpha");
        assert!(values.contains(&expected), "{values:?}");
        let (cover, label, caption) = if language == Language::Vi {
            (
                format!(
                    "Đã lưu lựa chọn ảnh bìa cho {ALBUM_CANARY}. Không thể bắt đầu cập nhật ảnh bìa trên Google Photos: {PROVIDER_CANARY}"
                ),
                "Chú thích",
                "Đã áp dụng (1 lần thử)",
            )
        } else {
            (
                format!(
                    "Saved cover selection for {ALBUM_CANARY}. Could not start the Google Photos cover update: {PROVIDER_CANARY}"
                ),
                "Caption",
                "Applied (1 attempt)",
            )
        };
        assert!(values.contains(&cover), "{values:?}");
        assert!(values.iter().any(|value| value == label), "{values:?}");
        assert!(values.iter().any(|value| value == caption), "{values:?}");
    }

    pane.read_with(cx, |pane, _| {
        let items = pane.page_items();
        assert_eq!(
            (items[0].status.as_str(), items[1].status.as_str()),
            ("no_face", "future_status")
        );
    });
}

#[gpui::test]
fn thumbnail_cache_evicts_off_page_entries_at_the_limit(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        assert!(pane.page_items().is_empty());
        for n in 0..MAX_THUMB_CACHE - 1 {
            pane.thumbnails.insert(
                ("fixture-uid".to_owned(), n.to_string()),
                Err("fixture".to_owned()),
            );
        }
        pane.prepare_thumbnails(cx);
        assert_eq!(pane.thumbnails.len(), MAX_THUMB_CACHE - 1);
        pane.thumbnails.insert(
            ("fixture-uid".to_owned(), "at-limit".to_owned()),
            Err("fixture".to_owned()),
        );
        pane.prepare_thumbnails(cx);
        assert!(pane.thumbnails.is_empty());
        assert!(pane.queue.is_empty());
        assert!(pane.fetching.is_empty());
    });
}

#[gpui::test]
fn pressing_enter_in_note_search_submits_immediately_without_debounce(cx: &mut TestAppContext) {
    use gpui::Focusable as _;

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    let initial_query_id = pane.read_with(cx, |pane, _| pane.query_id);
    cx.update(|window, app| {
        pane.read(app)
            .note
            .read(app)
            .focus_handle(app)
            .focus(window, app);
    });
    cx.simulate_input("urgent");
    pane.read_with(cx, |pane, _| {
        assert!(
            pane.filters.note.is_empty(),
            "debounce must hold the note filter before Enter"
        );
        assert_eq!(pane.query_id, initial_query_id);
    });
    cx.simulate_keystrokes("enter");
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.note, "urgent");
        assert!(pane.query_id > initial_query_id);
    });
    cx.run_until_parked();
}
