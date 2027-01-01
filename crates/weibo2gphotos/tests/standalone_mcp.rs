//! The official MCP client connects to the real executable outside a source checkout.
//! No test uses a live provider, personal state or external MCP host installation.
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, ReadResourceRequestParams},
    service::{RunningService, ServiceError},
};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const TIMEOUT: Duration = Duration::from_secs(30);

struct TestClient {
    service: RunningService<RoleClient, ()>,
    child: Child,
}

fn command(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"));
    cmd.arg("--home")
        .arg(home)
        .current_dir(home.parent().unwrap())
        .env("W2G_CREDENTIALS_DIR", home.join("missing-credentials"))
        .env_remove("CREDENTIALS_DIRECTORY")
        .env_remove("WEIBO_COOKIE")
        .env_remove("GP_AUTH_DATA");
    cmd
}

impl TestClient {
    async fn connect(home: &Path, flags: &[&str]) -> Self {
        Self::start(command(home).arg("mcp").args(flags)).await
    }
    async fn start(cmd: &mut Command) -> Self {
        let mut child = cmd
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pipes = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let service = ().serve(pipes).await.expect("stdio handshake");
        Self { service, child }
    }
    fn instructions(&self) -> String {
        self.service
            .peer_info()
            .unwrap()
            .instructions
            .clone()
            .unwrap()
    }
    async fn call(&self, name: &str, args: Value) -> Result<Value, ServiceError> {
        self.service
            .call_tool(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .map(|v| v.structured_content.expect("structured MCP result"))
    }
    async fn stop(mut self) {
        self.service.close().await.unwrap();
        drop(self.service);
        let res = timeout(TIMEOUT, self.child.wait_with_output())
            .await
            .expect("exit on pipe closure")
            .unwrap();
        assert!(res.status.success(), "{:?}", res.stderr);
        assert!(
            res.stderr.is_empty(),
            "no unsolicited diagnostic/payload: {:?}",
            res.stderr
        );
    }
}

#[test]
fn official_client_reads_same_cli_plan_without_side_effects() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                let c = TestClient::connect(&home, &[]).await;
                let peer = c.service.peer_info().unwrap();
                let info = peer.server_info.as_ref().expect("server identity");
                assert_eq!(info.name, "weibo2gphotos");
                assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
                let tools = c.service.list_all_tools().await.unwrap();
                let names: Vec<_> = tools.iter().map(|t| t.name.as_ref()).collect();
                assert!(names.contains(&"sync_plan") && names.contains(&"list_albums"));
                assert!(!names.contains(&"apply_album_change") && !names.contains(&"find_uid"));
                let schema = &tools
                    .iter()
                    .find(|t| t.name == "sync_plan")
                    .unwrap()
                    .input_schema;
                assert_eq!(schema["additionalProperties"], false);
                for (name, args) in [
                    ("sync_plan", json!({})),
                    (
                        "sync_plan",
                        json!({"scope":{"kind":"all_configured","uid":"100","album":"Solo"}}),
                    ),
                    ("sync_plan", json!({"scope":{"kind":"uid","uid":""}})),
                    ("sync_plan", json!({"scope":{"kind":"album","name":"A,B"}})),
                    (
                        "sync_plan",
                        json!({"scope":{"kind":"all_configured"},"exclusions_limit":0}),
                    ),
                    (
                        "sync_plan",
                        json!({"scope":{"kind":"all_configured"},"exclusions_limit":101}),
                    ),
                    (
                        "sync_plan",
                        json!({"scope":{"kind":"all_configured"},"exclusions_offset":-1}),
                    ),
                    ("list_albums", json!({"limit":101})),
                    ("library_status", json!({"db":"other.sqlite3"})),
                    (
                        "apply_album_change",
                        json!({"confirmation_token":"invented"}),
                    ),
                    (
                        "find_uid",
                        json!({"target":{"kind":"name","name":"synthetic"}}),
                    ),
                ] {
                    assert!(c.call(name, args).await.is_err(), "must reject {name}");
                }
                assert_eq!(
                    c.call("library_status", json!({})).await.unwrap()["initialized"],
                    false
                );
                let list = c.call("list_albums", json!({})).await.unwrap();
                assert_eq!(list["total"], 0);
                let hidden = c
                    .call(
                        "preview_album_change",
                        json!({"change":{"operation":"create","name":"Synthetic","uids":["1001"]}}),
                    )
                    .await
                    .unwrap();
                assert!(hidden["confirmation_token"].is_null());
                let resources = c.service.list_all_resources().await.unwrap();
                assert_eq!(resources.len(), 4);
                let resource = resources.iter().find(|r| r.name == "sync-ops").unwrap();
                let content = c
                    .service
                    .read_resource(ReadResourceRequestParams::new(resource.uri.clone()))
                    .await
                    .unwrap();
                assert!(
                    serde_json::to_string(&content)
                        .unwrap()
                        .contains("sync --plan")
                );
                assert!(
                    c.service
                        .read_resource(ReadResourceRequestParams::new("file:///private"))
                        .await
                        .is_err()
                );
                let direct = command(&home)
                    .args(["sync", "--plan", "--json"])
                    .output()
                    .await
                    .unwrap();
                assert!(direct.status.success(), "{:?}", direct.stderr);
                let mut expected: Value = serde_json::from_slice(&direct.stdout).unwrap();
                expected["exclusions_total"] = json!(0);
                expected["exclusions_next_offset"] = Value::Null;
                assert_eq!(
                    c.call("sync_plan", json!({"scope":{"kind":"all_configured"}}))
                        .await
                        .unwrap(),
                    expected
                );
                c.stop().await;
                assert!(
                    !home.exists(),
                    "connecting, reading skills and planning must not initialize a home"
                );
            })
            .await
            .expect("bounded test");
        });
}

