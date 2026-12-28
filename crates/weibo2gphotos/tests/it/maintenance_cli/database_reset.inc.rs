fn seed_two_account_db(db_path: &std::path::Path) -> SyncDatabase {
    let db = SyncDatabase::open(db_path).unwrap();
    let mut post = PostRecord::new("p1");
    post.content = Some("Hello Weibo".to_owned());
    let photo1 = PhotoRecord {
        pid: "pid1".to_owned(),
        post_id: "p1".to_owned(),
        status: PhotoStatus::Uploaded,
        media_key: Some("mk1".to_owned()),
        taken_at: None,
        photo_score: 85.0,
        filename: Some("u100-pp1-i01.jpg".to_owned()),
        ext: ".jpg".to_owned(),
        pic_idx: 1,
        total_pics: 1,
        taken_ts: Some(1_700_000_000.0),
        live_video_url: None,
        phash: Some(1),
        width: Some(500),
        height: Some(500),
        face_count: Some(1),
        face_confidence: Some(0.9),
        face_box_norm: None,
        live_embedded: false,
        live_bytes: None,
        final_bytes: Some(1024),
        screen_version: Some(1),
        mux_version: None,
        dedup_key: Some("dk_photo_1".to_owned()),
        caption_status: CaptionStatus::Pending,
        last_error: None,
    };
    let mut photo2 = photo1.clone();
    "pid2".clone_into(&mut photo2.pid);
    "p2".clone_into(&mut photo2.post_id);
    photo2.media_key = Some("mk2".to_owned());
    photo2.filename = Some("u200-pp2-i01.jpg".to_owned());
    photo2.phash = Some(2);
    photo2.dedup_key = Some("dk_photo_2".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["p1".to_owned()],
            &[photo1],
            Some("Alb"),
            &[post],
        )
        .unwrap();
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["p2".to_owned()],
            &[photo2],
            Some("Alb"),
            &[PostRecord::new("p2")],
        )
        .unwrap();
    db
}

#[test]
fn maintenance_db_commands() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = seed_two_account_db(&db_path);

    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new(
                "Alb",
                vec!["100".to_owned(), "200".to_owned()],
            ),
        )
        .unwrap();

    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        cmd_stats(&db.db_path, Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let stats_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(stats_json["uploaded_photos"], 2);

    out.clear();
    assert_eq!(
        cmd_status(&db.db_path, dir.path(), Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let overview_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(overview_json["running"], false);
    assert_eq!(overview_json["stats"]["uploaded_photos"], 2);

    out.clear();
    err.clear();
    assert_eq!(
        cmd_check_db(&db.db_path, Some(OutputFormat::Json), &mut out, &mut err).unwrap(),
        0
    );
    let check_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(check_json["ok"], true);
    assert_eq!(check_json["integrity_ok"], true);
    assert_eq!(check_json["issues"].as_array().unwrap().len(), 0);

    out.clear();
    assert_eq!(
        cmd_vacuum(&db.db_path, Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let vacuum_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(vacuum_json["ok"], true);

    // Unified non-polymorphic `reset-account --json`: always returns `{"ok": true, "accounts": [...]}` even for 1 UID.
    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100".to_owned()],
            ResetMode::Discovery,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let reset_one: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reset_one["ok"], true);
    assert_eq!(reset_one["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(reset_one["accounts"][0]["uid"], "100");
    assert_eq!(reset_one["accounts"][0]["dry_run"], true);
    assert_reset_preview_contract(&reset_one);

    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100,200".to_owned()],
            ResetMode::Discovery,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let reset_two: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reset_two["ok"], true);
    assert_eq!(reset_two["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(reset_two["accounts"][0]["uid"], "100");
    assert_eq!(reset_two["accounts"][1]["uid"], "200");

    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100".to_owned()],
            ResetMode::Wipe,
            false,
            None,
            &mut out,
        )
        .unwrap(),
        0
    );
    assert_eq!(db.get_stats().unwrap().total_photos, 1);
}

fn assert_reset_preview_contract(preview: &Value) {
    insta::assert_json_snapshot!(preview, @r#"
    {
      "ok": true,
      "accounts": [
        {
          "uid": "100",
          "mode": "discovery",
          "dry_run": true,
          "summary": {
            "uid": "100",
            "screen_name": "",
            "full_sync_completed": false,
            "discovery_completed": false,
            "discovery_cursor": null,
            "batches_synced": 1,
            "full_synced_at": null,
            "posts_count": 1,
            "photos_count": 1,
            "uploaded_photos": 1,
            "pending_photos": 0
          },
          "updated": null,
          "wiped": null
        }
      ]
    }
    "#);
}

#[test]
fn reset_account_validates_all_uids_before_mutating() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let _db = seed_two_account_db(&db_path);

    let mut out = Vec::new();
    let err = cmd_reset_account(
        &db_path,
        &["100".to_owned(), "999".to_owned()],
        ResetMode::Wipe,
        false,
        Some(OutputFormat::Json),
        &mut out,
    )
    .unwrap_err();
    assert!(err.to_string().contains("999"), "{err}");

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.get_stats().unwrap().total_photos, 2);
}

#[test]
fn reset_account_dry_run_never_opens_db_read_write() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = seed_two_account_db(&db_path);
    drop(db);
    let before = std::fs::read(&db_path).unwrap();

    // A read-only file makes SyncDatabase::open (which commits a write tx) fail.
    let original_perms = std::fs::metadata(&db_path).unwrap().permissions();
    let mut perms = original_perms.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&db_path, perms).unwrap();

    let mut out = Vec::new();
    assert_eq!(
        cmd_reset_account(
            &db_path,
            &["100".to_owned(), "200".to_owned()],
            ResetMode::Wipe,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let payload: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(payload["accounts"].as_array().unwrap().len(), 2);
    assert!(payload["accounts"][0]["dry_run"].as_bool().unwrap());
    assert_eq!(std::fs::read(&db_path).unwrap(), before);

    std::fs::set_permissions(&db_path, original_perms).unwrap();
}
