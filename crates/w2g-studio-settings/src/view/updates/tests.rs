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