#[test]
fn personal_workflow_is_opt_in_and_only_sent_at_initialization() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                let file = work.path().join("album notes.md");
                let note = "# Private fixture\nPrefer the credited name for 示例.\n";
                std::fs::write(&file, format!("\u{feff}{note}")).unwrap();
                let default = TestClient::connect(&home, &[]).await;
                let base = default.instructions();
                assert!(base.contains("use the installed CLI"));
                assert!(!base.contains(note));
                default.stop().await;

                let c =
                    TestClient::connect(&home, &["--personal-workflow", file.to_str().unwrap()])
                        .await;
                let instructions = c.instructions();
                assert!(instructions.starts_with(&base));
                assert!(instructions.ends_with(note));
                assert!(!instructions.contains('\u{feff}'));
                assert!(!instructions.contains("album notes.md"));
                let tools = c.service.list_all_tools().await.unwrap();
                assert!(!tools.iter().any(|t| matches!(
                    t.name.as_ref(),
                    "apply_album_change" | "find_uid" | "sino_vietnamese"
                )));
                let resources = c.service.list_all_resources().await.unwrap();
                assert_eq!(resources.len(), 4);
                for name in ["guide", "library-ops"] {
                    let doc = c.call("read_skill", json!({"name":name})).await.unwrap();
                    assert!(
                        !doc["markdown"]
                            .as_str()
                            .unwrap()
                            .contains("Private fixture")
                    );
                }
                let refused = c.call("read_skill", json!({"name":file})).await.unwrap();
                assert_eq!(refused["code"], "unknown_skill");
                c.stop().await;
                assert!(!home.exists());
            })
            .await
            .expect("bounded test");
        });
}

