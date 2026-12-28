//! Keyboard-only first sync through the actual scoped job runner and SQLite.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use serde_json::Value;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument, MetadataMode, ScreeningMode};
use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};
use w2g_core::models::RunStatus;
use w2g_db::records::{AccountSummary, UserState};
use w2g_db::{SyncDatabase, db_version_token};

use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::{AlbumsPane, test_support::*};
use w2g_studio_core::{
    locale,
    preferences::{Language, Style},
    theme,
};

use super::first_profile_fixture::{
    DESTINATION, FIRST, FirstProfileFixture, PEER, PEER_DESTINATION, PEER_SOURCE, SOURCE,
    SYNC_MEDIA, SYNC_PHOTO,
};
use super::{require, require_equal};
use w2g_desktop::jobs::sync::FixtureSyncPorts;
use w2g_desktop::types::{JobKind, JobOutcomeKind};
use w2g_platform::lock::ProcessLock;
use w2g_studio::StudioRoot;

mod native;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct WorkerGuard {
    runtime: DesktopRuntime,
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        // Publish stop, disconnect the held fixture, then drain while the
        // disposable database is still alive, even on assertion failure.
        let release = self.release.take();
        self.runtime.drain_fixture_workers(move || drop(release));
    }
}

fn tree(cx: &mut VisualTestContext) -> TestResult<Value> {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let rendered = window
            .debug_a11y_tree_json()
            .ok_or("missing rendered tree")?;
        Ok(serde_json::from_str(&rendered)?)
    })
}

fn has_label(tree: &Value, role: &str, label: &str) -> bool {
    tree["nodes"].as_object().is_some_and(|nodes| {
        nodes
            .values()
            .any(|node| node["aria"]["role"] == role && node["aria"]["label"] == label)
    })
}

fn tab_to(cx: &mut VisualTestContext, role: &str, label: &str) -> TestResult {
    let mut visited = Vec::new();
    for _ in 0..96 {
        cx.run_until_parked();
        let tree = tree(cx)?;
        if let Some(id) = tree["gpui_focus"].as_str() {
            let node = &tree["nodes"][id]["aria"];
            if node["role"] == role && node["label"] == label {
                return Ok(());
            }
            visited.push((node["role"].clone(), node["label"].clone()));
        }
        cx.simulate_keystrokes("tab");
    }
    Err(format!("Keyboard focus did not reach {role} {label:?}; visited {visited:?}").into())
}

fn has_text(tree: &Value, text: &str) -> bool {
    tree["nodes"].as_object().is_some_and(|nodes| {
        nodes
            .values()
            .any(|node| node["aria"]["role"] == "Label" && node["aria"]["value"] == text)
    })
}

fn shortcut_that_must_not_write(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
) -> TestResult {
    cx.update(|window, app| -> TestResult {
        let focus = window.focused(app).ok_or("form field is not focused")?;
        require(
            window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-s")?, app),
            "Ctrl+S was not dispatched",
        )?;
        require(
            !pane.read(app).writing,
            "Rejected or unchanged profile started a write",
        )?;
        window.refresh();
        window.draw(app).clear(app);
        require(
            focus.is_focused(window) && focus.is_rendered(window),
            "Rejected or unchanged profile lost its focused field",
        )?;
        Ok(())
    })?;
    cx.run_until_parked();
    Ok(())
}

fn press_activation_key(cx: &mut VisualTestContext, key: &'static str) -> TestResult {
    let keystroke = gpui::Keystroke::parse(key)?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

fn activate(cx: &mut VisualTestContext, label: &str) -> TestResult {
    tab_to(cx, "Button", label)?;
    press_activation_key(cx, "enter")
}

fn pending_action_focus(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    key: &'static str,
    pending: fn(&AlbumsPane) -> bool,
    keep_original: bool,
) -> TestResult<gpui::FocusHandle> {
    cx.update(|window, app| {
        let prior = window
            .focused(app)
            .ok_or("Initiating control not focused")?;
        let keystroke = gpui::Keystroke::parse(key)?;
        if key == "enter" {
            let down = window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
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
            require(
                !down.propagate || !up.propagate || pending(pane.read(app)),
                "The actual keyboard action was not dispatched",
            )?;
        } else {
            require(
                window.dispatch_keystroke(keystroke, app),
                "The actual keyboard action was not dispatched",
            )?;
        }
        require(
            pending(pane.read(app)),
            "The request must actually be pending",
        )?;
        window.refresh();
        window.draw(app).clear(app);
        require(
            pending(pane.read(app)),
            "The first rendered frame must still be pending",
        )?;
        let current = window
            .focused(app)
            .ok_or("Pending action has no focused handle")?;
        require(
            current.is_rendered(window),
            "Pending action lost mounted focus",
        )?;
        if keep_original {
            require(
                prior.is_rendered(window),
                "The stable control must remain mounted",
            )?;
            require(
                prior.is_focused(window),
                "Save shortcut stole focus from a still-rendered control",
            )?;
        } else {
            require(
                !prior.is_focused(window),
                "Disabled initiating control must lose focus",
            )?;
            require(
                pane.read(app).pane_focus.is_focused(window),
                "Disabled control must transfer focus to the mounted pane",
            )?;
        }
        Ok(current)
    })
}

fn activate_pending(
    cx: &mut VisualTestContext,
    pane: &Entity<AlbumsPane>,
    label: &str,
    pending: fn(&AlbumsPane) -> bool,
) -> TestResult {
    tab_to(cx, "Button", label)?;
    pending_action_focus(cx, pane, "enter", pending, false)?;
    cx.run_until_parked();
    Ok(())
}

fn wait_until(
    cx: &mut VisualTestContext,
    description: &str,
    mut ready: impl FnMut(&mut VisualTestContext) -> TestResult<bool>,
) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if ready(cx)? {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            &format!("Timed out waiting for {description}"),
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
}

include!("keyboard_sync/save_shortcut.inc.rs");

include!("keyboard_sync/worker_fixture.inc.rs");

include!("keyboard_sync/first_sync_journey.inc.rs");
