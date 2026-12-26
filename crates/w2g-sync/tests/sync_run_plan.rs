//! Run-plan decisions checked against durable SQLite state and actual offline engine side effects.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use tempfile::TempDir;
    use w2g_core::config::{LoadSettingsArgs, load_sync_policy_settings, resolve_albums};
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{
        PendingAttempts, PendingAttemptsByUid, PendingPhoto, PhotoRecord, PostRecord, SyncDatabase,
    };
    use w2g_sync::error::SyncError;
    use w2g_sync::models::SyncStats;
    use w2g_sync::run_plan::{
        BindingStatus, PlanDecision, PlanOperation, PlanOrigin, PlanReason, PlannedAction,
        PlannedAlbum, SyncRunPlan, inspect_sync_plan, inspect_sync_plan_with_options,
    };
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

    use crate::support::{MockMedia, MockRpcBackend, MockWeibo, make_patterned_jpeg};

    const POLICY: &str = "[screening]\nmode = 'all_photos'\n[metadata]\nmode = 'preserve'\n";
    const SHARED: &str = "Shared";
    const SHARED_ID: &str = "remote-primary-01";
    const PEER: &str = "Peer";
    const PEER_ID: &str = "remote-primary-02";

    fn fixture() -> (TempDir, Arc<SyncDatabase>) {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("config.toml"), POLICY).unwrap();
        let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
        for (name, uids, id) in [
            (SHARED, &["101", "202"][..], SHARED_ID),
            (PEER, &["303"][..], PEER_ID),
        ] {
            let entry = AlbumEntry::new(name, uids.iter().map(|uid| (*uid).to_owned()).collect());
            db.albums.upsert_album_entry(None, entry).unwrap();
            db.albums.set_album_id(name, id).unwrap();
        }
        (dir, Arc::new(db))
    }

    fn select(album: Option<&str>, uids: Option<&str>) -> LoadSettingsArgs {
        LoadSettingsArgs {
            album: album.map(str::to_owned),
            uids: uids.map(str::to_owned),
            ..Default::default()
        }
    }

    fn inspect(home: &Path, args: &LoadSettingsArgs) -> SyncRunPlan {
        inspect_sync_plan(args, home, PlanOrigin::Cli).unwrap()
    }

    fn seed(db: &SyncDatabase, media: &MockMedia, uid: &str, pid: &str, color: u8) {
        let mut post = PostRecord::new(pid);
        post.content = Some("Synthetic caption".to_owned());
        db.discovery
            .record_discovery_page(
                uid,
                &[pid.to_owned()],
                &[PendingPhoto::new(pid, pid, None, 1, 1)],
                None,
                true,
                &[post],
            )
            .unwrap();
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            Ok(Some(make_patterned_jpeg(160, 160, color))),
        );
    }

    fn execute(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
    ) -> Result<SyncStats, SyncError> {
        execute_with_options(home, args, db, media, backend, SyncRunOptions::default())
    }

    fn execute_with_options(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        options: SyncRunOptions,
    ) -> Result<SyncStats, SyncError> {
        execute_with_weibo(
            home,
            args,
            db,
            media,
            backend,
            options,
            Arc::new(MockWeibo::default()),
        )
    }

    fn execute_with_weibo(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        options: SyncRunOptions,
        weibo: Arc<MockWeibo>,
    ) -> Result<SyncStats, SyncError> {
        let roster = db.albums.list_configured_albums().unwrap();
        let settings = load_sync_policy_settings(args, home, &roster).unwrap();
        run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(db),
                weibo,
                gp_client: MockRpcBackend::client(Arc::clone(backend)),
                media: Arc::<MockMedia>::clone(media),
                face_filter: None,
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            Some(1),
            true,
            options,
        )
    }

    fn assert_action(
        album: &PlannedAlbum,
        operation: PlanOperation,
        requested: bool,
        decision: PlanDecision,
        reason: PlanReason,
    ) {
        let matching = album
            .actions
            .iter()
            .filter(|action| action.operation == operation)
            .collect::<Vec<_>>();
        assert_eq!(
            matching,
            [&PlannedAction {
                operation,
                requested,
                decision,
                reason
            }]
        );
    }

    #[test]
    fn explicitly_empty_sources_never_select_the_saved_roster() {
        let roster = vec![(SHARED.to_owned(), vec!["101".to_owned(), "202".to_owned()])];
        for (album, uids) in [(None, Some("")), (Some(""), None), (Some(SHARED), Some(""))] {
            assert!(
                resolve_albums(&roster, album, uids).is_err(),
                "empty selection unexpectedly resolved: album={album:?}, uids={uids:?}"
            );
        }
        assert_eq!(resolve_albums(&roster, None, None).unwrap(), roster);
    }

    #[test]
    fn inspection_reads_real_queue_without_writing_or_creating_an_app_home() {
        let absent = TempDir::new().unwrap();
        assert_eq!(inspect(absent.path(), &select(None, None)).albums, []);
        assert_eq!(fs::read_dir(absent.path()).unwrap().count(), 0);

        let (dir, db) = fixture();
        let media = MockMedia::default();
        for (uid, pid, color) in [
            ("101", "first", 7),
            ("202", "second", 21),
            ("303", "third", 55),
        ] {
            seed(&db, &media, uid, pid, color);
        }
        let shared_num = db.albums.album_num_for_name(SHARED).unwrap().unwrap();
        let path = db.db_path.clone();
        drop(db);
        let before = fs::read(&path).unwrap();
        let args = select(Some(SHARED), None);
        let before_cfg = fs::read(dir.path().join("config.toml")).unwrap();
        for origin in [PlanOrigin::Cli, PlanOrigin::Studio, PlanOrigin::Schedule] {
            let plan = inspect_sync_plan(&args, dir.path(), origin).unwrap();
            assert!(plan.scoped);
            assert!(!plan.dry_run);
            let [album] = plan.albums.as_slice() else {
                panic!("expected just the shared album")
            };
            assert_eq!(album.local_name, SHARED);
            assert_eq!(album.local_number, Some(shared_num));
            assert_eq!(album.uids, ["101", "202"]);
            assert_eq!(album.destination.status, BindingStatus::BoundNeedsLiveCheck);
            assert_eq!(album.destination.primary_id.as_deref(), Some(SHARED_ID));
            assert_eq!(album.pending_rows, Some(2));
        }
        for args in [
            select(None, Some("")),
            select(Some("unknown"), None),
            select(Some(" , "), None),
        ] {
            assert!(inspect_sync_plan(&args, dir.path(), PlanOrigin::Cli).is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            fs::read(dir.path().join("config.toml")).unwrap(),
            before_cfg
        );
        assert!(!dir.path().join(".weibo2gphotos.lock").exists());
        assert_eq!(
            SyncDatabase::open(&path)
                .unwrap()
                .runs
                .get_recent_runs(2)
                .unwrap(),
            []
        );
    }

    #[test]
    fn selected_uid_plan_matches_only_the_actual_upload_and_attachment() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        for (uid, pid, color) in [
            ("101", "first", 7),
            ("202", "second", 21),
            ("303", "third", 55),
        ] {
            seed(&db, &media, uid, pid, color);
        }
        let args = select(Some(SHARED), Some("101,101"));
        let plan = inspect(dir.path(), &args);
        let [album] = plan.albums.as_slice() else {
            panic!("expected only Shared")
        };
        assert_eq!(album.uids, ["101"]);
        assert_eq!(album.local_name, SHARED);
        assert_eq!(album.pending_rows, Some(1));
        assert_eq!(plan.exclusions, ["202", "303"]);
        for operation in [
            PlanOperation::Upload,
            PlanOperation::Attach,
            PlanOperation::DrainBacklog,
        ] {
            assert_action(
                album,
                operation,
                true,
                PlanDecision::Conditional,
                PlanReason::VerifyExactDestination,
            );
        }
        assert_action(
            album,
            PlanOperation::NewItemMetadata,
            false,
            PlanDecision::Blocked,
            PlanReason::PreserveMetadata,
        );
        assert_action(
            album,
            PlanOperation::RepairMetadata,
            false,
            PlanDecision::Blocked,
            PlanReason::PreserveMetadata,
        );
        assert_action(
            album,
            PlanOperation::TrashDisplaced,
            false,
            PlanDecision::Blocked,
            PlanReason::TrashNotAuthorized,
        );
        let destination = album.destination.primary_id.as_deref().unwrap();
        assert_eq!(destination, SHARED_ID);

        let backend = Arc::new(MockRpcBackend::default());
        let stats = execute(dir.path(), &args, &db, &media, &backend).unwrap();
        assert_eq!(stats.uploaded, 1);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        let additions = backend.added_to_album.lock().unwrap();
        assert_eq!(additions.len(), 1);
        assert_eq!(additions[0].0, destination);
        let uploaded = db.query_photo_detail("101", "first").unwrap().unwrap();
        assert_eq!(uploaded.item.status, "uploaded");
        assert_eq!(additions[0].1, [uploaded.media_key.unwrap()]);
        for (uid, pid) in [("202", "second"), ("303", "third")] {
            let untouched = db.query_photo_detail(uid, pid).unwrap().unwrap();
            assert_eq!(untouched.item.status, "pending");
            assert_eq!(untouched.item.attempts, 0);
            assert!(untouched.media_key.is_none());
        }
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.favorited_keys.lock().unwrap().is_empty());
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
        assert!(backend.created_albums.lock().unwrap().is_empty());
    }

    #[test]
    fn shard_repost_attach_retains_excluded_owners_and_moves_only_when_all_are_selected() {
        use w2g_gphotos::uploader::UploadItem;

        for sibling_selected in [false, true] {
            for alias_only in [false, true] {
                let (dir, db) = fixture();
                let media = Arc::new(MockMedia::default());
                let backend = Arc::new(MockRpcBackend::default());
                for (year, id) in [(2019, "year-old"), (2021, "year-new")] {
                    db.albums
                        .upsert_album_shard(SHARED, year, year, id, true)
                        .unwrap();
                    backend
                        .album_members
                        .lock()
                        .unwrap()
                        .insert(id.into(), HashSet::new());
                }
                let image = make_patterned_jpeg(160, 160, 37);
                let key = UploadItem::new("same", image, None, None, None).dedup_key();
                let mut historical =
                    PhotoRecord::new("historic", "historic", PhotoStatus::Uploaded);
                historical.media_key = Some(key.clone());
                historical.dedup_key = (!alias_only).then(|| key.clone());
                historical.taken_at = Some("2019-06-01T00:00:00Z".to_owned());
                db.photos
                    .record_batch_sync(
                        "202",
                        1,
                        &["historic"],
                        &[historical],
                        Some(SHARED),
                        &[PostRecord::new("historic")],
                    )
                    .unwrap();
                backend
                    .album_members
                    .lock()
                    .unwrap()
                    .get_mut("year-old")
                    .unwrap()
                    .insert(key.clone());

                seed(&db, &media, "101", "repost", 37);
                let mut checkpoint = PhotoRecord::new("repost", "repost", PhotoStatus::Pending);
                checkpoint.media_key = Some(key.clone());
                checkpoint.dedup_key = Some(key.clone());
                checkpoint.taken_at = Some("2021-06-01T00:00:00Z".to_owned());
                checkpoint.last_error = Some("attach-pending".to_owned());
                db.photos
                    .record_batch_sync(
                        "101",
                        1,
                        &["repost"],
                        &[checkpoint],
                        Some(SHARED),
                        &[PostRecord::new("repost")],
                    )
                    .unwrap();

                let args = select(
                    Some(SHARED),
                    Some(if sibling_selected { "101,202" } else { "101" }),
                );
                let options = SyncRunOptions {
                    skip_discovery: true,
                    skip_startup_metadata: true,
                    ..Default::default()
                };
                let plan = inspect_sync_plan_with_options(&args, dir.path(), &options).unwrap();
                assert_eq!(plan.albums[0].pending_rows, Some(1));
                assert_action(
                    &plan.albums[0],
                    PlanOperation::ReconcileShardMembership,
                    true,
                    PlanDecision::Conditional,
                    PlanReason::ExclusiveOwnership,
                );

                let stats = execute_with_options(dir.path(), &args, &db, &media, &backend, options)
                    .unwrap();
                assert_eq!(stats.uploaded, 1);
                assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
                assert!(backend.committed_items.lock().unwrap().is_empty());
                assert_eq!(
                    backend.added_to_album.lock().unwrap().as_slice(),
                    &[("year-new".to_owned(), vec![key.clone()])]
                );
                let memberships = backend.album_members.lock().unwrap();
                assert!(memberships["year-new"].contains(&key));
                assert_eq!(
                    memberships["year-old"].contains(&key),
                    !sibling_selected,
                    "selected peer={sibling_selected}, media-only alias={alias_only}"
                );
                let removed = backend.removed_items.lock().unwrap();
                assert_eq!(removed.len(), usize::from(sibling_selected));
                if sibling_selected {
                    assert_eq!(removed.as_slice(), &[format!("year-old/{key}")]);
                }
                let settled = db.query_photo_detail("101", "repost").unwrap().unwrap();
                assert_eq!(settled.item.status, "uploaded");
                assert_eq!(settled.media_key.as_deref(), Some(key.as_str()));
                let peer = db.query_photo_detail("202", "historic").unwrap().unwrap();
                assert_eq!(peer.item.status, "uploaded");
                assert_eq!(peer.media_key.as_deref(), Some(key.as_str()));
                assert_eq!(
                    peer.dedup_key.as_deref(),
                    (!alias_only).then_some(key.as_str())
                );
                assert!(backend.trashed_keys.lock().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn inaccessible_destination_preserves_the_exact_checkpoint_for_rebinding() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        seed(&db, &media, "101", "checkpoint", 9);
        seed(&db, &media, "303", "peer", 65);
        let mut committed = PhotoRecord::new("checkpoint", "checkpoint", PhotoStatus::Pending);
        committed.media_key = Some("previously-committed-media".into());
        committed.dedup_key = Some("previously-committed-dedup".into());
        committed.last_error = Some("attach-pending".into());
        db.photos
            .record_batch_sync(
                "101",
                1,
                &["checkpoint"],
                &[committed],
                Some(SHARED),
                &[PostRecord::new("checkpoint")],
            )
            .unwrap();

        let args = select(None, None);
        let plan = inspect(dir.path(), &args);
        assert_eq!(plan.albums.len(), 2);
        assert!(
            plan.albums
                .iter()
                .all(|album| album.destination.status == BindingStatus::BoundNeedsLiveCheck)
        );
        let backend = Arc::new(MockRpcBackend::default());
        backend
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .insert(SHARED_ID.to_owned());
        let error = execute(dir.path(), &args, &db, &media, &backend).unwrap_err();
        assert!(error.to_string().contains(SHARED), "{error}");
        let blocked = db.query_photo_detail("101", "checkpoint").unwrap().unwrap();
        assert_eq!(blocked.item.status, "pending");
        assert_eq!(
            blocked.media_key.as_deref(),
            Some("previously-committed-media")
        );
        assert_eq!(
            blocked.dedup_key.as_deref(),
            Some("previously-committed-dedup")
        );
        assert_eq!(blocked.item.attempts, 0);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            db.query_photo_detail("303", "peer")
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );
        assert!(
            backend
                .added_to_album
                .lock()
                .unwrap()
                .iter()
                .all(|(id, _)| id == PEER_ID)
        );

        // Simulate an explicit local rebind, not a name-based fallback. A later
        // inspection and execution must agree on the new ID; no second upload.
        db.albums.set_album_id(SHARED, "replacement-id").unwrap();
        let next = select(Some(SHARED), Some("101"));
        let retry_plan = inspect(dir.path(), &next);
        let candidate = &retry_plan.albums[0];
        assert_eq!(candidate.pending_rows, Some(1));
        assert_eq!(
            candidate.destination.primary_id.as_deref(),
            Some("replacement-id")
        );
        let retry = Arc::new(MockRpcBackend::default());
        let stats = execute(dir.path(), &next, &db, &media, &retry).unwrap();
        assert_eq!(stats.uploaded, 1);
        assert_eq!(retry.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(retry.committed_items.lock().unwrap().is_empty());
        assert_eq!(
            retry.added_to_album.lock().unwrap().as_slice(),
            &[(
                "replacement-id".into(),
                vec!["previously-committed-media".into()]
            )]
        );
        assert_eq!(
            db.query_photo_detail("101", "checkpoint")
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );
    }

    #[test]
    fn missing_and_conflicting_saved_ids_do_not_authorize_any_staging() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        for (uid, pid, color) in [("101", "first", 9), ("303", "peer", 88)] {
            seed(&db, &media, uid, pid, color);
        }
        let args = select(Some(SHARED), None);
        for (id, expected) in [
            ("", BindingStatus::Missing),
            (PEER_ID, BindingStatus::Ambiguous),
        ] {
            db.albums.set_album_id(SHARED, id).unwrap();
            let plan = inspect(dir.path(), &args);
            let [album] = plan.albums.as_slice() else {
                panic!("expected selected scope")
            };
            assert_eq!(album.destination.status, expected);
            for operation in [PlanOperation::Upload, PlanOperation::Attach] {
                assert_action(
                    album,
                    operation,
                    true,
                    PlanDecision::Blocked,
                    if id.is_empty() {
                        PlanReason::NoBinding
                    } else {
                        PlanReason::ConflictingBinding
                    },
                );
            }
            let backend = Arc::new(MockRpcBackend::default());
            assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
            assert!(backend.created_albums.lock().unwrap().is_empty());
            assert!(backend.added_to_album.lock().unwrap().is_empty());
            assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 2);
            assert_eq!(
                db.albums.get_album_id(SHARED).unwrap().as_deref(),
                (!id.is_empty()).then_some(id)
            );
        }
    }

    #[test]
    fn a_watch_event_cannot_enlarge_a_scheduled_or_explicit_account_scope() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        for (uid, pid, color) in [
            ("101", "first", 15),
            ("101", "unrelated", 35),
            ("202", "sibling", 65),
            ("303", "peer", 90),
        ] {
            seed(&db, &media, uid, pid, color);
        }
        let args = select(Some(SHARED), Some("101"));
        assert!(inspect_sync_plan(&args, dir.path(), PlanOrigin::Watch).is_err());
        let scheduled = inspect_sync_plan(&args, dir.path(), PlanOrigin::Schedule).unwrap();
        assert_eq!(scheduled.origin, PlanOrigin::Schedule);
        assert_eq!(scheduled.albums[0].uids, ["101"]);
        let events = [("101", "first"), ("202", "sibling"), ("303", "peer")];
        let windows = events
            .into_iter()
            .map(|(uid, post)| {
                (
                    uid.into(),
                    PendingAttempts {
                        max_attempts: 2,
                        fresh_posts: HashSet::from([post.to_owned()]),
                    },
                )
            })
            .collect::<PendingAttemptsByUid>();
        let options = SyncRunOptions {
            trigger_name: Some("watch"),
            origin: PlanOrigin::Watch,
            pending_attempts_by_uid: Some(windows),
            skip_discovery: true,
            skip_startup_metadata: true,
            ..Default::default()
        };
        let exact = inspect_sync_plan_with_options(&args, dir.path(), &options).unwrap();
        assert_eq!(exact.albums[0].uids, ["101"]);
        assert_eq!(exact.albums[0].pending_rows, Some(1));
        assert_eq!(exact.exclusions, ["202", "303"]);
        let windows = exact.watch_windows.as_ref().unwrap();
        assert_eq!(
            windows.keys().map(String::as_str).collect::<Vec<_>>(),
            ["101"]
        );
        let reviewed = windows.get("101").unwrap();
        assert_eq!(reviewed.max_attempts, 2);
        assert_eq!(
            reviewed
                .fresh_posts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["first"]
        );
        assert_action(
            &exact.albums[0],
            PlanOperation::DrainBacklog,
            true,
            PlanDecision::Conditional,
            PlanReason::WatchAttempts,
        );
        assert_action(
            &exact.albums[0],
            PlanOperation::Discover,
            false,
            PlanDecision::Blocked,
            PlanReason::DiscoveryDisabled,
        );
        let backend = Arc::new(MockRpcBackend::default());
        let stats =
            execute_with_options(dir.path(), &args, &db, &media, &backend, options).unwrap();
        assert_eq!(stats.uploaded, 1);
        assert_eq!(
            db.query_photo_detail("101", "first")
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );
        for (uid, pid) in [("101", "unrelated"), ("202", "sibling"), ("303", "peer")] {
            let row = db.query_photo_detail(uid, pid).unwrap().unwrap();
            assert_eq!(row.item.status, "pending");
            assert_eq!(row.item.attempts, 0);
        }
        let attachments = backend.added_to_album.lock().unwrap();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].0, SHARED_ID);
    }

    fn replace_test_binding(db: &SyncDatabase, primary: &str, shard: Option<(i32, &str)>) {
        let shards = shard
            .into_iter()
            .map(|(end_year, id)| w2g_db::AlbumShardRecord {
                start_year: 2020,
                end_year,
                album_id: id.to_owned(),
                sort_synced: false,
            })
            .collect::<Vec<_>>();
        db.albums
            .replace_album_shards_and_primary(SHARED, primary, false, &shards)
            .unwrap();
    }

    #[test]
    fn binding_change_while_verification_is_paused_cannot_redirect_an_attachment() {
        for (primary_after, before_shard, after_shard) in [
            ("replacement-primary", None, None),
            (SHARED_ID, None, Some((2024, "new-shard"))),
            (
                SHARED_ID,
                Some((2024, "old-shard")),
                Some((2024, "new-shard")),
            ),
            (SHARED_ID, Some((2024, "old-shard")), None),
            (
                SHARED_ID,
                Some((2024, "old-shard")),
                Some((2025, "old-shard")),
            ),
        ] {
            let (dir, db) = fixture();
            if let Some((end_year, id)) = before_shard {
                db.albums
                    .upsert_album_shard(SHARED, 2020, end_year, id, false)
                    .unwrap();
            }
            let args = select(Some(SHARED), Some("101"));
            let preview = inspect(dir.path(), &args);
            assert_eq!(
                preview.albums[0]
                    .destination
                    .shards
                    .iter()
                    .map(|s| (s.start_year, s.end_year, s.remote_id.as_str()))
                    .collect::<Vec<_>>(),
                before_shard
                    .into_iter()
                    .map(|(end, id)| (2020, end, id))
                    .collect::<Vec<_>>()
            );
            let media = Arc::new(MockMedia::default());
            seed(&db, &media, "101", "first", 11);
            let backend = Arc::new(MockRpcBackend::default());
            let (entered_check, release_check) = backend.pause_next_collection();
            let result = std::thread::scope(|scope| {
                let worker = scope.spawn(|| execute(dir.path(), &args, &db, &media, &backend));
                entered_check
                    .recv_timeout(Duration::from_secs(15))
                    .expect("worker never began checking the reviewed destination");
                replace_test_binding(&db, primary_after, after_shard);
                release_check.send(()).unwrap();
                worker.join().unwrap()
            });
            assert!(
                result.is_err(),
                "accepted concurrent binding change: {primary_after} {before_shard:?} -> {after_shard:?}"
            );
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
            assert!(backend.added_to_album.lock().unwrap().is_empty());
            assert!(backend.created_albums.lock().unwrap().is_empty());
            let row = db.query_photo_detail("101", "first").unwrap().unwrap();
            assert_eq!(row.item.status, "pending");
            assert!(row.media_key.is_none());
            assert_eq!(
                db.albums.get_album_id(SHARED).unwrap().as_deref(),
                Some(primary_after)
            );
            assert_eq!(
                db.albums
                    .get_album_shards(SHARED)
                    .unwrap()
                    .iter()
                    .map(|s| (s.end_year, s.album_id.as_str()))
                    .collect::<Vec<_>>(),
                after_shard.into_iter().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn route_changed_after_remote_library_commit_retains_receipt_and_retries_current_route() {
        for (primary_after, before_shard, after_shard, target_after) in [
            (
                SHARED_ID,
                Some((2024, "year-id")),
                Some((2023, "year-id")),
                SHARED_ID,
            ),
            (SHARED_ID, Some((2024, "year-id")), None, SHARED_ID),
            (SHARED_ID, None, Some((2024, "new-year-id")), "new-year-id"),
            (
                SHARED_ID,
                Some((2024, "year-id")),
                Some((2024, "new-year-id")),
                "new-year-id",
            ),
            ("new-primary", None, None, "new-primary"),
        ] {
            let (dir, db) = fixture();
            if let Some((end, id)) = before_shard {
                db.albums
                    .upsert_album_shard(SHARED, 2020, end, id, false)
                    .unwrap();
            }
            let media = Arc::new(MockMedia::default());
            // The stored year is precisely on the original route's end-year.
            db.discovery
                .record_discovery_page(
                    "101",
                    &["repost".to_owned()],
                    &[PendingPhoto::new(
                        "repost",
                        "repost",
                        Some("2024-06-01T00:00:00Z".to_owned()),
                        1,
                        1,
                    )],
                    None,
                    true,
                    &[PostRecord::new("repost")],
                )
                .unwrap();
            media.originals.lock().unwrap().insert(
                "https://wx1.sinaimg.cn/large/repost.jpg".to_owned(),
                Ok(Some(make_patterned_jpeg(160, 160, 17))),
            );
            let args = select(Some(SHARED), Some("101"));
            let backend = Arc::new(MockRpcBackend::default());
            let receipt_key = "provider-confirmed-key";
            *backend.fixed_media_key.lock().unwrap() = Some(receipt_key.to_owned());
            let (observed, resume) = backend.pause_next_commit_reply();
            let (result, intended_dedup) = std::thread::scope(|scope| {
                let worker = scope.spawn(|| execute(dir.path(), &args, &db, &media, &backend));
                observed
                    .recv_timeout(Duration::from_secs(15))
                    .expect("actual Stage 2 did not reach its reply boundary");
                assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
                let Some(w2g_db::PendingUpload::Reconcile { dedup_key }) =
                    db.photos.pending_upload("101", "repost").unwrap()
                else {
                    panic!(
                        "Stage 2 has not replied, so SQLite must hold only the reconciliable hash intent"
                    );
                };
                assert_ne!(dedup_key, "");
                replace_test_binding(&db, primary_after, after_shard);
                resume.send(()).unwrap();
                (worker.join().unwrap(), dedup_key)
            });

            assert!(
                result.is_err(),
                "a run reused changed route: {before_shard:?} → {after_shard:?}"
            );
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
            assert!(backend.added_to_album.lock().unwrap().is_empty());
            assert!(backend.removed_items.lock().unwrap().is_empty());
            assert!(backend.created_albums.lock().unwrap().is_empty());
            let Some(w2g_db::PendingUpload::Attach {
                media_key,
                dedup_key: Some(key),
            }) = db.photos.pending_upload("101", "repost").unwrap()
            else {
                panic!("failed routing after Stage 2 must preserve the committed receipt");
            };
            assert_eq!(media_key, receipt_key);
            assert_eq!(key, intended_dedup);
            assert_eq!(
                db.query_photo_detail("101", "repost")
                    .unwrap()
                    .unwrap()
                    .item
                    .status,
                "pending"
            );

            // The next explicit run may use the new binding. The one confirmed
            // upload must be recovered from SQLite instead of creating another.
            let plan = inspect(dir.path(), &args);
            assert_eq!(plan.albums[0].pending_rows, Some(1));
            assert_eq!(
                plan.albums[0].destination.primary_id.as_deref(),
                Some(primary_after)
            );
            let retry = execute(dir.path(), &args, &db, &media, &backend).unwrap();
            assert_eq!(retry.uploaded, 1);
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
            assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
            assert_eq!(
                backend.added_to_album.lock().unwrap().as_slice(),
                &[(target_after.to_owned(), vec![receipt_key.to_owned()])]
            );
            assert!(backend.removed_items.lock().unwrap().is_empty());
            let uploaded = db.query_photo_detail("101", "repost").unwrap().unwrap();
            assert_eq!(uploaded.item.status, "uploaded");
            assert_eq!(uploaded.media_key.as_deref(), Some(receipt_key));
            assert_eq!(uploaded.dedup_key.as_deref(), Some(key.as_str()));
        }
    }

    #[test]
    fn invalid_persisted_year_ranges_block_inspection_and_engine_writes() {
        for bad_end in [2019, 2023] {
            let (dir, db) = fixture();
            let media = Arc::new(MockMedia::default());
            let backend = Arc::new(MockRpcBackend::default());
            seed(&db, &media, "101", "first", 37);
            db.albums
                .upsert_album_shard(SHARED, 2020, 2022, "early", false)
                .unwrap();
            db.albums
                .upsert_album_shard(SHARED, 2023, 2024, "later", false)
                .unwrap();
            assert!(
                db.albums
                    .upsert_album_shard(SHARED, 2020, bad_end, "early", false)
                    .is_err()
            );
            // Model an inconsistent persisted legacy catalogue, not a production write path.
            let conn = rusqlite::Connection::open(&db.db_path).unwrap();
            assert_eq!(
                conn.execute(
                    "UPDATE album_shards SET end_year=?1 WHERE album_id='early'",
                    [bad_end]
                )
                .unwrap(),
                1
            );
            drop(conn);
            let args = select(Some(SHARED), Some("101"));
            let plan = inspect(dir.path(), &args);
            assert_eq!(plan.albums[0].destination.status, BindingStatus::Ambiguous);
            for op in [
                PlanOperation::Upload,
                PlanOperation::Attach,
                PlanOperation::ReconcileShardMembership,
            ] {
                assert_action(
                    &plan.albums[0],
                    op,
                    true,
                    PlanDecision::Blocked,
                    PlanReason::ConflictingBinding,
                );
            }
            assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
            assert!(backend.checked_album_ids.lock().unwrap().is_empty());
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
            assert!(backend.committed_items.lock().unwrap().is_empty());
            assert!(backend.added_to_album.lock().unwrap().is_empty());
            assert!(backend.removed_items.lock().unwrap().is_empty());
            let pending = db.query_photo_detail("101", "first").unwrap().unwrap();
            assert_eq!(pending.item.status, "pending");
            assert_eq!(pending.item.attempts, 0);
            assert_eq!(
                db.albums.get_album_shards(SHARED).unwrap()[0].end_year,
                bad_end
            );
        }
    }

    #[test]
    fn typed_watch_rejects_inconsistent_attempt_window_and_skip_flags_before_execution() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        for (uid, pid, color) in [("101", "event", 9), ("202", "sibling", 27)] {
            seed(&db, &media, uid, pid, color);
        }
        let args = select(Some(SHARED), None);
        let window = PendingAttemptsByUid::from([(
            "101".to_owned(),
            PendingAttempts {
                max_attempts: 2,
                fresh_posts: HashSet::from(["event".to_owned()]),
            },
        )]);
        for targeted in [false, true] {
            for (skip_discovery, skip_startup_metadata) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                if skip_discovery == targeted && skip_startup_metadata == targeted {
                    continue;
                }
                let options = SyncRunOptions {
                    origin: PlanOrigin::Watch,
                    trigger_name: Some("watch"),
                    pending_attempts_by_uid: targeted.then(|| window.clone()),
                    skip_discovery,
                    skip_startup_metadata,
                    ..Default::default()
                };
                let plan = inspect_sync_plan_with_options(&args, dir.path(), &options);
                assert!(matches!(plan, Err(SyncError::InvalidInput(_))), "{plan:?}");
                let result =
                    execute_with_options(dir.path(), &args, &db, &media, &backend, options);
                assert!(
                    matches!(result, Err(SyncError::InvalidInput(_))),
                    "{result:?}"
                );
            }
        }
        assert_eq!(db.runs.get_recent_runs(10).unwrap(), []);
        for (uid, pid) in [("101", "event"), ("202", "sibling")] {
            let pending = db.query_photo_detail(uid, pid).unwrap().unwrap();
            assert_eq!(pending.item.status, "pending");
            assert_eq!(pending.item.attempts, 0);
            assert!(pending.media_key.is_none());
        }
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.committed_items.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.removed_items.lock().unwrap().is_empty());
    }

    #[test]
    fn inspecting_a_dry_run_is_not_executing_it_or_predicting_new_rows() {
        use w2g_weibo::models::{ImageWallItem, Post};

        let (dir, db) = fixture();
        let mut args = select(Some(SHARED), Some("101"));
        args.dry_run = true;
        let weibo = Arc::new(MockWeibo::default());
        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        let url = "https://wx1.sinaimg.cn/large/discovery.jpg";
        weibo.wall_pages.lock().unwrap().insert(
            "101".into(),
            vec![(
                None,
                vec![ImageWallItem {
                    post_id: "post_discovery".into(),
                    pid_hint: Some("discovery".into()),
                }],
                None,
            )],
        );
        weibo.posts.lock().unwrap().insert(
            "post_discovery".into(),
            Ok(Post {
                id: "post_discovery".into(),
                user_id: "101".into(),
                pic_urls: vec![url.to_owned()],
                ..Default::default()
            }),
        );
        media
            .originals
            .lock()
            .unwrap()
            .insert(url.to_owned(), Ok(Some(make_patterned_jpeg(160, 160, 31))));
        let before = inspect(dir.path(), &args);
        assert!(before.dry_run);
        assert_eq!(before.albums[0].pending_rows, Some(0));
        assert_action(
            &before.albums[0],
            PlanOperation::Discover,
            true,
            PlanDecision::Allowed,
            PlanReason::SelectedSources,
        );
        assert_action(
            &before.albums[0],
            PlanOperation::Upload,
            false,
            PlanDecision::Blocked,
            PlanReason::DryRun,
        );
        assert!(db.query_photo_detail("101", "discovery").unwrap().is_none());

        execute_with_weibo(
            dir.path(),
            &args,
            &db,
            &media,
            &backend,
            SyncRunOptions::default(),
            Arc::clone(&weibo),
        )
        .unwrap();
        assert!(weibo.wall_calls.load(Ordering::SeqCst) > 0);
        assert!(weibo.detail_calls.load(Ordering::SeqCst) > 0);
        let discovered = db.query_photo_detail("101", "discovery").unwrap().unwrap();
        assert_eq!(discovered.item.status, "pending");
        assert!(discovered.media_key.is_none());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        assert_eq!(inspect(dir.path(), &args).albums[0].pending_rows, Some(1));
    }

    #[test]
    fn empty_watch_window_rejects_real_worker_without_touching_unrelated_backlog() {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        seed(&db, &media, "202", "sibling", 45);
        let args = select(None, None);
        for window in [None, Some(PendingAttemptsByUid::new())] {
            let options = SyncRunOptions {
                trigger_name: Some("watch"),
                origin: PlanOrigin::Watch,
                skip_discovery: true,
                skip_startup_metadata: true,
                pending_attempts_by_uid: window,
                ..Default::default()
            };
            let error = execute_with_options(dir.path(), &args, &db, &media, &backend, options)
                .expect_err("a missing or empty Watch event must not become an all-account run");
            assert!(matches!(error, SyncError::InvalidInput(_)), "{error}");
        }
        assert_eq!(db.runs.get_recent_runs(10).unwrap(), []);
        let row = db.query_photo_detail("202", "sibling").unwrap().unwrap();
        assert_eq!(row.item.status, "pending");
        assert_eq!(row.item.attempts, 0);
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());

        // A feed-gap catch-up is a genuine full run, not a standalone event drain.
        let catch_up = inspect_sync_plan_with_options(
            &args,
            dir.path(),
            &SyncRunOptions {
                origin: PlanOrigin::Watch,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            catch_up
                .albums
                .iter()
                .find(|a| a.local_name == SHARED)
                .unwrap()
                .uids,
            ["101", "202"]
        );
        assert!(catch_up.watch_windows.is_none());

        // An ordinary scheduled run does own this row. Zero work above must
        // not be explained by an ineffective fixture.
        let scheduled = inspect_sync_plan(&args, dir.path(), PlanOrigin::Schedule).unwrap();
        assert_eq!(
            scheduled
                .albums
                .iter()
                .find(|a| a.local_name == SHARED)
                .unwrap()
                .pending_rows,
            Some(1)
        );
        let stats = execute_with_options(
            dir.path(),
            &args,
            &db,
            &media,
            &backend,
            SyncRunOptions {
                origin: PlanOrigin::Schedule,
                trigger_name: Some("schedule"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stats.uploaded, 1);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            db.query_photo_detail("202", "sibling")
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );
    }

    #[test]
    fn full_configured_roster_is_not_authority_for_historical_album_owners() {
        let (dir, db) = fixture();
        fs::write(
            dir.path().join("config.toml"),
            POLICY.replace("preserve", "curate"),
        )
        .unwrap();
        // Keep one active-only, one retired-only, and one cross-owner key in
        // the very same still-accessible destination. Binding checks alone
        // cannot distinguish these cases.
        for (uid, pid, key) in [
            ("101", "active", "active-only"),
            ("202", "retired", "retired-only"),
            ("101", "alias-active", "cross-owner"),
            ("202", "alias-retired", "cross-owner"),
        ] {
            let mut post = PostRecord::new(pid);
            post.content = Some(format!("Synthetic caption for {pid}"));
            let record = crate::support::make_uploaded_record(pid, pid, key, key, None, None);
            db.photos
                .record_batch_sync(uid, 1, &[pid.to_owned()], &[record], Some(SHARED), &[post])
                .unwrap();
        }
        db.albums
            .upsert_album_preserving_metadata(None, SHARED, None, vec!["101".into()])
            .unwrap();
        assert_eq!(
            db.albums.album_name_for_uid("202").unwrap().as_deref(),
            Some(SHARED)
        );
        let args = select(None, None);
        let plan = inspect(dir.path(), &args);
        assert_eq!(
            plan.albums
                .iter()
                .find(|a| a.local_name == SHARED)
                .unwrap()
                .uids,
            ["101"]
        );
        assert!(
            plan.albums
                .iter()
                .all(|a| !a.uids.iter().any(|uid| uid == "202"))
        );
        // Discovery legitimately refreshes the selected account profile. PhotoDetail
        // joins that screen name onto every photo; isolate the photo/alias state.
        db.discovery
            .set_user_screen_name("101", "User-101")
            .unwrap();
        let detail = |uid, pid| {
            serde_json::to_vec(&db.query_photo_detail(uid, pid).unwrap().unwrap()).unwrap()
        };
        let untouched = [
            ("202", "retired"),
            ("101", "alias-active"),
            ("202", "alias-retired"),
        ];
        let before = untouched.map(|(uid, pid)| detail(uid, pid));
        let backend = Arc::new(MockRpcBackend::default());
        execute(
            dir.path(),
            &args,
            &db,
            &Arc::new(MockMedia::default()),
            &backend,
        )
        .unwrap();
        let sent = backend.captioned_items.lock().unwrap().clone();
        assert_eq!(
            sent.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            ["active-only"]
        );
        assert!(sent[0].1.contains("Synthetic caption for active"));
        assert_eq!(
            db.query_photo_detail("101", "active")
                .unwrap()
                .unwrap()
                .item
                .caption_status,
            "applied"
        );
        assert_eq!(untouched.map(|(uid, pid)| detail(uid, pid)), before);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
    }
}
