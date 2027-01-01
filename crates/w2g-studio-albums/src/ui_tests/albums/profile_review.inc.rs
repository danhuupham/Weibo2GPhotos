fn profile_dialog_label(cx: &mut VisualTestContext) -> Result<String, String> {
    fn detail<'a>(
        nodes: &'a serde_json::Map<String, serde_json::Value>,
        node: &serde_json::Value,
    ) -> Option<&'a str> {
        node["children"].as_array()?.iter().find_map(|id| {
            let child = nodes.get(id.as_str()?)?;
            if child["element_id"]
                .as_str()
                .is_some_and(|id| id.contains("album-review-detail"))
            {
                child["aria"]["value"].as_str()
            } else {
                detail(nodes, child)
            }
        })
    }
    let text = cx
        .update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("capture profile review")?;
    let tree: serde_json::Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
    let nodes = tree["nodes"]
        .as_object()
        .ok_or("no accessible review tree")?;
    let mut dialogs = nodes
        .values()
        .filter(|node| node["aria"]["role"] == "Dialog");
    let dialog = dialogs.next().ok_or("profile review missing")?;
    if dialogs.next().is_some() {
        return Err("ambiguous profile review".into());
    }
    detail(nodes, dialog)
        .map(str::to_owned)
        .ok_or_else(|| "exact scoped profile review detail missing".to_owned())
}

fn check_plan_source_label(cx: &mut VisualTestContext) -> Result<(), Box<dyn std::error::Error>> {
    let (tree, expected) = cx.update(|window, app| {
        let _palette = paint_scope(app);
        window.refresh();
        window.draw(app).clear(app);
        let expected = [
            message("Weibo source UIDs: {}", &[&"123456"]),
            tr("No saved destination.").to_owned(),
            message("Excluded Weibo UIDs: {}", &[&"123457, 123458"]),
        ];
        (window.debug_a11y_tree_json(), expected)
    });
    let tree: serde_json::Value =
        serde_json::from_str(&tree.ok_or("inspector did not render its accessible labels")?)?;
    let nodes = tree["nodes"]
        .as_object()
        .ok_or("inspector has no accessible tree")?;
    let mut dialogs = nodes
        .values()
        .filter(|node| node["aria"]["role"] == "Dialog");
    let dialog = dialogs.next().ok_or("inspector dialog missing")?;
    if dialogs.next().is_some() {
        return Err("unexpected additional dialog".into());
    }
    let mut stack = vec![dialog];
    let mut labels = Vec::new();
    while let Some(node) = stack.pop() {
        if let Some(value) = node["aria"]["value"].as_str() {
            labels.push(value);
        }
        if let Some(children) = node["children"].as_array() {
            stack.extend(children.iter().filter_map(|id| nodes.get(id.as_str()?)));
        }
    }
    if expected
        .iter()
        .all(|value| labels.contains(&value.as_str()))
    {
        Ok(())
    } else {
        Err(format!("inspector expected {expected:?}; observed {labels:?}").into())
    }
}

