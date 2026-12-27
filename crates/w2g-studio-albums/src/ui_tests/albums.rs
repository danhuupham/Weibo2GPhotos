//! Standalone GPUI UI tests for `AlbumsPane`.

use super::test_window::{TestAlbumWindow, add_album_view, mount_album};
use crate::*;
use gpui::{Entity, Focusable, KeyDownEvent, TestAppContext, VisualTestContext};
use gpui::{prelude::*, px};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogEntrance;
use std::sync::Arc;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::ConfigDocument;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_studio_core::locale::{message, tr};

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
            message("Source UIDs: {}", &[&"123456"]),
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
    exercise_preview_review_cancel(window, &mut cx)?;
    assert!(w2g_core::lock_mutex(&received).is_empty());
    assert!(w2g_core::lock_mutex(&previews).is_empty());
    click_album_action(&mut cx, "preview-selected-album")?;
    click_album_action(&mut cx, "album-confirm")?;
    assert_eq!(
        w2g_core::lock_mutex(&previews).as_slice(),
        &[("Ảnh".to_owned(), vec!["123456".to_owned()])]
    );
    assert!(
        w2g_core::lock_mutex(&received).is_empty(),
        "preview must not dispatch sync"
    );
    assert!(window.read_with(&cx, |pane, _| matches!(&pane.notice, Some(Ok(AlbumReceipt::Preview { name, report })) if name == "Ảnh" && report.new_ids == 3))?);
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

