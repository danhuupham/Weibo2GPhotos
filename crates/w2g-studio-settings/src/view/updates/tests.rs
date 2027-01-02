//! Render the actual Settings entry using disposable paths; do not start a release request.
use super::*;
use std::sync::Arc;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::preferences::{Language, Style};

#[gpui::test]
fn storage_shows_localized_update_control_and_distinguishes_saved_from_installed(
    cx: &mut gpui::TestAppContext,
) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().into(),
        tmp.path().join("config.toml"),
        tmp.path().join("fixture.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| SettingsPane::new(runtime, window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1100.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    for lang in [Language::En, Language::Vi] {
        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = lang;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(cx, style, window.appearance());
            pane.update(cx, |pane, cx| {
                pane.open_section(Section::Storage, window, cx);
                pane.updates = UpdateState::Idle;
                cx.notify();
            });
        });
        cx.run_until_parked();
        let tree = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        for key in [
            "Studio updates",
            "Check for updates",
            "Check GitHub Releases for a newer stable version.",
        ] {
            assert!(tree.contains(lang.translate(key)), "{lang:?}: {key}");
        }
        assert!(!tree.contains(lang.translate("Download update")));
        pane.update(cx, |pane, cx| {
            pane.updates = UpdateState::Saved(tmp.path().join("verified-fixture.zip"));
            cx.notify();
        });
        let tree = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json().unwrap()
        });
        assert!(tree.contains(lang.translate("Show downloaded package")));
        assert!(tree.contains(if lang == Language::En {
            "not installed"
        } else {
            "chưa cài đặt"
        }));
    }
}

#[gpui::test]
fn localized_update_actions_fit_and_keep_the_leading_slot_at_each_text_size(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{TextRun, VisualTestContext, font, px, size};
    use gpui_component::{Root, Theme};
    use w2g_studio_core::preferences::FontCatalog;

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
        });
    }

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().into(),
        tmp.path().join("config.toml"),
        tmp.path().join("fixture.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(w2g_studio_core::theme::init_kit);
    let (root, cx) = cx.add_window_view(|window, app| {
        let pane = app.new(|cx| SettingsPane::new(runtime, window, cx));
        Root::new(pane, window, app)
    });
    let pane = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<SettingsPane>().unwrap()
    });
    let offered = Package::restart_offer_test_fixture("v9.7.0");
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Storage, window, cx);
        pane.one_click_updates = true;
        cx.notify();
    });
    let fitting_bounds = |id, key, lang: Language, cx: &mut VisualTestContext| {
        draw(cx);
        let bounds = cx.debug_bounds(id).expect("visible action");
        let row = cx.debug_bounds("studio-update-actions").unwrap();
        let label = lang.translate(key);
        let (required, widest) = cx.update(|window, app| {
            let measure = |label: &'static str| {
                let run = TextRun {
                    len: label.len(),
                    font: font(Theme::global(app).font_family.clone()),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                // Default Kit Button: 0.875rem text, 1rem icon, 0.5rem gap,
                // two 0.625rem horizontal paddings, and a possible 1px border each side.
                let rem = window.rem_size();
                window
                    .text_system()
                    .shape_line(label.into(), rem * 0.875, &[run], None)
                    .width
                    + rem * 2.75
                    + px(2.)
            };
            let widest = ["Check for updates", "Update & restart", "Download update"]
                .map(|key| measure(lang.translate(key)))
                .into_iter()
                .fold(px(0.), gpui::Pixels::max);
            (measure(label), widest)
        });
        assert!(
            bounds.size.width <= widest.ceil() + px(1.),
            "{lang:?}: {key} reserves space beyond the longest command: {bounds:?} vs {widest:?}"
        );
        assert!(
            bounds.size.width + px(0.5) >= required,
            "{lang:?} {key}: button width {:?} is smaller than full text, icon and padding {required:?}",
            bounds.size.width
        );
        assert!(bounds.left() >= row.left() && bounds.right() <= row.right() + px(0.5));
        bounds
    };
    for lang in [Language::Vi, Language::En] {
        for text_size in [16, 14, 18] {
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.font = FontCatalog::get(app)
                    .choices()
                    .find(|face| face.family().as_ref() == "Space Mono")
                    .unwrap();
                style.language = lang;
                style.size = text_size;
                style.reduce_motion = true;
                w2g_studio_core::theme::update(app, style, window.appearance());
            });
            for (width, height) in [(1280., 720.), (1600., 900.)] {
                cx.simulate_resize(size(px(width), px(height)));
                pane.update(cx, |p, cx| {
                    p.updates = UpdateState::Idle;
                    cx.notify();
                });
                let check = fitting_bounds("studio-update-check", "Check for updates", lang, cx);
                pane.update(cx, |p, cx| {
                    p.updates = UpdateState::Available(offered.clone());
                    cx.notify();
                });
                let restart = fitting_bounds("studio-update-restart", "Update & restart", lang, cx);
                assert_eq!(restart.left(), check.left());
                assert_eq!(restart.size.width, check.size.width);
            }
        }
    }
}

