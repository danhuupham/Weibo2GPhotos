//! Enter Studio's agent from the real toolbar without starting a provider.
use gpui::{Modifiers, TestAppContext};
use std::sync::Arc;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio::StudioRoot;

#[gpui::test]
fn agent_sheet_is_optional_and_opens_without_opencode(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("synthetic home");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().into(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    cx.run_until_parked();
    assert!(
        !temp.path().join("agent").exists(),
        "Studio boot does not start an agent"
    );
    let trigger = cx
        .debug_bounds("open-studio-agent")
        .expect("toolbar Agent button");
    cx.simulate_click(trigger.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("studio-agent-panel").is_some(),
        "the chat panel is present"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-agent-panel").is_none());
}

#[gpui::test]
fn instruction_edits_reach_only_the_private_workspace_and_survive_reopen(cx: &mut TestAppContext) {
    use std::fs;
    let temp = tempfile::tempdir().expect("synthetic home");
    let file = temp.path().join("agent/AGENTS.md");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().into(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (_root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    let click = |cx: &mut gpui::VisualTestContext, target: &'static str| {
        cx.run_until_parked();
        cx.update(|w, app| w.draw(app).clear(app));
        let bounds = cx.debug_bounds(target).expect("mounted user control");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    };
    click(cx, "open-studio-agent");
    assert!(
        file.exists(),
        "Open should prepare the default agent workspace"
    );
    let before = fs::read_to_string(&file).unwrap();
    click(cx, "agent-edit-instructions");
    cx.simulate_input("Đặt tên album tiếng Việt.");
    // Closing immediately must flush the pending debounce, even before 400 ms.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let written = fs::read_to_string(&file).unwrap();
    assert_eq!(written.matches("Đặt tên album tiếng Việt.").count(), 1);
    assert!(
        written.starts_with(&before),
        "preserve the current executable binding"
    );
    click(cx, "open-studio-agent");
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        written,
        "opening again must not inject the header or note twice"
    );
}

// Run in a private child test process so neither host PATH nor other tests
// can resolve a real OpenCode binary. No model, credentials, or services.
#[cfg(target_os = "linux")]
#[gpui::test]
fn native_child_streams_to_the_sheet_and_honors_deny_and_stop(cx: &mut TestAppContext) {
    use gpui::VisualTestContext;
    use std::{
        fs,
        os::unix::fs::PermissionsExt as _,
        process::Command,
        time::{Duration, Instant},
    };
    const CHILD: &str = "W2G_SYNTHETIC_AGENT_SHEET";
    if std::env::var_os(CHILD).is_none() {
        let bin = tempfile::tempdir().expect("isolated PATH");
        let exe = bin.path().join("opencode");
        fs::write(
            &exe,
            format!("#!/usr/bin/python3\n{}", include_str!("agent/fake_acp.py")),
        )
        .unwrap();
        fs::set_permissions(exe, fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent::native_child_streams_to_the_sheet_and_honors_deny_and_stop",
                "--nocapture",
            ])
            .env("PATH", bin.path())
            .env(CHILD, bin.path())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "synthetic child failed: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let isolated = std::env::var_os(CHILD).unwrap();
    assert_eq!(std::env::var_os("PATH"), Some(isolated.clone()));
    assert_eq!(
        fs::read(std::path::Path::new(&isolated).join("opencode")).unwrap(),
        format!("#!/usr/bin/python3\n{}", include_str!("agent/fake_acp.py")).as_bytes()
    );
    // This is a real OS stdio child, not a future scheduled by GPUI's
    // deterministic executor. Allow external wakes only in this isolated test.
    cx.executor().allow_parking();
    let temp = tempfile::tempdir().expect("synthetic library");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().into(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (kit, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), false, window, cx));
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    cx.simulate_accessibility_activation();
    let click = |cx: &mut VisualTestContext, target: &'static str| {
        cx.run_until_parked();
        cx.update(|w, a| w.draw(a).clear(a));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.update(|w, a| w.draw(a).clear(a));
        let bounds = cx.debug_bounds(target).expect(target);
        assert!(
            cx.update(
                |w, _| gpui::Bounds::new(gpui::Point::default(), w.viewport_size())
                    .contains(&bounds.center())
            ),
            "control {target} offscreen: {bounds:?}"
        );
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    };
    let until = |cx: &mut VisualTestContext, needles: &[&str]| {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let tree = cx.update(|w, a| {
                w.draw(a).clear(a);
                w.debug_a11y_tree_json().unwrap_or_default()
            });
            if needles.iter().all(|s| tree.contains(s)) {
                break;
            }
            assert!(
                Instant::now() < end,
                "missing {needles:?} in synthetic tree: {tree}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    click(cx, "open-studio-agent");
    // Simulate preferences edited externally after the sheet opened. A fresh
    // chat reads the current private workspace, not a stale panel snapshot.
    let note = temp.path().join("agent/AGENTS.md");
    fs::write(&note, "Đặt tên album: Sen xanh.").unwrap();
    click(cx, "agent-prompt");
    cx.simulate_input("First synthetic request");
    cx.simulate_keystrokes("enter");
    until(cx, &["fixture/offline", "Send with this model"]);
    assert!(
        !temp.path().join("agent/synthetic-prompt-received").exists(),
        "No provider prompt before model consent"
    );
    click(cx, "agent-stop");
    until(cx, &["Stopped. The next message starts a new session."]);
    assert!(!temp.path().join("agent/synthetic-prompt-received").exists());
    click(cx, "agent-send"); // cancelled negotiation preserved the draft
    until(cx, &["fixture/offline", "Send with this model"]);
    click(cx, "agent-confirm-model");
    until(
        cx,
        &["Synthetic streamed response", "Synthetic request", "no-op"],
    );
    click(cx, "agent-deny");
    until(cx, &["Synthetic denial received"]);
    click(cx, "agent-prompt");
    cx.simulate_input("Second synthetic request");
    click(cx, "agent-send");
    until(cx, &["Synthetic still running"]);
    click(cx, "agent-stop");
    until(cx, &["Stopped. The next message starts a new session."]);

    // The native host drops its sheet and then drains the runtime after
    // the GPUI loop ends. Exercise that same order with an actual child.
    click(cx, "agent-prompt");
    cx.simulate_input("Do not send this final fixture request");
    click(cx, "agent-send");
    until(cx, &["fixture/offline", "Send with this model"]);
    let pid: u32 = fs::read_to_string(temp.path().join("agent/synthetic-agent-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let child = std::path::Path::new("/proc").join(pid.to_string());
    assert!(child.exists(), "the companion really started");
    let studio = kit.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    studio.update_in(cx, |studio, w, cx| {
        assert!(studio.request_window_close(w, cx));
    });
    runtime.shutdown_blocking();
    assert!(
        !child.exists(),
        "ordinary native quit waits for the owned companion"
    );
    let workspace = runtime.open_agent_workspace().unwrap();
    assert!(
        runtime.spawn_agent_session(&workspace).is_err(),
        "shutdown seals any late startup"
    );
}