#[test]
fn saved_workflow_is_private_until_enabled_per_client_and_refreshed_on_restart() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("private home");
                let file = w2g_platform::workflow::path(&home);
                let note = "# Private saved fixture\nPrefer the first source.";
                w2g_platform::workflow::save(&file, None, note).unwrap();
                let default =
                    TestClient::connect(&home, &["--allow-network", "--allow-album-writes"]).await;
                assert!(!default.instructions().contains(note));
                default.stop().await;
                let client = TestClient::connect(&home, &["--share-workflow"]).await;
                assert!(client.instructions().ends_with(note));
                let resources = client.service.list_all_resources().await.unwrap();
                assert_eq!(resources.len(), 4);
                let tools = client.service.list_all_tools().await.unwrap();
                assert!(
                    !tools
                        .iter()
                        .any(|t| matches!(t.name.as_ref(), "apply_album_change" | "find_uid"))
                );
                assert_eq!(
                    client
                        .call("read_skill", json!({"name":"personal-workflow"}))
                        .await
                        .unwrap()["code"],
                    "unknown_skill"
                );
                let updated = "# Revised fixture";
                w2g_platform::workflow::save(&file, Some(note), updated).unwrap();
                let direct = command(&home)
                    .args(["workflow", "show"])
                    .output()
                    .await
                    .unwrap();
                assert!(direct.status.success() && direct.stderr.is_empty());
                assert_eq!(direct.stdout, updated.as_bytes());
                client.stop().await;
                let fresh = TestClient::start(
                    Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
                        .current_dir(work.path())
                        .env("W2G_HOME", &home)
                        .env("W2G_CREDENTIALS_DIR", home.join("missing-credentials"))
                        .args(["mcp", "--share-workflow"]),
                )
                .await;
                let instructions = fresh.instructions();
                assert!(instructions.ends_with(updated) && !instructions.contains(note));
                fresh.stop().await;
                assert!(!home.join("state.sqlite3").exists());
            })
            .await
            .expect("bounded test");
        });
}

#[test]
fn sharing_requires_one_explicit_trusted_source_before_stdio() {
    let work = tempfile::tempdir().unwrap();
    let dir = work.path();
    std::fs::write(dir.join("config.toml"), "").unwrap();
    let file = w2g_platform::workflow::path(dir);
    std::fs::write(&file, "untrusted-marker-note").unwrap();
    for extra in [
        vec![],
        vec!["--home", "."],
        vec![
            "--home",
            dir.to_str().unwrap(),
            "--personal-workflow",
            file.to_str().unwrap(),
        ],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
            .current_dir(dir)
            .env_remove("W2G_HOME")
            .args(["mcp", "--share-workflow"])
            .args(extra)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.contains("--share-workflow") && !message.contains("untrusted-marker-note"));
    }
}

#[test]
fn invalid_personal_workflows_fail_before_stdio_without_echoing_private_data() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let work = tempfile::tempdir().unwrap();
            let home = work.path().join("library");
            let missing = command(&home)
                .args(["mcp", "--share-workflow"])
                .stdin(Stdio::null())
                .output()
                .await
                .unwrap();
            assert!(!missing.status.success() && missing.stdout.is_empty());
            assert!(
                String::from_utf8(missing.stderr)
                    .unwrap()
                    .contains("--share-workflow")
            );
            let path = work.path().join("private-file.md");
            for data in [
                None,
                Some(b"  \n".to_vec()),
                Some(b"private-note\xff".to_vec()),
                Some(vec![b'x'; 32 * 1024 + 1]),
            ] {
                if let Some(data) = data {
                    std::fs::write(&path, data).unwrap();
                }
                let result = command(&home)
                    .args(["mcp", "--personal-workflow"])
                    .arg(&path)
                    .stdin(Stdio::null())
                    .output()
                    .await
                    .unwrap();
                assert!(!result.status.success());
                assert!(result.stdout.is_empty());
                let stderr = String::from_utf8(result.stderr).unwrap();
                assert!(stderr.contains("--personal-workflow"));
                assert!(!stderr.contains("private-file") && !stderr.contains("private-note"));
            }
            assert!(!home.exists());
        });
}