#[gpui::test]
async fn clicked_sync_album_uses_only_the_exact_saved_title(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let result = check_sync_album_action(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

pub(crate) fn preview_test_runtime(
    albums: &[(&str, &str)],
) -> Result<(tempfile::TempDir, DesktopRuntime), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let config = tmp.path().join("config.toml");
    save_config_doc(&config, &ConfigDocument::default())?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        config,
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    for &(name, uid) in albums {
        let draft = AlbumDraft {
            name: name.to_owned(),
            uids_text: uid.to_owned(),
            ..AlbumDraft::default()
        };
        runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    }
    Ok((tmp, runtime))
}

async fn check_sync_album_action(
    cx: &mut TestAppContext,
) -> Result<(), Box<dyn std::error::Error>> {
    let (_tmp, runtime) = preview_test_runtime(&[
        ("Ảnh", "123456"),
        ("Archive", "123457"),
        ("Ảnh,Archive", "123458"),
    ])?;
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&received);
    let admission_runtime = runtime.clone();
    let fake_runtime = runtime.clone();
    let fake: StartScopedSync = Arc::new(move |req, sources| {
        assert_eq!(sources, ["123456"]);
        let albums = fake_runtime
            .get_config_sync()
            .albums
            .into_iter()
            .map(|album| (album.name, album.uids))
            .collect::<Vec<_>>();
        let outcome =
            w2g_core::config::resolve_albums(&albums, req.album.as_deref(), req.uids.as_deref())
                .map_err(|error| BackendError::internal(error.to_string()))?;
        w2g_core::lock_mutex(&seen).push((req, outcome));
        Ok(())
    });
    let previews = Arc::new(std::sync::Mutex::new(Vec::new()));
    let reads = Arc::clone(&previews);
    let window = cx
        .update(|cx| {
            cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                cx.new(|cx| {
                    mount_album(window, cx, |window, cx| {
                        let mut pane = AlbumsPane::with_sync_starter(runtime, fake, window, cx);
                        pane.preview = Arc::new(move |name, sources, _, cx| {
                            w2g_core::lock_mutex(&reads).push((name, sources));
                            cx.background_spawn(async {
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
    // GPUI builds the accessibility tree only after a client activates it.
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Ảnh,Archive".to_owned(), window, cx);
    })?;
    click_album_action(&mut cx, "inspect-album-plan")?;
    assert!(
        cx.debug_bounds("sync-plan-content").is_none(),
        "CSV title cannot widen a plan"
    );
    click_album_action(&mut cx, "preview-selected-album")?;
    click_album_action(&mut cx, "sync-selected-album")?;
    assert_eq!(
        w2g_core::lock_mutex(&received).as_slice(),
        &[],
        "an ambiguous title must not dispatch"
    );
    assert!(window.read_with(&cx, |pane, _| matches!(pane.notice, Some(Err(_))))?);

    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Ảnh".to_owned(), window, cx);
        pane.set_field(Field::Name, "Archive", window, cx);
    })?;
    click_album_action(&mut cx, "inspect-album-plan")?;
    assert!(cx.debug_bounds("sync-plan-content").is_some());
    #[cfg(debug_assertions)]
    check_plan_source_label(&mut cx)?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("sync-plan-content").is_none());
    assert!(w2g_core::lock_mutex(&received).is_empty());
    assert!(w2g_core::lock_mutex(&previews).is_empty());
    click_album_action(&mut cx, "preview-selected-album")?;
    assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_none())?);
    assert_eq!(
        w2g_core::lock_mutex(&previews).as_slice(),
        &[("Ảnh".to_owned(), vec!["123456".to_owned()])]
    );
    assert!(
        w2g_core::lock_mutex(&received).is_empty(),
        "preview must not dispatch sync"
    );
    assert!(window.read_with(&cx, |pane, _| matches!(&pane.notice, Some(Ok(AlbumPreviewReceipt { name, report })) if name == "Ảnh" && report.new_ids == 3))?);
    let held = w2g_desktop::runtime::acquire_update_workspace_locks(
        admission_runtime.db_path(),
        _tmp.path(),
    )?;
    window.update(&mut cx, |pane, window, cx| {
        assert!(!pane.sync_admission_refreshing);
        assert!(!pane.sync_start_blocked);
        // Model delivery of an older free sample after lock acquisition.
        // The new refresh must not be dropped behind a held roster read.
        pane.sync_admission_refreshing = true;
        pane.loading = true;
        pane.refresh(window, cx);
        pane.refresh(window, cx);
        assert!(pane.sync_admission_pending);
        pane.finish_sync_admission(false, cx);
        assert!(pane.sync_admission_refreshing);
        assert!(!pane.sync_admission_pending);
    })?;
    cx.run_until_parked();
    window.update(&mut cx, |pane, _, cx| {
        assert!(pane.sync_start_blocked);
        assert!(!pane.sync_admission_refreshing);
        assert!(pane.loading);
        pane.loading = false;
        cx.notify();
    })?;
    click_album_action(&mut cx, "sync-selected-album")?;
    assert!(w2g_core::lock_mutex(&received).is_empty());
    click_album_action(&mut cx, "inspect-album-plan")?;
    assert!(cx.debug_bounds("sync-plan-content").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click_album_action(&mut cx, "preview-selected-album")?;
    assert_eq!(w2g_core::lock_mutex(&previews).len(), 2);
    // Model release while a prior blocked sample and a roster write are
    // still outstanding. The trailing sample must unblock without another wake.
    drop(held);
    window.update(&mut cx, |pane, window, cx| {
        assert!(!pane.sync_admission_refreshing);
        assert!(pane.sync_start_blocked);
        pane.sync_admission_refreshing = true;
        pane.writing = true;
        pane.refresh(window, cx);
        assert!(pane.sync_admission_pending);
        pane.finish_sync_admission(true, cx);
    })?;
    cx.run_until_parked();
    window.update(&mut cx, |pane, _, cx| {
        assert!(!pane.sync_start_blocked);
        assert!(!pane.sync_admission_refreshing);
        assert!(pane.writing);
        pane.writing = false;
        cx.notify();
    })?;
    click_album_action(&mut cx, "sync-selected-album")?;
    let seen = w2g_core::lock_mutex(&received);
    assert_eq!(
        seen.as_slice(),
        &[(
            SyncStartReq {
                album: Some("Ảnh".to_owned()),
                dry_run: false,
                uids: None,
                wall_pages: None
            },
            vec![("Ảnh".to_owned(), vec!["123456".to_owned()])],
        )]
    );
    Ok(())
}

fn press_keyboard_key(
    cx: &mut VisualTestContext,
    key: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let keystroke = gpui::Keystroke::parse(key)?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn long_binding_scope_scrolls_without_hiding_confirmation(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let destination = "long synthetic destination ".repeat(160);
    let (_home, runtime) =
        preview_test_runtime(&[("Synthetic profile", "123456")]).expect("fixture profile");
    let (window, mut cx, _) = focus_remove_profile(runtime, cx).await.expect("mount");
    cx.simulate_accessibility_activation();
    for (width, height) in [(960., 560.), (1400., 900.)] {
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        window
            .update(&mut cx, |pane, window, cx| {
                pane.review_id += 1;
                pane.confirmation = Some(Confirmation::Bind {
                    id: pane.review_id,
                    name: "Synthetic profile".into(),
                    album_num: 1,
                    destination: destination.clone(),
                });
                pane.present_confirmation(window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let expected = window
            .read_with(&cx, |pane, app| {
                let _palette = paint_scope(app);
                pane.review_detail(pane.confirmation.as_ref().expect("binding"))
            })
            .expect("read review");
        assert!(expected.contains(&destination));
        let actual = profile_dialog_label(&mut cx).expect("exact scoped review detail");
        assert!(
            actual == expected,
            "the complete accessible scope must match"
        );
        let detail = cx.debug_bounds("album-review-detail").expect("review body");
        let cancel = cx.debug_bounds("album-confirm-cancel").expect("Cancel");
        let confirm = cx.debug_bounds("album-confirm").expect("Confirm");
        assert!(detail.size.height > px(height) / 2.);
        assert!(cancel.origin.y >= px(0.) && cancel.bottom() <= px(height));
        assert!(confirm.origin.y >= px(0.) && confirm.bottom() <= px(height));
        // Wheel input on the visible top of the body must reveal later
        // scope text without moving either confirmation action.
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(detail.center().x, detail.origin.y + px(10.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-500.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        let scrolled = cx
            .debug_bounds("album-review-detail")
            .expect("scrolled body");
        assert!(
            scrolled.origin.y < detail.origin.y,
            "the full scope must scroll"
        );
        assert_eq!(cx.debug_bounds("album-confirm-cancel"), Some(cancel));
        assert_eq!(cx.debug_bounds("album-confirm"), Some(confirm));
        assert!(
            window
                .update(&mut cx, |pane, window, _| pane
                    .cancel_focus
                    .is_focused(window))
                .expect("Cancel focus")
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            window
                .read_with(&cx, |pane, _| pane.confirmation.is_none())
                .expect("dismissal")
        );
    }
}

#[gpui::test]
async fn remove_profile_review_preserves_keyboard_focus_and_exact_scope(cx: &mut TestAppContext) {
    let result = check_remove_profile_review(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

async fn check_remove_profile_review(
    cx: &mut TestAppContext,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.update(gpui_component::init);
    let (_tmp, runtime) = preview_test_runtime(&[
        ("Synthetic profile", "123456"),
        ("Synthetic replacement", "123457"),
    ])?;
    let before = runtime.get_config_sync();
    let observed = runtime.clone();
    let (window, mut cx, opener) = focus_remove_profile(runtime, cx).await?;
    assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_none())?);

    for dismissal in ["escape", "enter"] {
        // Reopen using only the focus restored by the first cancellation.
        press_keyboard_key(&mut cx, "enter")?;
        let (reviewing, cancel_focused) = window.update(&mut cx, |pane, window, _| {
            (
                matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic profile"),
                pane.cancel_focus.is_focused(window),
            )
        })?;
        assert!(reviewing, "Enter must review the exact selected profile");
        assert!(cancel_focused, "Remove profile review must focus Cancel");
        if dismissal == "escape" {
            cx.simulate_keystrokes(dismissal);
            cx.run_until_parked();
        } else {
            press_keyboard_key(&mut cx, dismissal)?;
        }
        assert!(
            window.update(&mut cx, |pane, window, _| {
                pane.confirmation.is_none() && opener.is_focused(window)
            })?,
            "{dismissal} must return focus to Remove local profile"
        );
        assert_eq!(observed.get_config_sync(), before);
    }

    // A read action behind a removal dialog must never start a network request.
    press_keyboard_key(&mut cx, "enter")?;
    window.update(&mut cx, |pane, _, cx| {
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::Remove { .. })
        ));
        pane.check_weibo_photos(cx);
        assert!(pane.preview_cancel.is_none());
    })?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // An abandoned rendered confirmation must not resolve a replacement review.
    press_keyboard_key(&mut cx, "enter")?;
    let abandoned = window.read_with(&cx, |pane, _| {
        assert!(matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic profile"));
        pane.confirmation.as_ref().map(Confirmation::review_id)
    })?.ok_or("remove review has no identity")?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Synthetic replacement".to_owned(), window, cx);
    })?;
    cx.run_until_parked();
    click_album_action(&mut cx, "remove-profile")?;
    window.update(&mut cx, |pane, window, cx| {
        assert!(matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic replacement"));
        assert!(pane.cancel_focus.is_focused(window));
        pane.answer_rendered(abandoned, true, window, cx);
    })?;
    cx.run_until_parked();
    assert_eq!(
        observed.get_config_sync(),
        before,
        "stale Confirm cannot remove either profile"
    );
    assert!(window.read_with(&cx, |pane, _| {
        matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic replacement")
    })?);

    // A backdrop click cancels removal without selecting the profile beneath it.
    click_album_action(&mut cx, "album-roster-row-0")?;
    assert!(window.update(&mut cx, |pane, window, _| {
        pane.selected.as_deref() == Some("Synthetic replacement")
            && pane.confirmation.is_none()
            && opener.is_focused(window)
    })?);
    assert_eq!(observed.get_config_sync(), before);

    // A genuine external stage change must still invalidate a fresh review.
    click_album_action(&mut cx, "remove-profile")?;
    assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_some())?);
    window.update(&mut cx, |pane, window, cx| {
        pane.change_stage(Stage::Covers, window, cx);
    })?;
    cx.run_until_parked();
    assert!(window.update(&mut cx, |pane, window, _| {
        pane.stage == Stage::Covers
            && pane.confirmation.is_none()
            && pane.pane_focus.is_focused(window)
    })?);
    click_album_action(&mut cx, "album-stage-1")?;
    click_album_action(&mut cx, "remove-profile")?;

    // When an asynchronous write disables the opener, Escape must not focus it.
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        assert!(pane.cancel_focus.is_focused(window));
        pane.set_writing(true, cx);
    })?;
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(window.update(&mut cx, |pane, window, _| {
        pane.confirmation.is_none()
            && pane.pane_focus.is_focused(window)
            && !opener.is_focused(window)
    })?);
    assert_eq!(observed.get_config_sync(), before);

    // A fresh, explicitly accepted review still removes only the named synthetic profile.
    window.update(&mut cx, |pane, _, cx| pane.set_writing(false, cx))?;
    click_album_action(&mut cx, "remove-profile")?;
    click_album_action(&mut cx, "album-confirm")?;
    let expected = before
        .albums
        .into_iter()
        .filter(|album| album.name == "Synthetic profile")
        .collect::<Vec<_>>();
    assert_eq!(observed.get_config_sync().albums, expected);
    Ok(())
}

async fn focus_remove_profile(
    runtime: DesktopRuntime,
    cx: &mut TestAppContext,
) -> Result<(TestAlbumWindow, VisualTestContext, gpui::FocusHandle), Box<dyn std::error::Error>> {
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
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.run_until_parked();
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Synthetic profile".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        window.activate_window();
        cx.notify();
    })?;
    cx.run_until_parked();

    // Reach the real footer control by keyboard focus; Kit buttons do not focus on mouse down.
    let _bounds = cx
        .debug_bounds("remove-profile")
        .ok_or("Remove local profile is not rendered")?;
    let opener = window.read_with(&cx, |pane, _| pane.remove_focus.clone())?;
    for _ in 0..48 {
        if cx.update(|window, _| opener.is_focused(window)) {
            break;
        }
        cx.update(Window::focus_next);
        cx.run_until_parked();
    }
    if !cx.update(|window, _| opener.is_focused(window)) {
        return Err("Remove local profile did not receive keyboard focus".into());
    }
    Ok((window, cx, opener))
}
