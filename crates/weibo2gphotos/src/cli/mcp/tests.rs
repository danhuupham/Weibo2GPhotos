use super::*;

pub(super) fn test_server(home: &Path) -> Server {
    Server::new(
        &McpArgs {
            allow_network: true,
            allow_album_writes: false,
            personal_workflow: None,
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
        assert!(session_instructions(Some(path)).is_err());
    }
    #[cfg(unix)]
    {
        let link = work.path().join("link.md");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(session_instructions(Some(&link)).is_err());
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
