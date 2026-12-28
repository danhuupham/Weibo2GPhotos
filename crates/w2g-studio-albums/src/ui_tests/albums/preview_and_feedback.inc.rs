#[gpui::test]
async fn cancelling_pending_preview_discards_late_counts(cx: &mut TestAppContext) {
    let result = check_cancel_pending_preview(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

async fn check_cancel_pending_preview(
    cx: &mut TestAppContext,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::{AtomicBool, Ordering};

    cx.update(gpui_component::init);
    let (_tmp, runtime) = preview_test_runtime(&[("Fixture", "123456")])?;
    let (release, wait) = async_channel::bounded(1);
    let (finished, completion) = async_channel::bounded(1);
    let sync_started = Arc::new(AtomicBool::new(false));
    let record_sync = Arc::clone(&sync_started);
    let window = cx
        .update(|cx| {
            cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                cx.new(|cx| {
                    mount_album(window, cx, |window, cx| {
                        let mut pane = AlbumsPane::with_sync_starter(
                            runtime,
                            Arc::new(move |_, _| {
                                record_sync.store(true, Ordering::Relaxed);
                                Err(BackendError::internal("preview must not dispatch sync"))
                            }),
                            window,
                            cx,
                        );
                        pane.preview = Arc::new(move |_, _, stop, cx| {
                            let wait = wait.clone();
                            let finished = finished.clone();
                            cx.background_spawn(async move {
                                wait.recv().await.map_err(|e| {
                                    BackendError::internal(format!(
                                        "release synthetic first page: {e}"
                                    ))
                                })?;
                                finished.try_send(stop.is_set()).map_err(|e| {
                                    BackendError::internal(format!(
                                        "record preview cancellation: {e}"
                                    ))
                                })?;
                                Ok(AlbumPreview {
                                    new_ids: 3,
                                    ..AlbumPreview::default()
                                })
                            })
                        });
                        pane
                    })
                })
            })
        })
        .await?;
    let window = TestAlbumWindow(window);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Fixture".to_owned(), window, cx);
        pane.notice = Some(Ok(AlbumReceipt::Label("Saved local album profile.")));
    })?;
    click_album_action(&mut cx, "preview-selected-album")?;
    click_album_action(&mut cx, "album-confirm")?;
    assert!(window.read_with(&cx, |pane, _| pane.notice.is_none())?);
    assert!(completion.is_empty());
    click_album_action(&mut cx, "cancel-album-preview")?;
    release.try_send(())?;
    cx.run_until_parked();
    assert!(completion.try_recv()?);
    assert!(cx.debug_bounds("cancel-album-preview").is_none());
    assert_eq!(
        window.read_with(&cx, |pane, _| pane.notice.clone())?,
        Some(Ok(AlbumReceipt::Label("Preview cancelled."))),
    );
    assert!(cx.debug_bounds("preview-selected-album").is_some());
    assert!(
        !sync_started.load(Ordering::Relaxed),
        "preview must not dispatch sync"
    );
    Ok(())
}

fn click_album_action(cx: &mut VisualTestContext, selector: &'static str) -> Result<(), String> {
    cx.run_until_parked();
    let target = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("{selector} was not rendered"))?;
    cx.simulate_click(target.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    Ok(())
}

#[cfg(debug_assertions)]
fn check_album_receipt(
    cx: &mut VisualTestContext,
    language: w2g_studio_core::preferences::Language,
    expected: &str,
) {
    use w2g_studio_core::{preferences::Style, theme};
    let rendered: Result<bool, &str> = cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = language;
        theme::update(app, style, window.appearance());
        window.refresh();
        window.draw(app).clear(app);
        let tree = window
            .debug_a11y_tree_json()
            .ok_or("profile was not rendered")?;
        let tree: serde_json::Value =
            serde_json::from_str(&tree).map_err(|_parse_error| "invalid tree")?;
        let nodes = tree["nodes"].as_object().ok_or("missing nodes")?;
        Ok(nodes
            .values()
            .any(|node| node["aria"]["role"] == "Status" && node["aria"]["label"] == expected))
    });
    assert_eq!(rendered, Ok(true), "missing rendered receipt: {expected}");
}