#[gpui::test]
fn check_only_offers_known_update_then_one_click_verifies_and_hands_off_once(
    cx: &mut gpui::TestAppContext,
) {
    use super::restart::{Outcome, VerifiedUpdate};
    use gpui::{Modifiers, VisualTestContext};
    use gpui_component::{Root, WindowExt as _};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn click(id: &'static str, cx: &mut VisualTestContext) {
        let button = cx.debug_bounds(id).expect("visible update control");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn draw(cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json().unwrap()
        })
    }

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().into(),
        tmp.path().join("config.toml"),
        tmp.path().join("fixture.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(w2g_studio_core::theme::init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let pane = cx.new(|cx| SettingsPane::new(runtime, window, cx));
        Root::new(pane, window, cx)
    });
    let pane = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<SettingsPane>().unwrap()
    });
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(1400.)));
    cx.simulate_accessibility_activation();
    let _ = draw(cx);
    let (deliver, gate) = async_channel::bounded(1);
    let (send, replies) = async_channel::bounded(1);
    pane.update_in(cx, |p, window, cx| {
        p.open_section(Section::Storage, window, cx);
        // Only the release check/preparation and native process handoff are stubbed.
        p.one_click_updates = true;
        p.update_fixture = Some(gate);
        p.manual_check_fixture = Some(replies);
        p.schedule_dirty = true;
        cx.notify();
    });
    let handoffs = Arc::new(AtomicUsize::new(0));
    let offered = Package::restart_offer_test_fixture("v9.7.0");
    let verified = |result: Result<(), UpdateError>| {
        let count = handoffs.clone();
        Ok(Outcome::Verified(
            offered.clone(),
            VerifiedUpdate::Fixture(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                result
            })),
        ))
    };
    // An ordinary window size is enough for the status and action row; the
    // slot has the same width for Check and Restart in both languages.
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(900.)));
    let discover = |cx: &mut VisualTestContext| {
        if cx.debug_bounds("studio-update-restart").is_none() {
            send.try_send(Ok(UpdateCheck::Available(offered.clone())))
                .unwrap();
            click("studio-update-check", cx);
        }
        assert!(cx.debug_bounds("studio-update-restart").is_some());
        assert!(draw(cx).contains(
            Language::Vi.translate("Windows may ask you to confirm the new executable.")
        ));
    };
    for lang in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = lang;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(app, style, window.appearance());
        });
        pane.update(cx, |p, cx| {
            p.updates = UpdateState::Idle;
            cx.notify();
        });
        send.try_send(Ok(UpdateCheck::Current)).unwrap();
        let tree = draw(cx);
        assert!(tree.contains(lang.translate("Check for updates")));
        assert!(!tree.contains(lang.translate("Update & restart")));
        assert!(!tree.contains(lang.translate("Download update")));
        assert_eq!(send.len(), 1, "viewing Settings is not consent to check");
        let check = cx.debug_bounds("studio-update-check").unwrap();
        let actions = cx.debug_bounds("studio-update-actions").unwrap();
        // Checking is read-only and available even while a draft is dirty.
        click("studio-update-check", cx);
        assert!(pane.read_with(cx, |p, _| p.is_dirty()
            && matches!(p.updates, UpdateState::Current)));
        assert!(draw(cx).contains(lang.translate("No newer stable version is available.")));
        assert!(cx.debug_bounds("studio-update-restart").is_none());
        click("studio-update-check", cx);
        assert!(draw(cx).contains(lang.translate("Checking for a Studio update…")));
        assert!(cx.debug_bounds("studio-update-check").is_none());
        assert!(cx.debug_bounds("studio-update-restart").is_none());
        assert_eq!(
            cx.debug_bounds("studio-update-actions")
                .unwrap()
                .size
                .height,
            actions.size.height
        );
        send.try_send(Ok(UpdateCheck::Available(offered.clone())))
            .unwrap();
        let tree = draw(cx);
        assert!(tree.contains(lang.translate("Update & restart")));
        assert!(!tree.contains(lang.translate("Check for updates")));
        assert!(tree.contains(
            lang.translate("Save or discard your unsaved changes before restarting Studio.")
        ));
        let restart = cx.debug_bounds("studio-update-restart").unwrap();
        assert_eq!(restart.left(), check.left());
        assert_eq!(restart.size.width, check.size.width);
        assert!(
            cx.debug_bounds("studio-update-actions")
                .unwrap()
                .contains(&restart.bottom_right())
        );
        click("studio-update-restart", cx);
        assert!(pane.read_with(cx, |p, _| p.is_dirty()
            && matches!(p.updates, UpdateState::Available(_))));
        assert_eq!(handoffs.load(Ordering::SeqCst), 0);
    }
    pane.update(cx, |p, cx| {
        p.schedule_dirty = false;
        p.updates = UpdateState::Idle;
        cx.notify();
    });
    let _ = draw(cx);
    for result in [Ok(UpdateCheck::NoRelease), Err(UpdateError::Network)] {
        send.try_send(result).unwrap();
        click("studio-update-check", cx);
        assert!(pane.read_with(cx, |p, _| matches!(
            p.updates,
            UpdateState::NoRelease | UpdateState::Failed(UpdateError::Network)
        )));
        assert!(cx.debug_bounds("studio-update-restart").is_none());
    }
    for failure in [UpdateError::Verification, UpdateError::ReleaseChanged] {
        discover(cx);
        deliver.try_send(Err(failure)).unwrap();
        click("studio-update-restart", cx);
        assert!(pane.read_with(
            cx,
            |p, _| matches!(p.updates, UpdateState::Failed(e) if e == failure)
        ));
        assert!(cx.debug_bounds("studio-update-check").is_some());
        assert!(cx.debug_bounds("studio-update-restart").is_none());
    }
    discover(cx);
    deliver
        .try_send(Ok(Outcome::Fallback(offered.clone())))
        .unwrap();
    click("studio-update-restart", cx);
    assert!(pane.read_with(
        cx,
        |p, _| matches!(&p.updates, UpdateState::ManualFallback(package) if package == &offered)
    ));
    assert!(cx.debug_bounds("studio-update-restart").is_none());
    assert!(cx.debug_bounds("studio-update-download").is_some());
    let manual = Package::manual_test_fixture("v9.8.0");
    send.try_send(Ok(UpdateCheck::Available(manual.clone())))
        .unwrap();
    click("studio-update-check", cx);
    assert!(pane.read_with(cx, |p, _| p.updates.package() == Some(&manual)));
    assert!(cx.debug_bounds("studio-update-download").is_some());
    assert!(cx.debug_bounds("studio-update-restart").is_none());
    for condition in ["cancel", "navigate", "draft", "busy"] {
        discover(cx);
        click("studio-update-restart", cx);
        assert!(
            cx.debug_bounds("studio-update-restart").is_none(),
            "no duplicate activation"
        );
        if condition == "cancel" {
            click("studio-update-cancel", cx);
        }
        pane.update_in(cx, |p, window, cx| {
            match condition {
                "navigate" => {
                    p.leave_workspace();
                    p.open_section(Section::Storage, window, cx);
                }
                "draft" => p.schedule_dirty = true,
                "busy" => p.checking = true,
                _ => {}
            }
            cx.notify();
        });
        let _ = draw(cx);
        deliver.try_send(verified(Ok(()))).unwrap();
        let _ = draw(cx);
        assert_eq!(handoffs.load(Ordering::SeqCst), 0, "{condition}");
        assert!(!pane.read_with(cx, |p, _| p.update_handoff_pending()));
        pane.update(cx, |p, cx| {
            p.schedule_dirty = false;
            p.checking = false;
            cx.notify();
        });
        let _ = draw(cx);
    }
    discover(cx);
    deliver.try_send(verified(Err(UpdateError::Busy))).unwrap();
    click("studio-update-restart", cx);
    assert_eq!(handoffs.load(Ordering::SeqCst), 1);
    assert!(
        draw(cx).contains(
            Language::Vi
                .translate("Studio or a CLI job is busy. Wait for it to finish, then try again.")
        )
    );
    assert!(!cx.update(|w, app| w.has_active_dialog(app)));
    discover(cx);
    deliver.try_send(verified(Ok(()))).unwrap();
    click("studio-update-restart", cx);
    assert_eq!(handoffs.load(Ordering::SeqCst), 2);
    assert!(pane.read_with(cx, |p, _| p.update_handoff_pending()));
    let dialog = cx.update(|w, app| w.active_dialog(app)).unwrap();
    cx.simulate_keystrokes("escape");
    cx.simulate_click(gpui::point(gpui::px(8.), gpui::px(860.)), Modifiers::none());
    let _ = draw(cx);
    assert_eq!(cx.update(|w, app| w.active_dialog(app)), Some(dialog));
    assert_eq!(handoffs.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn failed_handoff_keeps_the_verified_offer_and_manual_recovery(cx: &mut gpui::TestAppContext) {
    use super::restart::{Outcome, VerifiedUpdate};
    use gpui::Modifiers;
    use gpui_component::{Root, WindowExt as _};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().into(),
        tmp.path().join("config.toml"),
        tmp.path().join("fixture.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(w2g_studio_core::theme::init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let pane = cx.new(|cx| SettingsPane::new(runtime, window, cx));
        Root::new(pane, window, cx)
    });
    let pane = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<SettingsPane>().unwrap()
    });
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(1400.)));
    cx.simulate_accessibility_activation();

    let (deliver, gate) = async_channel::bounded(1);
    let (send, replies) = async_channel::bounded(1);
    let old = Package::restart_offer_test_fixture("v9.7.0");
    let new = Package::restart_offer_test_fixture("v9.8.0");
    pane.update_in(cx, |p, window, cx| {
        p.open_section(Section::Storage, window, cx);
        p.one_click_updates = true;
        p.update_fixture = Some(gate);
        p.manual_check_fixture = Some(replies);
        cx.notify();
    });
    cx.run_until_parked();
    send.try_send(Ok(UpdateCheck::Available(old.clone())))
        .unwrap();
    let check = cx.debug_bounds("studio-update-check").unwrap();
    cx.simulate_click(check.center(), Modifiers::none());
    cx.run_until_parked();
    let handoffs = Arc::new(AtomicUsize::new(0));
    let count = handoffs.clone();
    deliver
        .try_send(Ok(Outcome::Verified(
            old.clone(),
            VerifiedUpdate::Fixture(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Err(UpdateError::Handoff)
            })),
        )))
        .unwrap();
    let restart = cx.debug_bounds("studio-update-restart").unwrap();
    cx.simulate_click(restart.center(), Modifiers::none());
    cx.run_until_parked();

    assert_eq!(handoffs.load(Ordering::SeqCst), 1);
    assert!(!cx.update(|w, app| w.has_active_dialog(app)));
    assert!(pane.read_with(cx, |p, _| !p.update_handoff_pending()
        && !p.one_click_updates
        && p.updates.package() == Some(&old)));
    for button in ["studio-update-check", "studio-update-download"] {
        assert!(cx.debug_bounds(button).is_some(), "{button}");
    }
    assert!(cx.debug_bounds("studio-update-restart").is_none());
    assert_eq!(
        pane.read_with(cx, |p, _| p.updates.description(false, false)),
        error_label(UpdateError::Handoff)
    );

    // Rechecking the same or a newer offer never retries the failed native handoff.
    deliver.try_send(Err(UpdateError::Network)).unwrap();
    for pkg in [&old, &new] {
        send.try_send(Ok(UpdateCheck::Available(pkg.clone())))
            .unwrap();
        let check = cx.debug_bounds("studio-update-check").unwrap();
        cx.simulate_click(check.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(deliver.len(), 1);
        assert_eq!(handoffs.load(Ordering::SeqCst), 1);
        assert!(pane.read_with(cx, |p, _| p.updates.package() == Some(pkg)));
        assert!(cx.debug_bounds("studio-update-restart").is_none());
        assert!(pane.read_with(cx, |p, _| {
            let status = p.update_status(false);
            status.contains("manual updates only") || status.contains("cập nhật thủ công")
        }));

        let download = cx.debug_bounds("studio-update-download").unwrap();
        cx.simulate_click(download.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(pane.read_with(cx, |p, _| matches!(p.updates, UpdateState::Choosing)));
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert!(pane.read_with(cx, |p, _| p.updates.package() == Some(pkg)));
    }
}

#[gpui::test]
fn manual_download_can_recheck_after_cancel_or_failure(cx: &mut gpui::TestAppContext) {
    use gpui::Modifiers;
    use w2g_desktop::updates::Package;
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().into(),
        tmp.path().join("config.toml"),
        tmp.path().join("fixture.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(w2g_studio_core::theme::init_kit);
    let (pane, cx) = cx.add_window_view(|window, cx| SettingsPane::new(runtime, window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(1400.)));
    cx.simulate_accessibility_activation();
    let (send, replies) = async_channel::bounded(1);
    let old = Package::manual_test_fixture("v9.7.0");
    let new = Package::manual_test_fixture("v9.8.0");
    pane.update_in(cx, |p, w, cx| {
        p.open_section(Section::Storage, w, cx);
        p.manual_check_fixture = Some(replies);
        p.updates = UpdateState::Available(old.clone());
        cx.notify();
    });
    cx.run_until_parked();
    let download = cx.debug_bounds("studio-update-download").unwrap();
    cx.simulate_click(download.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(pane.read_with(cx, |p, _| matches!(p.updates, UpdateState::Choosing)));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert!(pane.read_with(
        cx,
        |p, _| matches!(&p.updates,UpdateState::Available(pkg) if pkg==&old)
    ));
    for state in [
        None,
        Some(UpdateState::RetryDownload(
            old.clone(),
            UpdateError::Verification,
        )),
        Some(UpdateState::ManualFallback(old)),
    ] {
        pane.update(cx, |p, cx| {
            if let Some(state) = state {
                p.one_click_updates = true;
                p.updates = state;
            }
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-update-download").is_some());
        let check = cx
            .debug_bounds("studio-update-check")
            .expect("a stale manual offer must be refreshable");
        send.try_send(Ok(UpdateCheck::Available(new.clone())))
            .unwrap();
        cx.simulate_click(check.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(pane.read_with(
            cx,
            |p, _| matches!(&p.updates,UpdateState::Available(pkg) if pkg==&new)
        ));
        assert!(cx.debug_bounds("studio-update-restart").is_none());
    }
}
