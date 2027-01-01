fn restore_test_source(
    settings: &Settings,
    gp: &GPhotosClient,
    source: &str,
    dry_run: bool,
) -> Result<usize, w2g_sync::maint::MaintError> {
    restore_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &settings.db_path,
        Some(gp),
        source,
        dry_run,
        None,
        false,
    )
}

#[test]
fn restore_does_not_send_batches_when_bin_listing_repeats_a_cursor() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let note = format_trash_note("cycle");
    let mut photo = make_uploaded_dedup_photo("pid-cycle", "post-cycle", "dk1");
    photo.status = PhotoStatus::Trashed;
    photo.last_error = Some(note.clone());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post-cycle".to_owned()],
            &[photo],
            Some("Alb"),
            &[PostRecord::new("post-cycle")],
        )
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend {
        repeat_bin_cursor: true,
        ..MockFeMaintenanceBackend::default()
    });
    let gp = mock_gp_client(&backend);
    let result = restore_test_source(&settings, &gp, "cycle", false);

    // The first bin page matches dk1, but no batch may run from a partial listing.
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Google Photos error: Trash walk is incomplete: Google Photos repeated a page token."
    );
    let ro = w2g_db::ReadOnlyDb::open(&settings.db_path).unwrap();
    assert_eq!(ro.trashed_dedup_keys_with_note(&note).unwrap(), ["dk1"]);
}

const RESTORE_LISTING_SOURCE: &str = "fixture-restore";
const RESTORE_LISTING_PIDS: [&str; 4] = [
    "fixture-photo-a",
    "fixture-alias-a",
    "fixture-photo-b",
    "fixture-peer",
];

fn restore_listing_fixture(dir: &Path) -> Settings {
    let (settings, db) = temp_settings_and_db(dir, vec![]);
    let keys = ["fixture-a", "fixture-a", "fixture-b", "fixture-peer-key"];
    record_search_items(&db, RESTORE_LISTING_PIDS.into_iter().zip(keys));
    let selected = format_trash_note(RESTORE_LISTING_SOURCE);
    assert_eq!(
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([
                ("fixture-a".to_owned(), selected.clone()),
                ("fixture-b".to_owned(), selected),
                ("fixture-peer-key".to_owned(), format_trash_note("other")),
            ]))
            .unwrap(),
        4
    );
    settings
}

fn restore_listing_snapshot(db_path: &Path) -> Vec<Value> {
    let db = w2g_db::ReadOnlyDb::open(db_path).unwrap();
    RESTORE_LISTING_PIDS
        .iter()
        .map(|pid| {
            serde_json::to_value(db.query_photo_detail("u1", pid).unwrap().unwrap()).unwrap()
        })
        .collect()
}

fn scripted_restore_backend(
    pages: std::collections::VecDeque<ScriptedBinPage>,
) -> Arc<MockFeMaintenanceBackend> {
    Arc::new(MockFeMaintenanceBackend {
        scripted_bin_pages: Mutex::new(Some(pages)),
        ..MockFeMaintenanceBackend::default()
    })
}

fn assert_bin_script_drained(backend: &MockFeMaintenanceBackend) {
    assert_eq!(
        backend.unexpected_bin_reads.load(Ordering::SeqCst),
        0,
        "no extra or mismatched bin requests"
    );
    assert!(
        backend
            .scripted_bin_pages
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_empty(),
        "all expected bin pages must be requested"
    );
}

fn assert_malformed_bin_page_stops_restore(malformed: &Value) {
    let dir = TempDir::new().unwrap();
    let settings = restore_listing_fixture(dir.path());
    let before = restore_listing_snapshot(&settings.db_path);
    let backend = scripted_restore_backend(
        [
            (
                None,
                json!([[["fixture-photo-a", null, null, "fixture-a"]], "next"]),
            ),
            (Some("next"), malformed.clone()),
        ]
        .into(),
    );
    let gp = mock_gp_client(&backend);
    let result = restore_test_source(&settings, &gp, RESTORE_LISTING_SOURCE, false);
    assert_bin_script_drained(&backend);
    let after = restore_listing_snapshot(&settings.db_path);
    assert_eq!(
        backend.restore_calls.load(Ordering::SeqCst),
        0,
        "malformed page {malformed}: no restore RPC may run, got {result:?}"
    );
    assert!(backend.restored.lock().unwrap().is_empty());
    assert!(
        matches!(
            &result,
            Err(w2g_sync::maint::MaintError::GPhotos(
                w2g_gphotos::error::GPhotosError::Rpc(RpcError::WireDecode(_))
            ))
        ),
        "malformed bin page must report a decoding error, got {result:?}"
    );
    assert_eq!(
        after, before,
        "both aliases, missing candidate, and peer remain unchanged"
    );
}