#[cfg(debug_assertions)]
#[gpui::test]
fn draft_validation_receipt_relabels_without_saving_again(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    use w2g_studio_core::theme;

    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("Existing", "123456")]).expect("offline fixture");
    let (albums, cx) = add_album_view(cx, |window, app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        theme::update(app, style, window.appearance());
        AlbumsPane::new(runtime, window, app)
    })
    .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1280.), px(1200.)));
    cx.simulate_accessibility_activation();
    click_album_action(cx, "add-album").expect("new profile");
    click_album_action(cx, "save-profile").expect("validate blank name");
    check_album_receipt(cx, Language::En, "Album name must not be empty.");
    check_album_receipt(cx, Language::Vi, "Tên album không được để trống.");

    albums.update_in(cx, |pane, window, cx| {
        pane.set_field(Field::Name, "Ảnh {} Mới", window, cx);
        pane.set_field(Field::Uids, "654321", window, cx);
        pane.set_field(Field::Aspects, "{}:x", window, cx);
    });
    click_album_action(cx, "save-profile").expect("validate invalid aspect ratio");
    let cause = w2g_core::config_profiles::parse_aspect_ratio_item("{}:x").unwrap_err();
    check_album_receipt(
        cx,
        Language::Vi,
        &format!("Tỷ lệ khung hình '{{}}:x' của album 'Ảnh {{}} Mới' không hợp lệ: {cause}."),
    );
    check_album_receipt(
        cx,
        Language::En,
        &format!("Invalid aspect ratio '{{}}:x' for album 'Ảnh {{}} Mới': {cause}."),
    );
    assert!(albums.read_with(cx, |pane, _| pane.creating && !pane.writing));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn saved_album_and_raw_command_failures_survive_language_changes(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::Language;

    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("Existing", "123456")]).expect("offline fixture");
    let (albums, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1280.), px(1200.)));
    cx.simulate_accessibility_activation();
    click_album_action(cx, "add-album").expect("new profile");
    albums.update_in(cx, |pane, window, cx| {
        pane.set_field(Field::Name, "Ảnh {} Mới", window, cx);
        pane.set_field(Field::Uids, "654321", window, cx);
    });
    click_album_action(cx, "save-profile").expect("save the valid local profile");
    check_album_receipt(cx, Language::En, "Saved local album profile.");
    check_album_receipt(cx, Language::Vi, "Đã lưu hồ sơ album trên máy.");

    albums.update(cx, |pane, _| {
        pane.preview = Arc::new(|_, _, _, cx| {
            cx.background_spawn(async {
                Ok(AlbumPreview {
                    new_ids: 2,
                    unknown: 1,
                    ..AlbumPreview::default()
                })
            })
        });
    });
    click_album_action(cx, "preview-selected-album").expect("review the saved profile");
    click_album_action(cx, "album-confirm").expect("inventory once");
    check_album_receipt(
        cx,
        Language::En,
        "“Ảnh {} Mới” · Untracked: 2 · Tracked for this source: 0 · Tracked for another source: 0 · Entries without a photo ID: 1. Counts are per source, before screening.",
    );
    check_album_receipt(
        cx,
        Language::Vi,
        "“Ảnh {} Mới” · Chưa ghi nhận: 2 · Đã ghi nhận ở nguồn này: 0 · Đã ghi nhận ở nguồn khác: 0 · Mục không có ID ảnh: 1. Số lượng được tính riêng theo nguồn, trước khi sàng lọc.",
    );

    albums.update(cx, |pane, _| {
        // A raw diagnostic could have exactly the same bytes as an app-owned receipt.
        pane.preview = Arc::new(|_, _, _, cx| {
            cx.background_spawn(async { Err(BackendError::internal("Preview cancelled.")) })
        });
        pane.start_sync =
            Arc::new(|_, _| Err(BackendError::unavailable("Saved local album profile.")));
    });
    click_album_action(cx, "preview-selected-album").expect("review saved profile");
    click_album_action(cx, "album-confirm").expect("preview starts once");
    check_album_receipt(cx, Language::Vi, "Preview cancelled.");
    check_album_receipt(cx, Language::En, "Preview cancelled.");
    click_album_action(cx, "sync-selected-album").expect("request scoped sync once");
    check_album_receipt(cx, Language::Vi, "Saved local album profile.");
    check_album_receipt(cx, Language::En, "Saved local album profile.");
}

#[gpui::test]
async fn clicked_new_preserves_bound_profile_on_title_conflict(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let result = check_new_title_conflict(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

async fn check_new_title_conflict(
    cx: &mut TestAppContext,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::TempDir::new()?;
    let cfg = tmp.path().join("config.toml");
    let path = tmp.path().join("state.sqlite3");
    save_config_doc(&cfg, &ConfigDocument::default())?;
    let db = w2g_db::SyncDatabase::open(&path)?;
    let original =
        w2g_core::config_profiles::AlbumEntry::new("Fixture", vec!["1000000001".to_owned()]);
    db.albums.create_album_entry(&original)?;
    db.albums.set_album_id("Fixture", "fixture-binding")?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        cfg,
        path,
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    // Keep the footer inside this synthetic window without depending on a display or scroll offset.
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
            gpui::Point::default(),
            gpui::size(px(1280.), px(1200.)),
        ))),
        ..Default::default()
    };
    let window = cx
        .update(|cx| {
            cx.open_window(options, |window, cx| {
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
    let new_button = cx
        .debug_bounds("add-album")
        .ok_or("New button not rendered")?;
    cx.simulate_click(new_button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        assert!(pane.creating);
        pane.set_field(Field::Name, "Fixture", window, cx);
        pane.set_field(Field::Uids, "1000000002", window, cx);
    })?;
    cx.run_until_parked();
    let save_button = cx
        .debug_bounds("save-profile")
        .ok_or("Save profile button not rendered")?;
    cx.simulate_click(save_button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    window.read_with(&cx, |pane, _| {
        assert!(!pane.writing && pane.creating && pane.is_dirty());
        assert_eq!(pane.draft.uids_text, "1000000002");
        assert!(
            matches!(&pane.notice, Some(Err(AlbumProblem::Verbatim(message))) if message.contains("already exists"))
        );
    })?;
    assert_eq!(db.albums.list_configured_albums()?, vec![original]);
    assert_eq!(
        db.albums.get_album_id("Fixture")?.as_deref(),
        Some("fixture-binding")
    );
    Ok(())
}
