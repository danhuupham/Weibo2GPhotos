use super::*;
use gpui::TestAppContext;
use std::{fs, sync::Arc};
use w2g_core::credentials::MemoryCredentialStore;

fn fixture(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    DesktopRuntime,
    Entity<StudioRoot>,
    &mut gpui::VisualTestContext,
) {
    let home = tempfile::tempdir().expect("synthetic home");
    let runtime = DesktopRuntime::with_credential_store(
        home.path().into(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), false, window, cx));
    let root = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    root.update_in(cx, StudioRoot::open_agent);
    cx.run_until_parked();
    (home, runtime, root, cx)
}

#[gpui::test]
fn close_waits_for_an_inflight_instruction_save_even_after_undo(cx: &mut TestAppContext) {
    let (home, runtime, root, cx) = fixture(cx);
    let file = home.path().join("agent/AGENTS.md");
    let previous = fs::read_to_string(&file).unwrap();
    let panel = root.read_with(cx, |root, _| root.agent.clone().unwrap());
    panel.update_in(cx, |p, w, cx| {
        let original = p.notes.read(cx).value().to_string();
        p.notes
            .update(cx, |i, cx| i.set_value("A new synthetic note", w, cx));
        p.flush_notes(w, cx);
        assert!(p.saving, "a real filesystem write is pending");
        p.notes.update(cx, |i, cx| i.set_value(original, w, cx));
        assert!(!p.dirty(cx), "undo matches the older persisted snapshot");
        assert!(p.saving, "the in-flight write must still settle");
    });
    assert!(runtime.agent_notes_pending());
    assert!(
        runtime.reserve_update_restart().is_err(),
        "an update cannot reserve while a write is pending"
    );
    root.update_in(cx, |root, w, cx| {
        assert!(
            !root.request_window_close(w, cx),
            "quit must wait for the undo to be saved"
        );
    });
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(&file).unwrap(), previous);
    assert!(panel.read_with(cx, |p, cx| !p.saving && !p.dirty(cx)));
    assert!(!runtime.agent_notes_pending());
    assert!(
        runtime.reserve_update_restart().is_ok(),
        "settled draft does not block updates"
    );
    root.update_in(cx, |root, w, cx| {
        assert!(
            root.request_window_close(w, cx),
            "settled undo permits quit"
        );
    });
}

#[gpui::test]
fn tray_and_ipc_quit_wait_for_the_actual_save_and_stop_on_conflict(cx: &mut TestAppContext) {
    use w2g_desktop::ipc_server::AppBackend;
    for conflict in [false, true] {
        let (home, runtime, root, cx) = fixture(cx);
        let file = home.path().join("agent/AGENTS.md");
        let panel = root.read_with(cx, |root, _| root.agent.clone().unwrap());
        if conflict {
            fs::write(&file, "External synthetic edit").unwrap();
        }
        panel.update_in(cx, |p, w, cx| {
            p.notes.update(cx, |i, cx| {
                i.set_value("Latest synthetic instructions", w, cx)
            });
            assert!(p.dirty(cx));
            assert!(!p.saving, "the debounce must not yet have launched a write");
        });
        let mut waiting = false;
        root.update_in(cx, |root, w, cx| {
            assert_eq!(root.poll_agent_quit(&mut waiting, w, cx), None);
        });
        // Tray uses request_quit directly; the desktop quit IPC delegates to
        // the same consumed flag. Neither path may bypass the shared guard.
        if conflict {
            runtime.request_quit();
        } else {
            assert!(AppBackend::quit(&runtime).unwrap().ok);
        }
        root.update_in(cx, |root, w, cx| {
            assert_eq!(
                root.poll_agent_quit(&mut waiting, w, cx),
                Some(AgentClose::Saving)
            );
            assert!(waiting);
        });
        cx.run_until_parked();
        root.update_in(cx, |root, w, cx| {
            assert_eq!(
                root.poll_agent_quit(&mut waiting, w, cx),
                Some(if conflict {
                    AgentClose::NeedsEditing
                } else {
                    AgentClose::Ready
                }),
            );
            assert!(!waiting);
            assert_eq!(
                root.poll_agent_quit(&mut waiting, w, cx),
                None,
                "no implicit retry"
            );
        });
        let written = fs::read_to_string(&file).unwrap();
        if conflict {
            assert_eq!(written, "External synthetic edit");
            assert!(runtime.agent_notes_pending());
            assert!(runtime.reserve_update_restart().is_err());
            assert!(
                panel.read_with(cx, |p, app| p.note_error == Some(WorkflowError::Conflict)
                    && p.notes.read(app).value().as_ref() == "Latest synthetic instructions")
            );
            // User reloads/discards explicitly and can request quit again.
            panel.update_in(cx, AgentPanel::load_workspace);
            cx.run_until_parked();
            assert!(!runtime.agent_notes_pending());
            runtime.request_quit();
            root.update_in(cx, |root, w, cx| {
                assert_eq!(
                    root.poll_agent_quit(&mut waiting, w, cx),
                    Some(AgentClose::Ready)
                );
            });
        } else {
            assert!(
                written.ends_with("Latest synthetic instructions\n")
                    || written.ends_with("Latest synthetic instructions")
            );
            assert!(!runtime.agent_notes_pending());
        }
    }
}
