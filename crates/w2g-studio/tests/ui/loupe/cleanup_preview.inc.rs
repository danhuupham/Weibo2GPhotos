#[gpui::test]
fn cleanup_preview_keeps_cancel_and_apply_still_in_compact_vietnamese_studio(
    cx: &mut TestAppContext,
) {
    let result = check_compact_cleanup_preview(cx, Language::Vi);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn cleanup_preview_keeps_cancel_and_apply_still_in_compact_english_studio(cx: &mut TestAppContext) {
    let result = check_compact_cleanup_preview(cx, Language::En);
    assert!(result.is_ok(), "{result:?}");
}

fn check_compact_cleanup_preview(
    cx: &mut TestAppContext,
    language: Language,
) -> Result<(), Box<dyn std::error::Error>> {
    use w2g_studio_core::preferences::Style;
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = language;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT)?;
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 15)?;
    install_cleanup_selection(cx, &pane, &targets)?;
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let selection = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    let version = w2g_db::db_version_token(&db_path);
    for failed in [true, false] {
        check_cleanup_preview_layout(cx, &pane, targets.len(), failed)?;
        pane.read_with(cx, |pane, _| {
            require_equal(&pane.selection.selected, &selection)?;
            require(!pane.busy, "Cancel must not start an action")
        })?;
        require_equal(&w2g_db::db_version_token(&db_path), &version)?;
    }
    Ok(())
}

fn install_cleanup_selection(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    targets: &[PhotoKey],
) -> Result<(), Box<dyn std::error::Error>> {
    let total = i64::try_from(targets.len())?;
    pane.update(cx, |pane, cx| {
        let fixture = pane
            .page_items()
            .first()
            .ok_or("offline grid tile missing")?
            .clone();
        let items = targets
            .iter()
            .map(|(uid, pid)| {
                let mut photo = fixture.clone();
                photo.uid.clone_from(uid);
                photo.pid.clone_from(pid);
                let key = photo_key(&photo);
                pane.thumbnails
                    .insert(key.clone(), Err("synthetic offline tile".to_owned()));
                pane.selection.selected.insert(key, photo.status.clone());
                photo
            })
            .collect::<Vec<_>>();
        pane.page = Some(PhotosPage {
            items,
            total,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
        Ok::<_, &'static str>(())
    })?;
    cx.run_until_parked();
    Ok(())
}

fn cleanup_preview_bounds(
    cx: &mut VisualTestContext,
) -> Result<[gpui::Bounds<gpui::Pixels>; 4], &'static str> {
    let mut show = |selector: &'static str| cx.debug_bounds(selector).ok_or(selector);
    Ok([
        show("cleanup-modal-card")?,
        show("cleanup-content-viewport")?,
        show("cleanup-cancel")?,
        show("cleanup-apply")?,
    ])
}

fn check_cleanup_preview_layout(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    count: usize,
    failed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.update(|window, app| window.draw(app).clear(app));
    require(
        cx.debug_bounds("studio-notice-photos").is_none(),
        "fixture starts without a Photos action result",
    )?;
    let (reply, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.cleanup_preview_gate = Some(gate));
    let opener = open_cleanup_layout_review(cx, pane)?;
    require(
        cx.debug_bounds("dialog-layer").is_some(),
        "Kit Root renders the cleanup dialog",
    )?;
    let (cancel, id) = pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("routed review missing")?;
        require(
            review.result.is_none(),
            "the preview is pending before the reply",
        )?;
        Ok::<_, String>((pane.cleanup_cancel.clone(), review.id))
    })?;
    let pending = cleanup_preview_bounds(cx)?;
    let [_, viewport, cancel_button, apply] = pending;
    require(
        cancel_button.bottom() <= px(COMPACT_VIEWPORT[1]),
        "Cancel fits in the compact viewport",
    )?;
    require(
        apply.bottom() <= px(COMPACT_VIEWPORT[1]),
        "Apply fits in the compact viewport",
    )?;
    cx.simulate_keystrokes("tab");
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    assert_cleanup_apply_blocked(cx, pane, apply, id)?;

    reply.try_send(failed.then(|| "Không thể đọc bản xem trước dọn ảnh trên máy. ".repeat(50)))?;
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("review closed unexpectedly")?;
        match review
            .result
            .as_ref()
            .ok_or("local preview did not settle")?
        {
            Ok(preview) => {
                require(!failed, "failed reply cannot yield a successful preview")?;
                require_equal(&preview.actionable_count(), &count)?;
                require_equal(&preview.items().len(), &count)?;
            }
            Err(_) => require(failed, "a successful reply must produce a preview")?,
        }
        Ok::<_, String>(())
    })?;
    require_equal(&cleanup_preview_bounds(cx)?, &pending)?;
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    cx.simulate_keystrokes("tab");
    require_equal(&(focused(cx).as_ref() == Some(&cancel)), &failed)?;
    if failed {
        assert_cleanup_apply_blocked(cx, pane, apply, id)?;
        let accessibility = cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        });
        require(
            accessibility.is_some_and(|tree| tree.contains("Không thể đọc bản xem trước")),
            "the failure message is exposed",
        )?;
    } else {
        require(
            cleanup_apply_exposes_click(cx)?,
            "Apply exposes its click action when ready",
        )?;
        cx.simulate_keystrokes("shift-tab");
        require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    }
    reveal_cleanup_preview_end(cx, pane, viewport)?;
    require_equal(&cleanup_preview_bounds(cx)?, &pending)?;
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    dismiss_cleanup_layout_review(cx, cancel_button, failed)?;
    cx.run_until_parked();
    require(
        pane.read_with(cx, |pane, _| pane.cleanup_review.is_none()),
        "Cancel dismisses the preview",
    )?;
    require_equal(&focused(cx).as_ref(), &Some(&opener))?;
    // Even a submitted action that fails without credentials posts a result.
    require(
        cx.debug_bounds("studio-notice-photos").is_none(),
        "Cancel must not dispatch a Photos action",
    )?;
    Ok(())
}

