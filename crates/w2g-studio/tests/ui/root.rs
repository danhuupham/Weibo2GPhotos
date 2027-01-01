//! Cross-workspace GPUI UI tests for `StudioRoot`.

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, Styled as _, TestAppContext, Window, div, px, size,
};
use gpui_component::{ActiveTheme as _, Theme, WindowExt as _, input::InputState};
use w2g_core::credentials::{CredentialStore, MemoryCredentialStore};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::{
    appearance,
    assets::W2G_LOGO_PNG,
    input::secret_input,
    locale::{self, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, Notices},
    preferences,
    route::{SettingsSection as Section, StudioRoute, Workspace},
    sync_plan,
    theme::{self, paint_scope},
};

use w2g_studio::StudioRoot;
use w2g_studio::test_support::{logo_target_px, render_scaled_logo};

use super::open_other_dialog;

include!("root/navigation.inc.rs");

include!("root/launcher_and_notices.inc.rs");

include!("root/appearance_preferences.inc.rs");

include!("root/discard_dialog.inc.rs");
include!("root/dialog_motion.inc.rs");

#[cfg(all(windows, debug_assertions))]
#[gpui::test]
fn simulated_native_credential_answer_clears_only_the_chosen_service_once(cx: &mut TestAppContext) {
    use std::sync::Mutex;
    use w2g_core::{
        credentials::{CredentialError, CredentialKey},
        lock_mutex,
    };

    #[derive(Debug, PartialEq, Eq)]
    enum Mutation {
        Set(CredentialKey),
        Delete(CredentialKey),
    }

    #[derive(Debug, Default)]
    struct RecordingStore {
        entries: MemoryCredentialStore,
        mutations: Mutex<Vec<Mutation>>,
    }

    impl CredentialStore for RecordingStore {
        fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
            self.entries.get(key)
        }

        fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
            lock_mutex(&self.mutations).push(Mutation::Set(key));
            self.entries.set(key, value)
        }

        fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
            lock_mutex(&self.mutations).push(Mutation::Delete(key));
            self.entries.delete(key)
        }

        fn backend_label(&self) -> &'static str {
            self.entries.backend_label()
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(RecordingStore::default());
    store
        .entries
        .set(CredentialKey::WeiboCookie, "SUB=fixture")
        .unwrap();
    store
        .entries
        .set(CredentialKey::GpAuthData, "fixture")
        .unwrap();
    let injected_store = Arc::clone(&store);
    let runtime = fixture_with_store(temp.path(), injected_store);
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    // TestPlatform can answer the native prompt but cannot deliver its
    // keyboard events. This checks the app's answer handling, not Windows keys.
    let clear_weibo = [Mutation::Delete(CredentialKey::WeiboCookie)];
    for (answer, remaining_weibo, expected_mutations) in [
        ("Cancel", Some("SUB=fixture"), &[][..]),
        ("Clear credential", None, &clear_weibo[..]),
    ] {
        click(cx, "clear-credential-0");
        assert_eq!(
            cx.pending_prompt().unwrap().0,
            "Clear the saved Weibo credential on this computer?"
        );
        assert_eq!(lock_mutex(&store.mutations).len(), 0);
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(
            lock_mutex(&store.mutations).as_slice(),
            expected_mutations,
            "{answer}"
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            remaining_weibo
        );
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some("fixture")
        );
    }
}

