use super::*;
use std::time::Instant as WallClock;
use tempfile::TempDir;

fn fixture(case: &str, timeout: Duration) -> (TempDir, AgentSession, Receiver<AgentEvent>) {
    let home = tempfile::tempdir().unwrap();
    let python = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let exe = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(python))
        .find(|p| p.is_file())
        .expect("Python 3 (repository test tool)");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode_acp.py");
    let (app, events) = AgentSession::launch(
        exe,
        vec!["-I".into(), "-S".into(), path.into_os_string(), case.into()],
        home.path(),
        timeout,
    )
    .unwrap();
    (home, app, events)
}
fn event(rx: &Receiver<AgentEvent>) -> AgentEvent {
    let until = WallClock::now() + Duration::from_secs(10);
    loop {
        match rx.try_recv() {
            Ok(e) => return e,
            Err(async_channel::TryRecvError::Empty) if WallClock::now() < until => {
                std::thread::sleep(Duration::from_millis(5))
            }
            e => panic!("missing event: {e:?}"),
        }
    }
}
#[test]
fn split_frames_permissions_correlation_two_turns_and_no_host_tools() {
    let (_home, app, events) = fixture("chat", START);
    assert_eq!(
        event(&events),
        AgentEvent::Ready {
            model: "mock/synthetic".into()
        }
    );
    for approved in [false, true] {
        app.prompt(if approved { "yes" } else { "no" }.into())
            .unwrap();
        assert_eq!(app.prompt("overlap".into()), Err(AgentError::Busy));
        let AgentEvent::Permission { id, description } = event(&events) else {
            panic!("permission event")
        };
        assert!(description.contains("inspect synthetic"));
        app.permission(id + 1, true).unwrap();
        app.permission(id, approved).unwrap();
        assert_eq!(
            event(&events),
            AgentEvent::Text(if approved { "once" } else { "denied" }.to_string())
        );
        assert_eq!(event(&events), AgentEvent::TurnComplete);
    }
}
#[test]
fn cancel_rejects_pending_permission_and_reuses_only_settled_session() {
    let (_home, app, events) = fixture("cancel", START);
    assert_eq!(
        event(&events),
        AgentEvent::Ready {
            model: "mock/synthetic".into()
        }
    );
    app.prompt("synthetic".into()).unwrap();
    let AgentEvent::Permission { id, .. } = event(&events) else {
        panic!("permission")
    };
    app.cancel().unwrap();
    assert_eq!(event(&events), AgentEvent::Cancelled);
    app.permission(id, true).unwrap(); // stale grant
    app.prompt("next".into()).unwrap();
    assert_eq!(event(&events), AgentEvent::TurnComplete);
}
#[test]
fn handshake_and_faults_fail_closed_without_forwarding_diagnostics() {
    for (case, err) in [
        ("bad_mode", AgentError::Protocol),
        ("no_model", AgentError::Unavailable),
        ("auto_model", AgentError::Unavailable),
        ("pin_other_model", AgentError::Protocol),
        ("pin_other_mode", AgentError::Protocol),
        ("pin_missing", AgentError::Protocol),
        ("old", AgentError::Protocol),
        ("auth", AgentError::Auth),
        ("crash", AgentError::Unavailable),
        ("malformed", AgentError::Protocol),
        ("oversize", AgentError::Limit),
    ] {
        let (_home, _app, events) = fixture(case, START);
        assert_eq!(event(&events), AgentEvent::Failed(err), "{case}");
    }
    for case in ["stall", "pin_stall"] {
        let (_home, app, events) = fixture(case, Duration::from_millis(300));
        assert_eq!(
            app.prompt("must not send before pin acknowledgement".into()),
            Err(AgentError::Busy)
        );
        assert_eq!(
            event(&events),
            AgentEvent::Failed(AgentError::Timeout),
            "{case}"
        );
    }
}
#[test]
fn closing_panel_stops_owned_child_and_its_worker() {
    let (home, app, events) = fixture("drop", START);
    assert_eq!(
        event(&events),
        AgentEvent::Ready {
            model: "mock/synthetic".into()
        }
    );
    drop(app);
    let until = WallClock::now() + Duration::from_secs(5);
    while !events.is_closed() && WallClock::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(events.is_closed());
    std::thread::sleep(Duration::from_millis(650));
    assert!(!home.path().join("escaped").exists());
}
#[test]
fn incompatible_session_or_resource_exhaustion_is_never_a_successful_turn() {
    for (case, err) in [
        ("modeswitch", AgentError::Protocol),
        ("modelswitch", AgentError::Protocol),
        ("turnlimit", AgentError::Limit),
        ("foreignreply", AgentError::Protocol),
    ] {
        let (_home, app, events) = fixture(case, START);
        assert_eq!(
            event(&events),
            AgentEvent::Ready {
                model: "mock/synthetic".into()
            }
        );
        app.prompt("synthetic".into()).unwrap();
        assert_eq!(event(&events), AgentEvent::Failed(err));
    }
}

#[test]
fn relative_workspace_and_aliased_search_dirs_never_become_install_paths() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("agent");
    let external = temp.path().join("bin");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&external).unwrap();
    let paths = vec![
        PathBuf::from("."),
        workspace.clone(),
        workspace.join("..").join("agent"),
        external.clone(),
    ];
    let paths = std::env::join_paths(paths).unwrap();
    assert_eq!(
        installed_paths(&paths, &workspace).unwrap(),
        [external.canonicalize().unwrap()]
    );
}