#[test]
fn album_pages_match_the_cli_across_the_mcp_limit() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                std::fs::create_dir(&home).unwrap();
                let db = w2g_db::SyncDatabase::open(home.join("state.sqlite3")).unwrap();
                // Insert out of sort order, plus two equivalent Vietnamese sort keys
                // spanning the page boundary. The database uses stable album_num ties.
                let create = |name: String, uid: u32| {
                    db.albums
                        .create_album_with_unowned_uids(&w2g_core::config_profiles::AlbumEntry {
                            name,
                            uids: vec![uid.to_string()],
                            han: None,
                            overrides: Default::default(),
                        })
                        .unwrap();
                };
                for n in (0..=100).rev() {
                    create(format!("Bảo Lam {n:03}"), 700000 + n);
                }
                create("Bao Lam 099".into(), 710000);
                create("Aster Vale".into(), 710001);
                drop(db);
                let c = TestClient::connect(&home, &[]).await;
                let cli = command(&home)
                    .args(["album", "list", "--filter", "bao lam", "--json"])
                    .output()
                    .await
                    .unwrap();
                assert!(cli.status.success());
                assert!(cli.stderr.is_empty());
                let full: Value = serde_json::from_slice(&cli.stdout).unwrap();
                let albums = full["albums"].as_array().unwrap();
                assert_eq!(full["total"], 102);
                assert_eq!(full["count"], 102);
                assert_eq!(full["offset"], 0);
                assert!(full["next_offset"].is_null());
                assert_eq!(albums[99]["name"], "Bảo Lam 099");
                assert_eq!(albums[100]["name"], "Bao Lam 099");
                let default = c
                    .call("list_albums", json!({"filter":"bao lam"}))
                    .await
                    .unwrap();
                assert_eq!(default["count"], 25);
                assert_eq!(default["next_offset"], 25);
                let mut all = Vec::new();
                for (offset, expected_count, next) in [(0, 100, json!(100)), (100, 2, Value::Null)]
                {
                    let page = c
                        .call(
                            "list_albums",
                            json!({"filter":"bao lam","offset":offset,"limit":100}),
                        )
                        .await
                        .unwrap();
                    assert_eq!(page["total"], 102);
                    assert_eq!(page["count"], expected_count);
                    assert_eq!(page["offset"], offset);
                    assert_eq!(page["next_offset"], next);
                    all.extend(page["albums"].as_array().unwrap().iter().cloned());
                    let offset_arg = offset.to_string();
                    let args = [
                        "album",
                        "list",
                        "--filter",
                        "bao lam",
                        "--offset",
                        &offset_arg,
                        "--limit",
                        "100",
                    ];
                    let json_page = command(&home)
                        .args(args)
                        .arg("--json")
                        .output()
                        .await
                        .unwrap();
                    let toon_page = command(&home)
                        .args(args)
                        .arg("--toon")
                        .output()
                        .await
                        .unwrap();
                    assert!(json_page.status.success() && toon_page.status.success());
                    assert!(json_page.stderr.is_empty() && toon_page.stderr.is_empty());
                    assert_eq!(
                        serde_json::from_slice::<Value>(&json_page.stdout).unwrap(),
                        page
                    );
                    assert_eq!(
                        toon_format::decode_strict::<Value>(
                            std::str::from_utf8(&toon_page.stdout).unwrap()
                        )
                        .unwrap(),
                        page
                    );
                }
                assert_eq!(all, *albums, "no duplicate or missing album");
                for args in [
                    json!({"offset":102,"filter":"bao lam"}),
                    json!({"offset":4294967295_u32,"filter":"bao lam"}),
                    json!({"filter":"no matching artist"}),
                ] {
                    let empty = c.call("list_albums", args).await.unwrap();
                    assert_eq!(empty["albums"], json!([]));
                    assert_eq!(empty["count"], 0);
                    assert!(empty["next_offset"].is_null());
                }
                for args in [
                    json!({"offset":-1}),
                    json!({"limit":0}),
                    json!({"limit":101}),
                ] {
                    assert!(c.call("list_albums", args).await.is_err());
                }
                let zero = command(&home)
                    .args(["album", "list", "--limit", "0", "--json"])
                    .output()
                    .await
                    .unwrap();
                assert!(zero.status.success());
                let zero: Value = serde_json::from_slice(&zero.stdout).unwrap();
                assert_eq!(zero["total"], 103);
                assert_eq!(zero["count"], 0);
                assert_eq!(zero["albums"], json!([]));
                assert!(zero["next_offset"].is_null());
                let tail = command(&home)
                    .args([
                        "album", "list", "--filter", "bao lam", "--offset", "100", "--json",
                    ])
                    .output()
                    .await
                    .unwrap();
                assert!(tail.status.success());
                let tail: Value = serde_json::from_slice(&tail.stdout).unwrap();
                assert_eq!(tail["albums"], json!(albums[100..]));
                assert!(tail["next_offset"].is_null());
                c.stop().await;
            })
            .await
            .expect("bounded test")
        });
}

