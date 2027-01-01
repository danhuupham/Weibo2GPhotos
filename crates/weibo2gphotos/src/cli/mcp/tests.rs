use super::*;

pub(super) fn test_server(home: &Path) -> Server {
    Server::new(
        &McpArgs {
            allow_network: true,
            allow_album_writes: false,
            personal_workflow: None,
            share_workflow: false,
        },
        home,
        &home.join("config.toml"),
        &home.join("state.sqlite3"),
    )
    .unwrap()
}

#[test]
fn workflow_requires_an_explicit_regular_markdown_file() {
    let work = tempfile::tempdir().unwrap();
    let other = work.path().join("not-markdown.txt");
    std::fs::write(&other, "synthetic").unwrap();
    let directory = work.path().join("directory.md");
    std::fs::create_dir(&directory).unwrap();
    for path in [Path::new("relative.md"), &other, &directory] {
        assert!(session_instructions(Some(("--personal-workflow", path))).is_err());
    }
    #[cfg(unix)]
    {
        let link = work.path().join("link.md");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(session_instructions(Some(("--personal-workflow", &link))).is_err());
    }
}

#[test]
fn concurrent_call_is_retryable_only_when_rejected_before_execution() {
    let home = tempfile::tempdir().unwrap();
    let state = Arc::new(test_server(home.path()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (server_io, client_io) = tokio::io::duplex(16 * 1024);
    let (server, client) = runtime.block_on(async {
        let started = tokio::spawn(Handler(state.clone()).serve(server_io));
        let client = ().serve(client_io).await.unwrap();
        (started.await.unwrap().unwrap(), client)
    });

    // Hold the preview lock so that two real MCP calls overlap without timing assumptions.
    let guard = state.pending.lock().unwrap();
    let peer = client.peer().clone();
    let preview = runtime.spawn(async move {
        let args = json!({"change":{"operation":"create","name":"Fixture","uids":["1001"]}});
        peer.call_tool(
            CallToolRequestParams::new("preview_album_change")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap()
    });
    let status = || CallToolRequestParams::new("library_status");
    let busy = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while state.slot.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
            client.call_tool(status()).await.unwrap()
        })
        .await
        .expect("overlapping call must not queue")
    });
    drop(guard);
    assert_eq!(busy.is_error, Some(true));
    let error = busy.structured_content.unwrap();
    assert_eq!(error["code"], "busy");
    assert_eq!(error["retryable"], true);
    assert!(error["hint"].as_str().unwrap().contains("retry"));
    runtime.block_on(async {
        assert!(
            preview
                .await
                .unwrap()
                .structured_content
                .unwrap()
                .get("preview")
                .is_some()
        );
        assert_eq!(
            client
                .call_tool(status())
                .await
                .unwrap()
                .structured_content
                .unwrap()["initialized"],
            false
        );
        client.cancel().await.unwrap();
        server.cancel().await.unwrap();
    });
    assert!(!state.db.exists());
}

// Accepted streams can inherit nonblocking mode. All request/response I/O
// below uses synchronous buffered reads and writes with bounded timeouts.
fn configure_mock_stream(stream: &std::net::TcpStream) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();
}

#[test]
fn mock_connection_waits_for_http_bytes_even_when_accept_inherits_nonblocking() {
    use std::{
        io::{ErrorKind, Read, Write},
        net::{TcpListener, TcpStream},
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    // Simulate Winsock inheritance even on platforms where accept() yields
    // a blocking socket. No bytes are sent until after the idle read.
    stream.set_nonblocking(true).unwrap();
    let mut byte = [0; 1];
    assert_eq!(
        stream.read(&mut byte).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );

    configure_mock_stream(&stream);
    let started = Instant::now();
    let error = stream.read(&mut byte).unwrap_err();
    // Linux may also report WouldBlock for a *blocking* socket's elapsed
    // read timeout; the existing one-second timeout must actually be honored.
    assert!(matches!(
        error.kind(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock
    ));
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "idle read returned immediately: {error}"
    );

    client
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    client.write_all(b"G").unwrap();
    stream.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"G");
}