fn dismiss_cleanup_layout_review(
    cx: &mut VisualTestContext,
    cancel: gpui::Bounds<gpui::Pixels>,
    failed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if failed {
        cx.simulate_click(cancel.center(), Modifiers::none());
        return Ok(());
    }
    // Cancel keeps the default Enter action even with a valid preview.
    let keystroke = gpui::Keystroke::parse("enter")?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    Ok(())
}

fn open_cleanup_layout_review(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
) -> Result<FocusHandle, &'static str> {
    let target = cx
        .debug_bounds(locale::tr("Review Trash"))
        .ok_or("rendered Trash review button missing")?
        .center();
    cx.simulate_click(target, Modifiers::none());
    Ok(pane.read_with(cx, |pane, _| pane.cleanup_triggers[0].clone()))
}

fn assert_cleanup_apply_blocked(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    apply: gpui::Bounds<gpui::Pixels>,
    id: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let before = focused(cx).ok_or("Cancel focus missing")?;
    require(
        !cleanup_apply_exposes_click(cx)?,
        "disabled Apply cannot expose a click action",
    )?;
    cx.simulate_click(apply.center(), Modifiers::none());
    require_equal(&focused(cx).as_ref(), &Some(&before))
        .map_err(|error| format!("disabled Apply cannot take focus: {error}"))?;
    pane.read_with(cx, |pane, _| {
        require_equal(
            &pane.cleanup_review.as_ref().map(|review| review.id),
            &Some(id),
        )?;
        require(!pane.busy, "disabled Apply must not start an action")
    })?;
    Ok(())
}

fn cleanup_apply_exposes_click(
    cx: &mut VisualTestContext,
) -> Result<bool, Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .ok_or("active accessibility tree missing")?;
    let tree = serde_json::from_str::<serde_json::Value>(&tree)?;
    let label = locale::tr("Move to Trash");
    let button = tree["nodes"]
        .as_object()
        .ok_or("accessibility nodes missing")?
        .values()
        .map(|node| &node["aria"])
        .find(|aria| {
            aria["role"].as_str() == Some("Button") && aria["label"].as_str() == Some(label)
        })
        .ok_or("Apply is missing its localized accessible name")?;
    Ok(button["on_action"].as_array().is_some_and(|actions| {
        actions
            .iter()
            .any(|action| action.as_str() == Some("Click"))
    }))
}

