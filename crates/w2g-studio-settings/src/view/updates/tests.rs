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
fn one_click_from_idle_checks_verifies_and_hands_off_once(cx: &mut gpui::TestAppContext) {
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
    pane.update_in(cx, |p, window, cx| {
        p.open_section(Section::Storage, window, cx);
        // Only the release check/preparation and native process handoff are stubbed.
        p.one_click_updates = true;
        p.update_fixture = Some(gate);
        p.schedule_dirty = true;
        cx.notify();
    });
    let handoffs = Arc::new(AtomicUsize::new(0));
    let verified = |result: Result<(), UpdateError>| {
        let count = handoffs.clone();
        Ok(Outcome::Verified(
            Package::manual_test_fixture("v9.7.0"),
            VerifiedUpdate::Fixture(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                result
            })),
        ))
    };
    for lang in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = lang;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(app, style, window.appearance());
        });
        let tree = draw(cx);
        assert!(tree.contains(lang.translate("Update & restart")));
        assert!(!tree.contains(lang.translate("Check for updates")));
        assert!(!tree.contains(lang.translate("Download update")));
        assert!(tree.contains(
            lang.translate("Save or discard your unsaved changes before restarting Studio.")
        ));
        click("studio-update-restart", cx);
        assert!(pane.read_with(cx, |p, _| p.is_dirty()
            && matches!(p.updates, UpdateState::Idle)));
    }
    pane.update(cx, |p, cx| {
        p.schedule_dirty = false;
        cx.notify();
    });
    let _ = draw(cx);
    deliver.try_send(Ok(Outcome::Current)).unwrap();
    let _ = draw(cx);
    assert_eq!(
        deliver.len(),
        1,
        "viewing Settings is not consent to check or install"
    );
    click("studio-update-restart", cx);
    assert!(pane.read_with(cx, |p, _| matches!(p.updates, UpdateState::Current)));
    for result in [
        Ok(Outcome::NoRelease),
        Err(UpdateError::Verification),
        Err(UpdateError::ReleaseChanged),
    ] {
        deliver.try_send(result).unwrap();
        click("studio-update-restart", cx);
        assert!(pane.read_with(cx, |p, _| matches!(
            p.updates,
            UpdateState::NoRelease
                | UpdateState::Failed(UpdateError::Verification | UpdateError::ReleaseChanged)
        )));
    }
    for condition in ["cancel", "navigate", "draft", "busy"] {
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
    deliver.try_send(verified(Ok(()))).unwrap();
    click("studio-update-restart", cx);
    assert_eq!(handoffs.load(Ordering::SeqCst), 2);
    assert!(pane.read_with(cx, |p, _| p.update_handoff_pending()));
    let dialog = cx.update(|w, app| w.active_dialog(app)).unwrap();
    cx.simulate_keystrokes("escape");
    cx.simulate_click(
        gpui::point(gpui::px(8.), gpui::px(1360.)),
        Modifiers::none(),
    );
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
    let old = Package::manual_test_fixture("v9.7.0");
    let new = Package::manual_test_fixture("v9.8.0");
    pane.update_in(cx, |p, window, cx| {
        p.open_section(Section::Storage, window, cx);
        p.one_click_updates = true;
        p.update_fixture = Some(gate);
        p.manual_check_fixture = Some(replies);
        cx.notify();
    });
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
        pane.read_with(cx, |p, _| p.updates.description(false)),
        error_label(UpdateError::Handoff)
    );

    // Rechecking the same or a newer offer never retries the failed native handoff.
    deliver.try_send(Ok(Outcome::Current)).unwrap();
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