#[test]
fn scoped_plan_pages_only_exclusions_and_keeps_the_cli_inventory_complete() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all().build().unwrap().block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                std::fs::create_dir(&home).unwrap();
                let db = w2g_db::SyncDatabase::open(home.join("state.sqlite3")).unwrap();
                let excluded: Vec<_> = (2001..2015).map(|n| n.to_string()).collect();
                for (name, uids) in [("Selected", vec!["1001".into()]), ("Other", excluded.clone())] {
                    db.albums.create_album_with_unowned_uids(&w2g_core::config_profiles::AlbumEntry {
                        name: name.into(), uids, han: None, overrides: Default::default(),
                    }).unwrap();
                }
                drop(db);
                let c = TestClient::connect(&home, &[]).await;
                let scope = json!({"kind":"album", "name":"Selected"});
                let page = c.call("sync_plan", json!({"scope":scope})).await.unwrap();
                assert_eq!(page["exclusions_total"], 14);
                assert_eq!(page["exclusions"], json!(excluded[..10]));
                assert_eq!(page["exclusions_next_offset"], 10);
                for (offset, end, next) in [(10, 13, json!(13)), (13, 14, Value::Null), (14, 14, Value::Null)] {
                    let more = c.call("sync_plan", json!({"scope":scope, "exclusions_offset":offset, "exclusions_limit":3})).await.unwrap();
                    assert_eq!(more["albums"], page["albums"]);
                    assert_eq!(more["exclusions"], json!(excluded[offset..end]));
                    assert_eq!(more["exclusions_total"], 14);
                    assert_eq!(more["exclusions_next_offset"], next);
                }
                let cli = command(&home).args(["sync", "--plan", "--album", "Selected", "--json"]).output().await.unwrap();
                assert!(cli.status.success());
                let full: Value = serde_json::from_slice(&cli.stdout).unwrap();
                assert_eq!(page["albums"], full["albums"]);
                assert_eq!(full["exclusions"], json!(excluded));
                c.stop().await;
            }).await.expect("bounded test")
        });
}

#[test]
fn an_existing_unreadable_database_is_not_an_empty_library() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                std::fs::create_dir_all(home.join("state.sqlite3")).unwrap();
                let c = TestClient::connect(&home, &[]).await;
                for tool in ["library_status", "list_albums"] {
                    let reply = c.call(tool, json!({})).await.unwrap();
                    assert_eq!(reply["code"], "local_unavailable", "{tool}: {reply}");
                    assert!(reply.get("total").is_none());
                }
                c.stop().await;
            })
            .await
            .expect("bounded test")
        });
}

#[test]
fn only_the_latest_confirmed_local_preview_can_write_once() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, exercise_confirmed_writes())
                .await
                .expect("bounded test");
        });
}

