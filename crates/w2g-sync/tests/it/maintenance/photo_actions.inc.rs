#[test]
fn photo_actions_archive_unarchive_and_dry_run() {
    use w2g_db::ReadOnlyDb;
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photo_actions_arch.sqlite3");
    seed_photo_actions_db(&db_path);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let dry_arch = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        None,
        PhotoActionKind::Archive,
        &PhotoTargetSpec {
            post_ids: vec!["post_1".to_owned()],
            pids: vec!["pid_no_dk".to_owned(), "pid_noface".to_owned()],
            ..Default::default()
        },
        None,
        true,
        None,
        false,
    )
    .unwrap();
    assert!(dry_arch.dry_run);
    assert_eq!(dry_arch.eligible, 2);
    assert_eq!(dry_arch.skipped, 2);
    assert_eq!(dry_arch.failed, 0);
    assert!(dry_arch.is_successful());
    assert!(backend.archived.lock().unwrap().is_empty());

    let arch = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Archive,
        &PhotoTargetSpec {
            post_ids: vec!["post_1".to_owned()],
            ..Default::default()
        },
        Some("curator"),
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(arch.applied, 2);
    assert_eq!(
        arch.note.as_deref(),
        Some("cleanup:manual-archive:v1:curator")
    );
    assert_eq!(
        backend.archived.lock().unwrap().as_slice(),
        &[(vec!["dk_1".to_owned(), "dk_2".to_owned()], true)]
    );
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.query_photo_detail("u1", "pid_1")
            .unwrap()
            .unwrap()
            .item
            .last_error
            .as_deref(),
        Some("cleanup:manual-archive:v1:curator")
    );
    drop(ro);

    let unarch = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Unarchive,
        &PhotoTargetSpec {
            pids: vec!["pid_1".to_owned()],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(unarch.applied, 1);
    assert!(unarch.is_successful());
    assert_eq!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_photo_detail("u1", "pid_1")
            .unwrap()
            .unwrap()
            .item
            .last_error,
        None
    );
}

#[test]
fn scoped_photo_action_never_trashes_another_owners_matching_post() {
    use w2g_db::ReadOnlyDb;
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photo_action_scope.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    for (uid, album, pid, key) in [("u1", "Alb1", "pid1", "dk1"), ("u2", "Alb2", "pid2", "dk2")] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["shared_post"],
                &[make_uploaded_dedup_photo(pid, "shared_post", key)],
                Some(album),
                &[PostRecord::new("shared_post")],
            )
            .unwrap();
    }
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let summary = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            post_ids: vec!["shared_post".to_owned()],
            uid_filter: Some(" u1 ".to_owned()),
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();

    assert!(summary.is_successful());
    assert_eq!(summary.applied, 1);
    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk1"]);
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.query_photo_detail("u1", "pid1")
            .unwrap()
            .unwrap()
            .item
            .status,
        "trashed"
    );
    assert_eq!(
        ro.query_photo_detail("u2", "pid2")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
}

#[test]
fn photo_actions_trash_restore_and_batch_error() {
    use w2g_db::ReadOnlyDb;
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoActionOutcome, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photo_actions_trash.sqlite3");
    seed_photo_actions_db(&db_path);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let trash_res = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            pids: vec![
                "pid_1".to_owned(),
                "pid_amb".to_owned(),
                "missing_pid".to_owned(),
            ],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(trash_res.applied, 1);
    assert_eq!(trash_res.failed, 2);
    assert!(trash_res.items.iter().any(|i| {
        i.pid.as_deref() == Some("pid_amb")
            && i.outcome == PhotoActionOutcome::Failed
            && i.reason
                .as_deref()
                .is_some_and(|r| r.starts_with("ambiguous_pid:"))
    }));
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.query_album_covers(None).unwrap(), Vec::new());
    assert_eq!(
        ro.query_photo_detail("u1", "pid_1")
            .unwrap()
            .unwrap()
            .item
            .status,
        "trashed"
    );
    drop(ro);

    let trash_again = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            targets: vec![("u1".to_owned(), "pid_1".to_owned())],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(trash_again.skipped, 1);
    assert!(trash_again.is_successful());
    assert_eq!(
        trash_again.items[0].reason.as_deref(),
        Some("already_trashed")
    );

    let restore_res = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Restore,
        &PhotoTargetSpec {
            pids: vec!["pid_1".to_owned(), "pid_2".to_owned()],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(restore_res.applied, 1);
    assert_eq!(restore_res.skipped, 1);
    assert_eq!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_photo_detail("u1", "pid_1")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );

    *backend.fail_trash_calls.lock().unwrap() = true;
    let failed_trash = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        Some(&gp),
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            targets: vec![("u1".to_owned(), "pid_1".to_owned())],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap();
    assert!(failed_trash.has_failures());
    assert!(!failed_trash.is_successful());
    assert_eq!(failed_trash.failed, 1);
}

