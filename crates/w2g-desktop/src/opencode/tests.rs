use super::*;
use std::time::Instant as WallClock;
use tempfile::TempDir;

fn fixture(
    case: &str,
    timeout: Duration,
) -> (TempDir, AgentSessions, AgentSession, Receiver<AgentEvent>) {
    let home = tempfile::tempdir().unwrap();
    let sessions = AgentSessions::default();
    let (app, events) = fixture_at(&sessions, case, timeout, home.path());
    (home, sessions, app, events)
}
fn fixture_at(
    sessions: &AgentSessions,
    case: &str,
    timeout: Duration,
    home: &Path,
) -> (AgentSession, Receiver<AgentEvent>) {
    try_fixture_at(sessions, case, timeout, home).unwrap()
}
fn try_fixture_at(
    sessions: &AgentSessions,
    case: &str,
    timeout: Duration,
    home: &Path,
) -> Result<(AgentSession, Receiver<AgentEvent>), AgentError> {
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
    sessions.launch(
        exe,
        vec!["-I".into(), "-S".into(), path.into_os_string(), case.into()],
        home,
        timeout,
    )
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
    let (_home, _sessions, app, events) = fixture("chat", START);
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
    let (_home, _sessions, app, events) = fixture("cancel", START);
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
        let (_home, _sessions, _app, events) = fixture(case, START);
        assert_eq!(event(&events), AgentEvent::Failed(err), "{case}");
    }
    for case in ["stall", "pin_stall"] {
        let (_home, _sessions, app, events) = fixture(case, Duration::from_millis(300));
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
    let (home, _sessions, app, events) = fixture("drop", START);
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
        let (_home, _sessions, app, events) = fixture(case, START);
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

#[cfg(target_os = "linux")]
#[test]
fn orderly_exit_does_not_orphan_worker() {
    const FIXTURE_ENV: &str = "W2G_SYNTHETIC_ACP_EXIT_DIRECTORY";
    if let Some(dir) = std::env::var_os(FIXTURE_ENV) {
        let dir = PathBuf::from(dir);
        let sessions = AgentSessions::default();
        let (app, events) = fixture_at(&sessions, "parent_exit", START, &dir);
        assert!(matches!(event(&events), AgentEvent::Ready { .. }));
        app.prompt("x".repeat(120 * 1024)).unwrap();
        let until = WallClock::now() + Duration::from_secs(5);
        while !dir.join("blocked").exists() {
            assert!(WallClock::now() < until, "fixture never received prompt");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(app);
        sessions.shutdown_blocking();
        std::process::exit(0);
    }
    let home = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "opencode::tests::orderly_exit_does_not_orphan_worker",
        ])
        .env(FIXTURE_ENV, home.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(home.path().join("blocked").exists());
    std::thread::sleep(Duration::from_millis(2200));
    assert!(
        !home.path().join("escaped").exists(),
        "OpenCode grandchild survived orderly app exit"
    );
}

#[test]
fn shutdown_drains_pending_starts_and_refuses_future_admission() {
    let home = tempfile::tempdir().unwrap();
    let sessions = AgentSessions::default();
    let peers: Vec<_> = (0..MAX_WORKERS)
        .map(|_| fixture_at(&sessions, "stall", START, home.path()))
        .collect();
    assert!(matches!(
        try_fixture_at(&sessions, "stall", START, home.path()),
        Err(AgentError::Busy)
    ));
    sessions.shutdown_blocking();
    for (app, events) in peers {
        assert!(events.is_closed());
        assert_eq!(app.cancel(), Err(AgentError::Unavailable));
    }
    assert!(matches!(
        try_fixture_at(&sessions, "stall", START, home.path()),
        Err(AgentError::Unavailable)
    ));
    sessions.shutdown_blocking();
}

#[test]
fn opaque_nested_code_mode_permission_is_not_displayed_or_authorized() {
    let (_home, _sessions, app, events) = fixture("nested_permission", START);
    assert!(matches!(event(&events), AgentEvent::Ready { .. }));
    app.prompt("synthetic".into()).unwrap();
    assert_eq!(event(&events), AgentEvent::Text("nested refused".into()));
    assert_eq!(event(&events), AgentEvent::TurnComplete);
}

#[test]
fn javascript_whitespace_cannot_route_followup_text_to_slash_command() {
    let (_home, _sessions, app, events) = fixture("slash", START);
    assert!(matches!(event(&events), AgentEvent::Ready { .. }));
    assert_eq!(app.prompt("\u{feff} \t".into()), Err(AgentError::Limit));
    for input in ["first", "\u{feff} /review", "\t\u{feff}\u{00a0}/compact"] {
        app.prompt(input.into()).unwrap();
        assert_eq!(event(&events), AgentEvent::TurnComplete);
    }
}