fn reveal_cleanup_preview_end(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    viewport: gpui::Bounds<gpui::Pixels>,
) -> Result<(), String> {
    let (review, gallery, body) = pane.read_with(cx, |pane, _| {
        Ok::<_, &'static str>((
            pane.cleanup_review
                .as_ref()
                .ok_or("cleanup modal missing")?
                .scroll
                .clone(),
            pane.gallery_scroll.clone(),
            pane.body_scroll.clone(),
        ))
    })?;
    let underlying = (gallery.offset(), body.offset());
    let max_offset = review.max_offset().y;
    require(max_offset > px(0.), "fixture must overflow")?;
    let position = viewport.center();
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -max_offset)),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    let bottom = review.offset().y;
    require(bottom < px(0.), "wheel scrolls the preview")?;
    let backdrop = gpui::point(px(24.), viewport.center().y);
    require(
        backdrop.x < viewport.left(),
        "test clicks the backdrop outside the review",
    )?;
    let initial_focus = focused(cx);
    cx.simulate_click(backdrop, Modifiers::none());
    require(focused(cx) == initial_focus, "rail click stole focus")?;
    let titlebar = cx
        .debug_bounds("studio-theme")
        .ok_or("background titlebar theme control missing")?;
    require(
        titlebar.center().y < viewport.top(),
        "the native titlebar hit is outside the review",
    )?;
    cx.simulate_click(titlebar.center(), Modifiers::none());
    require(focused(cx) == initial_focus, "toolbar click stole focus")?;
    let accounts = cx
        .debug_bounds("studio-accounts")
        .ok_or("missing accounts button")?;
    cx.simulate_click(accounts.center(), Modifiers::none());
    require(focused(cx) == initial_focus, "accounts click stole focus")?;
    cx.simulate_keystrokes("pageup");
    let above = review.offset().y;
    require(
        above > bottom,
        "Page Up still scrolls after a blocked backdrop click",
    )?;
    cx.simulate_keystrokes("pagedown");
    require(review.offset().y < above, "Page Down scrolls the preview")?;
    let end = cx
        .debug_bounds("cleanup-preview-end")
        .ok_or("rendered details missing")?;
    require(
        end.bottom() > viewport.top() && end.bottom() <= viewport.bottom() + px(1.),
        "the end of the review content becomes visible",
    )?;
    require_equal(&(gallery.offset(), body.offset()), &underlying)?;
    Ok(())
}

#[gpui::test]
fn cleanup_starts_on_cancel_and_blocks_shell_shortcuts(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    pane.update(cx, |pane, cx| {
        let photo = photo_key(&pane.page_items()[0]);
        pane.selection.selected.insert(photo, "uploaded".to_owned());
        cx.notify();
    });
    cx.run_until_parked();
    for key in ["escape", "enter"] {
        if key == "enter" {
            use w2g_studio_core::preferences::{Language, Style};
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.size = 18;
                    style.reduce_motion = true;
                    style.language = Language::Vi;
                    studio.change_style(style, window, cx);
                });
            });
            cx.run_until_parked();
        }
        let button = cx.debug_bounds(locale::tr("Review Trash")).unwrap();
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        let cancel = pane.read_with(cx, |pane, _| pane.cleanup_cancel.clone());
        assert_eq!(focused(cx).as_ref(), Some(&cancel));
        let bounds = cx.debug_bounds("cleanup-cancel").unwrap();
        assert!(bounds.bottom() <= px(COMPACT_VIEWPORT[1]));
        cx.simulate_keystrokes("ctrl-j alt-1 tab shift-tab");
        assert_eq!(focused(cx).as_ref(), Some(&cancel));
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Photos);
            assert!(!studio.activity_open);
        });
        cx.simulate_keystrokes(key);
        if key == "enter" {
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
        }
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(!pane.dialog_is_open(), "{key} must cancel");
            assert!(!pane.busy);
            assert_eq!(pane.selection.selected.len(), 1);
        });
        assert_ne!(
            focused(cx).as_ref(),
            Some(&cancel),
            "restore focus after {key}"
        );
    }
}