#[test]
fn photo_actions_missing_db_is_not_created() {
    use w2g_db::DbError;
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let missing_db = dir.path().join("does_not_exist.sqlite3");
    let missing_err = apply_photo_action_pass_with_sleep(
        "",
        &missing_db,
        None,
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            pids: vec!["pid_1".to_owned()],
            ..Default::default()
        },
        None,
        false,
        None,
        false,
    )
    .unwrap_err();
    assert!(matches!(
        missing_err,
        w2g_sync::maint::MaintError::Db(DbError::NotFound(_))
    ));
    assert!(!missing_db.exists());
}

#[test]
fn photo_actions_stop_preserves_completed_batches() {
    use w2g_sync::maint::photo_actions::{
        PhotoActionKind, PhotoActionOutcome, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("photo_actions_stop.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    let mut records = Vec::new();
    let mut pids = Vec::new();
    for i in 0..105_usize {
        let pid = format!("p_{i:03}");
        let mut rec = PhotoRecord::new(pid.clone(), "post_many", PhotoStatus::Uploaded);
        rec.dedup_key = Some(format!("dk_{i:03}"));
        records.push(rec);
        pids.push(pid);
    }
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_many"],
            &records,
            Some("AlbMany"),
            &[PostRecord::new("post_many")],
        )
        .unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let preset_stop = StopEvent::new();
    preset_stop.set();
    let preset_res = apply_photo_action_pass_with_sleep(
        "",
        &db_path,
        None,
        PhotoActionKind::Trash,
        &PhotoTargetSpec {
            post_ids: vec!["post_many".to_owned()],
            ..Default::default()
        },
        None,
        false,
        Some(&preset_stop),
        false,
    )
    .unwrap();
    assert_eq!(preset_res.applied, 0);
    assert_eq!(preset_res.skipped, 105);
    assert!(preset_res.items.iter().all(|it| {
        it.outcome == PhotoActionOutcome::Skipped && it.reason.as_deref() == Some("aborted")
    }));
    assert!(backend.trashed.lock().unwrap().is_empty());

    let mid_stop = Arc::new(StopEvent::new());
    *backend.stop_after_trash.lock().unwrap() = Some(Arc::clone(&mid_stop));
    let targets = PhotoTargetSpec {
        pids,
        ..Default::default()
    };
    let run = || {
        apply_photo_action_pass_with_sleep(
            "",
            &db_path,
            Some(&gp),
            PhotoActionKind::Trash,
            &targets,
            None,
            false,
            Some(&mid_stop),
            false,
        )
        .unwrap()
    };
    let mid_res = run();
    assert_eq!(mid_res.applied, 50);
    assert_eq!(mid_res.skipped, 55);
    let aborted_count = mid_res
        .items
        .iter()
        .filter(|it| {
            it.outcome == PhotoActionOutcome::Skipped && it.reason.as_deref() == Some("aborted")
        })
        .count();
    assert_eq!(aborted_count, 55);
    assert!(!mid_res.has_failures());
    assert!(
        !mid_res.is_successful(),
        "Stop left 55 eligible items unfinished"
    );
    assert!(!preset_res.has_failures());
    assert!(!preset_res.is_successful());

    // The fake sets Stop after each successful RPC. Each retry picks up at the
    // next unfinished batch, and Stop after the final batch isn't incomplete.
    mid_stop.clear();
    let next = run();
    assert_eq!((next.eligible, next.applied), (55, 50));
    assert!(!next.is_successful());
    mid_stop.clear();
    let last = run();
    assert_eq!((last.eligible, last.applied), (5, 5));
    assert!(mid_stop.is_set());
    assert!(last.is_successful());

    let all_keys: Vec<_> = (0..105).map(|i| format!("dk_{i:03}")).collect();
    assert_eq!(*backend.trashed.lock().unwrap(), all_keys);
    let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.trashed_dedup_keys_with_note("manual").unwrap(), all_keys);
}