#[gpui::test]
fn secret_input_blocks_copy_cut_accessibility_and_native_text_services(cx: &mut TestAppContext) {
    use gpui::{ClipboardItem, EntityInputHandler as _, Focusable as _};

    struct Harness {
        state: Entity<InputState>,
    }

    impl Render for Harness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            div().w(px(420.)).child(secret_input(
                &self.state,
                "Google Photos",
                "Paste GP_AUTH_DATA",
                false,
                window,
                cx,
            ))
        }
    }

    cx.update(StudioRoot::init_kit);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| InputState::new(window, cx).masked(true));
        Harness { state }
    });
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        app.write_to_clipboard(ClipboardItem::new_string("kept".to_owned()));
        view.read(app)
            .state
            .read(app)
            .focus_handle(app)
            .focus(window, app);
    });
    let secret = "Ả活🎞secret-token";
    let utf16_len = secret.encode_utf16().count();
    let expected_mask = "•".repeat(utf16_len);
    cx.simulate_input(secret);
    let (copy, cut, select_all) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-x", "cmd-a")
    } else {
        ("ctrl-c", "ctrl-x", "ctrl-a")
    };
    for attempt_unmask in [false, true] {
        if attempt_unmask {
            // Even if a caller accidentally unmasks the state, rendering
            // secret_input must restore masked(true) unconditionally.
            view.update_in(cx, |harness, window, cx| {
                harness
                    .state
                    .update(cx, |input, cx| input.set_masked(false, window, cx));
                cx.notify();
            });
        }
        cx.run_until_parked();
        cx.simulate_keystrokes(select_all);
        cx.simulate_keystrokes(copy);
        cx.simulate_keystrokes(cut);
        cx.update(|window, app| {
            let state = view.read(app).state.clone();
            assert!(
                state.read(app).presentation().is_masked(),
                "attempt_unmask={attempt_unmask}: underlying InputState must stay masked"
            );
            let mut adjusted = None;
            let visible = state.update(app, |input, cx| {
                input.text_for_range(0..utf16_len, &mut adjusted, window, cx)
            });
            assert_eq!(
                visible.as_deref(),
                Some(expected_mask.as_str()),
                "attempt_unmask={attempt_unmask}: native text services must always receive bullets"
            );
            assert_eq!(adjusted, Some(0..utf16_len));
            assert_eq!(
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("kept"),
                "attempt_unmask={attempt_unmask}: clipboard must not receive secret text"
            );
            assert_eq!(
                state.read(app).value(),
                secret,
                "attempt_unmask={attempt_unmask}: Cut must not remove secret text"
            );
            window.refresh();
            window.draw(app).clear(app);
            let tree = window
                .debug_a11y_tree_json()
                .expect("accessibility tree for secret input");
            assert!(
                !tree.contains("secret-token") && !tree.contains("Ả活🎞"),
                "attempt_unmask={attempt_unmask}: accessibility tree must not expose secret value"
            );
        });
    }
}

fn fixture_runtime(home: &std::path::Path) -> DesktopRuntime {
    fixture_with_store(home, Arc::new(MemoryCredentialStore::default()))
}

include!("root/shell_geometry.inc.rs");
include!("root/navigation_motion.inc.rs");
include!("root/theme_motion.inc.rs");

include!("root/modal_accessibility.inc.rs");

#[test]
fn scaled_sidebar_logo_matches_physical_pixels_with_clean_bgra_alpha() {
    assert_eq!(logo_target_px(px(14.), 1.0), 28);
    assert_eq!(logo_target_px(px(16.), 1.0), 32);
    assert_eq!(logo_target_px(px(16.), 1.25), 40);
    assert_eq!(logo_target_px(px(18.), 1.5), 54);
    assert_eq!(logo_target_px(px(16.), 2.0), 64);

    for target in [32_u32, 48] {
        let image = render_scaled_logo(target);
        let size = image.size(0);
        assert_eq!(size.width, gpui::DevicePixels(target as i32));
        assert_eq!(size.height, gpui::DevicePixels(target as i32));
        let bytes = image.as_bytes(0).expect("BGRA frame bytes");
        assert_eq!(bytes.len(), (target * target * 4) as usize);
        let mut opaque = 0usize;
        let mut antialiased = 0usize;
        for px in bytes.as_chunks::<4>().0 {
            match px[3] {
                0 => assert_eq!(*px, [0, 0, 0, 0], "transparent pixels stay zeroed"),
                255 => opaque += 1,
                _ => antialiased += 1,
            }
        }
        assert!(opaque > 0, "logo must contain opaque artwork pixels");
        assert!(
            antialiased > 0,
            "Lanczos3 logo must produce smooth anti-aliased edge pixels"
        );
    }
}

fn fixture_with_store(home: &std::path::Path, store: Arc<dyn CredentialStore>) -> DesktopRuntime {
    DesktopRuntime::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        home.join("state.sqlite3"),
        store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}

#[cfg(all(windows, test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn tray_wakes_on_an_idle_language_change_and_revert(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    use w2g_studio::test_support::{TrayLanguage, observe_tray_language};

    let wake_count = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let mut style = preferences::Style::current(cx);
        style.language = TrayLanguage::En;
        cx.set_global(style);
        let wakes = Rc::clone(&wake_count);
        observe_tray_language(cx, move || wakes.set(wakes.get() + 1))
    });
    for (language, expected) in [
        (TrayLanguage::En, 0),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::En, 2),
    ] {
        cx.update(|cx| {
            let mut style = preferences::Style::current(cx);
            style.language = language;
            cx.set_global(style);
        });
        cx.run_until_parked();
        assert_eq!(wake_count.get(), expected);
    }
}