#[test]
fn restore_rejects_malformed_bin_envelope_before_any_mutation() {
    assert_malformed_bin_page_stops_restore(&json!({"unexpected": true}));
}

#[test]
fn restore_rejects_malformed_bin_item_slot_before_any_mutation() {
    assert_malformed_bin_page_stops_restore(&json!([{"unexpected": true}, null]));
}

#[test]
fn restore_rejects_malformed_bin_cursor_before_any_mutation() {
    assert_malformed_bin_page_stops_restore(&json!([[], 42]));
}

#[test]
fn restore_rejects_malformed_bin_row_object_before_any_mutation() {
    assert_malformed_bin_page_stops_restore(&json!([[{"unexpected": true}], null]));
}

#[test]
fn restore_rejects_malformed_bin_row_key_before_any_mutation() {
    for invalid in [json!(42), json!(" \t"), json!(" fixture-b ")] {
        assert_malformed_bin_page_stops_restore(&json!([
            [["fixture-photo-b", null, null, invalid]],
            null
        ]));
    }
}

#[test]
fn restore_rejects_malformed_bin_row_beside_usable_key_before_any_mutation() {
    assert_malformed_bin_page_stops_restore(&json!([
        [
            ["fixture-photo-b", null, null, "fixture-b"],
            ["unreadable", null, null, ""]
        ],
        null
    ]));
}

#[test]
fn restore_follows_fresh_empty_bin_pages_and_preserves_valid_terminal_shapes() {
    for terminal in [
        json!([]),
        json!([null]),
        json!([null, null]),
        json!([[]]),
        json!([[], null]),
        json!([[], ""]),
    ] {
        let dir = TempDir::new().unwrap();
        let settings = restore_listing_fixture(dir.path());
        let before = restore_listing_snapshot(&settings.db_path);
        let backend = scripted_restore_backend(
            [
                (
                    None,
                    json!([[["fixture-photo-a", null, null, "fixture-a"]], "empty"]),
                ),
                (Some("empty"), json!([[], "duplicate"])),
                (
                    Some("duplicate"),
                    json!([[["fixture-photo-a", null, null, "fixture-a"]], "terminal"]),
                ),
                (Some("terminal"), terminal.clone()),
            ]
            .into(),
        );
        let gp = mock_gp_client(&backend);
        // The legacy return value counts local alias rows, not unique remote keys.
        assert_eq!(
            restore_test_source(&settings, &gp, RESTORE_LISTING_SOURCE, false).unwrap(),
            2,
            "valid terminal page {terminal}"
        );
        assert_bin_script_drained(&backend);
        assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.restored.lock().unwrap().as_slice(), ["fixture-a"]);
        let after = restore_listing_snapshot(&settings.db_path);
        for alias in &after[..2] {
            assert_eq!(alias["status"], "uploaded");
            assert!(alias["last_error"].is_null());
        }
        assert_eq!(
            after[2..],
            before[2..],
            "missing candidate and peer stay trashed"
        );
    }
}

#[test]
fn restore_listing_dry_run_counts_unique_candidates_without_remote_reads() {
    let dir = TempDir::new().unwrap();
    let settings = restore_listing_fixture(dir.path());
    let before = restore_listing_snapshot(&settings.db_path);
    // An empty scripted queue rejects any bin lookup, including a first page.
    let backend = scripted_restore_backend(std::collections::VecDeque::new());
    let gp = mock_gp_client(&backend);
    assert_eq!(
        restore_test_source(&settings, &gp, RESTORE_LISTING_SOURCE, true).unwrap(),
        2
    );
    assert_eq!(
        restore_test_source(&settings, &gp, "unrecorded-source", false).unwrap(),
        0
    );
    assert_bin_script_drained(&backend);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 0);
    assert!(backend.restored.lock().unwrap().is_empty());
    assert_eq!(restore_listing_snapshot(&settings.db_path), before);
}

