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
fn verified_download_requires_explicit_restart_and_preserves_unsaved_settings(
    cx: &mut gpui::TestAppContext,
) {
    use super::restart::{RestartState, VerifiedUpdate};
    use gpui::{Modifiers, VisualTestContext};
    use gpui_component::{Root, WindowExt as _};
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    let attempts = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&attempts);
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Storage, window, cx);
        // In-process handoff stub. No official release, executable, real
        // process, system restart, or provider is involved in this test.
        pane.updates = UpdateState::Restart(RestartState::Ready(
            "v9.8.7".into(),
            VerifiedUpdate::Fixture(Box::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Err(UpdateError::Busy)
            })),
        ));
        pane.schedule_dirty = true;
        cx.notify();
    });
    for lang in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = lang;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(app, style, window.appearance());
        });
        let tree = draw(cx);
        assert!(tree.contains(lang.translate("Update & restart")));
        assert!(tree.contains(
            lang.translate("Save or discard your unsaved changes before restarting Studio.")
        ));
        let button = cx.debug_bounds("studio-update-restart").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        let _ = draw(cx);
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert!(pane.read_with(cx, |pane, _| pane.is_dirty()));
    }
    pane.update(cx, |pane, cx| {
        pane.schedule_dirty = false;
        cx.notify();
    });
    let tree = draw(cx);
    assert!(tree.contains("v9.8.7"));
    assert!(tree.contains("update-result.txt"));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        0,
        "a prepared update must not restart on its own"
    );
    pane.update_in(cx, |pane, window, cx| {
        // A queued activation from a page the user has since left cannot quit
        // from a new workspace (which could now contain unsaved album edits).
        pane.leave_workspace();
        pane.restart_studio("v9.8.7", window, cx);
        assert!(!pane.update_handoff_pending());
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        cx.notify();
    });
    let _ = draw(cx);
    let button = cx.debug_bounds("studio-update-restart").unwrap();
    cx.simulate_click(button.center(), Modifiers::none());
    let tree = draw(cx);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(
        tree.contains(
            Language::Vi
                .translate("Studio or a CLI job is busy. Wait for it to finish, then try again.")
        )
    );
    assert!(cx.debug_bounds("studio-update-restart").is_none());
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));

    // An accepted test handoff doesn't quit the test process. Until the real
    // helper commits (or returns an error), keyboard/backdrop cannot dismiss
    // the modal to edit the workspace or submit the command again.
    pane.update(cx, |pane, cx| {
        pane.updates = UpdateState::Restart(RestartState::Ready(
            "v9.8.7".into(),
            VerifiedUpdate::Fixture(Box::new(|| Ok(()))),
        ));
        cx.notify();
    });
    let _ = draw(cx);
    let button = cx.debug_bounds("studio-update-restart").unwrap();
    cx.simulate_click(button.center(), Modifiers::none());
    let _ = draw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.update_handoff_pending()));
    let dialog = cx.update(|window, app| window.active_dialog(app)).unwrap();
    cx.simulate_keystrokes("escape");
    cx.simulate_click(
        gpui::point(gpui::px(8.), gpui::px(1360.)),
        Modifiers::none(),
    );
    let _ = draw(cx);
    assert_eq!(
        cx.update(|window, app| window.active_dialog(app)),
        Some(dialog)
    );
}