fn exercise_preview_review_cancel(
    window: TestAlbumWindow,
    cx: &mut VisualTestContext,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.run_until_parked();
    window.update(cx, |pane, window, cx| {
        window.activate_window();
        pane.preview_focus.focus(window, cx);
    })?;
    cx.run_until_parked();
    for dismissal in ["escape", "enter"] {
        // The second Enter reopens the review using only the restored focus.
        press_keyboard_key(cx, "enter")?;
        let reviewing = window.update(cx, |pane, window, _| {
            matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
                && pane.cancel_focus.is_focused(window)
        })?;
        if !reviewing {
            return Err("Preview review did not open with Cancel focused".into());
        }
        if dismissal == "escape" {
            cx.simulate_keystrokes(dismissal);
            cx.run_until_parked();
        } else {
            press_keyboard_key(cx, dismissal)?;
        }
        let restored = window.update(cx, |pane, window, _| {
            pane.confirmation.is_none() && pane.preview_focus.is_focused(window)
        })?;
        if !restored {
            return Err(format!("{dismissal} did not restore focus to Preview sync").into());
        }
    }

    // A configuration error can arrive while the review is open. The old
    // opener then becomes disabled and must not get focus.
    press_keyboard_key(cx, "enter")?;
    let reviewing = window.update(cx, |pane, window, cx| {
        let reviewing = matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
            && pane.cancel_focus.is_focused(window);
        pane.config_error = Some("Offline fixture configuration error".to_owned());
        cx.notify();
        reviewing
    })?;
    if !reviewing {
        return Err("Preview review did not open before the configuration changed".into());
    }
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let fell_back = window.update(cx, |pane, window, cx| {
        let fell_back = pane.confirmation.is_none()
            && pane.pane_focus.is_focused(window)
            && !pane.preview_focus.is_focused(window);
        pane.config_error = None;
        cx.notify();
        fell_back
    })?;
    if fell_back {
        Ok(())
    } else {
        Err("Cancel did not fall back to the Albums pane with disabled Preview sync".into())
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn long_preview_scope_scrolls_without_hiding_confirmation(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    // Valid, disposable numeric UID list long enough to exceed even the
    // wide dialog. Never confirm this read-only provider review.
    let sources = (100_000..100_500)
        .map(|uid| uid.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let (_home, runtime) =
        preview_test_runtime(&[("Synthetic profile", &sources)]).expect("fixture profile");
    let (window, mut cx, _) = focus_remove_profile(runtime, cx).await.expect("mount");
    cx.simulate_accessibility_activation();
    for (width, height) in [(960., 560.), (1400., 900.)] {
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        assert!(click_album_action(&mut cx, "preview-selected-album").is_ok());
        let expected = window
            .read_with(&cx, |pane, app| {
                let _palette = paint_scope(app);
                pane.review_detail(pane.confirmation.as_ref().expect("preview"))
            })
            .expect("read review");
        assert!(expected.contains(&sources));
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

    // An open preview review must not be replaced by the disabled Remove control.
    window.update(&mut cx, |pane, window, cx| {
        pane.preview_focus.focus(window, cx);
    })?;
    cx.run_until_parked();
    press_keyboard_key(&mut cx, "enter")?;
    assert!(window.update(&mut cx, |pane, window, _| {
        matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
            && pane.cancel_focus.is_focused(window)
            && !opener.is_rendered(window)
    })?);
    click_album_action(&mut cx, "remove-profile")?;
    assert!(window.read_with(&cx, |pane, _| {
        matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
    })?);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_none())?);
    cx.update(|window, cx| opener.focus(window, cx));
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

    // The modal blocks an underlying tab click. A genuine external
    // stage change must still invalidate the exact review.
    click_album_action(&mut cx, "album-stage-0")?;
    assert!(window.read_with(&cx, |pane, _| {
        pane.stage == Stage::Profile && pane.confirmation.is_some()
    })?);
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

#[gpui::test]
fn roster_keyboard_highlight_and_confirmation_keep_the_dirty_profile(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("A synthetic".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved title", window, cx);
        pane.sync_roster(window, cx);
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
        == Some("A synthetic")
        && pane.is_dirty()));
    press_keyboard_key(cx, "enter").expect("review roster selection");
    assert!(pane.read_with(cx, |pane, _| matches!(
        pane.confirmation,
        Some(Confirmation::Discard { .. })
    )));
    let cancel = pane.read_with(cx, |pane, _| pane.cancel_focus.clone());
    assert!(cx.update(|window, _| cancel.is_focused(window)));
    press_keyboard_key(cx, "enter").expect("default Cancel");
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.draft.name == "Unsaved title"));

    let pressed = cx
        .debug_bounds("album-roster-row-0")
        .expect("original roster row")
        .center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    pane.update_in(cx, |pane, window, cx| {
        pane.search
            .update(cx, |input, cx| input.set_value("987654", window, cx));
        pane.sync_roster(window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("album-roster-row-0").is_none());
    assert!(cx.debug_bounds("album-roster-row-1").is_some());
    let replacement = cx
        .debug_bounds("album-roster-row-1")
        .expect("filtered replacement");
    assert!(
        replacement.contains(&pressed),
        "replacement occupies the pressed row"
    );
    cx.simulate_event(gpui::MouseUpEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("A synthetic")
        && pane.draft.name == "Unsaved title"));
    pane.update_in(cx, |pane, window, cx| {
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.simulate_keystrokes("down");
    press_keyboard_key(cx, "enter").expect("review filtered UID match");
    click_album_action(cx, "album-confirm").expect("discard only after confirmation");
    assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
        == Some("B synthetic")
        && !pane.is_dirty()));
    assert_eq!(observed.get_config_sync(), before);
}

fn assert_roster_draft_retained(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("A synthetic")
        && pane.is_dirty()
        && pane.draft.name == "Unsaved title"));
}

fn focus_second_roster_row(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    pane.update_in(cx, |pane, window, cx| {
        pane.sync_roster(window, cx);
        pane.roster.update(cx, |state, cx| {
            state.set_selected_index(Some(gpui_component::IndexPath::new(1)), window, cx);
            cx.notify();
        });
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
}

// Deliver the real List action without parking the app between the
// keyboard event and a route/overlay transition.
fn dispatch_roster_enter(window: &mut Window, app: &mut gpui::App) -> Option<()> {
    let keystroke = gpui::Keystroke::parse("enter").ok()?;
    let down = window.dispatch_event(
        gpui::PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }),
        app,
    );
    let up = window.dispatch_event(
        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
        app,
    );
    assert!(
        !down.propagate || !up.propagate,
        "actual roster confirmation was dispatched"
    );
    Some(())
}