#[test]
fn restore_db_failure_logs_acknowledged_count_without_remote_keys() {
    use w2g_sync::maint::MaintError;

    let dir = TempDir::new().unwrap();
    let settings = restore_listing_fixture(dir.path());
    let before = restore_listing_snapshot(&settings.db_path);
    // Acknowledge two unique remote keys (three local aliases), then abort the
    // SQLite transaction after processing begins. The failure must not leak
    // remote identifiers or misreport committed local rows.
    let guard = rusqlite::Connection::open(&settings.db_path).unwrap();
    guard
        .execute_batch(
            "CREATE TRIGGER fixture_restore_cut BEFORE INSERT ON photos \
         WHEN NEW.pid='fixture-photo-b' BEGIN SELECT RAISE(ABORT,'fixture restore cut'); END",
        )
        .unwrap();
    let backend = scripted_restore_backend(
        [(
            None,
            json!([
                [
                    ["fixture-photo-a", null, null, "fixture-a"],
                    ["fixture-photo-b", null, null, "fixture-b"]
                ],
                null
            ]),
        )]
        .into(),
    );
    let gp = mock_gp_client(&backend);
    let (result, log) =
        crate::support::capture_fixture_log(dir.path(), "restore_persist_privacy", || {
            restore_test_source(&settings, &gp, RESTORE_LISTING_SOURCE, false)
        });
    assert!(matches!(
        result,
        Err(MaintError::ApplyIncomplete {
            action: "Restore",
            applied: 0,
            source,
        }) if matches!(*source, MaintError::Db(_))
    ));
    assert_bin_script_drained(&backend);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend.restored.lock().unwrap().as_slice(),
        ["fixture-a", "fixture-b"]
    );
    assert_eq!(restore_listing_snapshot(&settings.db_path), before);
    let own_lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("regression=restore_persist_privacy"))
        .collect();
    let failure: Vec<_> = own_lines
        .iter()
        .filter(|line| line.contains("event=restore_db_persist_failed"))
        .collect();
    assert_eq!(
        failure.len(),
        1,
        "restore persistence failure must be logged"
    );
    assert!(failure[0].contains("remote_acknowledged=2"));
    assert!(failure[0].contains("persisted=0"));
    assert!(failure[0].contains("fixture restore cut"));
    assert!(own_lines.iter().all(|line| {
        !line.contains("remote_keys=") && !line.contains("fixture-a") && !line.contains("fixture-b")
    }));
}

#[test]
fn restore_report_distinguishes_candidates_accepted_keys_and_local_aliases() {
    use w2g_sync::maint::search_trash::{RestoreReport, restore_trash_sources_report_with_sleep};

    let dir = TempDir::new().unwrap();
    let settings = restore_listing_fixture(dir.path());
    let before = restore_listing_snapshot(&settings.db_path);
    let sources = [RESTORE_LISTING_SOURCE.to_owned()];
    let backend = scripted_restore_backend(std::collections::VecDeque::new());
    let gp = mock_gp_client(&backend);
    let run = |dry_run| {
        restore_trash_sources_report_with_sleep(
            &settings.gp_auth_data,
            &settings.db_path,
            Some(&gp),
            &sources,
            dry_run,
            None,
            false,
        )
        .unwrap()
    };

    assert_eq!(
        run(true),
        RestoreReport {
            candidate_keys: 2,
            ..RestoreReport::default()
        }
    );
    assert_eq!(restore_listing_snapshot(&settings.db_path), before);
    assert_bin_script_drained(&backend);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 0);
    *backend.scripted_bin_pages.lock().unwrap() = Some(
        [(
            None,
            json!([[["fixture-photo-a", null, null, "fixture-a"]], null]),
        )]
        .into(),
    );

    assert_eq!(
        run(false),
        RestoreReport {
            candidate_keys: 2,
            not_listed_keys: Some(1),
            accepted_batches: 1,
            accepted_keys: 1,
            updated_rows: 2,
        }
    );
    assert_bin_script_drained(&backend);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.restored.lock().unwrap().as_slice(), ["fixture-a"]);
    let after = restore_listing_snapshot(&settings.db_path);
    for alias in &after[..2] {
        assert_eq!(alias["status"], "uploaded");
        assert!(alias["last_error"].is_null());
    }
    assert_eq!(after[2..], before[2..]);

    // The remaining candidate is not listed. A successful scan cannot tell
    // whether it was permanently deleted, and sends no additional request.
    *backend.scripted_bin_pages.lock().unwrap() = Some([(None, json!([[], null]))].into());
    assert_eq!(
        run(false),
        RestoreReport {
            candidate_keys: 1,
            not_listed_keys: Some(1),
            ..RestoreReport::default()
        }
    );
    assert_bin_script_drained(&backend);
    assert_eq!(restore_listing_snapshot(&settings.db_path), after);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 1);

    // With neither an eligible source nor local candidates, no scan occurs.
    let report = restore_trash_sources_report_with_sleep(
        &settings.gp_auth_data,
        &settings.db_path,
        Some(&gp),
        &["unrecorded-source".to_owned()],
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(report, RestoreReport::default());
    assert_bin_script_drained(&backend);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 1);
    assert_eq!(restore_listing_snapshot(&settings.db_path), after);
}