#[test]
fn anonymous_lookup_preserves_backoff_without_cli_retry_handoff() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::atomic::{AtomicBool, Ordering},
        thread,
    };

    // Test the actual MCP tool over a duplex transport using only loopback HTTP.
    // Mock extra requests with the same response so any replay is observable.
    let empty = r#"{"ok":1,"data":{"users":[]}}"#;
    let found = r#"{"ok":1,"data":{"users":[{"idstr":"101","screen_name":"Fixture"}]}}"#;
    for (query, side_body, status, delay, paths, partial) in [
        (
            json!({"query":"Fixture"}),
            None,
            429,
            None,
            vec!["/ajax/side/search"],
            false,
        ),
        (
            json!({"query":"Fixture"}),
            None,
            503,
            Some(30),
            vec!["/ajax/side/search"],
            false,
        ),
        (
            json!({"query":"Fixture"}),
            Some(empty),
            503,
            Some(45),
            vec!["/ajax/side/search", "/user"],
            false,
        ),
        (
            json!({"target":{"kind":"uid","uid":"101"}}),
            None,
            429,
            Some(20),
            vec!["/ajax/profile/info"],
            false,
        ),
        (
            json!({"query":"Fixture"}),
            None,
            403,
            None,
            vec!["/ajax/side/search"],
            false,
        ),
        (
            json!({"query":"Fixture"}),
            Some(found),
            429,
            Some(30),
            vec!["/ajax/side/search", "/user"],
            true,
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut server = test_server(home.path());
        server.weibo_test_base_url = Some(format!("http://{}", listener.local_addr().unwrap()));
        let done = AtomicBool::new(false);
        let requests = Mutex::new(Vec::new());
        let outcome = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                // Own the listener so a worker failure closes the socket
                // rather than leaving the MCP client waiting on a dead server.
                let listener = listener;
                let deadline = Instant::now() + Duration::from_secs(15);
                while !done.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(err) => panic!("accept: {err}"),
                    };
                    configure_mock_stream(&stream);
                    let mut request = BufReader::new(&stream);
                    let mut line = String::new();
                    request.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap().split('?').next().unwrap().to_owned();
                    requests.lock().unwrap().push(path.clone());
                    loop {
                        line.clear();
                        request.read_line(&mut line).unwrap();
                        if matches!(line.as_str(), "\r\n" | "") {
                            break;
                        }
                        assert!(!line.to_ascii_lowercase().starts_with("cookie:"));
                    }
                    let (status, delay, body) = match side_body {
                        Some(body) if path == "/ajax/side/search" => (200, None, body),
                        _ => (status, delay, "Untrusted provider response"),
                    };
                    let retry = delay.map_or_else(String::new, |s| format!("Retry-After: {s}\r\n"));
                    write!(stream, "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            });
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let response = runtime.block_on(async {
                let (server_io, client_io) = tokio::io::duplex(16 * 1024);
                let started = tokio::spawn(Handler(Arc::new(server)).serve(server_io));
                let client = ().serve(client_io).await.unwrap();
                let server = started.await.unwrap().unwrap();
                let result = tokio::time::timeout(
                    Duration::from_secs(10),
                    client.call_tool(
                        CallToolRequestParams::new("find_uid")
                            .with_arguments(query.as_object().unwrap().clone()),
                    ),
                )
                .await;
                client.cancel().await.unwrap();
                server.cancel().await.unwrap();
                result
            });
            done.store(true, Ordering::Relaxed);
            worker.join().unwrap();
            response.unwrap().unwrap()
        });
        assert_eq!(*requests.lock().unwrap(), paths);
        let report = outcome.structured_content.unwrap();
        if partial {
            assert_ne!(outcome.is_error, Some(true));
            assert_eq!(report["searches"][0]["users"][0]["uid"], "101");
        } else {
            assert_eq!(outcome.is_error, Some(true));
            assert_eq!(report["provider"], "weibo");
            if status == 403 {
                assert_eq!(report["code"], "provider_unavailable");
                assert!(report["hint"].as_str().unwrap().contains("find-uid"));
            } else {
                assert_eq!(report["code"], "provider_backoff");
                assert_eq!(report["http_status"], status);
                assert!(report.get("hint").is_none());
                if let Some(delay) = delay {
                    assert_eq!(
                        report["retry_after_seconds"].as_f64(),
                        Some(f64::from(delay))
                    );
                } else {
                    assert!(report.get("retry_after_seconds").is_none());
                }
            }
            assert!(!report.to_string().contains("Untrusted provider response"));
            assert!(!report.to_string().contains("127.0.0.1"));
        }
        assert!(!home.path().join("state.sqlite3").exists());
    }
}