#[gpui::test]
fn roster_held_and_deferred_actions_cannot_cross_workspace_or_modal_boundaries(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("A synthetic".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved title", window, cx);
    });
    focus_second_roster_row(&pane, cx);

    // Even the same title at the same physical row belongs to a new
    // visit after leaving and entering the workspace.
    let pressed = cx.debug_bounds("album-roster-row-1").unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    cx.update(|window, app| {
        let keystroke = gpui::Keystroke::parse("alt-1").expect("valid route key");
        window.dispatch_event(
            gpui::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        );
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            app,
        );
        assert!(window.last_input_was_keyboard());
        pane.update(app, |pane, cx| {
            pane.leave_workspace(cx);
            pane.enter_workspace();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("album-roster-row-1")
            .unwrap()
            .contains(&pressed)
    );
    cx.simulate_event(gpui::MouseUpEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    assert_roster_draft_retained(&pane, cx);

    focus_second_roster_row(&pane, cx);
    cx.update(|window, app| {
        dispatch_roster_enter(window, app).expect("actual roster confirmation");
        assert!(
            pane.read(app).confirmation.is_none(),
            "activation is deferred"
        );
        pane.update(app, |pane, cx| {
            pane.leave_workspace(cx);
            pane.enter_workspace();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert_roster_draft_retained(&pane, cx);

    focus_second_roster_row(&pane, cx);
    let before_review = pane.read_with(cx, |pane, _| pane.review_id);
    let overlay = cx.update(|window, app| {
        dispatch_roster_enter(window, app).expect("actual roster confirmation");
        assert!(
            pane.read(app).confirmation.is_none(),
            "activation is deferred"
        );
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Synthetic unrelated review")
                .entrance(DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    assert_roster_draft_retained(&pane, cx);
    assert_eq!(pane.read_with(cx, |pane, _| pane.review_id), before_review);
    assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
    cx.update(|window, app| window.close_dialog_by_id(overlay, app));
    cx.run_until_parked();

    // A new actual keyboard activation on this visit still works.
    focus_second_roster_row(&pane, cx);
    press_keyboard_key(cx, "enter").expect("fresh roster confirmation");
    assert!(pane.read_with(cx, |pane, _| matches!(
        pane.confirmation,
        Some(Confirmation::Discard { .. })
    )));
    press_keyboard_key(cx, "enter").expect("default Cancel");
    assert_roster_draft_retained(&pane, cx);
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
fn buried_same_domain_review_cannot_answer_until_it_owns_focus(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("Original profile", "123456"), ("Second profile", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Original profile".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved profile", window, cx);
        pane.show_album("Second profile".to_owned(), window, cx);
    });
    cx.run_until_parked();
    let review_id = pane.read_with(cx, |pane, _| {
        pane.confirmation.as_ref().unwrap().review_id()
    });
    let overlay = cx.update(|window, app| {
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Synthetic unrelated decision")
                .entrance(DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    let overlay_focus = cx.update(|window, app| window.focused(app));
    assert!(overlay_focus.is_some());
    pane.update_in(cx, |pane, window, cx| {
        for accepted in [true, false] {
            pane.answer_rendered(review_id, accepted, window, cx);
            assert_eq!(
                pane.confirmation.as_ref().map(Confirmation::review_id),
                Some(review_id)
            );
            assert_eq!(pane.selected.as_deref(), Some("Original profile"));
            assert!(pane.is_dirty());
        }
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|window, app| window.focused(app)), overlay_focus);
    cx.update(|window, app| window.close_dialog_by_id(overlay, app));
    cx.run_until_parked();
    click_album_action(cx, "album-confirm").expect("active review confirmation");
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
        && pane.selected.as_deref() == Some("Second profile")
        && !pane.is_dirty()));
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
fn stale_discard_review_cannot_confirm_a_replacement(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) = preview_test_runtime(&[
        ("Original profile", "123456"),
        ("Second profile", "123457"),
        ("Third profile", "123458"),
    ])
    .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
        .expect("mount Kit Albums fixture");
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Original profile".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.set_field(Field::Name, "Unsaved profile", window, cx);
        pane.show_album("Second profile".to_owned(), window, cx);
        let old = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");
        pane.show_album("Third profile".to_owned(), window, cx);
        let replacement = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");

        assert_ne!(old, replacement);
        pane.answer_rendered(old, true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Original profile"));
        assert_eq!(pane.draft.name, "Unsaved profile");
        assert!(pane.is_dirty());
        assert!(pane.confirmation.is_some());

        pane.answer_rendered(replacement, false, window, cx);
        assert!(pane.confirmation.is_none());
        assert!(pane.is_dirty());

        pane.show_album("Third profile".to_owned(), window, cx);
        let current = pane
            .confirmation
            .as_ref()
            .map(Confirmation::review_id)
            .expect("discard review identity");
        pane.answer_rendered(current, true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Third profile"));
        assert!(!pane.is_dirty());
    });
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
async fn typed_album_edits_guard_navigation_and_preserve_original_values(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let result = check_edit_navigation(cx).await;
    assert!(result.is_ok(), "{result:?}");
}

async fn check_edit_navigation(cx: &mut TestAppContext) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::TempDir::new()?;
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");
    save_config_doc(&cfg, &ConfigDocument::default())?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        cfg,
        db,
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    for (name, uid) in [("Ảnh sự kiện", "123456"), ("Ảnh du lịch", "987654")] {
        let draft = AlbumDraft {
            name: name.to_owned(),
            uids_text: uid.to_owned(),
            ..AlbumDraft::default()
        };
        runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    }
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
    cx.run_until_parked();
    let view = window.root(&cx)?;
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Ảnh sự kiện".to_owned(), window, cx);
        pane.stage = Stage::Profile;
        pane.fields[Field::Name as usize]
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    })?;
    cx.run_until_parked();
    cx.simulate_keystrokes("end x");
    assert!(view.read_with(&cx, |pane, _| pane.is_dirty()));
    window.update(&mut cx, |pane, window, cx| {
        pane.show_album("Ảnh du lịch".to_owned(), window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Ảnh sự kiện"));
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::Discard { .. })
        ));
        pane.answer(false, window, cx);
        assert!(pane.is_dirty());
        pane.show_album("Ảnh du lịch".to_owned(), window, cx);
        pane.answer(true, window, cx);
        assert_eq!(pane.selected.as_deref(), Some("Ảnh du lịch"));
        assert!(!pane.is_dirty());
        pane.show_album("Ảnh sự kiện".to_owned(), window, cx);
        assert_eq!(pane.draft.name, "Ảnh sự kiện");
    })?;
    Ok(())
}

#[gpui::test]
fn roster_cover_badges_and_filter_agree_across_year_shards(cx: &mut TestAppContext) {
    use w2g_desktop::types::AlbumOverrides;
    use w2g_sync::maint::cover_picker::PickerAlbum;

    cx.update(gpui_component::init);
    let (_home, runtime) = preview_test_runtime(&[]).unwrap();
    let (pane, cx) = add_album_view(cx, |window, cx| AlbumsPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        pane.albums = (1..=1_000)
            .map(|n| AlbumConfigDto {
                name: format!("Fixture {n}"),
                han: None,
                uids: vec![n.to_string()],
                overrides: AlbumOverrides::default(),
            })
            .collect();
        pane.albums[1].name = "Fixture 1 2024".into();
        assert!(
            pane.roster_snapshot(cx)
                .rows
                .iter()
                .all(|row| row.cover_needs.is_none())
        );

        let targets = &mut pane.covers.roster.albums;
        for (album_num, album) in (1..=999).zip(&pane.albums) {
            targets.push(PickerAlbum {
                album_num,
                album_name: album.name.clone(),
                start_year: i32::MIN,
                end_year: i32::MAX,
                cells: vec![],
                cover: None,
                cover_cell: None,
                picked: true,
            });
        }
        targets.push(PickerAlbum {
            album_name: pane.albums[1].name.clone(),
            start_year: 2024,
            picked: false,
            ..targets[0].clone()
        });
        let rows = pane.roster_snapshot(cx).rows;
        assert_eq!(rows.len(), 1_000);
        assert_eq!(rows[0].cover_needs, Some(true));
        assert!(
            rows[1..999]
                .iter()
                .all(|row| row.cover_needs == Some(false))
        );
        assert_eq!(rows[999].cover_needs, Some(true));
        pane.filter = RailFilter::NeedsCover;
        assert_eq!(
            pane.roster_snapshot(cx).rows,
            [rows[0].clone(), rows[999].clone()]
        );
    });
}