async fn exercise_confirmed_writes() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("library");
    std::fs::create_dir(&home).unwrap();
    let c = TestClient::connect(&home, &["--allow-album-writes"]).await;
    let preview =
        |name: &str, uid: &str| json!({"change":{"operation":"create","name":name,"uids":[uid]}});
    for zero in ["0", "000"] {
        let refused = c
            .call("preview_album_change", preview("New", zero))
            .await
            .unwrap();
        assert_eq!(refused["code"], "refused", "{zero}");
        assert!(refused["confirmation_token"].is_null());
        assert!(!home.join("state.sqlite3").exists());
    }
    let invalid = c
        .call("preview_album_change", preview("First,Second", "1001"))
        .await
        .unwrap();
    assert_eq!(invalid["code"], "refused");
    assert!(invalid["confirmation_token"].is_null());
    let token = c
        .call("preview_album_change", preview("First", "1001"))
        .await
        .unwrap()["confirmation_token"]
        .clone();
    let second = c
        .call("preview_album_change", preview("Second", "1002"))
        .await
        .unwrap();
    assert_eq!(second["preview"]["remote_destination"], "missing");
    let token2 = second["confirmation_token"].clone();
    assert!(token.is_string() && token2.is_string() && token != token2);
    assert!(
        !home.join("state.sqlite3").exists(),
        "preview must not initialize the database"
    );
    assert_eq!(
        c.call("apply_album_change", json!({"confirmation_token":token}))
            .await
            .unwrap()["code"],
        "invalid_preview"
    );
    let apply = json!({"confirmation_token":token2});
    let saved = c.call("apply_album_change", apply.clone()).await.unwrap();
    assert!(saved.get("code").is_none(), "{saved}");
    assert_eq!(saved["remote_mutated"], false);
    assert_eq!(saved["remote_destination"], "missing");
    assert_eq!(
        c.call("apply_album_change", apply).await.unwrap()["code"],
        "invalid_preview"
    );
    let list = c.call("list_albums", json!({})).await.unwrap();
    assert_eq!(list["albums"][0]["name"], "Second");
    assert_eq!(list["count"], 1);
    let bind=c.call("preview_album_change",json!({"change":{"operation":"bind","name":"Second","album_id":"synthetic-destination"}})).await.unwrap();
    assert!(
        bind["confirmation_token"].is_null(),
        "network verification not authorized"
    );
    assert_eq!(
        c.call(
            "sync_plan",
            json!({"scope":{"kind":"uid","uid":"1002","album":"Wrong"}})
        )
        .await
        .unwrap()["code"],
        "plan_unavailable"
    );
    let plan = c
        .call(
            "sync_plan",
            json!({"scope":{"kind":"uid","uid":"1002","album":"Second"}}),
        )
        .await
        .unwrap();
    let direct = command(&home)
        .args([
            "sync", "--plan", "--uids", "1002", "--album", "Second", "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(direct.status.success());
    let mut expected: Value = serde_json::from_slice(&direct.stdout).unwrap();
    expected["exclusions_total"] = json!(0);
    expected["exclusions_next_offset"] = Value::Null;
    assert_eq!(plan, expected);
    c.stop().await;
}

/// A FIFO is an external, synthetic configuration file: its open file descriptor proves
/// the executable is *inside* the validation step, without adding a test hook to the server.
#[cfg(target_os = "linux")]
#[test]
fn stdio_cancellation_during_config_validation_prevents_commit() {
    use rmcp::{
        model::{ClientRequest, Request},
        service::PeerRequestOptions,
    };
    use tokio::net::unix::pipe;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            timeout(TIMEOUT, async {
                let work = tempfile::tempdir().unwrap();
                let home = work.path().join("library");
                std::fs::create_dir(&home).unwrap();
                let fifo = home.join("config.toml");
                assert!(
                    std::process::Command::new("mkfifo")
                        .arg(&fifo)
                        .status()
                        .unwrap()
                        .success()
                );
                let client = TestClient::connect(&home, &["--allow-album-writes"]).await;
                let p = client
                    .call(
                        "preview_album_change",
                        json!({"change":{"operation":"create","name":"Cancel me","uids":["1001"]}}),
                    )
                    .await
                    .unwrap();
                let args = json!({"confirmation_token":p["confirmation_token"]})
                    .as_object()
                    .unwrap()
                    .clone();
                let live = client
                    .service
                    .send_request_with_option(
                        ClientRequest::CallToolRequest(Request::new(
                            CallToolRequestParams::new("apply_album_change").with_arguments(args),
                        )),
                        PeerRequestOptions::no_options(),
                    )
                    .await
                    .unwrap();
                let writer = loop {
                    match pipe::OpenOptions::new().open_sender(&fifo) {
                        Ok(writer) => break writer,
                        Err(e) if e.raw_os_error() == Some(6) => {
                            tokio::time::sleep(Duration::from_millis(5)).await
                        } // Linux ENXIO: no reader yet.
                        Err(e) => panic!("unexpected FIFO error: {e}"),
                    }
                };
                let busy = client.call("library_status", json!({})).await.unwrap();
                assert_eq!(busy["code"], "busy");
                assert_eq!(busy["retryable"], true);
                assert!(busy["hint"].as_str().unwrap().contains("retry"));
                live.cancel(Some("cancel synthetic operation".into()))
                    .await
                    .unwrap();
                // Round trip past the cancellation on the same stream before allowing the read to finish.
                client
                    .service
                    .send_request(ClientRequest::PingRequest(Default::default()))
                    .await
                    .unwrap();
                drop(writer);
                loop {
                    let status = client.call("library_status", json!({})).await.unwrap();
                    if status["code"] != "busy" {
                        assert_eq!(status["initialized"], false);
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                assert!(!home.join("state.sqlite3").exists());
                client.stop().await;
            })
            .await
            .expect("bounded cancellation proof");
        });
}
