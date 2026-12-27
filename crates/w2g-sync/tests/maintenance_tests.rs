//! Offline tests for headless maintenance services: cover candidates, album covers, sort order,
//! search-and-trash/archive/restore, photo actions, and year-sharded album splits.

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use w2g_core::config::{LoadSettingsArgs, Settings, load_settings_with_albums_and_store};
    use w2g_core::config_profiles::KeywordScope;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::StopEvent;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_db::{ReadOnlyPool, SyncDatabase};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_sync::maint::album_split::{
        RepairRunCtx, count_years, enqueue_drifted_album_repairs, inspect_album_shards,
        plan_album_split_ro, plan_year_ranges, repair_album_now, repair_shard_membership,
        run_pending_repairs, shard_layout_needs_rebalance, split_albums_pass_with_client,
    };
    use w2g_sync::maint::cover_picker::PickerState;
    use w2g_sync::maint::search_trash::{
        MANUAL_ARCHIVE_TRASH_NOTE, archive_to_trash_pass_with_sleep, auto_trash_pass_with_sleep,
        format_trash_note, has_search_targets, restore_trash_pass_with_sleep,
        search_and_archive_pass_with_sleep, search_and_trash_pass_with_sleep,
    };
    use w2g_sync::maint::set_covers::{
        ExactCoverScope, set_covers_with_client, set_covers_with_client_and_progress,
        set_exact_covers_with_client_and_progress,
    };
    use w2g_sync::maint::set_sort_order::set_sort_order_with_client;

    fn temp_settings_and_db(
        dir: &Path,
        albums: Vec<(String, Vec<String>)>,
    ) -> (Settings, Arc<SyncDatabase>) {
        let db_path = dir.join("state.sqlite3");
        let mut settings = Settings::with_defaults(albums, db_path.clone());
        settings.app_home = dir.to_path_buf();
        "auth=mock".clone_into(&mut settings.gp_auth_data);
        settings.screening.enable_aspect_ratio_filter = false;
        let db = Arc::new(SyncDatabase::open(&db_path).expect("open temp db"));
        (settings, db)
    }

    fn make_uploaded_dedup_photo(pid: &str, post_id: &str, dedup_key: &str) -> PhotoRecord {
        let mut pr = PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
        pr.media_key = Some(format!("mk-{pid}"));
        pr.dedup_key = Some(dedup_key.to_owned());
        pr
    }

    #[derive(Clone, Copy)]
    enum CoverTestFailure {
        RpcError,
        NotAccepted,
    }

    type ScriptedBinPage = (Option<&'static str>, Value);

    #[derive(Default)]
    struct MockFeMaintenanceBackend {
        trashed: Mutex<Vec<String>>,
        restored: Mutex<Vec<String>>,
        archived: Mutex<Vec<(Vec<String>, bool)>>,
        set_covers: Mutex<Vec<(String, String, String)>>,
        rebind_after_cover_rpc: Mutex<Option<Arc<SyncDatabase>>>,
        cover_test_failure: Option<CoverTestFailure>,
        scripted_cover_pages: Mutex<std::collections::VecDeque<Value>>,
        reordered: Mutex<Vec<(String, bool)>>,
        after_reorder: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        fail_cover_album: Mutex<Option<String>>,
        fail_restore_on_call: Mutex<Option<usize>>,
        fail_trash_calls: Mutex<bool>,
        trash_calls: AtomicUsize,
        restore_calls: AtomicUsize,
        collection_pages: AtomicUsize,
        cover_collection_reads: Mutex<Vec<String>>,
        auth_fail_cover_album: Mutex<Option<String>>,
        gated_collection_album: Mutex<Option<String>>,
        bin_keys: Mutex<Vec<String>>,
        scripted_bin_pages: Mutex<Option<std::collections::VecDeque<ScriptedBinPage>>>,
        unexpected_bin_reads: AtomicUsize,
        repeat_bin_cursor: bool,
        stop_bin_listing: Mutex<Option<Arc<StopEvent>>>,
        stop_after_restore: Option<Arc<StopEvent>>,
        archive_keys: Mutex<Vec<String>>,
        archive_calls: AtomicUsize,
        expired_archive_login: bool,
        scripted_archive_pages: Mutex<std::collections::VecDeque<Value>>,
        stop_after_archive_list: Mutex<Option<Arc<StopEvent>>>,
        proto_search_dk: Mutex<Option<String>>,
        stop_after_trash: Mutex<Option<Arc<StopEvent>>>,
    }

    impl RpcBackend for MockFeMaintenanceBackend {
        fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }
        fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
            Ok(ScottyTicket::default())
        }
        fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
            Ok(String::new())
        }
        fn commit_uploads(
            &self,
            _: &[CommitItem],
            _: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Ok(Vec::new())
        }
        fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
            Ok(String::new())
        }
        fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
        fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.trash_calls.fetch_add(1, Ordering::Relaxed);
            if *self.fail_trash_calls.lock().unwrap() {
                return Err(RpcError::Other("simulated trash batch error".to_owned()));
            }
            self.trashed
                .lock()
                .unwrap()
                .extend(dedup_keys.iter().cloned());
            if let Some(ref stop) = *self.stop_after_trash.lock().unwrap() {
                stop.set();
            }
            Ok(())
        }
        fn search_items_jspb(&self, args: &Value) -> Result<Value, RpcError> {
            let class_num = args[6].as_i64().unwrap_or(1);
            if class_num == 1 {
                Ok(json!([[["p1", null, null, "dk1"]], Value::Null]))
            } else {
                Ok(json!([[], Value::Null]))
            }
        }
        fn search_items_proto(&self, _: &[u8]) -> Result<Vec<u8>, RpcError> {
            let Some(dk) = self.proto_search_dk.lock().unwrap().clone() else {
                return Ok(Vec::new());
            };
            let mut w = w2g_gphotos::proto::ProtoWriter::new();
            w.write_message(1, |item| item.write_str(4, &dk)).unwrap();
            Ok(w.into_bytes())
        }
        fn get_user_trash_page(&self, cursor: Option<&str>) -> Result<Value, RpcError> {
            if let Some(pages) = self.scripted_bin_pages.lock().unwrap().as_mut() {
                if let Some((expected_cursor, payload)) = pages.pop_front()
                    && cursor == expected_cursor
                {
                    return Ok(payload);
                }
                self.unexpected_bin_reads.fetch_add(1, Ordering::SeqCst);
                return Err(RpcError::Other(format!(
                    "unexpected fixture bin cursor: {cursor:?}"
                )));
            }
            if let Some(stop) = self.stop_bin_listing.lock().unwrap().as_ref() {
                stop.set();
                return Ok(json!([[], "next-page"]));
            }
            let bin = self.bin_keys.lock().unwrap();
            let next_token = self.repeat_bin_cursor.then_some("fixture-repeat");
            if bin.is_empty() {
                Ok(json!([[["p1", null, null, "dk1"]], next_token]))
            } else {
                let items: Vec<Value> = bin
                    .iter()
                    .enumerate()
                    .map(|(i, dk)| json!([format!("p{i}"), null, null, dk]))
                    .collect();
                Ok(json!([items, next_token]))
            }
        }
        fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            let call_num = self.restore_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self
                .fail_restore_on_call
                .lock()
                .unwrap()
                .is_some_and(|n| call_num >= n)
            {
                return Err(RpcError::Other("simulated restore batch error".to_owned()));
            }
            if let Some(stop) = &self.stop_after_restore {
                stop.set();
            }
            self.restored
                .lock()
                .unwrap()
                .extend(dedup_keys.iter().cloned());
            Ok(())
        }
        fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
            self.archived
                .lock()
                .unwrap()
                .push((dedup_keys.to_vec(), is_archived));
            if is_archived {
                let mut arch = self.archive_keys.lock().unwrap();
                for k in dedup_keys {
                    if !arch.contains(k) {
                        arch.push(k.clone());
                    }
                }
            }
            Ok(())
        }
        fn get_user_archive_page(&self, _: Option<&str>, _: usize) -> Result<Value, RpcError> {
            self.archive_calls.fetch_add(1, Ordering::Relaxed);
            if self.expired_archive_login {
                return Err(RpcError::GoogleAuthExpired {
                    message: "fixture Archive login expired".to_owned(),
                    status_code: Some(401),
                });
            }
            if let Some(stop) = self.stop_after_archive_list.lock().unwrap().as_ref() {
                stop.set();
            }
            let scripted = self.scripted_archive_pages.lock().unwrap().pop_front();
            if let Some(page) = scripted {
                return Ok(page);
            }
            let arch = self.archive_keys.lock().unwrap();
            if arch.is_empty() {
                Ok(json!([]))
            } else {
                let items: Vec<Value> = arch
                    .iter()
                    .enumerate()
                    .map(|(i, dk)| json!([format!("a{i}"), null, 1000, dk]))
                    .collect();
                Ok(json!([items, Value::Null, "1000"]))
            }
        }
        fn get_collection_page(&self, album_id: &str, _: &str) -> Result<Value, RpcError> {
            self.collection_pages.fetch_add(1, Ordering::SeqCst);
            self.cover_collection_reads
                .lock()
                .unwrap()
                .push(album_id.to_owned());
            let scripted_page = self.scripted_cover_pages.lock().unwrap().pop_front();
            if let Some(page) = scripted_page {
                return Ok(page);
            }
            if self.gated_collection_album.lock().unwrap().as_deref() == Some(album_id) {
                // Deterministic latch: hold this album's scan until the other
                // workers have recorded their set-cover calls (30 s safety cap).
                let waited = std::time::Instant::now();
                while self.set_covers.lock().unwrap().len() < 2
                    && waited.elapsed() < std::time::Duration::from_secs(30)
                {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            let current_cover = self
                .set_covers
                .lock()
                .unwrap()
                .iter()
                .rfind(|(aid, _, _)| aid == album_id)
                .map_or_else(|| "other-cover".to_owned(), |(_, pid, _)| pid.clone());
            let mut info = vec![Value::Null; 41];
            info[40] = json!(current_cover);
            Ok(json!([
                null,
                [["mk1", ["https://lh3/cover"], "100", "dk1"]],
                null,
                info
            ]))
        }
        fn set_collection_cover(
            &self,
            album_id: &str,
            _: &str,
            photo_id: &str,
            dedup_key: &str,
        ) -> Result<Value, RpcError> {
            if self.auth_fail_cover_album.lock().unwrap().as_deref() == Some(album_id) {
                return Err(RpcError::GoogleAuthExpired {
                    message: "mock auth expired".to_owned(),
                    status_code: Some(401),
                });
            }
            if self.fail_cover_album.lock().unwrap().as_deref() == Some(album_id) {
                return Err(RpcError::Other("simulated album cover failure".to_owned()));
            }
            let rebind = self.rebind_after_cover_rpc.lock().unwrap().take();
            if let Some(db) = rebind {
                db.albums
                    .set_album_id(EXACT_COVER_MAIN, "replacement-primary")
                    .map_err(|err| RpcError::Other(err.to_string()))?;
            }
            match self.cover_test_failure {
                Some(CoverTestFailure::RpcError) => Err(RpcError::Other(
                    "simulated cover response failure".to_owned(),
                )),
                Some(CoverTestFailure::NotAccepted) => Ok(Value::Null),
                None => {
                    self.set_covers.lock().unwrap().push((
                        album_id.to_owned(),
                        photo_id.to_owned(),
                        dedup_key.to_owned(),
                    ));
                    Ok(json!([]))
                }
            }
        }
        fn reorder_collection_by_timestamp(
            &self,
            album_id: &str,
            descending: bool,
        ) -> Result<Value, RpcError> {
            self.reordered
                .lock()
                .unwrap()
                .push((album_id.to_owned(), descending));
            let after_reorder = self.after_reorder.lock().unwrap().take();
            if let Some(after_reorder) = after_reorder {
                after_reorder();
            }
            Ok(json!([]))
        }
    }

    #[test]
    fn set_sort_order_retries_the_replacement_after_a_binding_changes_during_rpc() {
        for is_shard in [false, true] {
            let dir = TempDir::new().unwrap();
            let (_, db) = temp_settings_and_db(dir.path(), vec![]);
            let album = "Sort fixture";
            if is_shard {
                db.albums.set_album_id(album, "primary").unwrap();
                db.albums.mark_sorted(album).unwrap();
            }
            let set_binding = move |db: &SyncDatabase, id: &str| {
                if is_shard {
                    db.albums.upsert_album_shard(album, 2015, 2020, id, false)
                } else {
                    db.albums.set_album_id(album, id)
                }
                .unwrap();
            };
            set_binding(&db, "original");

            let backend = Arc::new(MockFeMaintenanceBackend::default());
            let peer = Arc::clone(&db);
            *backend.after_reorder.lock().unwrap() =
                Some(Box::new(move || set_binding(&peer, "replacement")));
            let gp = mock_gp_client(&backend);
            let run = || set_sort_order_with_client(&db.db_path, &[], false, Some(&gp), "", false);
            let first = run().unwrap();
            let retry = run().unwrap();
            let settled = run().unwrap();

            assert_eq!(
                *backend.reordered.lock().unwrap(),
                [
                    ("original".to_owned(), true),
                    ("replacement".to_owned(), true)
                ],
                "the replacement must not inherit the previous binding's success"
            );
            assert!(first.has_failures());
            assert_eq!(first.updated, Vec::<String>::new());
            assert_eq!(first.failed.len(), 1);
            assert_eq!(retry.updated, first.failed);
            assert!(!retry.has_failures());
            assert_eq!(settled.targets, Vec::<(String, String)>::new());
            assert!(!settled.has_failures());
        }
    }

    #[test]
    fn set_covers_resolves_shard_picks_to_shard_albums() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        let db_path = db.db_path.clone();

        db.albums.set_album_id("Sharded", "gp-primary").unwrap();
        db.albums
            .upsert_album_shard("Sharded", 2015, 2020, "gp-shard-2015", false)
            .unwrap();

        let taken_ts =
            w2g_core::datetime::display_year_start_unix_secs(2018).unwrap() as f64 + 100.0;
        let mut rec = PhotoRecord::new("pid-shard", "p-shard", PhotoStatus::Uploaded);
        rec.taken_ts = Some(taken_ts);
        rec.media_key = Some("mk-shard".to_owned());
        rec.dedup_key = Some("dk-shard".to_owned());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["p-shard".to_owned()],
                &[rec],
                Some("Sharded"),
                &[PostRecord::new("p-shard")],
            )
            .unwrap();
        let picked = db
            .albums
            .set_cover_pick("u1", "pid-shard")
            .unwrap()
            .expect("pick shard target");
        assert_eq!(picked.start_year, 2015);
        drop(db);

        let dry = set_covers_with_client(&db_path, &[], true, None, "", false).unwrap();
        assert_eq!(dry.planned.len(), 1);
        assert_eq!(dry.planned[0].album_name, "Sharded 2015–2020");
        assert_eq!(dry.planned[0].album_id, "gp-shard-2015");
        assert_eq!(dry.planned[0].logical_album, "Sharded");
        assert!(!dry.planned[0].primary);
        assert_eq!(dry.unresolved, Vec::<String>::new());

        let scoped =
            set_covers_with_client(&db_path, &["Sharded".to_owned()], true, None, "", false)
                .unwrap();
        assert_eq!(scoped.planned.len(), 1);
        assert_eq!(scoped.planned[0].album_id, "gp-shard-2015");
    }

    #[test]
    fn headless_maintenance_dry_runs_live_mocks_and_helpers() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        let db_path = db.db_path.clone();

        db.albums.set_album_id("Alb", "aid-1").unwrap();
        let mut rec = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
        rec.media_key = Some("mk1".to_owned());
        rec.dedup_key = Some("dk1".to_owned());
        rec.filename = Some("u1-pp1-i01.jpg".to_owned());
        rec.photo_score = 91.0;
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["p1".to_owned()],
                &[rec],
                Some("Alb"),
                &[PostRecord::new("p1")],
            )
            .unwrap();
        db.albums.set_cover_pick("u1", "pid1").unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        let cover_dry = set_covers_with_client(&db_path, &[], true, Some(&gp), "", false).unwrap();
        assert_eq!(cover_dry.planned.len(), 1);
        assert_eq!(cover_dry.unresolved.len(), 0);
        assert!(!cover_dry.has_failures());

        let no_match =
            set_covers_with_client(&db_path, &["Other".to_owned()], true, Some(&gp), "", false)
                .unwrap();
        assert!(no_match.no_matching_albums);
        assert!(no_match.has_failures());

        let cover_live =
            set_covers_with_client(&db_path, &["Alb".to_owned()], false, Some(&gp), "", false)
                .unwrap();
        assert_eq!(cover_live.applied.len(), 1);
        assert_eq!(
            *backend.set_covers.lock().unwrap(),
            vec![("aid-1".to_owned(), "mk1".to_owned(), "dk1".to_owned())]
        );

        let sort_dry = set_sort_order_with_client(
            &db_path,
            &["Alb,NoSuch".to_owned()],
            true,
            Some(&gp),
            "",
            false,
        )
        .unwrap();
        assert_eq!(
            sort_dry.targets,
            vec![("Alb".to_owned(), "aid-1".to_owned())]
        );
        assert_eq!(sort_dry.missing_album_ids, vec!["NoSuch".to_owned()]);
        assert!(sort_dry.has_failures());

        let sort_live =
            set_sort_order_with_client(&db_path, &["Alb".to_owned()], false, Some(&gp), "", false)
                .unwrap();
        assert_eq!(sort_live.updated, vec!["Alb".to_owned()]);
        assert_eq!(
            *backend.reordered.lock().unwrap(),
            vec![("aid-1".to_owned(), true)]
        );

        assert_eq!(format_trash_note("receipt"), "search:receipt");
        assert!(!has_search_targets(&settings));
        let empty_trash =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
                .unwrap();
        assert_eq!(empty_trash.sources_checked, 0);

        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        let trashed_sum =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
                .unwrap();
        assert_eq!(trashed_sum.matched, 1);
        assert_eq!(trashed_sum.trashed, 1);
        assert_eq!(*backend.trashed.lock().unwrap(), vec!["dk1".to_owned()]);

        let restored = restore_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            "poster",
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(restored, 1);
        assert_eq!(*backend.restored.lock().unwrap(), vec!["dk1".to_owned()]);
    }

    #[test]
    fn set_covers_continues_on_non_auth_error_and_restore_commits_per_batch() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        let db_path = db.db_path.clone();

        db.albums.set_album_id("AlbFail", "aid-fail").unwrap();
        db.albums.set_album_id("AlbOk", "aid-ok").unwrap();
        let mut r_fail = PhotoRecord::new("pid-fail", "p-fail", PhotoStatus::Uploaded);
        r_fail.media_key = Some("mk1".to_owned());
        r_fail.dedup_key = Some("dk1".to_owned());
        r_fail.photo_score = 80.0;
        let mut r_ok = PhotoRecord::new("pid-ok", "p-ok", PhotoStatus::Uploaded);
        r_ok.media_key = Some("mk1".to_owned());
        r_ok.dedup_key = Some("dk1".to_owned());
        r_ok.photo_score = 85.0;
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["p-fail".to_owned()],
                &[r_fail],
                Some("AlbFail"),
                &[PostRecord::new("p-fail")],
            )
            .unwrap();
        db.photos
            .record_batch_sync(
                "u2",
                1,
                &["p-ok".to_owned()],
                &[r_ok],
                Some("AlbOk"),
                &[PostRecord::new("p-ok")],
            )
            .unwrap();

        let mut trashed_map = HashMap::new();
        let mut bin_keys = Vec::new();
        let mut posts = Vec::new();
        let mut photos = Vec::new();
        let mut pids = Vec::new();
        for i in 0..52 {
            let pid = format!("t-pid-{i}");
            let post_id = format!("t-post-{i}");
            let dk = format!("t-dk-{i}");
            let mut pr = PhotoRecord::new(&pid, &post_id, PhotoStatus::Uploaded);
            pr.dedup_key = Some(dk.clone());
            trashed_map.insert(dk.clone(), "search:undo-kw".to_owned());
            bin_keys.push(dk);
            pids.push(post_id.clone());
            posts.push(PostRecord::new(&post_id));
            photos.push(pr);
        }
        db.photos
            .record_batch_sync("u2", 1, &pids, &photos, Some("AlbOk"), &posts)
            .unwrap();
        assert_eq!(
            db.photos.mark_trashed_by_dedup_keys(&trashed_map).unwrap(),
            52
        );
        db.albums.set_cover_pick("u1", "pid-fail").unwrap();
        db.albums.set_cover_pick("u2", "pid-ok").unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend {
            fail_cover_album: Mutex::new(Some("aid-fail".to_owned())),
            fail_restore_on_call: Mutex::new(Some(2)),
            bin_keys: Mutex::new(bin_keys),
            ..MockFeMaintenanceBackend::default()
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        let cover_res = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
        assert_eq!(cover_res.applied.len(), 1);
        assert_eq!(cover_res.applied[0].album_name, "AlbOk");
        assert_eq!(cover_res.failed, vec!["AlbFail".to_owned()]);

        let restore_err = restore_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            "undo-kw",
            false,
            None,
            false,
        );
        assert!(restore_err.is_err());

        let db_check = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        let remaining = db_check
            .trashed_dedup_keys_with_note("search:undo-kw")
            .unwrap();
        // Batch 1 (50 items) committed before batch 2 (2 items) failed remotely.
        assert_eq!(remaining.len(), 2);
        assert_eq!(backend.restored.lock().unwrap().len(), 50);
        drop(db_check);
        check_partial_restore_retry(&settings, &gp, &backend, remaining);
    }

    fn check_partial_restore_retry(
        settings: &Settings,
        gp: &GPhotosClient,
        backend: &MockFeMaintenanceBackend,
        mut remaining: Vec<String>,
    ) {
        let first_batch = backend.restored.lock().unwrap().clone();
        let mut pending = backend.bin_keys.lock().unwrap().clone();
        pending.retain(|key| !first_batch.contains(key));
        pending.sort_unstable();
        remaining.sort_unstable();
        assert_eq!(remaining, pending);

        // Keep the stale bin listing intact: only local state excludes the
        // successfully persisted first batch from this retry.
        let before_retry = backend.restore_calls.load(Ordering::SeqCst);
        *backend.fail_restore_on_call.lock().unwrap() = None;
        assert_eq!(
            restore_test_source(settings, gp, "undo-kw", false).unwrap(),
            2
        );
        assert_eq!(
            backend.restore_calls.load(Ordering::SeqCst),
            before_retry + 1
        );
        let mut expected = first_batch;
        expected.extend(remaining);
        assert_eq!(*backend.restored.lock().unwrap(), expected);

        let db_check = w2g_db::ReadOnlyDb::open(&settings.db_path).unwrap();
        assert_eq!(
            db_check
                .trashed_dedup_keys_with_note("search:undo-kw")
                .unwrap(),
            Vec::<String>::new()
        );
        for key in &expected {
            assert!(
                db_check.has_uploaded_dedup_key(key).unwrap(),
                "restored key {key} must remain locally uploaded"
            );
        }
    }

    #[test]
    fn interrupted_restore_preserves_committed_rows_and_retries_only_unfinished_keys() {
        use w2g_sync::maint::search_trash::restore_trash_sources_pass_with_sleep;

        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let keys: Vec<_> = (0..51).map(|i| format!("restore-{i:02}")).collect();
        for key in &keys {
            record_budget_fixture(&db, key, key);
        }
        let notes = keys
            .iter()
            .map(|key| (key.clone(), "search:undo".to_owned()))
            .collect();
        assert_eq!(db.photos.mark_trashed_by_dedup_keys(&notes).unwrap(), 51);
        drop(db);

        let stop = Arc::new(StopEvent::new());
        let backend = Arc::new(MockFeMaintenanceBackend {
            bin_keys: Mutex::new(keys.clone()),
            stop_after_restore: Some(Arc::clone(&stop)),
            ..MockFeMaintenanceBackend::default()
        });
        let gp = mock_gp_client(&backend);
        let sources = ["search:undo".to_owned()];
        let run = || {
            restore_trash_sources_pass_with_sleep(
                &settings.gp_auth_data,
                &settings.db_path,
                Some(&gp),
                &sources,
                false,
                Some(&stop),
                false,
            )
        };
        let ro = w2g_db::ReadOnlyDb::open(&settings.db_path).unwrap();
        let pending = || ro.trashed_dedup_keys_with_note("search:undo").unwrap();

        *backend.bin_keys.lock().unwrap() = vec!["unrelated".to_owned()];
        assert_eq!(
            run().unwrap(),
            0,
            "completed bin scan with no matching keys"
        );
        *backend.bin_keys.lock().unwrap() = keys.clone();
        stop.set();
        let before_listing = run();
        stop.clear();
        *backend.stop_bin_listing.lock().unwrap() = Some(Arc::clone(&stop));
        let during_listing = run();
        assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 0);
        assert_eq!(pending(), keys);

        stop.clear();
        *backend.stop_bin_listing.lock().unwrap() = None;
        let partial = run();
        assert_eq!(backend.restored.lock().unwrap().as_slice(), &keys[..50]);
        assert_eq!(pending().as_slice(), &keys[50..]);
        assert!(
            matches!(
                &partial,
                Err(w2g_sync::maint::MaintError::RestoreApplyInterrupted { persisted: 50 })
            ),
            "{partial:?}"
        );
        assert!(matches!(
            before_listing,
            Err(w2g_sync::maint::MaintError::RestoreStoppedBeforeApply)
        ));
        assert!(matches!(
            during_listing,
            Err(w2g_sync::maint::MaintError::RestoreStoppedBeforeApply)
        ));

        // The fake bin remains stale and Stop fires again on the final successful batch.
        stop.clear();
        assert_eq!(run().unwrap(), 1);
        assert!(stop.is_set());
        assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 2);
        assert_eq!(*backend.restored.lock().unwrap(), keys);
        assert_eq!(pending(), Vec::<String>::new());
        for key in &keys {
            assert!(ro.has_uploaded_dedup_key(key).unwrap());
        }

        stop.clear();
        assert_eq!(run().unwrap(), 0);
        assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 2);
    }

    fn seed_cover_pick(
        dir: &Path,
        album: &str,
        album_id: &str,
        uid: &str,
        pid: &str,
        post_id: &str,
        dedup: Option<&str>,
    ) -> std::path::PathBuf {
        let (_, db) = temp_settings_and_db(dir, vec![]);
        db.albums.set_album_id(album, album_id).unwrap();
        let mut rec = PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
        rec.media_key = Some("mk1".to_owned());
        rec.dedup_key = dedup.map(ToOwned::to_owned);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[post_id.to_owned()],
                &[rec],
                Some(album),
                &[PostRecord::new(post_id)],
            )
            .unwrap();
        db.albums.set_cover_pick(uid, pid).unwrap();
        let db_path = db.db_path.clone();
        drop(db);
        db_path
    }

    fn find_cover_pick(db_path: &Path, pid: &str) -> w2g_db::AlbumCoverRecord {
        let db = SyncDatabase::open(db_path).unwrap();
        let record = db
            .albums
            .list_covers(None)
            .unwrap()
            .into_iter()
            .find(|row| row.pid == pid)
            .expect("seeded cover pick");
        drop(db);
        record
    }

    fn mock_gp_client(backend: &Arc<MockFeMaintenanceBackend>) -> GPhotosClient {
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(backend);
        GPhotosClient::with_backend("auth=mock", dyn_backend)
    }

    const EXACT_COVER_MAIN: &str = "Fixture Album 2026";
    const EXACT_COVER_OTHER: &str = "Fixture Album";

    fn seed_exact_cover_fixture(dir: &Path) -> (Arc<SyncDatabase>, ExactCoverScope) {
        let (_, db) = temp_settings_and_db(dir, vec![]);
        let main = EXACT_COVER_MAIN;
        let other = EXACT_COVER_OTHER;
        for (name, uid, id) in [
            (main, "123456", "selected-primary"),
            (other, "123457", "other-primary"),
        ] {
            db.albums
                .upsert_album_preserving_metadata(None, name, None, vec![uid.to_owned()])
                .unwrap();
            db.albums.set_album_id(name, id).unwrap();
        }
        let selected_num = db.albums.album_num_for_name(main).unwrap().unwrap();
        let chosen = ExactCoverScope::LogicalAlbum {
            name: main.to_owned(),
            album_num: selected_num,
        };
        db.albums
            .upsert_album_shard(main, 2018, 2018, "selected-shard", false)
            .unwrap();
        // This colliding display title appears after the UI selected the primary.
        db.albums
            .upsert_album_shard(other, 2026, 2026, "other-shard", false)
            .unwrap();
        for (name, uid, pid, post, year) in [
            (main, "123456", "selected-photo", "p1", 2025),
            (main, "123456", "selected-shard-photo", "p2", 2018),
            (other, "123457", "other-shard-photo", "p3", 2026),
        ] {
            let mut photo = make_uploaded_dedup_photo(pid, post, "dk1");
            photo.taken_ts =
                Some(w2g_core::datetime::display_year_start_unix_secs(year).unwrap() as f64 + 60.0);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[post.to_owned()],
                    &[photo],
                    Some(name),
                    &[PostRecord::new(post)],
                )
                .unwrap();
            assert!(db.albums.set_cover_pick(uid, pid).unwrap().is_some());
        }
        (db, chosen)
    }

    fn cover_plan_ids(summary: &w2g_sync::maint::set_covers::SetCoversSummary) -> Vec<String> {
        let mut ids = summary
            .planned
            .iter()
            .map(|item| item.album_id.clone())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn exact_cover_apply_ignores_the_other_albums_colliding_shard() {
        let dir = TempDir::new().unwrap();
        let (db, chosen) = seed_exact_cover_fixture(dir.path());
        let main = EXACT_COVER_MAIN;
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let client = mock_gp_client(&backend);
        let legacy = set_covers_with_client(
            &db.db_path,
            &[main.to_owned()],
            true,
            Some(&client),
            "",
            false,
        )
        .unwrap();
        assert_eq!(
            cover_plan_ids(&legacy),
            ["other-shard", "selected-primary", "selected-shard"]
        );

        let run = |scope, dry_run| {
            set_exact_covers_with_client_and_progress(
                &db.db_path,
                scope,
                dry_run,
                Some(&client),
                "",
                false,
                None,
                true,
                None,
            )
        };
        let dry_run = run(&chosen, true).unwrap();
        assert_eq!(
            cover_plan_ids(&dry_run),
            ["selected-primary", "selected-shard"]
        );
        assert!(backend.set_covers.lock().unwrap().is_empty());
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);

        let apply = run(&chosen, false).unwrap();
        assert_eq!(cover_plan_ids(&apply), cover_plan_ids(&dry_run));
        assert_eq!(apply.applied.len(), 2);
        let mut mutated = backend
            .set_covers
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _, _)| id.clone())
            .collect::<Vec<_>>();
        mutated.sort_unstable();
        assert_eq!(mutated, ["selected-primary", "selected-shard"]);
        let mut read_ids = backend.cover_collection_reads.lock().unwrap().clone();
        read_ids.sort_unstable();
        read_ids.dedup();
        assert_eq!(read_ids, ["selected-primary", "selected-shard"]);
        let other_pick = find_cover_pick(&db.db_path, "other-shard-photo");
        assert_ne!(
            other_pick.status("other-shard"),
            w2g_db::CoverPickStatus::Applied
        );

        let pages_after_apply = backend.collection_pages.load(Ordering::SeqCst);
        let retry = set_exact_covers_with_client_and_progress(
            &db.db_path,
            &chosen,
            false,
            Some(&client),
            "",
            false,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(cover_plan_ids(&retry), cover_plan_ids(&apply));
        assert_eq!(retry.skipped.len(), 2);
        assert_eq!(retry.applied, Vec::new());
        assert_eq!(backend.set_covers.lock().unwrap().len(), 2);
        assert_eq!(
            backend.collection_pages.load(Ordering::SeqCst),
            pages_after_apply
        );
    }

    #[test]
    fn exact_cover_collection_blocks_stale_unbound_and_shared_slots() {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        let main = EXACT_COVER_MAIN;
        let other = EXACT_COVER_OTHER;
        let selected_num = db.albums.album_num_for_name(main).unwrap().unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let client = mock_gp_client(&backend);
        let run = |scope, dry_run| {
            set_exact_covers_with_client_and_progress(
                &db.db_path,
                scope,
                dry_run,
                Some(&client),
                "",
                false,
                None,
                true,
                None,
            )
        };
        let slot = ExactCoverScope::Collection {
            name: main.to_owned(),
            album_num: selected_num,
            start_year: 2018,
        };
        assert_eq!(
            cover_plan_ids(&run(&slot, true).unwrap()),
            ["selected-shard"]
        );
        assert_eq!(
            cover_plan_ids(&run(&slot, false).unwrap()),
            ["selected-shard"]
        );
        assert_eq!(backend.set_covers.lock().unwrap()[0].0, "selected-shard");
        assert_eq!(backend.set_covers.lock().unwrap().len(), 1);
        assert!(
            backend
                .cover_collection_reads
                .lock()
                .unwrap()
                .iter()
                .all(|id| id == "selected-shard")
        );

        backend.set_covers.lock().unwrap().clear();
        let pages = backend.collection_pages.load(Ordering::SeqCst);
        let stale = ExactCoverScope::LogicalAlbum {
            name: main.to_owned(),
            album_num: db.albums.album_num_for_name(other).unwrap().unwrap(),
        };
        assert!(run(&stale, false).is_err());
        // Old state can contain a shared ID even when display titles differ.
        db.albums
            .upsert_album_shard(other, 2026, 2026, "selected-shard", false)
            .unwrap();
        assert!(run(&slot, false).is_err());
        assert!(run(&slot, true).is_err());
        db.albums.set_album_id(main, "").unwrap();
        let unbound = ExactCoverScope::Collection {
            name: main.to_owned(),
            album_num: selected_num,
            start_year: i32::MIN,
        };
        assert!(run(&unbound, false).is_err());
        assert!(backend.set_covers.lock().unwrap().is_empty());
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), pages);
    }

    fn pin_primary_cover(db: &SyncDatabase) -> ExactCoverScope {
        let (_, slot) = ReadOnlyPool::with_actor(&db.db_path, "test-loupe-cover")
            .query_photo_detail_with_cover_slot("123456", "selected-photo")
            .unwrap()
            .unwrap();
        let slot = slot.unwrap();
        assert_eq!(slot.album_id, "selected-primary");
        let (target, _) = PickerState::new(db.db_path.clone())
            .pick_cover_target_if_current_blocking("123456", "selected-photo", slot.key)
            .unwrap();
        ExactCoverScope::Pinned {
            name: target.logical_album,
            title: target.title,
            album_id: slot.album_id,
            pick: Box::new(target.record),
        }
    }

    fn run_cover_apply(
        db: &SyncDatabase,
        scope: &ExactCoverScope,
        backend: &Arc<MockFeMaintenanceBackend>,
    ) -> Result<w2g_sync::maint::set_covers::SetCoversSummary, w2g_sync::maint::error::MaintError>
    {
        let client = mock_gp_client(backend);
        set_exact_covers_with_client_and_progress(
            &db.db_path,
            scope,
            false,
            Some(&client),
            "",
            false,
            None,
            false,
            None,
        )
    }

    #[test]
    fn stale_pinned_cover_never_sends_an_rpc_for_replaced_pick_or_binding() {
        enum StaleCover {
            Pick,
            Binding,
            SharedBinding,
        }
        for case in [
            StaleCover::Pick,
            StaleCover::Binding,
            StaleCover::SharedBinding,
        ] {
            let dir = TempDir::new().unwrap();
            let (db, _) = seed_exact_cover_fixture(dir.path());
            let scope = pin_primary_cover(&db);
            match case {
                StaleCover::Binding => db
                    .albums
                    .set_album_id(EXACT_COVER_MAIN, "replacement-primary")
                    .unwrap(),
                StaleCover::SharedBinding => db
                    .albums
                    .set_album_id(EXACT_COVER_OTHER, "selected-primary")
                    .unwrap(),
                StaleCover::Pick => {
                    let photo = make_uploaded_dedup_photo("new-primary-photo", "p4", "new-key");
                    db.photos
                        .record_batch_sync(
                            "123456",
                            1,
                            &["p4"],
                            &[photo],
                            Some(EXACT_COVER_MAIN),
                            &[PostRecord::new("p4")],
                        )
                        .unwrap();
                    let new_pick = db
                        .albums
                        .set_cover_pick("123456", "new-primary-photo")
                        .unwrap()
                        .unwrap();
                    assert_eq!(new_pick.start_year, i32::MIN);
                }
            }
            let before = db.albums.list_covers(None).unwrap();
            let backend = Arc::new(MockFeMaintenanceBackend::default());
            let error = run_cover_apply(&db, &scope, &backend).unwrap_err();
            assert!(error.to_string().contains("No cover update was sent"));
            assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
            assert!(backend.set_covers.lock().unwrap().is_empty());
            assert_eq!(db.albums.list_covers(None).unwrap(), before);
        }
    }

    fn scripted_cover_page(photo_id: &str, key: &str, next: Option<&str>) -> Value {
        let mut info = vec![Value::Null; 41];
        info[40] = json!("other-cover");
        json!([
            null,
            [[photo_id, ["https://lh3/cover"], "100", key]],
            next,
            info
        ])
    }

    #[test]
    fn pinned_cover_rejects_wrong_dedup_with_matching_id_but_manual_keeps_fallback() {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        let scope = pin_primary_cover(&db);
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let misleading = scripted_cover_page("mk-selected-photo", "dk-other", None);
        backend
            .scripted_cover_pages
            .lock()
            .unwrap()
            .push_back(misleading.clone());
        let summary = run_cover_apply(&db, &scope, &backend).unwrap();
        assert!(summary.has_failures());
        assert_eq!(summary.applied.len(), 0);
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 1);
        assert!(backend.set_covers.lock().unwrap().is_empty());

        // Explicit Apply still supports the old fallback to the collection photo ID.
        backend
            .scripted_cover_pages
            .lock()
            .unwrap()
            .push_back(misleading);
        let manual = ExactCoverScope::Collection {
            name: EXACT_COVER_MAIN.to_owned(),
            album_num: db
                .albums
                .album_num_for_name(EXACT_COVER_MAIN)
                .unwrap()
                .unwrap(),
            start_year: i32::MIN,
        };
        assert_eq!(
            run_cover_apply(&db, &manual, &backend)
                .unwrap()
                .applied
                .len(),
            1
        );
        let calls = backend.set_covers.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "mk-selected-photo");
        assert_eq!(calls[0].2, "dk-other");
    }

    #[test]
    fn pinned_cover_looks_past_a_wrong_dedup_id_to_a_later_approved_match() {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        let scope = pin_primary_cover(&db);
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        backend.scripted_cover_pages.lock().unwrap().extend([
            scripted_cover_page("mk-selected-photo", "dk-other", Some("page-two")),
            scripted_cover_page("approved-on-next-page", "dk1", None),
        ]);
        let summary = run_cover_apply(&db, &scope, &backend).unwrap();
        assert_eq!(summary.applied.len(), 1);
        assert!(backend.collection_pages.load(Ordering::SeqCst) >= 2);
        let calls = backend.set_covers.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "selected-primary");
        assert_eq!(calls[0].1, "approved-on-next-page");
        assert_eq!(calls[0].2, "dk1");
    }

    fn seed_pinned_metadata_collision(db: &SyncDatabase) {
        db.albums
            .upsert_album_preserving_metadata(
                None,
                EXACT_COVER_MAIN,
                None,
                vec!["123450".to_owned(), "123456".to_owned()],
            )
            .unwrap();
        for (uid, pid, filename, score, key) in [
            (
                "123450",
                "000-colliding-photo",
                "wrong.jpg",
                3.0,
                "dk-other",
            ),
            ("123450", "selected-photo", "wrong-uid.jpg", 2.0, "dk-other"),
            ("123456", "selected-photo", "approved.jpg", 8.0, "dk1"),
        ] {
            let mut photo = make_uploaded_dedup_photo(pid, "p4", key);
            photo.filename = Some(filename.to_owned());
            photo.media_key = Some("mk-selected-photo".to_owned());
            photo.photo_score = score;
            photo.taken_ts =
                Some(w2g_core::datetime::display_year_start_unix_secs(2025).unwrap() as f64 + 60.0);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &["p4"],
                    &[photo],
                    Some(EXACT_COVER_MAIN),
                    &[PostRecord::new("p4")],
                )
                .unwrap();
        }
    }

    #[test]
    fn pinned_cover_applies_only_the_approved_photo_and_physical_destination() {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        seed_pinned_metadata_collision(&db);
        let scope = pin_primary_cover(&db);
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let summary = run_cover_apply(&db, &scope, &backend).unwrap();
        assert_eq!(summary.applied.len(), 1);
        assert_eq!(summary.applied[0].pid, "selected-photo");
        assert_eq!(summary.applied[0].filename, "approved.jpg");
        assert!((summary.applied[0].photo_score - 8.0).abs() < f64::EPSILON);
        assert_eq!(
            *backend.set_covers.lock().unwrap(),
            [(
                "selected-primary".to_owned(),
                "mk1".to_owned(),
                "dk1".to_owned()
            )]
        );
        let pick = find_cover_pick(&db.db_path, "selected-photo");
        assert_eq!(pick.applied_cover_id.as_deref(), Some("mk1"));
        assert_eq!(pick.applied_album_id.as_deref(), Some("selected-primary"));
    }

    #[test]
    fn pinned_cover_does_not_stamp_a_late_rebinding_after_the_approved_rpc() {
        for failure in [
            None,
            Some(CoverTestFailure::RpcError),
            Some(CoverTestFailure::NotAccepted),
        ] {
            let dir = TempDir::new().unwrap();
            let (db, _) = seed_exact_cover_fixture(dir.path());
            let scope = pin_primary_cover(&db);
            let backend = Arc::new(MockFeMaintenanceBackend {
                cover_test_failure: failure,
                ..Default::default()
            });
            *backend.rebind_after_cover_rpc.lock().unwrap() = Some(Arc::clone(&db));
            let summary = run_cover_apply(&db, &scope, &backend).unwrap();
            assert!(summary.has_failures());
            assert_eq!(summary.applied.len(), 0);
            assert!(backend.rebind_after_cover_rpc.lock().unwrap().is_none());
            let calls = backend.set_covers.lock().unwrap();
            if failure.is_none() {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].0, "selected-primary");
            } else {
                assert!(calls.is_empty());
            }
            assert_eq!(
                db.albums.get_album_id(EXACT_COVER_MAIN).unwrap().as_deref(),
                Some("replacement-primary")
            );
            let pick = find_cover_pick(&db.db_path, "selected-photo");
            assert!(pick.applied_album_id.is_none());
            assert!(pick.applied_cover_id.is_none());
            assert!(pick.last_error.is_none());
        }
    }

    #[test]
    fn set_covers_skips_applied_pick_without_rpc_and_force_reapplies() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));
        let snapshot = find_cover_pick(&db_path, "pid1");
        let db = SyncDatabase::open(&db_path).unwrap();
        assert!(
            db.albums
                .mark_cover_applied(&snapshot, "aid-1", "mk1")
                .unwrap()
        );
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);

        let dry = set_covers_with_client(&db_path, &[], true, Some(&gp), "", false).unwrap();
        assert_eq!(dry.planned.len(), 1);
        assert_eq!(dry.skipped.len(), 1);
        assert!(!dry.has_failures());

        let skipped_run =
            set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
        assert_eq!(skipped_run.planned.len(), 1);
        assert_eq!(skipped_run.applied.len(), 0);
        assert_eq!(skipped_run.skipped.len(), 1);
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
        assert!(backend.set_covers.lock().unwrap().is_empty());

        let progress_log: Arc<Mutex<Vec<(usize, usize, String)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&progress_log);
        let progress: &(dyn Fn(usize, usize, &str) + Send + Sync) =
            &move |done: usize, total: usize, album: &str| {
                sink.lock().unwrap().push((done, total, album.to_owned()));
            };
        let forced = set_covers_with_client_and_progress(
            &db_path,
            &[],
            false,
            Some(&gp),
            "",
            false,
            None,
            true,
            Some(progress),
        )
        .unwrap();
        assert_eq!(forced.applied.len(), 1);
        assert_eq!(forced.skipped.len(), 0);
        assert!(backend.collection_pages.load(Ordering::SeqCst) >= 2);
        assert_eq!(
            *backend.set_covers.lock().unwrap(),
            vec![("aid-1".to_owned(), "mk1".to_owned(), "dk1".to_owned())]
        );
        assert_eq!(
            *progress_log.lock().unwrap(),
            vec![(1, 1, "Alb".to_owned())]
        );
    }

    #[test]
    fn set_covers_applied_pick_with_last_error_is_reapplied() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));
        let snapshot = find_cover_pick(&db_path, "pid1");
        let db = SyncDatabase::open(&db_path).unwrap();
        assert!(
            db.albums
                .mark_cover_applied(&snapshot, "aid-1", "mk1")
                .unwrap()
        );
        drop(db);
        let applied_snapshot = find_cover_pick(&db_path, "pid1");
        let db = SyncDatabase::open(&db_path).unwrap();
        assert!(
            db.albums
                .mark_cover_failed(&applied_snapshot, "boom")
                .unwrap()
        );
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);
        let run = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
        assert_eq!(run.applied.len(), 1);
        assert_eq!(run.skipped.len(), 0);
        assert_eq!(backend.set_covers.lock().unwrap().len(), 1);
    }

    #[test]
    fn set_covers_missing_or_blank_dedup_key_never_scans() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(dir.path(), "AlbA", "aid-a", "u1", "pid-a", "p-a", None);
        let _ = seed_cover_pick(
            dir.path(),
            "AlbB",
            "aid-b",
            "u2",
            "pid-b",
            "p-b",
            Some("   "),
        );

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);
        let run = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
        assert_eq!(run.planned.len(), 0);
        assert_eq!(run.applied.len(), 0);
        assert_eq!(run.unresolved.len(), 2);
        assert!(
            run.unresolved
                .iter()
                .all(|msg| msg.contains("no dedup_key"))
        );
        assert!(run.has_failures());
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
        assert!(backend.set_covers.lock().unwrap().is_empty());
    }

    #[test]
    fn set_covers_parallel_auth_abort_flushes_completed_stamps() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(
            dir.path(),
            "AlbOk1",
            "aid-ok1",
            "u1",
            "pid-ok1",
            "p-ok1",
            Some("dk1"),
        );
        let _ = seed_cover_pick(
            dir.path(),
            "AlbOk2",
            "aid-ok2",
            "u2",
            "pid-ok2",
            "p-ok2",
            Some("dk1"),
        );
        let _ = seed_cover_pick(
            dir.path(),
            "AlbAuth",
            "aid-auth",
            "u3",
            "pid-auth",
            "p-auth",
            Some("dk1"),
        );

        let backend = Arc::new(MockFeMaintenanceBackend {
            auth_fail_cover_album: Mutex::new(Some("aid-auth".to_owned())),
            gated_collection_album: Mutex::new(Some("aid-auth".to_owned())),
            ..MockFeMaintenanceBackend::default()
        });
        let gp = mock_gp_client(&backend);
        let res = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false);
        let err = res.unwrap_err();
        assert!(err.is_google_auth_expired());
        assert!(matches!(
            err,
            w2g_sync::maint::MaintError::ApplyIncomplete { applied: 2, .. }
        ));

        let db = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        let covers = db.query_album_covers(None).unwrap();
        let by_pid = |pid: &str| {
            covers
                .iter()
                .find(|row| row.pid == pid)
                .expect("seeded pick")
                .clone()
        };
        assert_eq!(by_pid("pid-ok1").applied_cover_id.as_deref(), Some("mk1"));
        assert_eq!(by_pid("pid-ok2").applied_cover_id.as_deref(), Some("mk1"));
        assert!(by_pid("pid-auth").applied_cover_id.is_none());
        assert!(by_pid("pid-auth").last_error.is_none());
    }

    #[test]
    fn set_covers_progress_counts_every_pending_cover_once() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(
            dir.path(),
            "AlbP1",
            "aid-p1",
            "u1",
            "pid-p1",
            "p-p1",
            Some("dk1"),
        );
        let _ = seed_cover_pick(
            dir.path(),
            "AlbP2",
            "aid-p2",
            "u2",
            "pid-p2",
            "p-p2",
            Some("dk1"),
        );
        let _ = seed_cover_pick(
            dir.path(),
            "AlbP3",
            "aid-p3",
            "u3",
            "pid-p3",
            "p-p3",
            Some("dk1"),
        );

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);
        let progress_log: Arc<Mutex<Vec<(usize, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&progress_log);
        let progress: &(dyn Fn(usize, usize, &str) + Send + Sync) =
            &move |done: usize, total: usize, _album: &str| {
                sink.lock().unwrap().push((done, total));
            };
        let run = set_covers_with_client_and_progress(
            &db_path,
            &[],
            false,
            Some(&gp),
            "",
            false,
            None,
            false,
            Some(progress),
        )
        .unwrap();
        assert_eq!(run.applied.len(), 3);
        let mut dones: Vec<usize> = progress_log
            .lock()
            .unwrap()
            .iter()
            .map(|(done, _total)| *done)
            .collect();
        dones.sort_unstable();
        assert_eq!(dones, vec![1, 2, 3]);
        assert!(
            progress_log
                .lock()
                .unwrap()
                .iter()
                .all(|(_done, total)| *total == 3)
        );
    }

    #[test]
    fn set_covers_pre_set_stop_interrupts_without_rpc() {
        let dir = TempDir::new().unwrap();
        let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);
        let stop = StopEvent::new();
        stop.set();
        let res = set_covers_with_client_and_progress(
            &db_path,
            &[],
            false,
            Some(&gp),
            "",
            false,
            Some(&stop),
            false,
            None,
        );
        assert!(matches!(
            res,
            Err(w2g_sync::maint::MaintError::StoppedBeforeApply(
                "Cover update"
            ))
        ));
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
        assert!(find_cover_pick(&db_path, "pid1").applied_cover_id.is_none());
    }

    fn assert_archive_trash_counts(
        result: &w2g_sync::maint::search_trash::ArchiveTrashSummary,
        matched_uploaded: usize,
        trashed: usize,
        failed: usize,
    ) {
        assert_eq!(result.matched_uploaded, matched_uploaded);
        assert_eq!(result.trashed, trashed);
        assert_eq!(result.failed, failed);
    }

    #[test]
    fn search_and_archive_and_archive_to_trash_workflow() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        let db_path = db.db_path.clone();

        // pid1 is matched by search "poster"; pid2 was manually archived by user in Google Photos UI.
        let mut p1 = PhotoRecord::new("pid1", "post1", PhotoStatus::Uploaded);
        p1.media_key = Some("mk1".to_owned());
        p1.dedup_key = Some("dk1".to_owned());
        let mut p2 = PhotoRecord::new("pid2", "post2", PhotoStatus::Uploaded);
        p2.media_key = Some("mk2".to_owned());
        p2.dedup_key = Some("dk-manual".to_owned());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post1".to_owned(), "post2".to_owned()],
                &[p1, p2],
                Some("Alb"),
                &[PostRecord::new("post1"), PostRecord::new("post2")],
            )
            .unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        let arch_dry =
            search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
                .unwrap();
        assert_eq!(arch_dry.matched, 1);
        assert_eq!(arch_dry.archived, 0);
        assert!(backend.archived.lock().unwrap().is_empty());

        // Live search-and-archive records provenance without flipping status off uploaded.
        let arch_live =
            search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
                .unwrap();
        assert_eq!(arch_live.matched, 1);
        assert_eq!(arch_live.archived, 1);
        assert_eq!(
            *backend.archived.lock().unwrap(),
            vec![(vec!["dk1".to_owned()], true)]
        );
        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        let notes = ro.uploaded_notes_for_dedup_keys(&["dk1"]).unwrap();
        let stored = r#"cleanup:archive:v1:["search:poster"]"#;
        assert_eq!(notes["dk1"].as_deref(), Some(stored));
        drop(ro);

        // Second search-and-archive run skips dk1 even if user later unarchived it.
        let arch_again =
            search_and_archive_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
                .unwrap();
        assert_eq!(arch_again.matched, 0);
        assert_eq!(arch_again.archived, 0);

        // Simulate user manually archiving dk-manual and a foreign item not in state.sqlite3.
        backend
            .archive_keys
            .lock()
            .unwrap()
            .extend(["dk-manual".to_owned(), "dk-foreign".to_owned()]);

        let to_trash_dry = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            true,
            None,
            false,
        )
        .unwrap();
        assert_eq!(to_trash_dry.archived_remote, 3);
        assert_archive_trash_counts(&to_trash_dry, 2, 0, 0);
        assert_eq!(to_trash_dry.not_completed, None);
        assert!(!to_trash_dry.has_failures());
        assert!(backend.trashed.lock().unwrap().is_empty());

        let to_trash_live = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(to_trash_live.archived_remote, 3);
        assert_eq!(to_trash_live.matched_uploaded, 2);
        assert_eq!(to_trash_live.trashed, 2);
        assert!(!to_trash_live.has_failures());
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            vec!["dk-manual".to_owned(), "dk1".to_owned()]
        );

        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        assert_eq!(
            ro.trashed_dedup_keys_with_note("search:poster").unwrap(),
            vec!["dk1".to_owned()]
        );
        assert_eq!(
            ro.trashed_dedup_keys_with_note(MANUAL_ARCHIVE_TRASH_NOTE)
                .unwrap(),
            vec!["dk-manual".to_owned()]
        );
        drop(ro);

        // Both keyword-specific restore and "archive" manual restore work from bin.
        *backend.bin_keys.lock().unwrap() = vec!["dk1".to_owned(), "dk-manual".to_owned()];
        let restored_kw = restore_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            "poster",
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(restored_kw, 1);
        let restored_manual = restore_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            MANUAL_ARCHIVE_TRASH_NOTE,
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(restored_manual, 1);
    }

    #[test]
    fn archive_to_trash_stop_and_failure_reporting() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let db_path = db.db_path.clone();

        let mut p1 = PhotoRecord::new("pid1", "post1", PhotoStatus::Uploaded);
        p1.dedup_key = Some("dk-arch".to_owned());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post1".to_owned()],
                &[p1],
                Some("Alb"),
                &[PostRecord::new("post1")],
            )
            .unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend {
            archive_keys: Mutex::new(vec!["dk-arch".to_owned()]),
            ..MockFeMaintenanceBackend::default()
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        // Stopping before the first page is not a completed empty scan or a failed batch.
        let db_before = w2g_db::db_version_token(&db_path);
        let stopped = StopEvent::new();
        stopped.set();
        let stop_sum = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            false,
            Some(&stopped),
            false,
        )
        .unwrap();
        assert!(stop_sum.scan_stopped && stop_sum.has_failures());
        assert_eq!(stop_sum.archived_remote, 0);
        assert_archive_trash_counts(&stop_sum, 0, 0, 0);
        assert_eq!(stop_sum.not_completed, None, "no Archive plan was made");
        assert_eq!(backend.archive_calls.load(Ordering::Relaxed), 0);
        assert_eq!(backend.trash_calls.load(Ordering::Relaxed), 0);
        assert_eq!(w2g_db::db_version_token(&db_path), db_before);
        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        assert!(ro.has_uploaded_dedup_key("dk-arch").unwrap());

        // Failed remote trash batch sets `failed > 0` and leaves rows `uploaded`.
        *backend.fail_trash_calls.lock().unwrap() = true;
        let fail_sum = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(fail_sum.trashed, 0);
        assert_eq!(fail_sum.failed, 1);
        assert!(!fail_sum.scan_stopped && fail_sum.has_failures());
        assert!(backend.trash_calls.load(Ordering::Relaxed) > 0);
        assert!(backend.trashed.lock().unwrap().is_empty());
        assert!(ro.has_uploaded_dedup_key("dk-arch").unwrap());
    }

    #[test]
    fn collection_notes_and_multi_source_restore_walk_bin_once() {
        use w2g_sync::maint::search_trash::{
            format_collection_archive_note, format_collection_trash_note,
            restore_trash_sources_pass_with_sleep,
        };

        assert_eq!(
            format_collection_trash_note("Identity"),
            "collection:Identity"
        );
        assert_eq!(
            format_collection_archive_note("Identity"),
            "archive:collection:Identity"
        );

        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let db_path = db.db_path.clone();

        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post1".to_owned(), "post2".to_owned(), "post3".to_owned()],
                &[
                    make_uploaded_dedup_photo("pid1", "post1", "dk-old-col"),
                    make_uploaded_dedup_photo("pid2", "post2", "dk-new-col"),
                    make_uploaded_dedup_photo("pid3", "post3", "dk-arch-col"),
                ],
                Some("Alb"),
                &[
                    PostRecord::new("post1"),
                    PostRecord::new("post2"),
                    PostRecord::new("post3"),
                ],
            )
            .unwrap();
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([
                ("dk-old-col".to_owned(), format_trash_note("Identity")),
                (
                    "dk-new-col".to_owned(),
                    format_collection_trash_note("Books & magazines"),
                ),
            ]))
            .unwrap();
        db.photos
            .mark_archived_notes_by_dedup_keys(&HashMap::from([(
                "dk-arch-col".to_owned(),
                format_collection_archive_note("Social"),
            )]))
            .unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend {
            bin_keys: Mutex::new(vec![
                "dk-old-col".to_owned(),
                "dk-new-col".to_owned(),
                "dk-arch-col".to_owned(),
            ]),
            archive_keys: Mutex::new(vec!["dk-arch-col".to_owned()]),
            ..MockFeMaintenanceBackend::default()
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        // A legacy Archive note could represent either a literal keyword or a Collection.
        let arch_trashed = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(arch_trashed.trashed, 1);
        assert_eq!(
            restore_test_source(&settings, &gp, "collection:Social", false).unwrap(),
            0
        );
        assert_eq!(
            restore_test_source(&settings, &gp, "archive", false).unwrap(),
            0
        );

        // Multi-source restore recovers both legacy `search:Identity` and `collection:Books & magazines`.
        let dry_count = restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            &["Identity".to_owned(), "Books & magazines".to_owned()],
            true,
            None,
            false,
        )
        .unwrap();
        assert_eq!(dry_count, 2);

        let restored = restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            &["Identity".to_owned(), "Books & magazines".to_owned()],
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(restored, 2);
        let mut restored_keys = backend.restored.lock().unwrap().clone();
        restored_keys.sort();
        assert_eq!(
            restored_keys,
            vec!["dk-new-col".to_owned(), "dk-old-col".to_owned()]
        );
        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        assert!(ro.has_uploaded_dedup_key("dk-old-col").unwrap());
        assert!(ro.has_uploaded_dedup_key("dk-new-col").unwrap());
        assert!(!ro.has_uploaded_dedup_key("dk-arch-col").unwrap());
    }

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
        for (pid, key) in RESTORE_LISTING_PIDS.into_iter().zip([
            "fixture-a",
            "fixture-a",
            "fixture-b",
            "fixture-peer-key",
        ]) {
            record_budget_fixture(&db, pid, key);
        }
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
        assert_malformed_bin_page_stops_restore(&json!([
            [["fixture-photo-b", null, null, 42]],
            null
        ]));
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
    fn restore_report_distinguishes_candidates_accepted_keys_and_local_aliases() {
        use w2g_sync::maint::search_trash::{
            RestoreReport, restore_trash_sources_report_with_sleep,
        };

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

    fn seed_restore_provenance_fixture(db: &SyncDatabase) {
        let mut alias = make_uploaded_dedup_photo("same_key", "alias", "dk1");
        alias.status = PhotoStatus::Trashed;
        alias.last_error = Some("manual".to_owned());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["target", "alias", "legacy", "missing", "single"],
                &[
                    make_uploaded_dedup_photo("target", "target", "dk1"),
                    alias,
                    make_uploaded_dedup_photo("legacy", "legacy", "dk-legacy"),
                    make_uploaded_dedup_photo("missing", "missing", "dk-missing"),
                    make_uploaded_dedup_photo("single", "single", "dk-single"),
                ],
                Some("Alb"),
                &["target", "alias", "legacy", "missing", "single"].map(PostRecord::new),
            )
            .unwrap();
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([
                (
                    "dk-legacy".to_owned(),
                    "search:poster, collection:Distraction".to_owned(),
                ),
                (
                    "dk-missing".to_owned(),
                    "collection:Screenshots & recordings".to_owned(),
                ),
                (
                    "dk-single".to_owned(),
                    "search:confident, older label".to_owned(),
                ),
            ]))
            .unwrap();
    }

    fn check_combined_restore(archive_first: bool) {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        seed_restore_provenance_fixture(&db);
        let literal_keyword = format!("{}, collection:Distraction", "genuine label ".repeat(40));
        let collection = "Screenshots & recordings";
        settings.search_trash.keywords = [(literal_keyword.clone(), KeywordScope::All)].into();
        settings.search_trash.collections = vec![collection.to_owned()];
        let backend = Arc::new(MockFeMaintenanceBackend {
            bin_keys: Mutex::new(vec![
                "dk1".to_owned(),
                "dk-legacy".to_owned(),
                "dk-single".to_owned(),
            ]),
            proto_search_dk: Mutex::new(Some("dk1".to_owned())),
            ..MockFeMaintenanceBackend::default()
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

        let selected = if archive_first {
            let sum = search_and_archive_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                false,
                None,
                false,
            )
            .unwrap();
            assert_eq!(sum.archived, 1);
            let sum = archive_to_trash_pass_with_sleep(
                &settings.gp_auth_data,
                &db.db_path,
                Some(&gp),
                false,
                None,
                false,
            )
            .unwrap();
            assert_eq!(sum.trashed, 1);
            format!("search:{literal_keyword}")
        } else {
            let sum = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&gp),
                false,
                None,
                false,
            )
            .unwrap();
            assert_eq!(sum.trashed, 1);
            format!("collection:{collection}")
        };

        assert_eq!(
            restore_test_source(&settings, &gp, "collection:Distraction", false).unwrap(),
            0
        );
        assert_eq!(
            restore_test_source(&settings, &gp, "search:poster", false).unwrap(),
            0
        );
        assert_eq!(
            restore_test_source(
                &settings,
                &gp,
                "search:poster, collection:Distraction",
                false
            )
            .unwrap(),
            0
        );
        assert!(backend.restored.lock().unwrap().is_empty());
        assert!(restore_test_source(&settings, &gp, &selected, true).unwrap() >= 1);

        *backend.fail_restore_on_call.lock().unwrap() = Some(1);
        assert!(restore_test_source(&settings, &gp, &selected, false).is_err());
        assert!(!db.read_view().has_uploaded_dedup_key("dk1").unwrap());
        *backend.fail_restore_on_call.lock().unwrap() = None;
        assert_eq!(
            restore_test_source(&settings, &gp, &selected, false).unwrap(),
            2
        );
        assert_eq!(*backend.restored.lock().unwrap(), vec!["dk1".to_owned()]);
        assert!(db.read_view().has_uploaded_dedup_key("dk1").unwrap());
        assert!(!db.read_view().has_uploaded_dedup_key("dk-legacy").unwrap());
        assert!(!db.read_view().has_uploaded_dedup_key("dk-missing").unwrap());
        assert_eq!(
            restore_test_source(&settings, &gp, "confident, older label", false).unwrap(),
            1
        );
    }

    #[test]
    fn search_trash_restores_shared_key_by_exact_collection_source() {
        check_combined_restore(false);
    }

    #[test]
    fn archive_sweep_preserves_exact_keyword_including_punctuation_and_long_labels() {
        check_combined_restore(true);
    }

    #[test]
    fn restore_dedup_and_archive_keyword_precedence() {
        use w2g_sync::maint::search_trash::{
            format_collection_trash_note, format_trash_note, restore_trash_sources_pass_with_sleep,
        };

        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let db_path = db.db_path.clone();

        db.photos
            .record_batch_sync(
                "u1",
                1,
                &[
                    "p2".to_owned(),
                    "p3".to_owned(),
                    "p4".to_owned(),
                    "p5".to_owned(),
                ],
                &[
                    make_uploaded_dedup_photo("pid2", "p2", "dk-arch-kw"),
                    make_uploaded_dedup_photo("pid3", "p3", "dk-arch-manual"),
                    make_uploaded_dedup_photo("pid4a", "p4", "dk-shared"),
                    make_uploaded_dedup_photo("pid4b", "p5", "dk-shared"),
                ],
                Some("Alb"),
                &[
                    PostRecord::new("p2"),
                    PostRecord::new("p3"),
                    PostRecord::new("p4"),
                    PostRecord::new("p5"),
                ],
            )
            .unwrap();
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([
                ("dk-arch-kw".to_owned(), format_trash_note("archive")),
                ("dk-arch-manual".to_owned(), "archive".to_owned()),
                ("dk-shared".to_owned(), "search:Identity".to_owned()),
            ]))
            .unwrap();
        // Mark again under collection note to simulate mixed legacy/new notes on dk-shared rows.
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([(
                "dk-shared".to_owned(),
                format_collection_trash_note("Identity"),
            )]))
            .unwrap();
        drop(db);

        let backend = Arc::new(MockFeMaintenanceBackend {
            bin_keys: Mutex::new(vec![
                "dk-arch-kw".to_owned(),
                "dk-arch-manual".to_owned(),
                "dk-shared".to_owned(),
            ]),
            ..MockFeMaintenanceBackend::default()
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        // `--keyword archive` must NOT restore manual `"archive"` rows when `search:archive` exists.
        assert_eq!(
            restore_trash_sources_pass_with_sleep(
                &settings.gp_auth_data,
                &db_path,
                Some(&gp),
                &["archive".to_owned()],
                false,
                None,
                false,
            )
            .unwrap(),
            1
        );
        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        assert!(ro.has_uploaded_dedup_key("dk-arch-kw").unwrap());
        assert_eq!(
            ro.trashed_dedup_keys_with_note("archive").unwrap(),
            vec!["dk-arch-manual".to_owned()]
        );
        drop(ro);

        // Duplicate --keyword values and shared dedup_key across rows restore once remotely.
        backend.restored.lock().unwrap().clear();
        assert_eq!(
            restore_trash_sources_pass_with_sleep(
                &settings.gp_auth_data,
                &db_path,
                Some(&gp),
                &["Identity".to_owned(), "Identity".to_owned()],
                true,
                None,
                false,
            )
            .unwrap(),
            1
        );
        restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            &[
                "collection:Identity".to_owned(),
                "search:Identity".to_owned(),
            ],
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            *backend.restored.lock().unwrap(),
            vec!["dk-shared".to_owned()]
        );
    }

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum KeywordFixture {
        #[default]
        Normal,
        TimeoutAfterFirst,
        MalformedAfterFirst,
        RepeatedCursor,
        AdvancingDuplicate,
        AdvancingEmpty,
        EmptyCollectionThenMatch,
        EndlessEmptyCollection,
        CollectionHttp(u16),
        OptionalHttp(u16),
        OptionalAborted,
        CatalogThrottled,
        CollectionCursorCycle,
        UnusableCollectionRows,
        BulkMatches,
    }

    impl KeywordFixture {
        fn uses_collection_filters(self) -> bool {
            matches!(
                self,
                Self::EmptyCollectionThenMatch
                    | Self::EndlessEmptyCollection
                    | Self::OptionalHttp(_)
                    | Self::OptionalAborted
                    | Self::CatalogThrottled
                    | Self::CollectionCursorCycle
                    | Self::UnusableCollectionRows
                    | Self::CollectionHttp(_)
            )
        }
    }

    struct MultiItemSearchBackend {
        search_calls: AtomicUsize,
        keyword_fixture: KeywordFixture,
        trashed: Mutex<Vec<String>>,
        archived: Mutex<Vec<String>>,
        stop_on_fixture_event: Mutex<Option<Arc<StopEvent>>>,
    }

    impl MultiItemSearchBackend {
        fn request_fixture_stop(&self) {
            let stop = self.stop_on_fixture_event.lock().unwrap().take();
            if let Some(stop) = stop {
                stop.set();
            }
        }
    }

    fn bulk_search_key(index: usize) -> String {
        format!("dk-bulk-{index:02}")
    }

    impl RpcBackend for MultiItemSearchBackend {
        fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }
        fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
            Err(RpcError::Other(
                "unexpected upload_file in test mock".to_owned(),
            ))
        }
        fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
            Err(RpcError::Other(
                "unexpected commit_upload in test mock".to_owned(),
            ))
        }
        fn commit_uploads(
            &self,
            _: &[CommitItem],
            _: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Err(RpcError::Other(
                "unexpected commit_uploads in test mock".to_owned(),
            ))
        }
        fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
            Err(RpcError::Other(
                "unexpected create_album in test mock".to_owned(),
            ))
        }
        fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected add_media_to_album in test mock".to_owned(),
            ))
        }
        fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.trashed
                .lock()
                .unwrap()
                .extend(dedup_keys.iter().cloned());
            self.request_fixture_stop();
            Ok(())
        }
        fn search_items_jspb(&self, args: &Value) -> Result<Value, RpcError> {
            let earlier = self.search_calls.fetch_add(1, Ordering::SeqCst);
            if self.keyword_fixture == KeywordFixture::TimeoutAfterFirst && earlier != 0 {
                return Err(RpcError::Transport {
                    message: "fixture timeout during required search".to_owned(),
                    is_timeout: true,
                    url: None,
                });
            }
            if self.keyword_fixture == KeywordFixture::MalformedAfterFirst && earlier != 0 {
                return Ok(json!({}));
            }
            if matches!(
                self.keyword_fixture,
                KeywordFixture::AdvancingDuplicate | KeywordFixture::AdvancingEmpty
            ) {
                if args[6].as_i64() != Some(1) {
                    return Ok(json!([[], null]));
                }
                return Ok(match args[2].as_str() {
                    None => json!([[["id-a", null, null, "dk-a"]], "next-1"]),
                    Some("next-1") if self.keyword_fixture == KeywordFixture::AdvancingEmpty => {
                        json!([[], "next-2"])
                    }
                    Some("next-1") => json!([[["id-a", null, null, "dk-a"]], "next-2"]),
                    Some("next-2") => json!([[["id-b", null, null, "dk-b"]], null]),
                    token => {
                        return Err(RpcError::Other(format!(
                            "unexpected synthetic search cursor {token:?}"
                        )));
                    }
                });
            }
            if args[6].as_i64() == Some(1) {
                if self.keyword_fixture == KeywordFixture::BulkMatches {
                    let items = (0..51)
                        .map(|i| json!(["fixture", null, null, bulk_search_key(i)]))
                        .collect::<Vec<_>>();
                    return Ok(json!([items, null]));
                }
                if self.keyword_fixture.uses_collection_filters() {
                    if args[2].as_str().is_some() {
                        match self.keyword_fixture {
                            KeywordFixture::OptionalHttp(status) => {
                                return Err(RpcError::HttpStatus {
                                    status,
                                    body: "fixture failure".to_owned(),
                                    retry_after: None,
                                    url: String::new(),
                                });
                            }
                            KeywordFixture::OptionalAborted => {
                                self.request_fixture_stop();
                                return Err(RpcError::Aborted("fixture stop".to_owned()));
                            }
                            _ => {}
                        }
                    }
                    if self.keyword_fixture == KeywordFixture::EmptyCollectionThenMatch
                        && args[2].as_str().is_some()
                    {
                        return Ok(json!([
                            [["id-deepen", null, null, format!("dk-deepen-{earlier}")]],
                            format!("kw-deepen-{earlier}")
                        ]));
                    }
                    let token = matches!(
                        self.keyword_fixture,
                        KeywordFixture::EmptyCollectionThenMatch
                            | KeywordFixture::CollectionHttp(429)
                            | KeywordFixture::OptionalHttp(_)
                            | KeywordFixture::OptionalAborted
                            | KeywordFixture::CatalogThrottled
                    )
                    .then_some("kw-deepen");
                    return Ok(json!([
                        [
                            ["id-a", null, null, "dk-a"],
                            ["id-overlap", null, null, "dk-overlap"]
                        ],
                        token
                    ]));
                }
                let token = (self.keyword_fixture == KeywordFixture::RepeatedCursor)
                    .then_some("fixture-next");
                Ok(json!([
                    [
                        ["id-a", null, null, "dk-a"],
                        ["id-b", null, null, "dk-b"],
                        ["id-c", null, null, "dk-c"],
                        ["id-x", null, null, "dk-foreign"]
                    ],
                    token
                ]))
            } else {
                Ok(json!([[], Value::Null]))
            }
        }
        fn search_items_proto(&self, req: &[u8]) -> Result<Vec<u8>, RpcError> {
            let earlier = self.search_calls.fetch_add(1, Ordering::SeqCst);
            let mut w = w2g_gphotos::proto::ProtoWriter::new();
            if matches!(
                self.keyword_fixture,
                KeywordFixture::RepeatedCursor | KeywordFixture::MalformedAfterFirst
            ) {
                w.write_message(1, |item| item.write_str(4, "dk-b"))
                    .unwrap();
                return Ok(w.into_bytes());
            }
            if self.keyword_fixture.uses_collection_filters() {
                let screens_filter =
                    w2g_gphotos::rpc::protocol::encode_special_category_filter(14).unwrap();
                let mut reader = w2g_gphotos::proto::ProtoReader::new(req);
                let mut f8 = None;
                let mut tok = None;
                while let Some((field, wire)) = reader.read_tag().unwrap() {
                    if field == 8 && wire == w2g_gphotos::proto::WireKind::Bytes {
                        f8 = Some(reader.read_bytes().unwrap().to_vec());
                    } else if field == 3 && wire == w2g_gphotos::proto::WireKind::Bytes {
                        tok = Some(reader.read_str().unwrap());
                    } else {
                        reader.skip_field(wire).unwrap();
                    }
                }
                if f8.as_deref() == Some(screens_filter.as_slice()) {
                    match (self.keyword_fixture, tok.as_deref()) {
                        (KeywordFixture::EndlessEmptyCollection, _) => {
                            w.write_str(2, &format!("empty-{earlier}")).unwrap();
                        }
                        (KeywordFixture::CollectionHttp(status), Some("col-sparse-p2")) => {
                            return Err(RpcError::HttpStatus {
                                status,
                                body: if status == 403 {
                                    "UNAUTHENTICATED"
                                } else {
                                    "fixture"
                                }
                                .to_owned(),
                                url: String::new(),
                                retry_after: None,
                            });
                        }
                        (KeywordFixture::UnusableCollectionRows, None) => {
                            // Non-empty wire page whose rows lack usable dedup keys.
                            w.write_message(1, |item| item.write_str(4, "")).unwrap();
                            w.write_message(1, |_empty_row| Ok(())).unwrap();
                        }
                        (_, None)
                        | (KeywordFixture::CollectionCursorCycle, Some("col-sparse-p3")) => {
                            w.write_str(2, "col-sparse-p2").unwrap();
                        }
                        (
                            KeywordFixture::OptionalHttp(_) | KeywordFixture::OptionalAborted,
                            Some("col-sparse-p2"),
                        )
                        | (KeywordFixture::EmptyCollectionThenMatch, Some("col-sparse-p4")) => {
                            for dk in ["dk-overlap", "dk-col-only"] {
                                w.write_message(1, |item| item.write_str(4, dk)).unwrap();
                            }
                        }
                        (_, Some("col-sparse-p2")) => {
                            w.write_str(2, "col-sparse-p3").unwrap();
                        }
                        (KeywordFixture::EmptyCollectionThenMatch, Some("col-sparse-p3")) => {
                            w.write_str(2, "col-sparse-p4").unwrap();
                        }
                        (_, other) => {
                            return Err(RpcError::Other(format!(
                                "unexpected synthetic collection cursor {other:?}"
                            )));
                        }
                    }
                } else if matches!(
                    self.keyword_fixture,
                    KeywordFixture::OptionalHttp(_) | KeywordFixture::OptionalAborted
                ) {
                    match tok.as_deref() {
                        None => w.write_str(2, "docs-sparse-p2").unwrap(),
                        Some("docs-sparse-p2") => {
                            if earlier != 5 {
                                return Err(RpcError::Other(format!(
                                    "expected the last required page on call 6, got {}",
                                    earlier + 1
                                )));
                            }
                            w.write_message(1, |item| item.write_str(4, "dk-b"))
                                .unwrap();
                        }
                        other => {
                            return Err(RpcError::Other(format!(
                                "unexpected synthetic docs cursor {other:?}"
                            )));
                        }
                    }
                } else {
                    w.write_message(1, |item| item.write_str(4, "dk-b"))
                        .unwrap();
                }
                return Ok(w.into_bytes());
            }
            for dk in ["dk-a", "dk-b", "dk-c", "dk-foreign"] {
                w.write_message(1, |item| item.write_str(4, dk)).unwrap();
            }
            Ok(w.into_bytes())
        }
        fn get_user_trash_page(&self, _: Option<&str>) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn restore_remote_media_from_trash(&self, _: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_archived(&self, keys: &[String], archive: bool) -> Result<(), RpcError> {
            if !archive {
                return Err(RpcError::Other(
                    "unexpected unarchive in search mock".to_owned(),
                ));
            }
            self.archived.lock().unwrap().extend_from_slice(keys);
            self.request_fixture_stop();
            Ok(())
        }
        fn get_user_archive_page(&self, _: Option<&str>, _: usize) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn get_collection_page(&self, _: &str, _: &str) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn set_collection_cover(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn reorder_collection_by_timestamp(&self, _: &str, _: bool) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn get_document_cluster_filters(
            &self,
        ) -> Result<HashMap<String, w2g_gphotos::rpc::protocol::DocumentCluster>, RpcError>
        {
            if self.keyword_fixture == KeywordFixture::CatalogThrottled {
                self.search_calls.fetch_add(1, Ordering::SeqCst);
                return Err(RpcError::HttpStatus {
                    status: 429,
                    body: "fixture catalog throttle".to_owned(),
                    url: String::new(),
                    retry_after: None,
                });
            }
            let mut clusters = HashMap::new();
            if self.keyword_fixture.uses_collection_filters() {
                clusters.insert(
                    "fixture docs".to_owned(),
                    w2g_gphotos::rpc::protocol::DocumentCluster {
                        title: "Fixture Docs".to_owned(),
                        filter_bytes: b"fixture-docs-filter".to_vec(),
                    },
                );
            }
            Ok(clusters)
        }
    }

    fn record_budget_fixture(db: &SyncDatabase, pid: &str, key: &str) {
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &[pid],
                &[make_uploaded_dedup_photo(pid, pid, key)],
                Some("FixtureAlbum"),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }

    fn set_recent_budget_usage(home: &Path, used: usize) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        std::fs::write(
            home.join(".search_rpc_budget.json"),
            serde_json::to_vec(&vec![now; used]).unwrap(),
        )
        .unwrap();
    }

    fn budget_fixture_backend() -> (Arc<MultiItemSearchBackend>, GPhotosClient) {
        search_fixture_backend(KeywordFixture::Normal)
    }

    fn search_fixture_backend(
        keyword_fixture: KeywordFixture,
    ) -> (Arc<MultiItemSearchBackend>, GPhotosClient) {
        let backend = Arc::new(MultiItemSearchBackend {
            search_calls: AtomicUsize::new(0),
            keyword_fixture,
            trashed: Mutex::default(),
            archived: Mutex::default(),
            stop_on_fixture_event: Mutex::default(),
        });
        let rpc: Arc<dyn RpcBackend> = Arc::<MultiItemSearchBackend>::clone(&backend);
        let client = GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false);
        (backend, client)
    }

    fn assert_scan(
        pass: &w2g_sync::maint::search_trash::SearchTrashSummary,
        expected: w2g_sync::maint::search_trash::SearchScanStatus,
        counters: (usize, usize, usize),
    ) {
        assert_eq!(pass.status, expected);
        assert_eq!((pass.sources_checked, pass.matched, pass.trashed), counters);
        assert_eq!(pass.is_successful(), expected.is_complete());
    }

    #[test]
    fn stopped_repair_drain_does_not_claim_queued_work() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        db.albums
            .upsert_album_preserving_metadata(None, "fixture album", None, vec!["1001".to_owned()])
            .unwrap();
        let job = db.repair_jobs.enqueue("fixture album", "fixture").unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let gp = mock_gp_client(&backend);
        let stop = StopEvent::new();
        stop.set();
        let summary = run_pending_repairs(&gp, &db, "fixture", Some(&stop), 8, 100).unwrap();
        assert!(summary.stopped);
        assert_eq!((summary.processed, summary.completed), (0, 0));
        assert_eq!(db.repair_jobs.list_due(1).unwrap()[0].job_id, job.job_id);
        assert!(backend.reordered.lock().unwrap().is_empty());
    }

    #[test]
    fn stopped_manual_search_never_uses_an_incomplete_plan() {
        use w2g_sync::maint::search_trash::SearchScanStatus;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        record_budget_fixture(&db, "tracked", "dk1");
        let (backend, client) = budget_fixture_backend();
        let stop = StopEvent::new();
        stop.set();
        let trash = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            Some(&stop),
            false,
        )
        .unwrap();
        let archive = search_and_archive_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            Some(&stop),
            false,
        )
        .unwrap();
        assert_eq!(trash.status, SearchScanStatus::Stopped);
        assert_eq!(archive.status, SearchScanStatus::Stopped);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);
        assert!(backend.trashed.lock().unwrap().is_empty());
        assert!(backend.archived.lock().unwrap().is_empty());
        assert!(db.read_view().has_uploaded_dedup_key("dk1").unwrap());
    }

    #[test]
    fn search_apply_stop_keeps_committed_batches_and_retries_only_the_remaining_key() {
        use w2g_gphotos::search::{RpcBudget, SEARCH_RPC_LIMIT};

        for archive in [false, true] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            let keys = (0..51).map(bulk_search_key).collect::<Vec<_>>();
            for key in &keys {
                record_budget_fixture(&db, key, key);
            }
            let (backend, client) = search_fixture_backend(KeywordFixture::BulkMatches);
            let stop = Arc::new(StopEvent::new());
            *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&stop));
            let ledger = if archive {
                &backend.archived
            } else {
                &backend.trashed
            };

            let run = |event: &StopEvent| {
                let (success, report) = if archive {
                    let summary = search_and_archive_pass_with_sleep(
                        &settings,
                        &db.db_path,
                        Some(&client),
                        false,
                        Some(event),
                        false,
                    )
                    .unwrap();
                    (summary.is_successful(), serde_json::to_value(summary))
                } else {
                    let summary = search_and_trash_pass_with_sleep(
                        &settings,
                        &db.db_path,
                        Some(&client),
                        false,
                        Some(event),
                        false,
                    )
                    .unwrap();
                    (summary.is_successful(), serde_json::to_value(summary))
                };
                (success, report.unwrap())
            };
            let metric = if archive { "archived" } else { "trashed" };

            // This plan needs two search pages. The first mutation starts
            // with no search quota left, then requests a stop between batches.
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
            let (successful, stopped) = run(&stop);
            let mut budget =
                RpcBudget::default_at(Some(dir.path().join(".search_rpc_budget.json")));
            assert_eq!(budget.remaining(), 0);
            assert!(stop.is_set());
            assert_eq!(stopped["status"], "complete");
            assert_eq!(stopped["matched"], 51);
            assert_eq!(stopped[metric], 50);
            assert_eq!(stopped["failed"], 0);
            assert_eq!(ledger.lock().unwrap().as_slice(), &keys[..50]);
            assert_search_apply_notes(&db, &keys, 50, archive);
            assert!(!successful, "the apply did not complete: {stopped}");
            assert_eq!(stopped["not_completed"], 1);

            // Model enough earlier search calls aging out for the next plan.
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
            ledger.lock().unwrap().clear();
            let retry_stop = Arc::new(StopEvent::new());
            *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&retry_stop));
            let (successful, retried) = run(&retry_stop);
            // The fresh run settled its only target, so a simultaneous stop is not a partial apply.
            assert!(retry_stop.is_set());
            assert!(successful, "the retry completed: {retried}");
            assert_eq!(retried["status"], "complete");
            assert_eq!(retried["matched"], 1);
            assert_eq!(retried[metric], 1);
            assert!(retried.get("not_completed").is_none());
            assert_eq!(ledger.lock().unwrap().as_slice(), &keys[50..]);
            assert_search_apply_notes(&db, &keys, 51, archive);
            assert!(if archive {
                backend.trashed.lock().unwrap().is_empty()
            } else {
                backend.archived.lock().unwrap().is_empty()
            });
        }
    }

    fn assert_search_apply_notes(
        db: &SyncDatabase,
        keys: &[String],
        applied: usize,
        archive: bool,
    ) {
        let ro = db.read_view();
        let notes = ro.uploaded_notes_for_dedup_keys(keys).unwrap();
        if archive {
            let note = r#"cleanup:archive:v1:["search:poster"]"#;
            assert_eq!(notes.len(), keys.len());
            for key in &keys[..applied] {
                assert_eq!(notes[key].as_deref(), Some(note));
            }
        } else {
            let mut trashed = ro
                .trashed_dedup_keys_with_note(&format_trash_note("poster"))
                .unwrap();
            trashed.sort_unstable();
            assert_eq!(trashed, keys[..applied]);
            assert_eq!(notes.len(), keys.len() - applied);
        }
        for key in &keys[applied..] {
            assert_eq!(notes[key], None);
        }
    }

    #[test]
    fn search_budget_distinguishes_empty_deferred_and_partial_then_retries_safely() {
        use w2g_gphotos::search::SEARCH_RPC_LIMIT;
        use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Deferred, Partial};

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        record_budget_fixture(&db, "unrelated", "fixture-key-outside-results");
        let (backend, client) = budget_fixture_backend();
        let run = |dry_run| {
            search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                dry_run,
                None,
                false,
            )
            .unwrap()
        };

        // Both source kinds really ran; the only tracked row did not match.
        let empty = run(false);
        assert_scan(&empty, Complete, (2, 0, 0));
        assert_eq!(empty.required_pages_read, 3);
        let calls = backend.search_calls.load(Ordering::SeqCst);
        assert_eq!(calls, 3);

        record_budget_fixture(&db, "tracked", "dk-a");
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT);
        let deferred = run(false);
        assert_scan(&deferred, Deferred, (0, 0, 0));
        assert_eq!(deferred.required_pages_read, 0);
        assert_eq!(
            serde_json::to_value(&deferred).unwrap()["status"],
            "deferred"
        );
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());

        // A single remaining request sees one known photo, but the scan can't
        // obtain the other keyword class or Collection. Preview and apply agree.
        for dry_run in [true, false] {
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 1);
            let partial = run(dry_run);
            assert_scan(&partial, Partial, (1, 1, 0));
            assert_eq!(partial.required_pages_read, 1);
            assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
            assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        }
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls + 2);
        assert_eq!(*backend.archived.lock().unwrap(), Vec::<String>::new());

        // Resume from released mock quota; both notes are present on the only
        // committed key, so either source can preview a recovery.
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 3);
        assert_scan(&run(false), Complete, (2, 1, 1));
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
        assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert!(
            db.read_view()
                .has_uploaded_dedup_key("fixture-key-outside-results")
                .unwrap()
        );
        assert_eq!(
            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
            1
        );
        assert_eq!(
            restore_test_source(
                &settings,
                &client,
                "collection:Screenshots & recordings",
                true
            )
            .unwrap(),
            1
        );

        // An already settled photo does not get a redundant Trash RPC on retry.
        set_recent_budget_usage(dir.path(), 0);
        assert_scan(&run(false), Complete, (2, 0, 0));
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
    }

    #[test]
    fn missing_collection_reports_failure_but_keeps_completed_keyword_archive() {
        use w2g_sync::maint::search_trash::SearchScanStatus::Unavailable;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Missing fixture collection".to_owned()];
        record_budget_fixture(&db, "tracked", "dk-a");
        let (backend, client) = budget_fixture_backend();
        let result = search_and_archive_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(result.status, Unavailable);
        assert_eq!(
            (result.sources_checked, result.matched, result.archived),
            (1, 1, 1)
        );
        assert_eq!(
            result.unavailable_collections,
            ["Missing fixture collection"]
        );
        assert!(!result.is_successful());
        assert_eq!(backend.archived.lock().unwrap().as_slice(), &["dk-a"]);
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        let notes = db
            .read_view()
            .uploaded_notes_for_dedup_keys(&["dk-a"])
            .unwrap();
        assert!(notes["dk-a"].is_some());
    }

    #[test]
    fn invalid_required_search_reply_never_applies_observed_matches() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        record_budget_fixture(&db, "tracked", "dk-a");
        for (case, expected) in [
            (KeywordFixture::TimeoutAfterFirst, "fixture timeout"),
            (
                KeywordFixture::MalformedAfterFirst,
                "did not return a JSPB response array",
            ),
        ] {
            let (backend, client) = search_fixture_backend(case);
            let err = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                false,
                None,
                false,
            )
            .unwrap_err();
            assert!(err.to_string().contains(expected), "{err}");
            assert!(backend.search_calls.load(Ordering::SeqCst) >= 2);
            assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
            assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        }
    }

    #[test]
    fn repeated_keyword_cursor_blocks_required_scan_but_not_optional_deepening() {
        use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Stalled};

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        record_budget_fixture(&db, "tracked", "dk-a");
        let (backend, client) = search_fixture_backend(KeywordFixture::RepeatedCursor);
        let run = |settings: &Settings, dry_run| {
            search_and_trash_pass_with_sleep(
                settings,
                &db.db_path,
                Some(&client),
                dry_run,
                None,
                false,
            )
            .unwrap()
        };

        let optional = run(&settings, true);
        assert_eq!(optional.status, Complete);
        assert_eq!(optional.matched, 1);
        assert_eq!(backend.search_calls.swap(0, Ordering::SeqCst), 3);

        settings.search_trash.include_albums = Some(vec!["FixtureAlbum".to_owned()]);
        let stalled = run(&settings, false);
        assert_scan(&stalled, Stalled, (1, 1, 0));
        assert_eq!(stalled.required_pages_read, 2);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 2);
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());

        // A finished collection must not authorize the stalled keyword's other matches.
        record_budget_fixture(&db, "collection", "dk-b");
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        let mixed = run(&settings, false);
        assert_scan(&mixed, Stalled, (2, 1, 1));
        assert_eq!(mixed.completed_sources, 1);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-b"]);
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert_eq!(
            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
            0
        );
    }

    #[test]
    fn required_search_continues_past_duplicate_or_empty_pages_with_a_new_cursor() {
        use w2g_gphotos::search::SEARCH_RPC_LIMIT;
        use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

        for mode in [
            KeywordFixture::AdvancingDuplicate,
            KeywordFixture::AdvancingEmpty,
        ] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.include_albums = Some(vec!["FixtureAlbum".to_owned()]);
            record_budget_fixture(&db, "first", "dk-a");
            record_budget_fixture(&db, "later", "dk-b");
            let (backend, client) = search_fixture_backend(mode);
            let run = || {
                search_and_trash_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&client),
                    false,
                    None,
                    false,
                )
                .unwrap()
            };

            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 2);
            let partial = run();
            assert_scan(&partial, Partial, (1, 1, 0));
            assert_eq!(partial.required_pages_read, 2);
            assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
            assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
            assert!(db.read_view().has_uploaded_dedup_key("dk-b").unwrap());

            set_recent_budget_usage(dir.path(), 0);
            let complete = run();
            assert_scan(&complete, Complete, (1, 2, 2));
            assert_eq!(complete.required_pages_read, 4);
            let mut written = backend.trashed.lock().unwrap().clone();
            written.sort_unstable();
            assert_eq!(written, ["dk-a", "dk-b"]);
            assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
            assert!(!db.read_view().has_uploaded_dedup_key("dk-b").unwrap());
        }
    }

    #[test]
    fn sparse_collection_retry_finishes_before_optional_pages_and_keeps_both_sources() {
        use w2g_gphotos::search::SEARCH_RPC_LIMIT;
        use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec![
            "Screenshots & recordings".to_owned(),
            "Fixture Docs".to_owned(),
        ];
        record_budget_fixture(&db, "kw-item", "dk-a");
        record_budget_fixture(&db, "overlap-item", "dk-overlap");
        record_budget_fixture(&db, "col-only-item", "dk-col-only");
        record_budget_fixture(&db, "second-col-item", "dk-b");

        let (backend, client) = search_fixture_backend(KeywordFixture::EmptyCollectionThenMatch);

        // Preview can still plan the two keyword matches if quota runs out mid-collection.
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 4);
        let partial = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            true,
            None,
            false,
        )
        .unwrap();
        assert_scan(&partial, Partial, (2, 2, 0));
        assert_eq!(partial.completed_sources, 1);
        assert_eq!(partial.required_pages_read, 4);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 4);
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(db.read_view().has_uploaded_dedup_key("dk-overlap").unwrap());

        // Exactly enough for both keyword classes, four sparse pages and the second collection.
        backend.search_calls.store(0, Ordering::SeqCst);
        set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - 7);
        let summary = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap();
        assert_scan(&summary, Complete, (3, 4, 4));
        assert_eq!(summary.required_pages_read, 7);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 7);
        let mut trashed = backend.trashed.lock().unwrap().clone();
        trashed.sort_unstable();
        assert_eq!(trashed, ["dk-a", "dk-b", "dk-col-only", "dk-overlap"]);
        for key in ["dk-a", "dk-b", "dk-col-only", "dk-overlap"] {
            assert!(!db.read_view().has_uploaded_dedup_key(key).unwrap());
        }
        // Restoring by either source matches `dk-overlap`, proving both provenances were stored.
        assert_eq!(
            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
            2
        );
        assert_eq!(
            restore_test_source(
                &settings,
                &client,
                "collection:Screenshots & recordings",
                true
            )
            .unwrap(),
            2
        );
        assert_eq!(
            restore_test_source(&settings, &client, "collection:Fixture Docs", true).unwrap(),
            1
        );
    }

    #[test]
    fn scheduled_search_shares_one_budget_and_rations_empty_collection_pages() {
        use w2g_gphotos::search::{RpcBudget, SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC};
        use w2g_sync::maint::search_trash::SearchScanStatus::{Complete, Partial};

        assert_eq!((SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC), (55, 2700.0));
        for available in [2, 4, 7, 8, 55] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.scheduled_search_allow_all_albums = true;
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.collections = vec![
                "Screenshots & recordings".to_owned(),
                "Fixture Docs".to_owned(),
            ];
            record_budget_fixture(&db, "keyword", "dk-a");
            record_budget_fixture(&db, "second-collection", "dk-b");
            let (backend, client) = search_fixture_backend(KeywordFixture::EndlessEmptyCollection);
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
            let result =
                auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false)
                    .unwrap()
                    .search;
            let calls = available.min(8);
            assert_eq!(result.required_pages_read, calls);
            assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
            let mut budget =
                RpcBudget::default_at(Some(dir.path().join(".search_rpc_budget.json")));
            assert_eq!(budget.remaining(), available - calls);
            if available >= 7 {
                assert_eq!(result.capped_collections, ["Screenshots & recordings"]);
            } else {
                assert_eq!(result.capped_collections, Vec::<String>::new());
            }
            if available >= 8 {
                assert_scan(&result, Complete, (3, 2, 2));
                assert_eq!(
                    backend.trashed.lock().unwrap().as_slice(),
                    &["dk-a", "dk-b"]
                );
            } else {
                assert_eq!(result.status, Partial);
                assert!(!result.is_successful());
                assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
            }
            assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
            assert_eq!(
                db.read_view().has_uploaded_dedup_key("dk-b").unwrap(),
                available < 8
            );
        }
    }

    #[test]
    fn collection_auth_failure_cancels_changes_and_throttling_stops_further_reads() {
        use w2g_sync::maint::search_trash::SearchScanStatus::Partial;
        for status in [403, 429] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.collections = vec![
                "Screenshots & recordings".to_owned(),
                "Fixture Docs".to_owned(),
            ];
            record_budget_fixture(&db, "keyword", "dk-a");
            let (backend, client) = search_fixture_backend(KeywordFixture::CollectionHttp(status));
            let result = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                false,
                None,
                false,
            );
            if status == 403 {
                assert!(result.unwrap_err().is_google_auth_expired());
                assert_eq!(backend.search_calls.load(Ordering::SeqCst), 4);
                assert!(backend.trashed.lock().unwrap().is_empty());
            } else {
                let result = result.unwrap();
                assert_scan(&result, Partial, (2, 1, 1));
                assert_eq!(result.required_pages_read, 3);
                assert_eq!(result.unavailable_collections, Vec::<String>::new());
                // Two keyword reads, one empty collection page and three throttled attempts.
                assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);
                assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
            }
        }
    }

    #[test]
    fn collection_read_failures_skip_only_the_broken_collection() {
        use w2g_sync::maint::search_trash::SearchScanStatus::{Stalled, Unavailable};

        for (fixture, status, calls) in [
            (KeywordFixture::CollectionCursorCycle, Stalled, 6),
            (KeywordFixture::UnusableCollectionRows, Unavailable, 4),
            (KeywordFixture::CollectionHttp(400), Unavailable, 5),
        ] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.collections = vec![
                "Screenshots & recordings".to_owned(),
                "Fixture Docs".to_owned(),
            ];
            record_budget_fixture(&db, "kw-item", "dk-a");
            record_budget_fixture(&db, "overlap-item", "dk-overlap");
            record_budget_fixture(&db, "other-collection", "dk-b");
            let (backend, client) = search_fixture_backend(fixture);
            let result = search_and_trash_pass_with_sleep(
                &settings,
                &db.db_path,
                Some(&client),
                false,
                None,
                false,
            )
            .unwrap();
            let checked = if fixture == KeywordFixture::UnusableCollectionRows {
                2
            } else {
                3
            };
            assert_scan(&result, status, (checked, 3, 3));
            assert_eq!(result.completed_sources, 2);
            assert_eq!(
                result.required_pages_read,
                if status == Stalled { calls } else { calls - 1 }
            );
            assert_eq!(backend.search_calls.load(Ordering::SeqCst), calls);
            assert_eq!(
                backend.trashed.lock().unwrap().as_slice(),
                &["dk-a", "dk-overlap", "dk-b"]
            );
            assert!(!db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
            assert!(!db.read_view().has_uploaded_dedup_key("dk-b").unwrap());
        }
    }

    #[test]
    fn optional_read_failures_preserve_completed_sources_or_cancel_explicitly() {
        use w2g_gphotos::search::SEARCH_RPC_LIMIT;
        use w2g_sync::maint::search_trash::SearchScanStatus::Complete;

        for (mode, available, expected_attempts) in [
            (KeywordFixture::OptionalHttp(429), 7, 7),
            (KeywordFixture::OptionalHttp(429), 11, 9),
            (KeywordFixture::OptionalHttp(400), 11, 7),
            (KeywordFixture::OptionalHttp(401), 11, 7),
            (KeywordFixture::OptionalAborted, 11, 7),
        ] {
            for dry_run in [true, false] {
                let dir = TempDir::new().unwrap();
                let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
                settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
                settings.search_trash.collections = vec![
                    "Screenshots & recordings".to_owned(),
                    "Fixture Docs".to_owned(),
                ];
                record_budget_fixture(&db, "kw-item", "dk-a");
                record_budget_fixture(&db, "overlap-item", "dk-overlap");
                record_budget_fixture(&db, "col-only-item", "dk-col-only");
                record_budget_fixture(&db, "second-col-item", "dk-b");

                let (backend, client) = search_fixture_backend(mode);
                let stop = Arc::new(StopEvent::new());
                if mode == KeywordFixture::OptionalAborted {
                    *backend.stop_on_fixture_event.lock().unwrap() = Some(Arc::clone(&stop));
                }
                set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
                let result = search_and_trash_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&client),
                    dry_run,
                    Some(&stop),
                    false,
                );
                assert_eq!(
                    backend.search_calls.load(Ordering::SeqCst),
                    expected_attempts
                );
                if mode == KeywordFixture::OptionalHttp(401) {
                    assert!(result.unwrap_err().is_google_auth_expired());
                } else if mode == KeywordFixture::OptionalAborted {
                    let summary = result.unwrap();
                    assert_eq!(
                        summary.status,
                        w2g_sync::maint::search_trash::SearchScanStatus::Stopped
                    );
                    assert!(!summary.is_successful());
                } else {
                    let summary = result.unwrap();
                    assert_scan(&summary, Complete, (3, 4, if dry_run { 0 } else { 4 }));
                    assert_eq!(summary.completed_sources, 3);
                    assert_eq!(summary.required_pages_read, 6);
                    if !dry_run {
                        let mut trashed = backend.trashed.lock().unwrap().clone();
                        trashed.sort_unstable();
                        assert_eq!(trashed, ["dk-a", "dk-b", "dk-col-only", "dk-overlap"]);
                        assert_eq!(
                            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
                            2
                        );
                        assert_eq!(
                            restore_test_source(
                                &settings,
                                &client,
                                "collection:Screenshots & recordings",
                                true
                            )
                            .unwrap(),
                            2
                        );
                        assert_eq!(
                            restore_test_source(
                                &settings,
                                &client,
                                "collection:Fixture Docs",
                                true
                            )
                            .unwrap(),
                            1
                        );
                        continue;
                    }
                }
                assert!(backend.trashed.lock().unwrap().is_empty());
                for key in ["dk-a", "dk-b", "dk-col-only", "dk-overlap"] {
                    assert!(db.read_view().has_uploaded_dedup_key(key).unwrap());
                }
            }
        }
    }

    #[test]
    fn catalog_throttle_stops_further_reads_and_keeps_the_completed_keyword() {
        use w2g_sync::maint::search_trash::SearchScanStatus::Partial;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = ["Missing A", "Missing B", "Screenshots & recordings"]
            .map(str::to_owned)
            .into();
        record_budget_fixture(&db, "keyword", "dk-a");
        let (backend, client) = search_fixture_backend(KeywordFixture::CatalogThrottled);
        let result = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap();
        assert_scan(&result, Partial, (1, 1, 1));
        assert_eq!(result.completed_sources, 1);
        assert_eq!(result.required_pages_read, 2);
        // Two keyword classes, then exactly one exhausted catalog request; no second
        // lookup, recognized-collection page, or optional keyword continuation.
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-a"]);
        assert_eq!(
            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
            1
        );
    }

    #[test]
    fn malformed_required_keyword_does_not_prevent_an_independent_collection() {
        use w2g_sync::maint::search_trash::SearchScanStatus::Unavailable;
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        record_budget_fixture(&db, "keyword", "dk-a");
        record_budget_fixture(&db, "collection", "dk-b");
        let (backend, client) = search_fixture_backend(KeywordFixture::MalformedAfterFirst);
        let result = search_and_trash_pass_with_sleep(
            &settings,
            &db.db_path,
            Some(&client),
            false,
            None,
            false,
        )
        .unwrap();
        assert_scan(&result, Unavailable, (2, 1, 1));
        assert_eq!(result.completed_sources, 1);
        assert_eq!(result.required_pages_read, 2);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-b"]);
        assert!(db.read_view().has_uploaded_dedup_key("dk-a").unwrap());
        assert_eq!(
            restore_test_source(&settings, &client, "search:poster", true).unwrap(),
            0
        );
        assert_eq!(
            restore_test_source(
                &settings,
                &client,
                "collection:Screenshots & recordings",
                true
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn scheduled_cleanup_reports_search_changes_before_archive_login_failed() {
        use w2g_core::config_profiles::ScheduledCleanup;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
        settings.search_trash.scheduled_archive_allow_all_albums = true;
        settings.search_trash.scheduled_search_allow_all_albums = true;
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        record_budget_fixture(&db, "keyword", "dk1");
        let backend = Arc::new(MockFeMaintenanceBackend {
            expired_archive_login: true,
            ..Default::default()
        });
        let client = mock_gp_client(&backend);
        let result = auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false)
            .unwrap_err();

        assert!(result.is_google_auth_expired());
        assert!(matches!(
            result,
            w2g_sync::maint::MaintError::ApplyIncomplete { applied: 1, .. }
        ));
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk1"]);
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 1);
        assert!(!db.read_view().has_uploaded_dedup_key("dk1").unwrap());
    }

    #[test]
    fn scheduled_both_applies_only_authorized_archive_when_search_is_quota_blocked() {
        use w2g_core::config_profiles::ScheduledCleanup;
        use w2g_gphotos::search::SEARCH_RPC_LIMIT;
        use w2g_sync::maint::search_trash::SearchScanStatus::{Deferred, Partial};

        for (available, status) in [(0, Deferred), (1, Partial)] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
            settings.search_trash.scheduled_archive_allow_all_albums = true;
            settings.search_trash.scheduled_search_allow_all_albums = true;
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            record_budget_fixture(&db, "keyword", "dk1");
            record_budget_fixture(&db, "archive", "fixture-archive-only");
            set_recent_budget_usage(dir.path(), SEARCH_RPC_LIMIT - available);
            let backend = Arc::new(MockFeMaintenanceBackend {
                archive_keys: Mutex::new(vec!["fixture-archive-only".to_owned()]),
                ..Default::default()
            });
            let rpc: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
            let client = GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false);
            let result =
                auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&client), None, false)
                    .unwrap();
            assert_scan(&result.search, status, (available, available, 0));
            assert_eq!(result.archive.trashed, 1);
            assert!(result.has_failures());
            assert_eq!(
                backend.trashed.lock().unwrap().as_slice(),
                &["fixture-archive-only"]
            );
            assert_eq!(
                *backend.archived.lock().unwrap(),
                Vec::<(Vec<String>, bool)>::new()
            );
            let notes = db
                .read_view()
                .uploaded_notes_for_dedup_keys(&["dk1"])
                .unwrap();
            assert_eq!(notes["dk1"], None);
            assert!(
                !db.read_view()
                    .has_uploaded_dedup_key("fixture-archive-only")
                    .unwrap()
            );
        }
    }

    #[test]
    fn search_trash_respects_album_include_exclude_and_prunes_empty_scopes() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        let db_path = db.db_path.clone();

        for (uid, alb, dk) in [
            ("u1", "AlbA", "dk-a"),
            ("u2", "AlbB", "dk-b"),
            ("u3", "AlbC", "dk-c"),
        ] {
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &["p1".to_owned()],
                    &[make_uploaded_dedup_photo(&format!("pid-{uid}"), "p1", dk)],
                    Some(alb),
                    &[PostRecord::new("p1")],
                )
                .unwrap();
        }
        drop(db);

        let backend = Arc::new(MultiItemSearchBackend {
            search_calls: AtomicUsize::new(0),
            keyword_fixture: KeywordFixture::Normal,
            trashed: Mutex::new(Vec::new()),
            archived: Mutex::new(Vec::new()),
            stop_on_fixture_event: Mutex::default(),
        });
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MultiItemSearchBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        // 1. Disjoint shared and keyword include lists make zero RPC calls.
        settings.search_trash.include_albums = Some(vec!["AlbA".to_owned()]);
        settings.search_trash.keywords = [(
            "couple".to_owned(),
            KeywordScope::Filtered {
                only: Some(vec!["AlbC".to_owned()]),
                except: vec![],
            },
        )]
        .into();
        let pruned =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
                .unwrap();
        assert_eq!(pruned.sources_checked, 0);
        assert_eq!(pruned.matched, 0);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);

        // 2. Pass-wide `include_albums = ["AlbA", "AlbB"]` + `exclude_albums = ["AlbB"]` applies to both keywords and collections.
        settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
        settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
        settings.search_trash.include_albums = Some(vec!["AlbA".to_owned(), "AlbB".to_owned()]);
        settings.search_trash.exclude_albums = vec!["AlbB".to_owned()];
        let sum =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
                .unwrap();
        assert_eq!(sum.sources_checked, 2);
        assert_eq!(sum.matched, 1);
        assert_eq!(sum.trashed, 1);
        // `dk-b` (excluded) and `dk-c` (not in include_albums) are counted per source; `dk-foreign` is ignored.
        assert_eq!(sum.skipped_excluded, 4);
        assert_eq!(*backend.trashed.lock().unwrap(), vec!["dk-a".to_owned()]);
    }

    fn seed_shared_search_keys(db: &SyncDatabase) {
        for (uid, pid, album, key, media_key) in [
            ("u1", "only-a", "AlbA", Some("dk-a"), "mk-a"),
            ("u1", "shared-a", "AlbA", Some("dk-b"), "mk-b"),
            ("u2", "shared-b", "AlbB", Some("dk-b"), "mk-b"),
            ("u1", "alias-a", "AlbA", Some("dk-c"), "mk-c"),
            ("u2", "alias-b", "AlbB", None, "mk-c"),
        ] {
            let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
            photo.media_key = Some(media_key.to_owned());
            photo.dedup_key = key.map(str::to_owned);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[pid],
                    &[photo],
                    Some(album),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
        }
    }

    #[test]
    fn manual_scoped_search_actions_skip_shared_items_and_media_key_aliases() {
        for archive in [false, true] {
            let dir = TempDir::new().unwrap();
            let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
            settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
            settings.search_trash.collections = vec!["Screenshots & recordings".to_owned()];
            if archive {
                settings.search_trash.exclude_albums = vec!["AlbB".to_owned()];
            } else {
                settings.search_trash.include_albums = Some(vec!["AlbA".to_owned()]);
            }
            seed_shared_search_keys(&db);
            let backend = Arc::new(MultiItemSearchBackend {
                search_calls: AtomicUsize::new(0),
                keyword_fixture: KeywordFixture::Normal,
                trashed: Mutex::new(Vec::new()),
                archived: Mutex::new(Vec::new()),
                stop_on_fixture_event: Mutex::default(),
            });
            let gp = GPhotosClient::with_backend(
                "auth=mock",
                Arc::<MultiItemSearchBackend>::clone(&backend),
            );
            if archive {
                let preview = search_and_archive_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&gp),
                    true,
                    None,
                    false,
                )
                .unwrap();
                let applied = search_and_archive_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&gp),
                    false,
                    None,
                    false,
                )
                .unwrap();
                assert_eq!((preview.matched, preview.archived), (1, 0));
                assert_eq!(
                    (applied.matched, applied.archived, applied.skipped_excluded),
                    (1, 1, 4)
                );
                assert_eq!(*backend.archived.lock().unwrap(), ["dk-a"]);
            } else {
                let preview = search_and_trash_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&gp),
                    true,
                    None,
                    false,
                )
                .unwrap();
                let applied = search_and_trash_pass_with_sleep(
                    &settings,
                    &db.db_path,
                    Some(&gp),
                    false,
                    None,
                    false,
                )
                .unwrap();
                assert_eq!((preview.matched, preview.trashed), (1, 0));
                assert_eq!(
                    (applied.matched, applied.trashed, applied.skipped_excluded),
                    (1, 1, 4)
                );
                assert_eq!(*backend.trashed.lock().unwrap(), ["dk-a"]);
            }
            for (uid, pid) in [
                ("u1", "shared-a"),
                ("u2", "shared-b"),
                ("u1", "alias-a"),
                ("u2", "alias-b"),
            ] {
                let row = db.query_photo_detail(uid, pid).unwrap().unwrap().item;
                assert_eq!(row.status, "uploaded");
                assert_eq!(row.last_error, None);
            }
        }
    }

    #[derive(Default)]
    struct PaginatedAutoTrashBackend {
        search_calls: AtomicUsize,
        archive_calls: AtomicUsize,
        trashed: Mutex<Vec<String>>,
    }

    impl RpcBackend for PaginatedAutoTrashBackend {
        fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }
        fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
            Err(RpcError::Other(
                "unexpected upload_file in test mock".to_owned(),
            ))
        }
        fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
            Err(RpcError::Other(
                "unexpected commit_upload in test mock".to_owned(),
            ))
        }
        fn commit_uploads(
            &self,
            _: &[CommitItem],
            _: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Err(RpcError::Other(
                "unexpected commit_uploads in test mock".to_owned(),
            ))
        }
        fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
            Err(RpcError::Other(
                "unexpected create_album in test mock".to_owned(),
            ))
        }
        fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected add_media_to_album in test mock".to_owned(),
            ))
        }
        fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.trashed
                .lock()
                .unwrap()
                .extend(dedup_keys.iter().cloned());
            Ok(())
        }
        fn search_items_jspb(&self, args: &Value) -> Result<Value, RpcError> {
            self.search_calls.fetch_add(1, Ordering::SeqCst);
            if args[6].as_i64() != Some(1) {
                return Ok(json!([[], Value::Null]));
            }
            match args[2].as_str() {
                None => Ok(json!([[["id-1", null, null, "dk-excl"]], "p2"])),
                Some("p2") => Ok(json!([[["id-2", null, null, "dk-target"]], Value::Null])),
                _ => Ok(json!([[], Value::Null])),
            }
        }
        fn search_items_proto(&self, _: &[u8]) -> Result<Vec<u8>, RpcError> {
            Ok(Vec::new())
        }
        fn get_user_trash_page(&self, _: Option<&str>) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn restore_remote_media_from_trash(&self, _: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_archived(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn get_user_archive_page(&self, token: Option<&str>, _: usize) -> Result<Value, RpcError> {
            self.archive_calls.fetch_add(1, Ordering::SeqCst);
            if token.is_none() {
                Ok(json!([[["id-arch", null, null, "dk-arch"]], Value::Null]))
            } else {
                Ok(json!([[], Value::Null]))
            }
        }
        fn get_collection_page(&self, _: &str, _: &str) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn set_collection_cover(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
        fn reorder_collection_by_timestamp(&self, _: &str, _: bool) -> Result<Value, RpcError> {
            Ok(json!([]))
        }
    }

    #[test]
    fn scheduled_cleanup_reports_stop_only_when_a_scope_can_run() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let mut settings = Settings::with_defaults(Vec::new(), db_path.clone());
        settings.app_home = dir.path().to_path_buf();
        settings.search_trash.keywords = [(r#""MENU""#.to_owned(), KeywordScope::All)].into();
        settings.search_trash.include_albums = Some(Vec::new());
        let backend = Arc::new(PaginatedAutoTrashBackend::default());
        let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", rpc);

        let stop = StopEvent::new();
        stop.set();
        let empty =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(&stop), false).unwrap();
        assert!(!empty.has_failures());
        assert_eq!(empty.search.trashed, 0);

        settings.search_trash.include_albums = Some(vec!["AlbTarget".to_owned()]);
        let stopped =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(&stop), false);
        assert!(matches!(
            stopped,
            Err(w2g_sync::maint::MaintError::ScheduledCleanupStoppedBeforeScan)
        ));
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
        assert!(backend.trashed.lock().unwrap().is_empty());
        assert!(!db_path.exists());
    }

    #[test]
    fn scheduled_search_requires_scope_and_never_sweeps_archive() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        let db_path = db.db_path.clone();

        for (uid, pid, alb, dk) in [
            ("u1", "pid-excl", "AlbProtected", "dk-excl"),
            ("u2", "pid-tgt", "AlbTarget", "dk-target"),
            ("u3", "pid-arch", "AlbTarget", "dk-arch"),
        ] {
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &["p1".to_owned()],
                    &[make_uploaded_dedup_photo(pid, "p1", dk)],
                    Some(alb),
                    &[PostRecord::new("p1")],
                )
                .unwrap();
        }
        drop(db);

        let backend = Arc::new(PaginatedAutoTrashBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

        // Unscoped keyword deepens past page 1 with leftover budget, finding `dk-target` on page 2.
        settings.search_trash.keywords = [("\"MENU\"".to_owned(), KeywordScope::All)].into();
        let unscoped =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
                .unwrap();
        assert_eq!(unscoped.matched, 2);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 3);

        // A keyword with an `only` list walks page 2 and finds `dk-target`.
        settings.search_trash.keywords["\"MENU\""] = KeywordScope::Filtered {
            only: Some(vec!["AlbTarget".to_owned()]),
            except: vec![],
        };
        let scoped_inc =
            search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
                .unwrap();
        assert_eq!(scoped_inc.matched, 1);
        assert_eq!(scoped_inc.skipped_excluded, 1);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);

        // An explicit empty include list disables scheduled Search even with broad opt-in.
        settings.search_trash.scheduled_search_allow_all_albums = true;
        settings.search_trash.keywords["\"MENU\""] = KeywordScope::All;
        settings.search_trash.include_albums = Some(Vec::new());
        let empty =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
        assert!(!empty.has_failures());
        assert_eq!(empty.search.trashed, 0);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 6);

        // With explicit broad opt-in and no include list, Search still honors keyword exclusions.
        settings.search_trash.include_albums = None;
        settings.search_trash.keywords["\"MENU\""] = KeywordScope::Filtered {
            only: None,
            except: vec!["AlbProtected".to_owned()],
        };
        let auto_sum =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
        assert_eq!(auto_sum.search.matched, 1);
        assert_eq!(auto_sum.search.trashed, 1);
        assert_eq!(auto_sum.search.skipped_excluded, 1);
        assert_eq!(auto_sum.archive.trashed, 0);
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-target"]);

        let archive = archive_to_trash_pass_with_sleep(
            &settings.gp_auth_data,
            &db_path,
            Some(&gp),
            false,
            None,
            false,
        )
        .unwrap();
        assert_eq!(archive.trashed, 1);
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            vec!["dk-target".to_owned(), "dk-arch".to_owned()]
        );
    }

    #[test]
    fn scheduled_search_keeps_unscoped_keywords_off_until_explicit_opt_in() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        let config = dir.path().join("config.toml");
        let db_path = db.db_path.clone();
        for (uid, pid, album, key) in [
            ("u1", "target", "Album A", "dk-target"),
            ("u2", "untouched", "Album B", "dk-excl"),
        ] {
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[pid],
                    &[make_uploaded_dedup_photo(pid, pid, key)],
                    Some(album),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
        }
        drop(db);

        let backend = Arc::new(PaginatedAutoTrashBackend::default());
        let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", rpc);
        let args = LoadSettingsArgs {
            config: config.clone(),
            db: db_path,
            maintenance: true,
            ..Default::default()
        };
        let store = MemoryCredentialStore::default();
        let run = |consent: &str| {
            std::fs::write(
                &config,
                format!(
                    "[desktop]\nauto_trash_enabled = true\n[search_trash]\n{consent}\
                     [search_trash.keywords]\nposter = {{ only = [\"Album A\"] }}\nmenu = \"all\""
                ),
            )
            .unwrap();
            let settings =
                load_settings_with_albums_and_store(&args, dir.path(), &[], &store).unwrap();
            let scope = settings.search_trash.search_scope_summary();
            let report =
                auto_trash_pass_with_sleep(&settings, &settings.db_path, Some(&gp), None, false)
                    .unwrap();
            assert_eq!(report.search.trashed, 1);
            assert_eq!(report.archive.trashed, 0);
            (
                scope.active_sources,
                scope.unrestricted_search_sources,
                report.search.sources_checked,
            )
        };

        assert_eq!(run(""), (1, 0, 1));
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk-target"]);
        assert!(
            w2g_db::ReadOnlyDb::open(&args.db)
                .unwrap()
                .has_uploaded_dedup_key("dk-excl")
                .unwrap()
        );

        // A separately opted-in, reloaded configuration can include the unfiltered keyword.
        assert_eq!(run("scheduled_search_allow_all_albums = true\n"), (2, 1, 2));
        assert_eq!(
            backend.trashed.lock().unwrap().as_slice(),
            &["dk-target", "dk-excl"]
        );
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn scheduled_both_and_archive_only_report_totals_and_respect_shared_owners() {
        use w2g_core::config_profiles::ScheduledCleanup;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.app_home = dir.path().to_path_buf();
        let db_path = db.db_path.clone();
        for (pid, key) in [("target", "dk-target"), ("archive", "dk-arch")] {
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &[pid],
                    &[make_uploaded_dedup_photo(pid, pid, key)],
                    Some("AlbTarget"),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
        }
        drop(db);
        let backend = Arc::new(PaginatedAutoTrashBackend {
            search_calls: AtomicUsize::new(0),
            archive_calls: AtomicUsize::new(0),
            trashed: Mutex::new(Vec::new()),
        });
        let rpc: Arc<dyn RpcBackend> = Arc::<PaginatedAutoTrashBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", rpc);
        settings.search_trash.keywords = [("\"MENU\"".to_owned(), KeywordScope::All)].into();
        settings.search_trash.include_albums = Some(vec!["AlbTarget".to_owned()]);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::Both;
        settings.search_trash.scheduled_archive_allow_all_albums = true;

        let report =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
        assert_eq!((report.search.trashed, report.archive.trashed), (1, 1));
        assert_eq!(
            backend.trashed.lock().unwrap().as_slice(),
            &["dk-target", "dk-arch"]
        );
        let searches = backend.search_calls.load(Ordering::SeqCst);

        settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
        let report =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
        assert_eq!(report.search.sources_checked, 0);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), searches);
        assert_eq!(backend.archive_calls.load(Ordering::SeqCst), 2);

        let db = SyncDatabase::open(&db_path).unwrap();
        db.photos
            .restore_trashed_by_dedup_keys_any_note(&["dk-target"])
            .unwrap();
        db.photos
            .record_batch_sync(
                "u2",
                1,
                &["shared"],
                &[make_uploaded_dedup_photo("shared", "shared", "dk-target")],
                Some("Outside scope"),
                &[PostRecord::new("shared")],
            )
            .unwrap();
        drop(db);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
        let protected =
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), None, false).unwrap();
        assert_eq!(protected.search.trashed, 0);
        assert_eq!(
            backend.trashed.lock().unwrap().as_slice(),
            &["dk-target", "dk-arch"]
        );
    }

    #[test]
    fn stopped_archive_listing_is_not_a_successful_empty_scan() {
        use w2g_core::config_profiles::ScheduledCleanup;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
        settings.search_trash.scheduled_archive_allow_all_albums = true;
        record_budget_fixture(&db, "archive-tracked", "archive-page-two");
        let stop = Arc::new(StopEvent::new());
        let backend = Arc::new(MockFeMaintenanceBackend {
            scripted_archive_pages: Mutex::new(
                [
                    json!([[], "archive-page-two"]),
                    json!([[["id-arch", null, null, "archive-page-two"]], null]),
                ]
                .into(),
            ),
            stop_after_archive_list: Mutex::new(Some(Arc::clone(&stop))),
            ..MockFeMaintenanceBackend::default()
        });
        let gp = mock_gp_client(&backend);
        let run = || {
            auto_trash_pass_with_sleep(&settings, &db.db_path, Some(&gp), Some(&stop), false)
                .unwrap()
        };

        let stopped = run();
        assert!(stop.is_set());
        assert!(stopped.archive.scan_stopped && stopped.has_failures());
        assert_eq!(stopped.archive.not_completed, None, "no plan was made");
        assert_eq!(backend.scripted_archive_pages.lock().unwrap().len(), 1);
        assert!(backend.trashed.lock().unwrap().is_empty());
        assert!(
            db.read_view()
                .has_uploaded_dedup_key("archive-page-two")
                .unwrap()
        );
        let stopped_json = serde_json::to_value(&stopped.archive).unwrap();
        assert_eq!(stopped_json["scan_stopped"], true);

        // The same stop on a terminal empty page does not leave an unread page.
        *backend.scripted_archive_pages.lock().unwrap() = [json!([[], null])].into();
        stop.clear();
        let complete = run();
        assert!(stop.is_set());
        assert!(!complete.archive.scan_stopped && !complete.has_failures());
        assert_archive_trash_counts(&complete.archive, 0, 0, 0);
        assert!(backend.scripted_archive_pages.lock().unwrap().is_empty());
        assert!(backend.trashed.lock().unwrap().is_empty());
        let complete_json = serde_json::to_value(&complete.archive).unwrap();
        assert!(complete_json.get("scan_stopped").is_none());
    }

    #[test]
    fn scheduled_archive_to_trash_reports_partial_apply_after_stop() {
        use w2g_core::config_profiles::ScheduledCleanup;

        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.search_trash.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
        settings.search_trash.scheduled_archive_allow_all_albums = true;
        let db_path = db.db_path.clone();

        let keys: Vec<_> = (0..51).map(|i| format!("archive-fixture-{i:02}")).collect();
        let photos: Vec<_> = keys
            .iter()
            .map(|key| make_uploaded_dedup_photo(key, "archive-post", key))
            .collect();
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["archive-post"],
                &photos,
                Some("Fixture Album"),
                &[PostRecord::new("archive-post")],
            )
            .unwrap();
        drop(db);

        let stop = Arc::new(StopEvent::new());
        let backend = Arc::new(MockFeMaintenanceBackend {
            archive_keys: Mutex::new(keys.clone()),
            stop_after_archive_list: Mutex::new(Some(Arc::clone(&stop))),
            stop_after_trash: Mutex::new(Some(Arc::clone(&stop))),
            ..MockFeMaintenanceBackend::default()
        });
        let gp = mock_gp_client(&backend);
        let run = || {
            auto_trash_pass_with_sleep(&settings, &db_path, Some(&gp), Some(stop.as_ref()), false)
                .unwrap()
        };
        let ro = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
        let trashed = || {
            ro.trashed_dedup_keys_with_note(MANUAL_ARCHIVE_TRASH_NOTE)
                .unwrap()
        };

        let stopped_before_first_batch = run();
        assert!(stop.is_set());
        assert_archive_trash_counts(&stopped_before_first_batch.archive, 51, 0, 0);
        assert_eq!(
            serde_json::to_value(&stopped_before_first_batch.archive).unwrap()["not_completed"],
            51
        );
        assert!(stopped_before_first_batch.has_failures());
        assert_eq!(*backend.trashed.lock().unwrap(), Vec::<String>::new());
        assert!(ro.has_uploaded_dedup_key(&keys[0]).unwrap());

        *backend.stop_after_archive_list.lock().unwrap() = None;
        stop.clear();
        let stopped = run();
        assert!(stop.is_set());
        assert_eq!(stopped.search.sources_checked, 0);
        assert_archive_trash_counts(&stopped.archive, 51, 50, 0);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), &keys[..50]);
        assert_eq!(trashed().as_slice(), &keys[..50]);
        assert!(ro.has_uploaded_dedup_key(&keys[50]).unwrap());

        // The fake Archive listing stays stale; the retry must act only on the untouched key.
        stop.clear();
        let resumed = run();
        assert!(stop.is_set());
        assert_archive_trash_counts(&resumed.archive, 1, 1, 0);
        assert_eq!(backend.trashed.lock().unwrap().as_slice(), keys.as_slice());
        assert_eq!(trashed(), keys);
        assert!(!resumed.has_failures(), "the last planned batch settled");
        let resumed_report = serde_json::to_value(&resumed.archive).unwrap();
        assert!(resumed_report.get("not_completed").is_none());

        assert!(
            stopped.has_failures(),
            "scheduled cleanup must not report success with one archive item still unprocessed"
        );
        let stopped_report = serde_json::to_value(&stopped.archive).unwrap();
        assert_eq!(stopped_report["not_completed"], 1);
    }

    mod split_repair {
        use super::*;

        struct LateInject {
            collection_id: String,
            photo_id: String,
            dedup_key: String,
            db_path: std::path::PathBuf,
            album_name: String,
            uid: String,
            pid: String,
            post_id: String,
            year: i32,
            media_key: String,
        }

        pub(super) struct SplitMockBackend {
            collections: Mutex<HashMap<String, Vec<(String, String)>>>,
            page_size: usize,
            page_override: Option<(&'static str, &'static str, Value)>,
            clear_after_listing: Option<&'static str>,
            ignore_removals: bool,
            stop_after_removal: Option<Arc<StopEvent>>,
            late_inject: Mutex<Option<LateInject>>,
            hash_to_mk: Mutex<HashMap<Vec<u8>, String>>,
            covers: Mutex<HashMap<String, String>>,
            created: Mutex<Vec<(String, String, Vec<String>)>>,
            add_media_results: Mutex<std::collections::VecDeque<Result<(), RpcError>>>,
            add_media_calls: Mutex<Vec<(String, usize)>>,
            reordered: Mutex<Vec<(String, bool)>>,
            set_covers: Mutex<Vec<(String, String)>>,
            pub(super) removed: Mutex<Vec<Vec<String>>>,
            removed_items: Mutex<Vec<String>>,
            pub(super) library_albums: Mutex<Vec<w2g_gphotos::rpc::protocol::AlbumItem>>,
            next_id: AtomicUsize,
        }

        impl SplitMockBackend {
            pub(super) fn new() -> Self {
                Self {
                    collections: Mutex::new(HashMap::new()),
                    page_size: usize::MAX,
                    page_override: None,
                    clear_after_listing: None,
                    ignore_removals: false,
                    stop_after_removal: None,
                    late_inject: Mutex::new(None),
                    hash_to_mk: Mutex::new(HashMap::new()),
                    covers: Mutex::new(HashMap::new()),
                    created: Mutex::new(Vec::new()),
                    add_media_results: Mutex::new(std::collections::VecDeque::new()),
                    add_media_calls: Mutex::new(Vec::new()),
                    reordered: Mutex::new(Vec::new()),
                    set_covers: Mutex::new(Vec::new()),
                    removed: Mutex::new(Vec::new()),
                    removed_items: Mutex::new(Vec::new()),
                    library_albums: Mutex::new(Vec::new()),
                    next_id: AtomicUsize::new(1),
                }
            }
        }

        const DIGEST_2020: &[u8; 20] = b"0123456789abcdef0120";

        fn mock_collection_entry(album: &str, mk: &str) -> (String, String) {
            // Album item IDs are collection-specific, but a photo keeps its dedup key.
            let dk = if mk == "mk-2020-rec" {
                w2g_gphotos::dedup::sha1_bytes_to_dedup_key(DIGEST_2020)
            } else {
                mk.strip_prefix("mk-")
                    .map_or_else(|| format!("dk-for-{mk}"), |rest| format!("dk-{rest}"))
            };
            (format!("{album}-pid-{mk}"), dk)
        }

        impl RpcBackend for SplitMockBackend {
            fn find_remote_media_by_hash(
                &self,
                sha1_hash: &[u8],
            ) -> Result<Option<String>, RpcError> {
                Ok(self.hash_to_mk.lock().unwrap().get(sha1_hash).cloned())
            }
            fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
                Ok(ScottyTicket::default())
            }
            fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
                Ok(String::new())
            }
            fn commit_uploads(
                &self,
                _: &[CommitItem],
                _: UploadQuality,
            ) -> Result<Vec<Option<String>>, RpcError> {
                Ok(Vec::new())
            }
            fn create_album(
                &self,
                album_name: &str,
                media_keys: &[String],
            ) -> Result<String, RpcError> {
                let id = format!("new-alb-{}", self.next_id.fetch_add(1, Ordering::SeqCst));
                let items: Vec<(String, String)> = media_keys
                    .iter()
                    .map(|mk| mock_collection_entry(&id, mk))
                    .collect();
                self.collections.lock().unwrap().insert(id.clone(), items);
                self.created.lock().unwrap().push((
                    album_name.to_owned(),
                    id.clone(),
                    media_keys.to_vec(),
                ));
                // Simulate a concurrent sync attach landing in an old collection
                // (and settling in the DB) while the repair runs unlocked.
                let inject = self.late_inject.lock().unwrap().take();
                if let Some(inject) = inject {
                    let mut collections = self.collections.lock().unwrap();
                    collections
                        .entry(inject.collection_id.clone())
                        .or_default()
                        .push((inject.photo_id.clone(), inject.dedup_key.clone()));
                    drop(collections);
                    let inject_db = SyncDatabase::open(&inject.db_path).unwrap();
                    let mut rec =
                        PhotoRecord::new(&inject.pid, &inject.post_id, PhotoStatus::Uploaded);
                    rec.taken_ts = Some(
                        w2g_core::datetime::display_year_start_unix_secs(inject.year).unwrap()
                            as f64
                            + 100.0,
                    );
                    rec.media_key = Some(inject.media_key.clone());
                    rec.dedup_key = Some(inject.dedup_key.clone());
                    let post_ids = vec![inject.post_id.clone()];
                    let posts = vec![PostRecord::new(&inject.post_id)];
                    inject_db
                        .photos
                        .record_batch_sync(
                            &inject.uid,
                            1,
                            &post_ids,
                            &[rec],
                            Some(&inject.album_name),
                            &posts,
                        )
                        .unwrap();
                }
                Ok(id)
            }
            fn add_media_to_album(
                &self,
                album_media_key: &str,
                media_keys: &[String],
            ) -> Result<(), RpcError> {
                self.add_media_calls
                    .lock()
                    .unwrap()
                    .push((album_media_key.to_owned(), media_keys.len()));
                let scripted = self.add_media_results.lock().unwrap().pop_front();
                if let Some(res) = scripted {
                    res?;
                }
                let mut guard = self.collections.lock().unwrap();
                let entry = guard.entry(album_media_key.to_owned()).or_default();
                for mk in media_keys {
                    entry.push(mock_collection_entry(album_media_key, mk));
                }
                Ok(())
            }
            fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
                Ok(LibraryPage {
                    albums: self.library_albums.lock().unwrap().clone(),
                    ..LibraryPage::default()
                })
            }
            fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
                Ok(LibraryPage::default())
            }
            fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
                Ok(())
            }
            fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
                Ok(())
            }
            fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
                Ok(())
            }
            fn move_remote_media_to_trash(&self, _: &[String]) -> Result<(), RpcError> {
                Ok(())
            }
            fn get_collection_page(&self, album_id: &str, token: &str) -> Result<Value, RpcError> {
                if let Some((id, page, response)) = &self.page_override
                    && (album_id, token) == (*id, *page)
                {
                    return Ok(response.clone());
                }
                let mut guard = self.collections.lock().unwrap();
                let Some(items) = guard.get_mut(album_id) else {
                    return Err(RpcError::HttpStatus {
                        status: 404,
                        url: String::new(),
                        body: String::new(),
                        retry_after: None,
                    });
                };
                let start = if token.is_empty() {
                    0
                } else {
                    token.parse::<usize>().unwrap()
                };
                let end = start.saturating_add(self.page_size).min(items.len());
                let next = (end < items.len()).then(|| end.to_string());
                let arr_items: Vec<Value> = items[start..end]
                    .iter()
                    .map(|(mk, dk)| json!([mk, ["https://lh3/t"], "100", dk]))
                    .collect();
                if next.is_none() && self.clear_after_listing == Some(album_id) {
                    items.clear();
                }
                let mut info = vec![Value::Null; 41];
                if let Some(cov) = self.covers.lock().unwrap().get(album_id) {
                    info[40] = json!(cov);
                }
                Ok(json!([null, arr_items, next, info]))
            }
            fn set_collection_cover(
                &self,
                album_id: &str,
                _: &str,
                photo_id: &str,
                _: &str,
            ) -> Result<Value, RpcError> {
                self.set_covers
                    .lock()
                    .unwrap()
                    .push((album_id.to_owned(), photo_id.to_owned()));
                Ok(json!([]))
            }
            fn reorder_collection_by_timestamp(
                &self,
                album_id: &str,
                descending: bool,
            ) -> Result<Value, RpcError> {
                self.reordered
                    .lock()
                    .unwrap()
                    .push((album_id.to_owned(), descending));
                Ok(json!([]))
            }
            fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
                self.removed.lock().unwrap().push(album_ids.to_vec());
                Ok(())
            }
            fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
                self.removed_items
                    .lock()
                    .unwrap()
                    .extend(album_item_keys.iter().cloned());
                if self.ignore_removals {
                    return Ok(());
                }
                let mut collections = self.collections.lock().unwrap();
                for entries in collections.values_mut() {
                    entries.retain(|(photo_id, _)| !album_item_keys.contains(photo_id));
                }
                if let Some(stop) = &self.stop_after_removal {
                    stop.set();
                }
                Ok(())
            }
        }

        #[test]
        fn count_years_sums_duplicate_years() {
            assert_eq!(
                count_years(&[2020, 2019, 2020, 2021, 2020]),
                [(2019, 1), (2020, 3), (2021, 1)].into_iter().collect()
            );
        }

        #[test]
        fn plain_split_rejects_uploaded_years_outside_every_shard() {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_db::ReadOnlyDb;

            let dir = TempDir::new().unwrap();
            let (_settings, db) =
                temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["u1".to_owned()])]);
            let db_path = db.db_path.clone();
            db.albums.set_album_id("Alb", "primary").unwrap();
            db.albums
                .upsert_album_shard("Alb", 2020, 2022, "shard-2020", true)
                .unwrap();

            let mut records = Vec::new();
            let mut posts = Vec::new();
            let mut post_ids = Vec::new();
            for (year, prefix) in [(2010, "old"), (2011, "mid")] {
                for i in 0..4 {
                    let pid = format!("{prefix}_{i}");
                    let post_id = format!("post_{prefix}_{i}");
                    let mut rec = PhotoRecord::new(pid, post_id.clone(), PhotoStatus::Uploaded);
                    rec.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 100.0);
                    rec.media_key = Some(format!("mk-{prefix}-{i}"));
                    records.push(rec);
                    posts.push(PostRecord::new(post_id.clone()));
                    post_ids.push(post_id);
                }
            }
            db.photos
                .record_batch_sync("u1", 1, &post_ids, &records, Some("Alb"), &posts)
                .unwrap();
            drop(db);

            let ro = ReadOnlyDb::open(&db_path).unwrap();
            let err = plan_album_split_ro(&ro, "Alb", 4, false).unwrap_err();
            assert!(
                matches!(err, w2g_sync::maint::MaintError::Validation(_)),
                "unexpected error: {err}"
            );
            assert!(err.to_string().contains("--rebalance"));
            // The promoted rebalance plan covers the previously unsharded years.
            let promoted = plan_album_split_ro(&ro, "Alb", 4, true).unwrap().unwrap();
            assert!(
                promoted
                    .new_shards
                    .iter()
                    .any(|s| s.start_year <= 2010 && s.end_year >= 2010)
            );
        }

        #[test]
        fn year_shard_planner_packs_ranges_and_edge_cases() {
            let (shards, rem) = plan_year_ranges(
                "Album Mẫu",
                &[
                    (2015, 2_000),
                    (2018, 4_000),
                    (2021, 5_000),
                    (2022, 6_000),
                    (2024, 5_000),
                    (2025, 4_000),
                ],
                18_000,
            )
            .unwrap();
            // Pack target is 2/3 of the 18k trigger (12k): the shard stops at 2021.
            assert_eq!(shards.len(), 1);
            assert_eq!(shards[0].start_year, 2015);
            assert_eq!(shards[0].end_year, 2021);
            assert_eq!(shards[0].title, "Album Mẫu 2015\u{2013}2021");
            assert_eq!(shards[0].count, 11_000);
            assert_eq!(rem, 15_000);

            let (single, rem_single) =
                plan_year_ranges("Artist", &[(2022, 5), (2025, 2)], 6).unwrap();
            assert_eq!(single.len(), 1);
            assert_eq!(single[0].title, "Artist 2022");
            assert_eq!(rem_single, 2);

            let (multi, rem_multi) = plan_year_ranges(
                "Artist",
                &[(2019, 12_000), (2020, 8_000), (2021, 8_000), (2025, 5_000)],
                18_000,
            )
            .unwrap();
            assert_eq!(multi.len(), 2);
            assert_eq!(multi[0].title, "Artist 2019");
            assert_eq!(multi[1].title, "Artist 2020");
            assert_eq!(rem_multi, 13_000);

            let (multi_40k, rem_40k) = plan_year_ranges(
                "Artist",
                &[
                    (2019, 12_000),
                    (2020, 12_000),
                    (2021, 12_000),
                    (2025, 4_000),
                ],
                18_000,
            )
            .unwrap();
            assert_eq!(multi_40k.len(), 2);
            assert_eq!(multi_40k[0].title, "Artist 2019");
            assert_eq!(multi_40k[1].title, "Artist 2020");
            assert_eq!(rem_40k, 16_000);

            let (only_one_year, rem_one) =
                plan_year_ranges("Artist", &[(2025, 19_000)], 18_000).unwrap();
            assert_eq!(only_one_year, Vec::new());
            assert_eq!(rem_one, 19_000);
        }

        #[test]
        fn year_shard_drift_detector_flags_old_years_and_full_shards() {
            let shards = [(2024, 2025)];
            assert!(!shard_layout_needs_rebalance(
                &shards,
                &BTreeMap::from([(2024, 7_728), (2025, 5_757), (2026, 4_870)]),
                18_000,
            ));
            assert!(shard_layout_needs_rebalance(
                &shards,
                &BTreeMap::from([(2023, 6_508), (2024, 7_728), (2025, 5_757)]),
                18_000,
            ));
            assert!(shard_layout_needs_rebalance(
                &shards,
                &BTreeMap::from([(2024, 18_000), (2025, 5_757)]),
                18_000,
            ));
            assert!(!shard_layout_needs_rebalance(
                &[],
                &BTreeMap::from([(2023, 6_508)]),
                18_000,
            ));
            let multi = [(2015, 2018), (2020, 2022)];
            assert!(!shard_layout_needs_rebalance(
                &multi,
                &BTreeMap::from([(2015, 1_000), (2018, 1_000), (2020, 1_000), (2023, 1_000)]),
                18_000,
            ));
            // 2019 falls in the gap between shards and now lands in primary.
            assert!(shard_layout_needs_rebalance(
                &multi,
                &BTreeMap::from([(2015, 1_000), (2019, 500), (2020, 1_000)]),
                18_000,
            ));
            // A year equal to a shard boundary is covered, not drift.
            assert!(!shard_layout_needs_rebalance(
                &shards,
                &BTreeMap::from([(2024, 1_000), (2025, 1_000), (2026, 1_000)]),
                18_000,
            ));
            // A single-year shard at/over threshold cannot be split further (years are
            // atomic packing units), so it is not drift — flagging it re-enqueues a
            // repair that rebuilds the identical layout forever.
            let single = [(2017, 2017)];
            assert!(!shard_layout_needs_rebalance(
                &single,
                &BTreeMap::from([(2017, 18_127), (2018, 13_685)]),
                18_000,
            ));
            assert!(!shard_layout_needs_rebalance(
                &single,
                &BTreeMap::from([(2017, 18_000)]),
                18_000,
            ));
            // Same when the single-year shard is not first (previous_end counting).
            assert!(!shard_layout_needs_rebalance(
                &[(2015, 2016), (2018, 2018)],
                &BTreeMap::from([(2015, 1_000), (2016, 1_000), (2018, 18_127)]),
                18_000,
            ));
            // The same count spread over a multi-year shard still re-plans differently.
            assert!(shard_layout_needs_rebalance(
                &[(2017, 2018)],
                &BTreeMap::from([(2017, 18_127), (2018, 1_000)]),
                18_000,
            ));
        }

        fn seed_split_album_fixture(dir: &Path) -> (std::path::PathBuf, Arc<SplitMockBackend>) {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;

            let (_settings, db) =
                temp_settings_and_db(dir, vec![("Album Mẫu".to_owned(), vec!["u1".to_owned()])]);
            let db_path = db.db_path.clone();
            db.albums.set_album_id("Album Mẫu", "old-primary").unwrap();

            let dk_2020 = sha1_bytes_to_dedup_key(DIGEST_2020);
            let mut records = Vec::new();
            let mut posts = Vec::new();
            let mut post_ids = Vec::new();
            for (idx, (pid, year, mk, dk)) in [
                ("p_2018", 2018, Some("mk-2018"), Some("dk-2018")),
                ("p_2020", 2020, None, Some(dk_2020.as_str())),
                ("p_2022", 2022, Some("mk-2022"), Some("dk-2022")),
                ("p_2024a", 2024, Some("mk-2024a"), Some("dk-2024a")),
                ("p_2024b", 2024, Some("mk-2024b"), Some("dk-2024b")),
                ("p_2025", 2025, Some("mk-2025"), Some("dk-2025")),
            ]
            .into_iter()
            .enumerate()
            {
                let mut rec = PhotoRecord::new(pid, format!("post_{idx}"), PhotoStatus::Uploaded);
                rec.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 100.0);
                rec.media_key = mk.map(ToOwned::to_owned);
                rec.dedup_key = dk.map(ToOwned::to_owned);
                records.push(rec);
                posts.push(PostRecord::new(format!("post_{idx}")));
                post_ids.push(format!("post_{idx}"));
            }
            db.photos
                .record_batch_sync("u1", 1, &post_ids, &records, Some("Album Mẫu"), &posts)
                .unwrap();
            let pick = db.albums.set_cover_pick("u1", "p_2025").unwrap().unwrap();
            db.albums
                .mark_cover_applied(&pick, "old-primary", "cover-old")
                .unwrap();

            let backend = Arc::new(SplitMockBackend::new());
            backend
                .hash_to_mk
                .lock()
                .unwrap()
                .insert(DIGEST_2020.to_vec(), "mk-2020-rec".to_owned());
            backend.collections.lock().unwrap().insert(
                "old-primary".to_owned(),
                vec![
                    ("web-pid-mk-2018".to_owned(), "dk-2018".to_owned()),
                    ("web-pid-mk-2020-rec".to_owned(), dk_2020),
                    ("web-pid-mk-2022".to_owned(), "dk-2022".to_owned()),
                    ("web-pid-mk-2024a".to_owned(), "dk-2024a".to_owned()),
                    ("web-pid-mk-2024b".to_owned(), "dk-2024b".to_owned()),
                    ("web-pid-mk-2025".to_owned(), "dk-2025".to_owned()),
                ],
            );
            (db_path, backend)
        }

        #[test]
        fn repair_refuses_aliased_stored_ids_before_remote_writes() {
            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open(&db_path).unwrap();
            db.albums
                .upsert_album_shard("Archived", 2012, 2012, "old-primary", true)
                .unwrap();
            let gp =
                GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
                    .with_retry_sleeps(false);
            let err = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 4,
                    force_rebalance: false,
                    force_rebuild: false,
                },
                "Album Mẫu",
                "test",
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("already bound") || err.to_string().contains("also bound"),
                "{err}"
            );
            assert_eq!(
                *backend.created.lock().unwrap(),
                Vec::<(String, String, Vec<String>)>::new()
            );
            assert_eq!(
                *backend.add_media_calls.lock().unwrap(),
                Vec::<(String, usize)>::new()
            );
            assert_eq!(
                *backend.reordered.lock().unwrap(),
                Vec::<(String, bool)>::new()
            );
            assert_eq!(*backend.removed.lock().unwrap(), Vec::<Vec<String>>::new());
            assert_eq!(*backend.removed_items.lock().unwrap(), Vec::<String>::new());
            assert_eq!(
                db.albums.get_album_id("Album Mẫu").unwrap().as_deref(),
                Some("old-primary")
            );
        }

        #[test]
        fn repair_leaves_a_title_match_that_was_never_bound() {
            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open(&db_path).unwrap();
            let dry = plan_album_split_ro(&db.read_view(), "Album Mẫu", 4, false)
                .unwrap()
                .unwrap();
            let title = dry.new_shards[0].title.clone();
            backend
                .library_albums
                .lock()
                .unwrap()
                .push(w2g_gphotos::rpc::protocol::AlbumItem {
                    album_id: "unowned-match".to_owned(),
                    title,
                    cover_photo_id: None,
                });
            let gp =
                GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
                    .with_retry_sleeps(false);
            let summary = split_albums_pass_with_client(
                &db_path,
                &[],
                4,
                false,
                false,
                false,
                Some(&gp),
                "",
                false,
                None,
            )
            .unwrap();
            assert_eq!(summary.split_count, 1);
            assert_eq!(*backend.removed.lock().unwrap(), Vec::<Vec<String>>::new());
        }

        fn seed_primary_cleanup(
            db: &SyncDatabase,
            album: &str,
            pending_removals: Vec<String>,
        ) -> w2g_db::repair_jobs::RepairJournal {
            let jobs = &db.repair_jobs;
            let job = jobs.enqueue(album, "test").unwrap();
            jobs.claim(job.job_id, job.generation, "seed")
                .unwrap()
                .unwrap();
            let journal = w2g_db::repair_jobs::RepairJournal {
                swap_done: true,
                pending_primary_id: Some("old-primary".into()),
                pending_removals,
                superseded_shells: vec!["old-shard".into()],
                superseded_shells_verified: true,
                ..Default::default()
            };
            assert!(
                jobs.set_journal(job.job_id, "seed", job.generation, &journal)
                    .unwrap()
            );
            assert!(
                jobs.fail(job.job_id, "seed", job.generation, "interrupted")
                    .unwrap()
            );
            journal
        }

        fn seed_photo_only_in_old_shard(
            db: &SyncDatabase,
            backend: &SplitMockBackend,
            album: &str,
        ) -> w2g_db::repair_jobs::RepairJournal {
            db.albums
                .upsert_album_shard(album, 2022, 2022, "archive", true)
                .unwrap();
            let journal = seed_primary_cleanup(db, album, vec!["dk-2022".into()]);
            let mut remote = backend.collections.lock().unwrap();
            remote
                .get_mut("old-primary")
                .unwrap()
                .retain(|(_, key)| key != "dk-2022");
            remote.insert("new-primary".into(), vec![]);
            remote.insert("archive".into(), vec![]);
            remote.insert(
                "old-shard".into(),
                vec![mock_collection_entry("old-shard", "mk-2022")],
            );
            journal
        }

        #[test]
        fn resumed_repair_verifies_the_destination_even_if_the_primary_is_already_clean() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(path).unwrap();
            let album = "Album Mẫu";
            let journal = seed_photo_only_in_old_shard(&db, &backend, album);
            let jobs = &db.repair_jobs;
            jobs.set_physical_count("old-primary", 6, true).unwrap();
            let gp = reuse_test_client(&backend);
            let resume = || repair_album_now(&reuse_ctx(&gp, &db), album, "resume");
            let err = resume().unwrap_err();
            assert!(
                err.to_string().contains("Unconfirmed shard membership"),
                "{err}"
            );
            let saved = jobs.get_by_album_name(album).unwrap().unwrap();
            assert_eq!(saved.parsed_journal(), journal);
            assert_eq!(jobs.physical_state("old-primary").unwrap(), (Some(6), true));
            assert!(backend.removed.lock().unwrap().is_empty());
            assert!(backend.removed_items.lock().unwrap().is_empty());

            backend.collections.lock().unwrap().insert(
                "archive".into(),
                vec![mock_collection_entry("archive", "mk-2022")],
            );
            resume().unwrap();
            let saved = jobs.get_by_album_name(album).unwrap().unwrap();
            assert_eq!(saved.journal, "");
            assert_eq!(
                jobs.physical_state("old-primary").unwrap(),
                (Some(5), false)
            );
            assert_eq!(*backend.removed.lock().unwrap(), [vec!["old-shard"]]);
            assert!(backend.removed_items.lock().unwrap().is_empty());
            assert!(backend.add_media_calls.lock().unwrap().is_empty());
        }

        #[test]
        fn resumed_repair_keeps_primary_membership_reclaimed_by_a_pending_repost() {
            let dir = TempDir::new().unwrap();
            let (path, mut backend) = seed_split_album_fixture(dir.path());
            Arc::get_mut(&mut backend).unwrap().page_size = 1;
            let db = SyncDatabase::open_existing(path).unwrap();
            let album = "Album Mẫu";
            db.albums
                .upsert_album_shard(album, 2018, 2022, "archive", true)
                .unwrap();
            let jobs = &db.repair_jobs;
            let journal =
                seed_primary_cleanup(&db, album, vec!["dk-2018".into(), "dk-2022".into()]);
            let mut photo = PhotoRecord::new("again", "later", PhotoStatus::Pending);
            photo.media_key = Some("mk-2018".into());
            photo.dedup_key = Some("dk-2018".into());
            photo.taken_at = Some("2025-02-01T00:00:00Z".into());
            db.photos
                .checkpoint_uploads(&[w2g_db::UploadCheckpoint {
                    album_name: album,
                    uid: "u1",
                    photo,
                }])
                .unwrap();
            backend.collections.lock().unwrap().insert(
                "archive".into(),
                vec![mock_collection_entry("archive", "manual")],
            );
            let resume = |backend: &Arc<SplitMockBackend>| {
                repair_album_now(
                    &reuse_ctx(&reuse_test_client(backend), &db),
                    album,
                    "resume",
                )
            };
            // The repost now belongs in the primary, so its membership also needs proof.
            backend
                .collections
                .lock()
                .unwrap()
                .get_mut("old-primary")
                .unwrap()
                .retain(|(_, key)| key != "dk-2018");
            let err = resume(&backend).unwrap_err();
            assert!(
                err.to_string().contains("Unconfirmed primary membership"),
                "{err}"
            );
            assert!(backend.removed.lock().unwrap().is_empty());
            backend
                .collections
                .lock()
                .unwrap()
                .get_mut("old-primary")
                .unwrap()
                .push(mock_collection_entry("old-primary", "mk-2018"));
            let err = resume(&backend).unwrap_err();
            assert!(
                err.to_string().contains("Unconfirmed shard membership"),
                "{err}"
            );
            assert!(backend.removed_items.lock().unwrap().is_empty());
            let saved = jobs.get_by_album_name(album).unwrap().unwrap();
            assert_eq!(saved.parsed_journal(), journal);

            Arc::get_mut(&mut backend).unwrap().ignore_removals = true;
            backend
                .collections
                .lock()
                .unwrap()
                .get_mut("archive")
                .unwrap()
                .push(mock_collection_entry("archive", "mk-2022"));
            let err = resume(&backend).unwrap_err();
            assert!(
                err.to_string().contains("Unconfirmed primary removal"),
                "{err}"
            );
            assert!(jobs.physical_state("old-primary").unwrap().1);
            let saved = jobs.get_by_album_name(album).unwrap().unwrap();
            assert_eq!(saved.parsed_journal(), journal);

            Arc::get_mut(&mut backend).unwrap().ignore_removals = false;
            resume(&backend).unwrap();
            assert_eq!(
                *backend.removed_items.lock().unwrap(),
                ["web-pid-mk-2022"; 2]
            );
            assert_eq!(
                jobs.physical_state("old-primary").unwrap(),
                (Some(5), false)
            );
        }

        #[test]
        fn resumed_repair_keeps_the_only_copy_in_an_old_shard_after_a_rebind() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(path).unwrap();
            let album = "Album Mẫu";
            let journal = seed_photo_only_in_old_shard(&db, &backend, album);

            let gp = reuse_test_client(&backend);
            for primary in ["new-primary", ""] {
                db.albums.set_album_id(album, primary).unwrap();
                let err = repair_album_now(&reuse_ctx(&gp, &db), album, "resume").unwrap_err();
                assert!(err.to_string().contains("primary binding"), "{err}");
                let saved = db.repair_jobs.get_by_album_name(album).unwrap().unwrap();
                assert_eq!(saved.parsed_journal(), journal);
                assert!(backend.removed.lock().unwrap().is_empty());
                assert!(backend.removed_items.lock().unwrap().is_empty());
                assert!(backend.add_media_calls.lock().unwrap().is_empty());
            }
        }

        #[test]
        fn resumed_repair_deletes_only_verified_and_unbound_shells() {
            for verified in [false, true] {
                let dir = TempDir::new().unwrap();
                let (db_path, backend) = seed_split_album_fixture(dir.path());
                let db = SyncDatabase::open(&db_path).unwrap();
                db.albums.set_album_id("Archived", "now-bound").unwrap();
                let jobs = &db.repair_jobs;
                let job = jobs.enqueue("Album Mẫu", "test").unwrap();
                jobs.claim(job.job_id, job.generation, "seed")
                    .unwrap()
                    .unwrap();
                let journal = w2g_db::repair_jobs::RepairJournal {
                    swap_done: true,
                    superseded_shells: vec!["now-bound".to_owned(), "old-shard".to_owned()],
                    superseded_shells_verified: verified,
                    ..Default::default()
                };
                assert!(
                    jobs.set_journal(job.job_id, "seed", job.generation, &journal)
                        .unwrap()
                );
                assert!(
                    jobs.fail(job.job_id, "seed", job.generation, "resume")
                        .unwrap()
                );
                let gp = GPhotosClient::with_backend(
                    "auth=mock",
                    Arc::<SplitMockBackend>::clone(&backend),
                )
                .with_retry_sleeps(false);
                let result = repair_album_now(
                    &RepairRunCtx {
                        gp_client: &gp,
                        db: &db,
                        owner: "run",
                        stop_event: None,
                        threshold: 4,
                        force_rebalance: false,
                        force_rebuild: false,
                    },
                    "Album Mẫu",
                    "resume",
                )
                .unwrap();
                assert!(result.is_none());
                let removed = backend.removed.lock().unwrap();
                let expected = if verified {
                    vec![vec!["old-shard".to_owned()]]
                } else {
                    Vec::new()
                };
                assert_eq!(*removed, expected);
                assert_eq!(*backend.removed_items.lock().unwrap(), Vec::<String>::new());
            }
        }

        #[test]
        fn album_split_aborts_when_an_item_cannot_be_resolved() {
            use w2g_db::SyncDatabase;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            // p_2020 has no stored media_key; make its dedup lookup miss remotely.
            backend
                .hash_to_mk
                .lock()
                .unwrap()
                .remove(&b"0123456789abcdef0120".to_vec());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let db = SyncDatabase::open(&db_path).unwrap();

            let err = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 4,
                    force_rebalance: false,
                    force_rebuild: false,
                },
                "Album Mẫu",
                "test",
            )
            .unwrap_err();
            assert!(err.to_string().contains("could not be resolved"), "{err}");
            // Nothing was switched or removed: the old primary album is intact.
            assert_eq!(
                db.albums.get_album_id("Album Mẫu").unwrap().as_deref(),
                Some("old-primary")
            );
            assert!(
                backend
                    .collections
                    .lock()
                    .unwrap()
                    .contains_key("old-primary")
            );
        }

        #[test]
        fn year_shard_auto_rebalance_only_on_late_drift() {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_db::{ReadOnlyDb, SyncDatabase};

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            split_albums_pass_with_client(
                &db_path,
                &[],
                4,
                false,
                false,
                false,
                Some(&gp),
                "",
                false,
                None,
            )
            .unwrap();

            let db = SyncDatabase::open(&db_path).unwrap();
            assert_eq!(
                enqueue_drifted_album_repairs(&db, 4, None).unwrap().len(),
                0
            );

            let mut rec = PhotoRecord::new("p_2015", "post_2015", PhotoStatus::Uploaded);
            rec.taken_ts = Some(display_year_start_unix_secs(2015).unwrap() as f64 + 100.0);
            rec.media_key = Some("mk-2015".to_owned());
            rec.dedup_key = Some("dk-2015".to_owned());
            db.photos
                .record_batch_sync(
                    "u1",
                    2,
                    &["post_2015".to_owned()],
                    &[rec],
                    Some("Album Mẫu"),
                    &[PostRecord::new("post_2015".to_owned())],
                )
                .unwrap();

            assert_eq!(
                enqueue_drifted_album_repairs(&db, 4, None).unwrap(),
                vec!["Album Mẫu".to_owned()]
            );
            let summary = run_pending_repairs(&gp, &db, "test-owner", None, 4, 4).unwrap();
            assert_eq!(summary.plans.len(), 1);
            assert_eq!(
                summary.plans[0].new_shards[0].title,
                "Album Mẫu 2015\u{2013}2018"
            );
            assert_ne!(summary.plans[0].removed_album_ids.len(), 0);
            let ro = ReadOnlyDb::open(&db_path).unwrap();
            assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 2);
        }

        #[test]
        fn year_shard_pending_batch_year_is_included_in_rebalance_plan() {
            use w2g_db::SyncDatabase;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            split_albums_pass_with_client(
                &db_path,
                &[],
                4,
                false,
                false,
                false,
                Some(&gp),
                "",
                false,
                None,
            )
            .unwrap();

            let db = SyncDatabase::open(&db_path).unwrap();
            // No committed 2015 item exists yet: a DB-only repair is a no-op.
            assert!(
                repair_album_now(
                    &RepairRunCtx {
                        gp_client: &gp,
                        db: &db,
                        owner: "test-owner",
                        stop_event: None,
                        threshold: 4,
                        force_rebalance: true,
                        force_rebuild: false,
                    },
                    "Album Mẫu",
                    "test"
                )
                .unwrap()
                .is_none()
            );
            // Once the 2015 item is committed, the repair replans from the DB snapshot
            // and produces a shard covering its year.
            let mut rec = PhotoRecord::new("p_2015", "post_2015", PhotoStatus::Uploaded);
            rec.taken_ts = Some(
                w2g_core::datetime::display_year_start_unix_secs(2015).unwrap() as f64 + 100.0,
            );
            rec.media_key = Some("mk-2015".to_owned());
            rec.dedup_key = Some("dk-2015".to_owned());
            db.photos
                .record_batch_sync(
                    "u1",
                    2,
                    &["post_2015".to_owned()],
                    &[rec],
                    Some("Album Mẫu"),
                    &[PostRecord::new("post_2015".to_owned())],
                )
                .unwrap();
            let plan = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 4,
                    force_rebalance: true,
                    force_rebuild: false,
                },
                "Album Mẫu",
                "test",
            )
            .unwrap()
            .unwrap();
            assert_eq!(plan.new_shards[0].title, "Album Mẫu 2015\u{2013}2018");
        }

        #[test]
        fn year_shard_live_split_rebalance_and_sort_order() {
            use w2g_db::ReadOnlyDb;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

            let ro = ReadOnlyDb::open(&db_path).unwrap();
            let inspected = inspect_album_shards(&ro, &[], None, true, 4).unwrap();
            assert_eq!(inspected.len(), 1);
            assert!(inspected[0].needs_split);
            assert_eq!(inspected[0].years.as_ref().unwrap().len(), 5);
            drop(ro);

            let split_sum = split_albums_pass_with_client(
                &db_path,
                &[],
                4,
                false,
                false,
                false,
                Some(&gp),
                "",
                false,
                None,
            )
            .unwrap();
            assert_eq!(split_sum.split_count, 1);
            assert_eq!(
                split_sum.plans[0].new_shards[0].title,
                "Album Mẫu 2018\u{2013}2020"
            );
            // Primary is reconciled in place: same album id, never recreated.
            assert_eq!(
                split_sum.plans[0].new_primary_album_id.as_deref(),
                Some("old-primary")
            );

            let created = backend.created.lock().unwrap().clone();
            assert_eq!(created.len(), 2);
            assert_eq!(created[0].0, "Album Mẫu 2018\u{2013}2020");
            assert_eq!(created[0].2.len(), 2);
            assert!(created[0].2.contains(&"mk-2020-rec".to_owned()));
            assert_eq!(created[1].0, "Album Mẫu 2022");
            assert_eq!(created[1].2, vec!["mk-2022".to_owned()]);
            assert!(
                created
                    .iter()
                    .flat_map(|(_, _, keys)| keys.iter())
                    .all(|k| !k.starts_with("web-pid-"))
            );
            assert_eq!(backend.set_covers.lock().unwrap().as_slice(), &[]);
            // All three archived photos leave the primary without deleting its shell.
            assert!(backend.removed.lock().unwrap().is_empty());
            let removed_items = backend.removed_items.lock().unwrap().clone();
            assert!(removed_items.contains(&"web-pid-mk-2020-rec".to_owned()));
            assert!(
                removed_items.contains(&"web-pid-mk-2018".to_owned()),
                "{removed_items:?}"
            );
            assert!(
                removed_items.contains(&"web-pid-mk-2022".to_owned()),
                "{removed_items:?}"
            );

            let sort_sum = set_sort_order_with_client(
                &db_path,
                &["Album Mẫu".to_owned()],
                false,
                Some(&gp),
                "",
                false,
            )
            .unwrap();
            assert_eq!(sort_sum.targets.len(), 3);
            assert_eq!(sort_sum.updated.len(), 3);

            let rebal_sum = split_albums_pass_with_client(
                &db_path,
                &[],
                10,
                true,
                false,
                false,
                Some(&gp),
                "",
                false,
                None,
            )
            .unwrap();
            // A rebalance whose plan has no shards is a no-op now: existing shards are
            // never collapsed (the in-place reconcile keeps collections stable).
            assert_eq!(rebal_sum.split_count, 0);
            assert_eq!(rebal_sum.plans.len(), 0);
            let ro_after = ReadOnlyDb::open(&db_path).unwrap();
            assert_eq!(ro_after.get_album_shards("Album Mẫu").unwrap().len(), 2);
        }

        #[test]
        fn split_preview_and_live_share_rebalance_policy() {
            use w2g_db::ReadOnlyDb;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let run_pass = |threshold: usize, rebalance: bool, rebuild: bool, dry_run: bool| {
                split_albums_pass_with_client(
                    &db_path,
                    &[],
                    threshold,
                    rebalance,
                    rebuild,
                    dry_run,
                    Some(&gp),
                    "",
                    false,
                    None,
                )
            };
            assert_eq!(run_pass(4, false, false, false).unwrap().split_count, 1);
            let mut shard_ids: Vec<String> = backend
                .created
                .lock()
                .unwrap()
                .iter()
                .map(|(_, id, _)| id.clone())
                .collect();
            assert_eq!(shard_ids.len(), 2);

            // Identical layout: ordinary rebalance no-ops; forced rebuild recreates both shards.
            let sum = run_pass(4, true, false, true).unwrap();
            assert_eq!(sum.planned_count, 0);
            let sum = run_pass(4, true, false, false).unwrap();
            assert_eq!((sum.planned_count, sum.split_count), (0, 0));
            let sum = run_pass(4, true, true, true).unwrap();
            assert_eq!(sum.planned_count, 1);
            assert_eq!(sum.plans[0].kept_shards.len(), 0);
            assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
            let sum = run_pass(4, true, true, false).unwrap();
            assert_eq!(sum.split_count, 1);
            assert_eq!(sum.plans[0].kept_shards.len(), 0);
            assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
            assert_eq!(
                sum.plans[0].new_primary_album_id.as_deref(),
                Some("old-primary")
            );
            shard_ids = backend.created.lock().unwrap()[2..]
                .iter()
                .map(|(_, id, _)| id.clone())
                .collect();

            // Empty layout at threshold 10: ordinary rebalance no-ops; forced rebuild merges back.
            let sum = run_pass(10, true, false, true).unwrap();
            assert_eq!(sum.planned_count, 0);
            let sum = run_pass(10, true, false, false).unwrap();
            assert_eq!((sum.planned_count, sum.split_count), (0, 0));
            let ro = ReadOnlyDb::open(&db_path).unwrap();
            assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 2);
            drop(ro);
            let sum = run_pass(10, true, true, true).unwrap();
            assert_eq!(sum.planned_count, 1);
            assert_eq!(sum.plans[0].new_shards.len(), 0);
            assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
            let sum = run_pass(10, true, true, false).unwrap();
            assert_eq!(sum.split_count, 1);
            assert_eq!(sum.plans[0].kept_shards.len(), 0);
            assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
            assert_eq!(
                sum.plans[0].new_primary_album_id.as_deref(),
                Some("old-primary")
            );
            let ro = ReadOnlyDb::open(&db_path).unwrap();
            assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 0);
            assert_eq!(
                ro.get_album_id("Album Mẫu").unwrap().as_deref(),
                Some("old-primary")
            );
        }

        #[test]
        fn plain_split_preview_and_live_return_verified_kept_shards() {
            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let run_pass = |threshold: usize, rebalance: bool, rebuild: bool, dry_run: bool| {
                split_albums_pass_with_client(
                    &db_path,
                    &[],
                    threshold,
                    rebalance,
                    rebuild,
                    dry_run,
                    Some(&gp),
                    "",
                    false,
                    None,
                )
            };
            assert_eq!(run_pass(4, false, false, false).unwrap().split_count, 1);
            let shard_ids: Vec<String> = backend
                .created
                .lock()
                .unwrap()
                .iter()
                .map(|(_, id, _)| id.clone())
                .collect();
            assert_eq!(shard_ids.len(), 2);

            // At threshold 3 the primary (2024/2025) plans a plain split; previous shards are kept, not removals.
            let sum = run_pass(3, false, false, true).unwrap();
            assert_eq!(sum.planned_count, 1);
            assert_eq!(
                sum.plans[0]
                    .kept_shards
                    .iter()
                    .map(|s| s.album_id.clone())
                    .collect::<Vec<_>>(),
                shard_ids
            );
            assert_eq!(sum.plans[0].removed_album_ids.len(), 0);
            let sum = run_pass(3, false, false, false).unwrap();
            assert_eq!(sum.split_count, 1);
            assert_eq!(
                sum.plans[0]
                    .kept_shards
                    .iter()
                    .map(|s| s.album_id.clone())
                    .collect::<Vec<_>>(),
                shard_ids
            );
            assert_eq!(sum.plans[0].removed_album_ids.len(), 0);
            assert_eq!(backend.created.lock().unwrap().len(), 3);

            // Wrong-but-clean tracked count on the 2018 shard: the internal mismatch
            // replan must not collapse shards at threshold 10 (actual rebuild is off)...
            let db = SyncDatabase::open(&db_path).unwrap();
            db.repair_jobs
                .set_physical_count(&shard_ids[0], 999, false)
                .unwrap();
            let ctx = |threshold: usize| RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "test-owner",
                stop_event: None,
                threshold,
                force_rebalance: false,
                force_rebuild: false,
            };
            assert!(
                repair_album_now(&ctx(10), "Album Mẫu", "test")
                    .unwrap()
                    .is_none()
            );
            assert_eq!(db.albums.get_album_shards("Album Mẫu").unwrap().len(), 3);
            // ...and at threshold 3 it replaces only that shard (and removes its old
            // shell), keeping the verified 2022 and 2024 shards.
            let last_created_id = backend.created.lock().unwrap()[2].1.clone();
            let done = repair_album_now(&ctx(3), "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            assert_eq!(
                done.kept_shards
                    .iter()
                    .map(|s| s.album_id.clone())
                    .collect::<Vec<_>>(),
                vec![shard_ids[1].clone(), last_created_id.clone()]
            );
            assert_eq!(done.removed_album_ids, vec![shard_ids[0].clone()]);
            let created = backend.created.lock().unwrap().clone();
            assert_eq!(created.len(), 4);
            assert_eq!(created[3].0, "Album Mẫu 2018\u{2013}2020");
            assert_eq!(
                db.albums
                    .get_album_shards("Album Mẫu")
                    .unwrap()
                    .iter()
                    .map(|s| s.album_id.clone())
                    .collect::<Vec<_>>(),
                vec![created[3].1.clone(), shard_ids[1].clone(), last_created_id]
            );
        }

        #[test]
        fn album_repair_copies_late_attach_from_old_primary_to_final_shard() {
            use w2g_db::ReadOnlyDb;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            *backend.late_inject.lock().unwrap() = Some(LateInject {
                collection_id: "old-primary".to_owned(),
                photo_id: "web-pid-mk-late-2019".to_owned(),
                dedup_key: "dk-late-2019".to_owned(),
                db_path: db_path.clone(),
                album_name: "Album Mẫu".to_owned(),
                uid: "u1".to_owned(),
                pid: "p_late".to_owned(),
                post_id: "post_late".to_owned(),
                year: 2019,
                media_key: "mk-late-2019".to_owned(),
            });
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let db = SyncDatabase::open(&db_path).unwrap();
            let plan = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 4,
                    force_rebalance: true,
                    force_rebuild: false,
                },
                "Album Mẫu",
                "test",
            )
            .unwrap()
            .unwrap();
            assert_eq!(plan.new_shards.len(), 2);

            let ro = ReadOnlyDb::open(&db_path).unwrap();
            let shards = ro.get_album_shards("Album Mẫu").unwrap();
            let shard_2018 = shards
                .iter()
                .find(|s| s.start_year == 2018)
                .expect("2018 shard exists");
            let collections = backend.collections.lock().unwrap().clone();
            let shard_items = &collections[&shard_2018.album_id];
            assert!(
                shard_items.contains(&mock_collection_entry(&shard_2018.album_id, "mk-late-2019")),
                "late item not copied to final shard: {shard_items:?}"
            );
            let primary_items = &collections["old-primary"];
            assert!(
                primary_items
                    .iter()
                    .all(|(photo_id, _)| photo_id != "web-pid-mk-late-2019"),
                "late item still in primary: {primary_items:?}"
            );
        }

        fn seed_album_with_missing_dedup(dir: &Path, media_key: &str) -> Arc<SyncDatabase> {
            let (_, db) = temp_settings_and_db(dir, vec![("Album".into(), vec!["u1".into()])]);
            db.albums.set_album_id("Album", "primary").unwrap();
            let mut photos = [
                ("old", "2021-06-01T00:00:00Z"),
                ("b", "2021-12-31T16:15:00Z"),
                ("a", "2021-12-31T16:30:00Z"),
            ]
            .map(|(pid, time)| {
                let mut photo = make_uploaded_dedup_photo(pid, "post", &format!("dk-{pid}"));
                photo.taken_ts = Some(
                    w2g_core::datetime::parse_offset_datetime(time)
                        .unwrap()
                        .timestamp() as f64,
                );
                photo
            });
            photos[2].media_key = Some(media_key.to_owned());
            photos[2].dedup_key = None;
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post"],
                    &photos,
                    Some("Album"),
                    &[PostRecord::new("post")],
                )
                .unwrap();
            db
        }

        #[test]
        fn repair_shards_rechecks_unchanged_destinations_and_verifies_detachments() {
            let dir = TempDir::new().unwrap();
            let (path, mut backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(&path).unwrap();
            let album = "Album Mẫu";
            db.albums
                .upsert_album_shard(album, 2018, 2018, "archive", true)
                .unwrap();
            let seed = |backend: &SplitMockBackend| {
                backend.collections.lock().unwrap().insert(
                    "archive".into(),
                    vec![mock_collection_entry("archive", "mk-2018")],
                );
            };
            let apply = |backend: &Arc<SplitMockBackend>| {
                repair_shard_membership(&reuse_test_client(backend), &path, album, true, None)
            };
            seed(&backend);
            Arc::get_mut(&mut backend).unwrap().clear_after_listing = Some("archive");
            assert!(
                apply(&backend)
                    .unwrap_err()
                    .to_string()
                    .contains("Unconfirmed")
            );
            assert!(backend.removed_items.lock().unwrap().is_empty());

            seed(&backend);
            let mock = Arc::get_mut(&mut backend).unwrap();
            mock.clear_after_listing = None;
            mock.ignore_removals = true;
            assert!(
                apply(&backend)
                    .unwrap_err()
                    .to_string()
                    .contains("Unconfirmed")
            );
            assert_eq!(*backend.removed_items.lock().unwrap(), ["web-pid-mk-2018"]);
            assert_eq!(
                db.repair_jobs.physical_state("old-primary").unwrap(),
                (Some(6), true)
            );

            let mock = Arc::get_mut(&mut backend).unwrap();
            mock.ignore_removals = false;
            // Another client also empties the source after planning.
            mock.clear_after_listing = Some("old-primary");
            assert_eq!(apply(&backend).unwrap().removals, 1);
            assert_eq!(
                db.repair_jobs.physical_state("old-primary").unwrap(),
                (Some(0), false)
            );
            assert!(backend.add_media_calls.lock().unwrap().is_empty());
        }

        #[test]
        fn repair_shards_verifies_the_destination_before_removing_a_duplicate_or_moving_a_photo() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(&path).unwrap();
            db.albums
                .upsert_album_shard("Album Mẫu", 2018, 2018, "older", true)
                .unwrap();
            db.albums
                .upsert_album_shard("Album Mẫu", 2022, 2022, "newer", true)
                .unwrap();
            // 2018 is in both shards. 2022 is in the older shard only.
            let mut remote = backend.collections.lock().unwrap();
            remote
                .get_mut("old-primary")
                .unwrap()
                .retain(|(_, dk)| dk != "dk-2018" && dk != "dk-2022");
            remote.insert(
                "older".into(),
                vec![
                    mock_collection_entry("older", "mk-2018"),
                    mock_collection_entry("older", "mk-2022"),
                ],
            );
            remote.insert(
                "newer".into(),
                vec![
                    mock_collection_entry("newer", "mk-2018"),
                    mock_collection_entry("newer", "manual"),
                ],
            );
            drop(remote);
            let mut backend = Arc::into_inner(backend).unwrap();
            backend.page_size = 1;
            // Simulate a successful add RPC that did not actually add the photo.
            backend.page_override = Some(("newer", "2", json!([null, [], null])));
            let backend = Arc::new(backend);
            let gp = reuse_test_client(&backend);
            let run = |apply| repair_shard_membership(&gp, &path, "Album Mẫu", apply, None);
            let preview = run(false).unwrap();
            assert_eq!(
                (
                    preview.additions,
                    preview.removals,
                    preview.duplicates,
                    preview.untracked
                ),
                (1, 2, 1, 1)
            );
            assert!(backend.add_media_calls.lock().unwrap().is_empty());
            let error = run(true).unwrap_err().to_string();
            assert!(error.contains("Unconfirmed shard membership. No removals sent."));
            assert!(error.contains("Earlier changes may have applied"));
            assert!(error.contains("fresh read-only preview"));
            assert!(error.contains("without --apply"));
            assert!(backend.removed_items.lock().unwrap().is_empty());
            assert!(db.repair_jobs.physical_state("newer").unwrap().1);
            drop(gp);
            let mut backend = Arc::into_inner(backend).unwrap();
            backend.page_override = None;
            let stop = Arc::new(StopEvent::new());
            backend.stop_after_removal = Some(Arc::clone(&stop));
            let backend = Arc::new(backend);
            let gp = reuse_test_client(&backend);
            let err =
                repair_shard_membership(&gp, &path, "Album Mẫu", true, Some(&stop)).unwrap_err();
            assert!(err.to_string().contains("fresh read-only preview"));
            assert_eq!(
                *backend.removed_items.lock().unwrap(),
                ["older-pid-mk-2022"]
            );
            assert!(db.repair_jobs.physical_state("older").unwrap().1);
            assert!(db.repair_jobs.physical_state("newer").unwrap().1);

            let done = repair_shard_membership(&gp, &path, "Album Mẫu", true, None).unwrap();
            assert_eq!((done.additions, done.removals), (0, 1));
            assert_eq!(
                db.repair_jobs.physical_state("older").unwrap(),
                (Some(1), false)
            );
            assert_eq!(backend.add_media_calls.lock().unwrap().len(), 1);
            assert_eq!(
                *backend.removed_items.lock().unwrap(),
                ["older-pid-mk-2022", "newer-pid-mk-2018"]
            );
            assert!(backend.removed.lock().unwrap().is_empty());
            assert!(backend.created.lock().unwrap().is_empty());
            assert_eq!(
                db.repair_jobs.physical_state("newer").unwrap(),
                (Some(2), false)
            );
            let after = repair_shard_membership(&gp, &path, "Album Mẫu", false, None).unwrap();
            assert_eq!(
                (
                    after.additions,
                    after.removals,
                    after.duplicates,
                    after.untracked
                ),
                (0, 0, 0, 1)
            );
        }

        #[test]
        fn album_repair_routes_a_shared_photo_only_to_its_newest_year() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(path).unwrap();
            let mut older = make_uploaded_dedup_photo("repost", "post", "dk-2022");
            older.media_key = Some("mk-2022".into());
            older.taken_at = Some("2017-04-03T00:00:00Z".into());
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post"],
                    &[older],
                    Some("Album Mẫu"),
                    &[PostRecord::new("post")],
                )
                .unwrap();
            let gp = reuse_test_client(&backend);
            let ctx = RepairRunCtx {
                threshold: 4,
                ..reuse_ctx(&gp, &db)
            };
            let preview = plan_album_split_ro(&db.read_view(), "Album Mẫu", 4, false)
                .unwrap()
                .unwrap();
            assert_eq!(
                (preview.total_uploaded, preview.previous_primary_uploaded),
                (6, 6)
            );
            assert_eq!(preview.new_shards[0].start_year, 2018);
            assert_eq!(preview.new_shards.iter().map(|s| s.count).sum::<usize>(), 3);
            repair_album_now(&ctx, "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            assert_eq!(
                enqueue_drifted_album_repairs(&db, 4, None).unwrap(),
                Vec::<String>::new()
            );
            assert!(
                repair_album_now(&ctx, "Album Mẫu", "test")
                    .unwrap()
                    .is_none()
            );
            let shards = db.albums.get_album_shards("Album Mẫu").unwrap();
            let collections = backend.collections.lock().unwrap();
            let owners: Vec<_> = shards
                .iter()
                .filter(|s| {
                    collections[&s.album_id]
                        .iter()
                        .any(|(_, dk)| dk == "dk-2022")
                })
                .map(|s| s.end_year)
                .collect();
            assert_eq!(owners, [2022]);
            assert!(
                !collections["old-primary"]
                    .iter()
                    .any(|(_, dk)| dk == "dk-2022")
            );
        }

        #[test]
        fn album_repair_stops_when_a_new_repost_changes_the_destination() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            *backend.late_inject.lock().unwrap() = Some(LateInject {
                collection_id: "old-primary".into(),
                photo_id: "web-pid-mk-2018".into(),
                dedup_key: "dk-2018".into(),
                db_path: path.clone(),
                album_name: "Album Mẫu".into(),
                uid: "u1".into(),
                pid: "repost".into(),
                post_id: "later".into(),
                year: 2025,
                media_key: "mk-2018".into(),
            });
            let db = SyncDatabase::open_existing(&path).unwrap();
            let gp = reuse_test_client(&backend);
            let ctx = RepairRunCtx {
                threshold: 4,
                ..reuse_ctx(&gp, &db)
            };
            let err = repair_album_now(&ctx, "Album Mẫu", "test").unwrap_err();
            assert!(err.to_string().contains("changed years"), "{err}");
            assert_eq!(db.albums.get_album_shards("Album Mẫu").unwrap(), Vec::new());
            assert!(backend.removed_items.lock().unwrap().is_empty());
        }

        #[test]
        fn album_repair_can_split_with_a_confirmed_repost_waiting_for_space() {
            let dir = TempDir::new().unwrap();
            let (path, backend) = seed_split_album_fixture(dir.path());
            let db = SyncDatabase::open_existing(path).unwrap();
            let mut photo = PhotoRecord::new("repost", "later", PhotoStatus::Pending);
            photo.media_key = Some("mk-2018".into());
            photo.dedup_key = Some("dk-2018".into());
            photo.taken_at = Some("2025-02-01T00:00:00Z".into());
            db.photos
                .checkpoint_uploads(&[w2g_db::UploadCheckpoint {
                    album_name: "Album Mẫu",
                    uid: "u1",
                    photo,
                }])
                .unwrap();
            let gp = reuse_test_client(&backend);
            let ctx = RepairRunCtx {
                threshold: 4,
                ..reuse_ctx(&gp, &db)
            };
            let plan = repair_album_now(&ctx, "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            assert_eq!(plan.total_uploaded, 6);
            assert!(
                backend.collections.lock().unwrap()["old-primary"]
                    .iter()
                    .any(|(_, dk)| dk == "dk-2018")
            );
            assert!(db.photos.pending_upload("u1", "repost").unwrap().is_some());
        }

        #[test]
        fn album_repair_detects_a_late_year_change_by_media_key_alone() {
            // The second case links the media-only row to another, newer media key.
            for (year, dk) in [(2025, "dk-a"), (2020, "dk-newer")] {
                let dir = TempDir::new().unwrap();
                let db = seed_album_with_missing_dedup(dir.path(), "mk-a");
                let mut newer = make_uploaded_dedup_photo("newer", "post", "dk-newer");
                newer.taken_at = Some("2024-02-01T00:00:00Z".into());
                db.photos
                    .record_batch_sync(
                        "u1",
                        1,
                        &["post"],
                        &[newer],
                        Some("Album"),
                        &[PostRecord::new("post")],
                    )
                    .unwrap();
                let backend = Arc::new(SplitMockBackend::new());
                backend.collections.lock().unwrap().insert(
                    "primary".into(),
                    vec![
                        mock_collection_entry("primary", "mk-old"),
                        mock_collection_entry("primary", "mk-b"),
                    ],
                );
                *backend.late_inject.lock().unwrap() = Some(LateInject {
                    collection_id: "primary".into(),
                    photo_id: "primary-pid-mk-a".into(),
                    dedup_key: dk.into(),
                    db_path: db.db_path.clone(),
                    album_name: "Album".into(),
                    uid: "u1".into(),
                    pid: "repost".into(),
                    post_id: "later".into(),
                    year,
                    media_key: "mk-a".into(),
                });
                let gp = reuse_test_client(&backend);
                let ctx = RepairRunCtx {
                    threshold: 2,
                    ..reuse_ctx(&gp, &db)
                };
                let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
                assert!(err.to_string().contains("changed years"), "{err}");
                assert!(backend.removed_items.lock().unwrap().is_empty());
            }
        }

        #[test]
        fn album_repair_retains_shared_primary_media_when_newest_row_lacks_dedup() {
            let dir = TempDir::new().unwrap();
            let db = seed_album_with_missing_dedup(dir.path(), "mk-b");
            let backend = Arc::new(SplitMockBackend::new());
            let shared = mock_collection_entry("primary", "mk-b");
            backend.collections.lock().unwrap().insert(
                "primary".into(),
                vec![mock_collection_entry("primary", "mk-old"), shared.clone()],
            );
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let ctx = RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "test",
                stop_event: None,
                threshold: 2, // Three posts share two distinct library photos.
                force_rebalance: false,
                force_rebuild: false,
            };
            repair_album_now(&ctx, "Album", "test").unwrap().unwrap();
            assert_eq!(
                backend.collections.lock().unwrap()["primary"].as_slice(),
                std::slice::from_ref(&shared)
            );
            assert_eq!(
                db.repair_jobs.physical_state("primary").unwrap(),
                (Some(1), false)
            );
            let rebuild = RepairRunCtx {
                force_rebalance: true,
                force_rebuild: true,
                ..ctx
            };
            repair_album_now(&rebuild, "Album", "test")
                .unwrap()
                .unwrap();
            assert!(backend.add_media_calls.lock().unwrap().is_empty());
            assert_eq!(backend.collections.lock().unwrap()["primary"], [shared]);
            assert_eq!(
                db.repair_jobs.physical_state("primary").unwrap(),
                (Some(1), false)
            );
        }

        #[test]
        fn album_repair_rejects_incomplete_primary_recount_before_swap() {
            for (bad_page, expected) in [
                (Value::Null, "Incomplete album listing"),
                (json!([null, [], "1"]), "Repeated album page token"),
                (json!([null, [], 42]), "Incomplete album listing"),
                (
                    json!([null, [["id", [], "100", null]], null]),
                    "Incomplete album listing",
                ),
            ] {
                let dir = TempDir::new().unwrap();
                let db = seed_album_with_missing_dedup(dir.path(), "mk-a");
                db.albums
                    .upsert_album_shard("Album", 2021, 2021, "archive", false)
                    .unwrap();
                // Only the recount after adding mk-a needs a second page of the primary.
                let backend = Arc::new(SplitMockBackend {
                    page_size: 1,
                    page_override: Some(("primary", "1", bad_page)),
                    ..SplitMockBackend::new()
                });
                backend.collections.lock().unwrap().extend([
                    (
                        "archive".into(),
                        vec![
                            mock_collection_entry("archive", "mk-old"),
                            mock_collection_entry("archive", "mk-a"),
                        ],
                    ),
                    (
                        "primary".into(),
                        vec![mock_collection_entry("primary", "mk-b")],
                    ),
                ]);
                let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
                let gp =
                    GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
                let ctx = RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test",
                    stop_event: None,
                    threshold: 3,
                    force_rebalance: true,
                    force_rebuild: true,
                };
                let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
                assert!(err.to_string().contains(expected), "{err}");
                assert_eq!(
                    *backend.add_media_calls.lock().unwrap(),
                    [("primary".into(), 1)]
                );
                assert_eq!(
                    db.albums.get_album_shards("Album").unwrap()[0].album_id,
                    "archive"
                );
                assert!(db.repair_jobs.physical_state("primary").unwrap().1);
                assert!(backend.removed.lock().unwrap().is_empty());
            }
        }

        #[test]
        fn album_repair_preserves_membership_across_weibo_year_boundaries() {
            let dir = TempDir::new().unwrap();
            let (_, db) =
                temp_settings_and_db(dir.path(), vec![("Album".into(), vec!["u1".into()])]);
            db.albums.set_album_id("Album", "primary").unwrap();
            let photos = [
                ("a", "2021-12-31T16:30:00Z"),
                ("b", "2022-06-01T12:00:00Z"),
                ("c", "2022-12-31T16:30:00Z"),
                ("d", "2023-06-01T12:00:00Z"),
                ("e", "2023-06-02T12:00:00Z"),
            ]
            .map(|(pid, taken)| {
                let mut photo = make_uploaded_dedup_photo(pid, "post", &format!("dk-{pid}"));
                photo.taken_at = Some(taken.to_owned());
                photo
            });
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post"],
                    &photos,
                    Some("Album"),
                    &[PostRecord::new("post")],
                )
                .unwrap();
            // Under UTC+7 the 2022 shard held b and c. In Weibo time it needs a and b.
            for year in [2021, 2022] {
                db.albums
                    .upsert_album_shard("Album", year, year, &year.to_string(), false)
                    .unwrap();
            }
            let backend = Arc::new(SplitMockBackend {
                page_size: 1,
                ..SplitMockBackend::new()
            });
            backend.collections.lock().unwrap().extend([
                (
                    "2021".to_owned(),
                    vec![mock_collection_entry("2021", "mk-a")],
                ),
                (
                    "2022".to_owned(),
                    vec![
                        mock_collection_entry("2022", "mk-b"),
                        mock_collection_entry("2022", "mk-c"),
                    ],
                ),
                (
                    "primary".to_owned(),
                    vec![
                        mock_collection_entry("primary", "mk-d"),
                        mock_collection_entry("primary", "mk-e"),
                    ],
                ),
            ]);
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let mut ctx = RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "test",
                stop_event: None,
                threshold: 3,
                force_rebalance: true,
                force_rebuild: false,
            };
            let plan = repair_album_now(&ctx, "Album", "test").unwrap().unwrap();

            let mut collections = backend.collections.lock().unwrap();
            let primary = &collections["primary"];
            assert_eq!(
                primary,
                &[
                    mock_collection_entry("primary", "mk-d"),
                    mock_collection_entry("primary", "mk-e"),
                    mock_collection_entry("primary", "mk-c")
                ]
            );
            let shard_id = plan.new_shards[0].album_id.as_ref().unwrap();
            let shard = &collections[shard_id];
            assert_eq!(shard.len(), 2);
            assert!(shard.contains(&mock_collection_entry(shard_id, "mk-a")));
            assert!(shard.contains(&mock_collection_entry(shard_id, "mk-b")));
            assert_eq!(
                db.repair_jobs.physical_state("primary").unwrap(),
                (Some(3), false)
            );
            // A duplicate across pages makes the listing unreliable. Abort before replacing any album.
            collections
                .get_mut("primary")
                .unwrap()
                .push(mock_collection_entry("primary", "mk-d"));
            drop(collections);
            ctx.force_rebuild = true;
            let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
            assert!(err.to_string().contains("duplicate photo key"), "{err}");
            assert_eq!(backend.created.lock().unwrap().len(), 1);
            assert_eq!(
                &db.albums.get_album_shards("Album").unwrap()[0].album_id,
                shard_id
            );
        }

        #[test]
        fn album_repair_ignores_unknown_item_in_superseded_shard() {
            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let db = SyncDatabase::open(&db_path).unwrap();
            let run_ctx = |force_rebuild: bool| RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "test-owner",
                stop_event: None,
                threshold: 4,
                force_rebalance: true,
                force_rebuild,
            };
            repair_album_now(&run_ctx(false), "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            let created = backend.created.lock().unwrap().clone();
            assert_eq!(created.len(), 2);
            let superseded_id = created[1].1.clone();
            backend
                .collections
                .lock()
                .unwrap()
                .get_mut(&superseded_id)
                .unwrap()
                .push(("web-pid-mk-unknown".to_owned(), "dk-unknown".to_owned()));

            let plan = repair_album_now(&run_ctx(true), "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            assert_eq!(plan.new_shards.len(), 2);

            // Owner decision (2026-12-11): items present only remotely (absent
            // from state.sqlite3) are not preserved across a split; their album
            // membership is discarded with the superseded shell (the library
            // photo itself is unaffected). This pins the relist-skip semantics:
            // with an unchanged DB snapshot the relist does not run.
            let collections = backend.collections.lock().unwrap().clone();
            let primary_items = &collections["old-primary"];
            assert!(
                !primary_items
                    .iter()
                    .any(|(photo_id, _)| photo_id.contains("mk-unknown")),
                "unknown remote-only item must not be copied to primary: {primary_items:?}"
            );
            assert!(
                backend
                    .removed
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|ids| ids.contains(&superseded_id)),
                "superseded shard was not deleted"
            );
        }

        #[test]
        fn album_repair_keeps_clean_verified_shard_without_recreating_it() {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_db::ReadOnlyDb;

            let dir = TempDir::new().unwrap();
            let (db_path, backend) = seed_split_album_fixture(dir.path());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
            let db = SyncDatabase::open(&db_path).unwrap();
            let run_ctx = || RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "test-owner",
                stop_event: None,
                threshold: 4,
                force_rebalance: true,
                force_rebuild: false,
            };
            repair_album_now(&run_ctx(), "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            let created_first = backend.created.lock().unwrap().clone();
            assert_eq!(created_first.len(), 2);

            // A 2023 photo lands in the primary, changing the 2022 range but
            // leaving the 2018-2020 range (and its clean physical count) intact.
            let db2 = SyncDatabase::open(&db_path).unwrap();
            let mut rec = PhotoRecord::new("p_2023", "post_2023", PhotoStatus::Uploaded);
            rec.taken_ts = Some(display_year_start_unix_secs(2023).unwrap() as f64 + 100.0);
            rec.media_key = Some("mk-2023".to_owned());
            rec.dedup_key = Some("dk-2023".to_owned());
            let post_ids = vec!["post_2023".to_owned()];
            db2.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &post_ids,
                    &[rec],
                    Some("Album Mẫu"),
                    &[PostRecord::new("post_2023")],
                )
                .unwrap();
            drop(db2);
            backend
                .collections
                .lock()
                .unwrap()
                .get_mut("old-primary")
                .unwrap()
                .push(("web-pid-mk-2023".to_owned(), "dk-2023".to_owned()));

            let plan = repair_album_now(&run_ctx(), "Album Mẫu", "test")
                .unwrap()
                .unwrap();
            assert_eq!(plan.new_shards.len(), 2);

            let created_after = backend.created.lock().unwrap().clone();
            assert_eq!(
                created_after.len(),
                3,
                "verified shard must not be recreated: {created_after:?}"
            );
            assert_eq!(created_after[2].0, "Album Mẫu 2022\u{2013}2023");
            let ro = ReadOnlyDb::open(&db_path).unwrap();
            let shards = ro.get_album_shards("Album Mẫu").unwrap();
            let shard_2018 = shards
                .iter()
                .find(|s| s.start_year == 2018)
                .expect("2018 shard exists");
            assert_eq!(shard_2018.album_id, created_first[0].1);
        }

        #[test]
        fn year_shard_split_leaves_covers_to_the_remap_and_apply_pass() {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_db::{ReadOnlyDb, SyncDatabase};

            // 1. A split never probes or restores the remote primary cover.
            let dir_remote = TempDir::new().unwrap();
            let (_settings_r, db_r) = temp_settings_and_db(
                dir_remote.path(),
                vec![("AlbumRemote".to_owned(), vec!["u1".to_owned()])],
            );
            let db_path_r = db_r.db_path.clone();
            db_r.albums.set_album_id("AlbumRemote", "old-p").unwrap();
            let mut recs = Vec::new();
            let mut pids = Vec::new();
            let mut posts = Vec::new();
            for (idx, (pid, yr, mk)) in [
                ("r1", 2019, "mk-r1"),
                ("r2", 2020, "mk-r2"),
                ("r3", 2024, "mk-r3"),
                ("r4", 2025, "mk-r4"),
            ]
            .into_iter()
            .enumerate()
            {
                let mut rec = PhotoRecord::new(pid, format!("rp_{idx}"), PhotoStatus::Uploaded);
                rec.taken_ts = Some(display_year_start_unix_secs(yr).unwrap() as f64 + 100.0);
                rec.media_key = Some(mk.to_owned());
                recs.push(rec);
                pids.push(format!("rp_{idx}"));
                posts.push(PostRecord::new(format!("rp_{idx}")));
            }
            db_r.photos
                .record_batch_sync("u1", 1, &pids, &recs, Some("AlbumRemote"), &posts)
                .unwrap();
            drop(db_r);

            let backend_r = Arc::new(SplitMockBackend::new());
            backend_r.collections.lock().unwrap().insert(
                "old-p".to_owned(),
                vec![("web-pid-mk-r4".to_owned(), "dk".to_owned())],
            );
            backend_r
                .covers
                .lock()
                .unwrap()
                .insert("old-p".to_owned(), "web-pid-mk-r4".to_owned());
            let dyn_r: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend_r);
            let gp_r = GPhotosClient::with_backend("auth=mock", dyn_r).with_retry_sleeps(false);

            let sum_r = split_albums_pass_with_client(
                &db_path_r,
                &[],
                3,
                false,
                false,
                false,
                Some(&gp_r),
                "",
                false,
                None,
            )
            .unwrap();
            assert_eq!(sum_r.split_count, 1);
            assert_eq!(*backend_r.set_covers.lock().unwrap(), Vec::new());

            // 2. A stored pick moves into an archive shard -> its applied state is cleared.
            let dir_arch = TempDir::new().unwrap();
            let (db_path_a, backend_a) = seed_split_album_fixture(dir_arch.path());
            let db_a = SyncDatabase::open(&db_path_a).unwrap();
            let arch_pick = db_a.albums.set_cover_pick("u1", "p_2018").unwrap().unwrap();
            assert!(
                db_a.albums
                    .mark_cover_applied(&arch_pick, "old-primary", "cover-arch")
                    .unwrap()
            );
            drop(db_a);
            let dyn_a: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend_a);
            let gp_a = GPhotosClient::with_backend("auth=mock", dyn_a).with_retry_sleeps(false);
            split_albums_pass_with_client(
                &db_path_a,
                &[],
                4,
                false,
                false,
                false,
                Some(&gp_a),
                "",
                false,
                None,
            )
            .unwrap();
            assert_eq!(*backend_a.set_covers.lock().unwrap(), Vec::new());
            assert!(
                ReadOnlyDb::open(&db_path_a)
                    .unwrap()
                    .query_album_covers(None)
                    .unwrap()
                    .iter()
                    .all(|row| row.applied_cover_id.is_none())
            );
        }

        #[test]
        fn album_repair_accepts_a_resolved_shard_at_capacity() {
            use w2g_core::datetime::display_year_start_unix_secs;
            use w2g_gphotos::rpc::client::ALBUM_ITEM_LIMIT;

            let dir = TempDir::new().unwrap();
            let album = "Capacity";
            let uid = "u-capacity";
            let (_settings, db) =
                temp_settings_and_db(dir.path(), vec![(album.to_owned(), vec![uid.to_owned()])]);
            // A single old year fills an entire shard; the newer year stays primary.
            // Both rows and resolved media keys are distinct, so the execution-time
            // payload reaches the exact cap instead of merely the planner's count.
            let old_ts = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
            let new_ts = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
            let mut records = Vec::with_capacity(ALBUM_ITEM_LIMIT + 1);
            for i in 0..ALBUM_ITEM_LIMIT {
                let mut rec = PhotoRecord::new(format!("p-{i}"), "old-post", PhotoStatus::Uploaded);
                rec.taken_ts = Some(old_ts);
                rec.media_key = Some(format!("mk-{i}"));
                rec.dedup_key = Some(format!("dk-{i}"));
                records.push(rec);
            }
            let mut newest = PhotoRecord::new("newest", "new-post", PhotoStatus::Uploaded);
            newest.taken_ts = Some(new_ts);
            newest.media_key = Some("mk-newest".to_owned());
            newest.dedup_key = Some("dk-newest".to_owned());
            records.push(newest);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &["old-post", "new-post"],
                    &records,
                    Some(album),
                    &[PostRecord::new("old-post"), PostRecord::new("new-post")],
                )
                .unwrap();

            // No saved primary binding: exercise reconstruction against an entirely
            // in-memory backend without a large historical collection to relist/remove.
            let backend = Arc::new(SplitMockBackend::new());
            let gp =
                GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
                    .with_retry_sleeps(false);
            let plan = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-capacity",
                    stop_event: None,
                    threshold: ALBUM_ITEM_LIMIT,
                    force_rebalance: false,
                    force_rebuild: false,
                },
                album,
                "test",
            )
            .unwrap()
            .expect("a full year fits in one shard");
            assert_eq!(plan.new_shards.len(), 1);
            assert_eq!(plan.new_shards[0].count, ALBUM_ITEM_LIMIT);
            assert_eq!(plan.new_primary_uploaded, 1);
            let shard_id = plan.new_shards[0].album_id.as_deref().unwrap();
            let primary_id = plan.new_primary_album_id.as_deref().unwrap();
            let collections = backend.collections.lock().unwrap();
            assert_eq!(collections[shard_id].len(), ALBUM_ITEM_LIMIT);
            let keys: std::collections::HashSet<_> = collections[shard_id]
                .iter()
                .map(|(_, key)| key.as_str())
                .collect();
            assert_eq!(keys.len(), ALBUM_ITEM_LIMIT);
            assert!(keys.contains("dk-0"));
            assert!(keys.contains(format!("dk-{}", ALBUM_ITEM_LIMIT - 1).as_str()));
            assert_eq!(
                collections[primary_id],
                vec![mock_collection_entry(primary_id, "mk-newest")]
            );
            drop(collections);
            assert_eq!(
                db.albums.get_album_id(album).unwrap().as_deref(),
                Some(primary_id)
            );
            assert_eq!(
                db.albums.get_album_shards(album).unwrap()[0].album_id,
                shard_id
            );
            assert_eq!(
                db.repair_jobs.physical_state(shard_id).unwrap(),
                (Some(i64::try_from(ALBUM_ITEM_LIMIT).unwrap()), false)
            );
        }

        #[test]
        fn album_split_retries_failing_add_media_chunk_without_creating_orphan_album() {
            use w2g_core::datetime::display_year_start_unix_secs;

            let dir = TempDir::new().unwrap();
            let (_settings, db) = temp_settings_and_db(
                dir.path(),
                vec![("BigAlb".to_owned(), vec!["u1".to_owned()])],
            );
            db.albums.set_album_id("BigAlb", "orig-primary").unwrap();

            let ts_2023 = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
            let ts_2025 = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
            let mut records = Vec::with_capacity(515);
            for i in 0..505 {
                let mut rec = PhotoRecord::new(format!("p23_{i}"), "post23", PhotoStatus::Uploaded);
                rec.taken_ts = Some(ts_2023 + f64::from(i));
                rec.media_key = Some(format!("mk-23-{i}"));
                rec.dedup_key = Some(format!("dk-23-{i}"));
                records.push(rec);
            }
            for i in 0..10 {
                let mut rec = PhotoRecord::new(format!("p25_{i}"), "post25", PhotoStatus::Uploaded);
                rec.taken_ts = Some(ts_2025 + f64::from(i));
                rec.media_key = Some(format!("mk-25-{i}"));
                rec.dedup_key = Some(format!("dk-25-{i}"));
                records.push(rec);
            }
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post23", "post25"],
                    &records,
                    Some("BigAlb"),
                    &[PostRecord::new("post23"), PostRecord::new("post25")],
                )
                .unwrap();

            let backend = Arc::new(SplitMockBackend::new());
            backend
                .collections
                .lock()
                .unwrap()
                .insert("orig-primary".to_owned(), Vec::new());
            backend
                .add_media_results
                .lock()
                .unwrap()
                .push_back(Err(RpcError::HttpStatus {
                    status: 503,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }));
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

            let plan = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 510,
                    force_rebalance: false,
                    force_rebuild: false,
                },
                "BigAlb",
                "test",
            )
            .unwrap()
            .expect("split executed");
            assert_eq!(plan.new_shards.len(), 1);
            let shard_id = plan.new_shards[0].album_id.as_deref().unwrap();

            // Only 1 create_album call (the shard); the primary is reconciled in place
            // and never recreated, so no duplicate orphan shell can appear.
            let created = backend.created.lock().unwrap();
            assert_eq!(created.len(), 1);
            assert_eq!(created[0].0, "BigAlb 2023");
            assert_eq!(created[0].2.len(), 500);

            // Chunk #2 (5 items) was retried on the same shard_id and succeeded.
            let add_calls = backend.add_media_calls.lock().unwrap();
            assert_eq!(
                *add_calls,
                vec![(shard_id.to_owned(), 5), (shard_id.to_owned(), 5)]
            );
            assert_eq!(backend.collections.lock().unwrap()[shard_id].len(), 505);
        }

        #[test]
        fn album_split_cleans_up_incomplete_shell_when_add_media_chunk_exhausts_retries() {
            use w2g_core::datetime::display_year_start_unix_secs;

            let dir = TempDir::new().unwrap();
            let (_settings, db) = temp_settings_and_db(
                dir.path(),
                vec![("BigAlbFail".to_owned(), vec!["u1".to_owned()])],
            );
            db.albums
                .set_album_id("BigAlbFail", "orig-primary")
                .unwrap();

            let ts_2023 = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
            let ts_2025 = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
            let mut records = Vec::with_capacity(515);
            for i in 0..505 {
                let mut rec = PhotoRecord::new(format!("p23_{i}"), "post23", PhotoStatus::Uploaded);
                rec.taken_ts = Some(ts_2023 + f64::from(i));
                rec.media_key = Some(format!("mk-23-{i}"));
                rec.dedup_key = Some(format!("dk-23-{i}"));
                records.push(rec);
            }
            for i in 0..10 {
                let mut rec = PhotoRecord::new(format!("p25_{i}"), "post25", PhotoStatus::Uploaded);
                rec.taken_ts = Some(ts_2025 + f64::from(i));
                rec.media_key = Some(format!("mk-25-{i}"));
                rec.dedup_key = Some(format!("dk-25-{i}"));
                records.push(rec);
            }
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post23", "post25"],
                    &records,
                    Some("BigAlbFail"),
                    &[PostRecord::new("post23"), PostRecord::new("post25")],
                )
                .unwrap();

            let backend = Arc::new(SplitMockBackend::new());
            backend
                .collections
                .lock()
                .unwrap()
                .insert("orig-primary".to_owned(), Vec::new());
            for _ in 0..3 {
                backend
                    .add_media_results
                    .lock()
                    .unwrap()
                    .push_back(Err(RpcError::HttpStatus {
                        status: 404,
                        url: String::new(),
                        body: String::new(),
                        retry_after: None,
                    }));
            }
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

            let err = repair_album_now(
                &RepairRunCtx {
                    gp_client: &gp,
                    db: &db,
                    owner: "test-owner",
                    stop_event: None,
                    threshold: 510,
                    force_rebalance: false,
                    force_rebuild: false,
                },
                "BigAlbFail",
                "test",
            )
            .unwrap_err();
            assert!(err.to_string().contains("404"), "err={err}");

            // Shard shell was created once, failed 3 times on chunk #2, and was cleaned up immediately.
            let created = backend.created.lock().unwrap();
            assert_eq!(created.len(), 1);
            let orphan_id = created[0].1.clone();
            assert_eq!(backend.add_media_calls.lock().unwrap().len(), 3);
            assert_eq!(*backend.removed.lock().unwrap(), vec![vec![orphan_id]]);
        }

        fn seed_reuse_album(dir: &Path) -> Arc<SyncDatabase> {
            use w2g_core::datetime::display_year_start_unix_secs;

            let (_settings, db) =
                temp_settings_and_db(dir, vec![("BigAlbReuse".to_owned(), vec!["u1".to_owned()])]);
            db.albums
                .set_album_id("BigAlbReuse", "orig-primary")
                .unwrap();
            let mut records = Vec::new();
            for (year, prefix, count) in [(2022, "22", 600), (2023, "23", 600), (2025, "25", 10)] {
                let ts = display_year_start_unix_secs(year).unwrap() as f64 + 100.0;
                for i in 0..count {
                    let mut rec = PhotoRecord::new(
                        format!("p{prefix}_{i}"),
                        format!("post{prefix}"),
                        PhotoStatus::Uploaded,
                    );
                    rec.taken_ts = Some(ts + f64::from(i));
                    rec.media_key = Some(format!("mk-{prefix}-{i}"));
                    rec.dedup_key = Some(format!("dk-{prefix}-{i}"));
                    records.push(rec);
                }
            }
            db.photos
                .record_batch_sync(
                    "u1",
                    1,
                    &["post22", "post23", "post25"],
                    &records,
                    Some("BigAlbReuse"),
                    &[
                        PostRecord::new("post22"),
                        PostRecord::new("post23"),
                        PostRecord::new("post25"),
                    ],
                )
                .unwrap();
            db
        }

        fn reuse_test_client(backend: &Arc<SplitMockBackend>) -> GPhotosClient {
            backend
                .collections
                .lock()
                .unwrap()
                .insert("orig-primary".to_owned(), Vec::new());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(backend);
            GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false)
        }

        fn reuse_ctx<'a>(gp: &'a GPhotosClient, db: &'a SyncDatabase) -> RepairRunCtx<'a> {
            RepairRunCtx {
                gp_client: gp,
                db,
                owner: "test-owner",
                stop_event: None,
                threshold: 510,
                force_rebalance: false,
                force_rebuild: false,
            }
        }

        /// Pass 1 against the reuse fixture: the 2022 shard fills, the 2023 shard's
        /// second chunk exhausts retries. Returns the filled 2022 shell id.
        fn run_failing_first_pass(db: &SyncDatabase, backend: &Arc<SplitMockBackend>) -> String {
            backend.add_media_results.lock().unwrap().extend([
                Ok(()),
                Err(RpcError::HttpStatus {
                    status: 404,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }),
                Err(RpcError::HttpStatus {
                    status: 404,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }),
                Err(RpcError::HttpStatus {
                    status: 404,
                    url: String::new(),
                    body: String::new(),
                    retry_after: None,
                }),
            ]);
            let gp = reuse_test_client(backend);
            let err = repair_album_now(&reuse_ctx(&gp, db), "BigAlbReuse", "test").unwrap_err();
            assert!(err.to_string().contains("404"), "err={err}");
            let created = backend.created.lock().unwrap();
            assert_eq!(created.len(), 2, "created={created:?}");
            created[0].1.clone()
        }

        #[test]
        fn album_repair_reuses_filled_shell_from_failed_pass() {
            let dir = TempDir::new().unwrap();
            let db = seed_reuse_album(dir.path());
            let backend = Arc::new(SplitMockBackend::new());
            let filled_id = run_failing_first_pass(&db, &backend);
            let (first_title, second_title, removed_first_pass) = {
                let created = backend.created.lock().unwrap();
                (
                    created[0].0.clone(),
                    created[1].0.clone(),
                    backend.removed.lock().unwrap().clone(),
                )
            };
            assert_eq!(first_title, "BigAlbReuse 2022");
            assert_eq!(second_title, "BigAlbReuse 2023");
            // Only the in-flight 2023 shell was deleted; the filled 2022 shell survives.
            assert_eq!(
                removed_first_pass,
                vec![vec![backend.created.lock().unwrap()[1].1.clone()]]
            );
            let journal = db
                .repair_jobs
                .get_by_album_name("BigAlbReuse")
                .unwrap()
                .unwrap()
                .parsed_journal();
            assert_eq!(journal.created_shard_shells.len(), 1);
            assert_eq!(journal.created_shard_shells[0].start_year, 2022);
            assert_eq!(journal.created_shard_shells[0].album_id, filled_id);

            let gp = reuse_test_client(&backend);
            let done = repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
                .unwrap()
                .expect("second pass completes the split");
            assert_eq!(done.album_name, "BigAlbReuse");

            let created = backend.created.lock().unwrap();
            let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
            assert_eq!(
                titles,
                ["BigAlbReuse 2022", "BigAlbReuse 2023", "BigAlbReuse 2023"],
                "the filled 2022 shell must be reused, not re-created"
            );
            let shards = db.albums.get_album_shards("BigAlbReuse").unwrap();
            let by_start: HashMap<i32, String> = shards
                .iter()
                .map(|s| (s.start_year, s.album_id.clone()))
                .collect();
            assert_eq!(by_start[&2022], filled_id);
            assert_eq!(by_start[&2023], created[2].1);
        }

        #[test]
        fn album_repair_deletes_journal_shell_with_count_mismatch() {
            let dir = TempDir::new().unwrap();
            let db = seed_reuse_album(dir.path());
            let backend = Arc::new(SplitMockBackend::new());
            let filled_id = run_failing_first_pass(&db, &backend);
            db.repair_jobs
                .set_physical_count(&filled_id, 599, false)
                .unwrap();

            let gp = reuse_test_client(&backend);
            repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
                .unwrap()
                .expect("second pass completes with a rebuilt 2022 shard");

            let created = backend.created.lock().unwrap();
            let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
            assert_eq!(
                titles,
                [
                    "BigAlbReuse 2022",
                    "BigAlbReuse 2023",
                    "BigAlbReuse 2022",
                    "BigAlbReuse 2023",
                ]
            );
            let removed_flat: Vec<String> = backend
                .removed
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .cloned()
                .collect();
            assert!(
                removed_flat.contains(&filled_id),
                "removed={removed_flat:?}"
            );
            let shards = db.albums.get_album_shards("BigAlbReuse").unwrap();
            let by_start: HashMap<i32, String> = shards
                .iter()
                .map(|s| (s.start_year, s.album_id.clone()))
                .collect();
            assert_eq!(by_start[&2022], created[2].1);
        }

        #[test]
        fn album_repair_deletes_old_format_journal_shell() {
            use w2g_db::repair_jobs::RepairJournal;

            let dir = TempDir::new().unwrap();
            let db = seed_reuse_album(dir.path());
            let backend = Arc::new(SplitMockBackend::new());
            backend
                .collections
                .lock()
                .unwrap()
                .insert("orphan-old".to_owned(), Vec::new());
            db.repair_jobs
                .set_physical_count("orphan-old", 600, false)
                .unwrap();

            // This other album acquired a shell once referenced by the aborted repair.
            db.albums
                .upsert_album_entry(
                    None,
                    w2g_core::config_profiles::AlbumEntry::new("OtherBound", vec!["u2".to_owned()]),
                )
                .unwrap();
            db.albums.set_album_id("OtherBound", "now-bound").unwrap();
            assert!(
                db.albums
                    .conflicting_album_binding("now-bound", None)
                    .unwrap()
                    .is_some()
            );
            backend.collections.lock().unwrap().insert(
                "now-bound".to_owned(),
                vec![mock_collection_entry("now-bound", "mk-keep")],
            );

            // Seed an old-format journal (ids only, no range metadata) under a claim.
            let job = db.repair_jobs.enqueue("BigAlbReuse", "test").unwrap();
            let claimed = db
                .repair_jobs
                .claim(job.job_id, job.generation, "test-owner")
                .unwrap()
                .unwrap();
            db.repair_jobs
                .set_journal(
                    claimed.job_id,
                    "test-owner",
                    claimed.generation,
                    &RepairJournal {
                        created_shells: vec!["orphan-old".to_owned(), "now-bound".to_owned()],
                        ..RepairJournal::default()
                    },
                )
                .unwrap();
            db.repair_jobs
                .fail(claimed.job_id, "test-owner", claimed.generation, "seed")
                .unwrap();

            let gp = reuse_test_client(&backend);
            repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
                .unwrap()
                .expect("pass completes with a fresh rebuild");

            let removed_flat: Vec<String> = backend
                .removed
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .cloned()
                .collect();
            assert!(
                removed_flat.contains(&"orphan-old".to_owned()),
                "old-format journal shells take the delete path; removed={removed_flat:?}"
            );
            assert!(
                !removed_flat.contains(&"now-bound".to_owned()),
                "repair must not delete a shell now bound to another album; removed={removed_flat:?}"
            );
            assert_eq!(
                db.albums.get_album_id("OtherBound").unwrap().as_deref(),
                Some("now-bound")
            );
            let created = backend.created.lock().unwrap();
            let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
            assert_eq!(titles, ["BigAlbReuse 2022", "BigAlbReuse 2023"]);
        }
    }

    fn seed_prune_bindings(dir: &Path) -> std::path::PathBuf {
        let (_settings, db) =
            temp_settings_and_db(dir, vec![("Album Mẫu".to_owned(), vec!["u1".to_owned()])]);
        db.albums
            .upsert_album_entry(
                None,
                w2g_core::config_profiles::AlbumEntry::new("Album Mẫu", vec!["u1".to_owned()]),
            )
            .unwrap();
        db.albums.set_album_id("Album Mẫu", "cur-primary").unwrap();
        db.albums
            .upsert_album_shard("Album Mẫu", 2020, 2022, "cur-shard", true)
            .unwrap();
        // A real album whose name is also a shard title of "Album Mẫu".
        db.albums
            .upsert_album_entry(
                None,
                w2g_core::config_profiles::AlbumEntry::new(
                    "Album Mẫu 2020\u{2013}2022",
                    vec!["u2".to_owned()],
                ),
            )
            .unwrap();
        db.albums
            .set_album_id("Album Mẫu 2020\u{2013}2022", "real-2020")
            .unwrap();
        // A configured album without any recorded Google Photos id: it cannot be judged.
        db.albums
            .upsert_album_entry(
                None,
                w2g_core::config_profiles::AlbumEntry::new("Không ID", vec!["u3".to_owned()]),
            )
            .unwrap();
        db.albums
            .set_album_id("Archived", "retained-primary")
            .unwrap();
        db.db_path.clone()
    }

    #[test]
    fn prune_shells_keeps_recorded_ids_and_removes_stale_titles() {
        use w2g_gphotos::rpc::protocol::AlbumItem;
        use w2g_sync::maint::prune_shells::prune_album_shells_with_client;

        let dir = TempDir::new().unwrap();
        let db_path = seed_prune_bindings(dir.path());
        let backend = Arc::new(split_repair::SplitMockBackend::new());
        *backend.library_albums.lock().unwrap() = [
            ("cur-primary", "Album Mẫu"),
            ("old-primary", "Album Mẫu"),
            ("retained-primary", "Album Mẫu"),
            // Duplicate pagination entry of the same remote album.
            ("old-primary", "Album Mẫu"),
            ("cur-shard", "Album Mẫu 2020\u{2013}2022"),
            ("old-shard", "Album Mẫu 2020\u{2013}2022"),
            ("real-2020", "Album Mẫu 2020\u{2013}2022"),
            ("old-layout", "Album Mẫu 2024\u{2013}2025"),
            ("anon-a", "Không ID"),
            ("anon-b", "Không ID"),
            ("other", "Người Khác"),
        ]
        .into_iter()
        .map(|(album_id, title)| AlbumItem {
            album_id: album_id.to_owned(),
            title: title.to_owned(),
            cover_photo_id: None,
        })
        .collect();
        let dyn_backend: Arc<dyn RpcBackend> =
            Arc::<split_repair::SplitMockBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

        // Preview: nothing is deleted, and an id recorded anywhere is never stale.
        let dry =
            prune_album_shells_with_client(&db_path, &[], false, Some(&gp), "", None).unwrap();
        let mut stale_ids: Vec<&str> = dry.stale.iter().map(|s| s.album_id.as_str()).collect();
        stale_ids.sort_unstable();
        assert_eq!(stale_ids, vec!["old-layout", "old-primary", "old-shard"]);
        assert_eq!(dry.removed, Vec::new());
        assert!(backend.removed.lock().unwrap().is_empty());
        assert!(
            dry.stale
                .iter()
                .any(|s| s.album_id == "old-layout" && !s.recorded)
        );
        assert!(
            dry.stale
                .iter()
                .any(|s| s.album_id == "old-primary" && s.recorded)
        );

        // A filter must not hide the recorded id of an album outside it.
        let filtered = prune_album_shells_with_client(
            &db_path,
            &["Album Mẫu".to_owned()],
            false,
            Some(&gp),
            "",
            None,
        )
        .unwrap();
        assert!(filtered.stale.iter().all(|s| s.album_id != "real-2020"));

        // A stop before the pass removes nothing and reports every shell as unattempted.
        let stopped = StopEvent::new();
        stopped.set();
        let stopped_sum =
            prune_album_shells_with_client(&db_path, &[], true, Some(&gp), "", Some(&stopped))
                .unwrap();
        assert_eq!(stopped_sum.removed, Vec::new());
        assert_eq!(stopped_sum.failed.len(), 3);
        assert!(stopped_sum.has_failures());
        assert!(backend.removed.lock().unwrap().is_empty());

        // Apply: only the stale ids are removed; kept albums are never touched.
        let applied =
            prune_album_shells_with_client(&db_path, &[], true, Some(&gp), "", None).unwrap();
        assert_eq!(applied.removed.len(), 3);
        assert!(!applied.has_failures());
        let mut removed: Vec<String> = backend
            .removed
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .cloned()
            .collect();
        removed.sort();
        assert_eq!(removed, vec!["old-layout", "old-primary", "old-shard"]);

        // Unknown and empty filters fail instead of silently pruning nothing or everything.
        for filters in [
            vec!["Missing".to_owned()],
            vec![String::new()],
            vec![",".to_owned()],
        ] {
            assert!(matches!(
                prune_album_shells_with_client(&db_path, &filters, false, Some(&gp), "", None),
                Err(w2g_sync::maint::MaintError::InvalidInput(_))
            ));
        }
    }

    fn seed_photo_actions_db(db_path: &Path) {
        use w2g_db::SyncDatabase;

        let db = SyncDatabase::open(db_path).unwrap();
        let mut p1 = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Uploaded);
        p1.dedup_key = Some("dk_1".to_owned());
        p1.media_key = Some("mk_1".to_owned());
        let mut p2 = PhotoRecord::new("pid_2", "post_1", PhotoStatus::Uploaded);
        p2.dedup_key = Some("dk_2".to_owned());
        let mut p_amb_u1 = PhotoRecord::new("pid_amb", "post_2", PhotoStatus::Uploaded);
        p_amb_u1.dedup_key = Some("dk_amb_1".to_owned());
        let p_no_dk = PhotoRecord::new("pid_no_dk", "post_2", PhotoStatus::Uploaded);
        let p_noface = PhotoRecord::new("pid_noface", "post_2", PhotoStatus::NoFace);
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post_1", "post_2"],
                &[p1, p2, p_amb_u1, p_no_dk, p_noface],
                Some("Alb1"),
                &[PostRecord::new("post_1"), PostRecord::new("post_2")],
            )
            .unwrap();
        let _pick = db.albums.set_cover_pick("u1", "pid_1").unwrap();

        let mut p_amb_u2 = PhotoRecord::new("pid_amb", "post_3", PhotoStatus::Uploaded);
        p_amb_u2.dedup_key = Some("dk_amb_2".to_owned());
        db.photos
            .record_batch_sync(
                "u2",
                1,
                &["post_3"],
                &[p_amb_u2],
                Some("Alb2"),
                &[PostRecord::new("post_3")],
            )
            .unwrap();
    }

    fn cleanup_fixture(
        db: &SyncDatabase,
        uid: &str,
        pid: &str,
        album: &str,
        key: Option<&str>,
        media_key: &str,
    ) -> (String, String) {
        let entry = w2g_core::config_profiles::AlbumEntry::new(album, vec![uid.to_owned()]);
        db.albums.upsert_album_entry(None, entry).unwrap();
        db.albums
            .set_album_id(album, &format!("id-{album}"))
            .unwrap();
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
        photo.taken_ts = Some(1_700_000_000.0); // 2023, well away from a year boundary.
        photo.dedup_key = key.map(str::to_owned);
        photo.media_key = Some(media_key.to_owned());
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[photo],
                Some(album),
                &[PostRecord::new(pid)],
            )
            .unwrap();
        (uid.to_owned(), pid.to_owned())
    }

    #[test]
    fn selected_cleanup_blocks_other_owners_and_deduplicates_reviewed_keys() {
        use w2g_sync::maint::photo_actions::{
            PhotoActionKind, PhotoActionOutcome, apply_photo_cleanup_preview, preview_photo_cleanup,
        };

        for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("preview.sqlite3");
            let db = SyncDatabase::open(&path).unwrap();
            let a = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
            let b = cleanup_fixture(&db, "200", "photo-b", "Album B", Some("dk"), "mk");
            let preview = preview_photo_cleanup(&path, kind, vec![a.clone()]).unwrap();
            assert_eq!(preview.actionable_count(), 0);
            assert_eq!(preview.items()[0].outcome, PhotoActionOutcome::Skipped);
            assert!(
                preview.items()[0]
                    .reason
                    .as_deref()
                    .unwrap()
                    .contains("Album B")
            );

            let backend = Arc::new(MockFeMaintenanceBackend::default());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
            assert!(
                apply_photo_cleanup_preview(&path, "", Some(&gp), preview, None, false).is_err()
            );
            assert_eq!(
                *backend.trashed.lock().unwrap(),
                Vec::<String>::new(),
                "unexpected Google Photos Trash RPCs"
            );
            assert_eq!(
                *backend.archived.lock().unwrap(),
                Vec::<(Vec<String>, bool)>::new(),
                "unexpected Google Photos Archive RPCs"
            );

            let joint = preview_photo_cleanup(&path, kind, vec![a.clone(), b.clone()]).unwrap();
            assert_eq!(joint.items().len(), 2);
            assert_eq!(joint.actionable_count(), 1);
            let result =
                apply_photo_cleanup_preview(&path, "", Some(&gp), joint, None, false).unwrap();
            assert_eq!(result.applied, 2);
            match kind {
                PhotoActionKind::Archive => {
                    assert_eq!(
                        backend.archived.lock().unwrap().as_slice(),
                        &[(vec!["dk".to_owned()], true)]
                    );
                    assert_eq!(
                        *backend.trashed.lock().unwrap(),
                        Vec::<String>::new(),
                        "unexpected Google Photos Trash RPCs"
                    );
                }
                PhotoActionKind::Trash => {
                    assert_eq!(backend.trashed.lock().unwrap().as_slice(), &["dk"]);
                    assert_eq!(
                        *backend.archived.lock().unwrap(),
                        Vec::<(Vec<String>, bool)>::new(),
                        "unexpected Google Photos Archive RPCs"
                    );
                }
                other => panic!("unexpected action {other:?}"),
            }
            for (uid, pid) in [a, b] {
                let item = w2g_db::ReadOnlyDb::open(&path)
                    .unwrap()
                    .query_photo_detail(&uid, &pid)
                    .unwrap()
                    .unwrap()
                    .item;
                if kind == PhotoActionKind::Archive {
                    assert_eq!(item.status, "uploaded");
                    assert!(
                        item.last_error
                            .as_deref()
                            .unwrap()
                            .contains("manual-archive")
                    );
                } else {
                    assert_eq!(item.status, "trashed");
                }
            }
        }
    }

    #[test]
    fn selected_cleanup_rejects_media_aliases_and_stale_preview_before_any_rpc() {
        use w2g_sync::maint::photo_actions::{
            PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
        };

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("preview.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let a = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        let unrelated = cleanup_fixture(
            &db,
            "201",
            "photo-other",
            "Album Other",
            Some("other"),
            "other",
        );
        let archive =
            preview_photo_cleanup(&path, PhotoActionKind::Archive, vec![a.clone()]).unwrap();
        db.albums.set_album_id("Album A", "rebound").unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
        assert!(matches!(
            apply_photo_cleanup_preview(&path, "", Some(&gp), archive, None, false),
            Err(w2g_sync::maint::MaintError::Validation(_))
        ));

        let trash =
            preview_photo_cleanup(&path, PhotoActionKind::Trash, vec![a.clone(), unrelated])
                .unwrap();
        assert_eq!(trash.actionable_count(), 2);

        let alias = cleanup_fixture(&db, "200", "photo-b", "Album B", None, "mk");
        assert!(matches!(
            apply_photo_cleanup_preview(&path, "", Some(&gp), trash, None, false),
            Err(w2g_sync::maint::MaintError::Validation(_))
        ));
        let only = preview_photo_cleanup(&path, PhotoActionKind::Trash, vec![a.clone()]).unwrap();
        assert!(
            only.items()[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("Album B")
        );
        let both = preview_photo_cleanup(&path, PhotoActionKind::Archive, vec![a, alias]).unwrap();
        assert_eq!(both.actionable_count(), 0);
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            Vec::<String>::new(),
            "unexpected Google Photos Trash RPCs"
        );
        assert_eq!(
            *backend.archived.lock().unwrap(),
            Vec::<(Vec<String>, bool)>::new(),
            "unexpected Google Photos Archive RPCs"
        );
    }

    #[test]
    fn selected_cleanup_blocks_unselected_aliases_with_padded_dedup_or_media_keys() {
        use w2g_sync::maint::photo_actions::{
            PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
        };

        for (kind, dedup, media) in [
            (PhotoActionKind::Trash, " dk \t", "other-media"),
            (PhotoActionKind::Archive, "other-dedup", "\u{a0}mk\u{3000}"),
        ] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("padded-alias.sqlite3");
            let db = SyncDatabase::open(&path).unwrap();
            let selected = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
            let approved = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
            assert_eq!(approved.actionable_count(), 1);

            let hidden = cleanup_fixture(&db, "200", "hidden", "Album B", Some(dedup), media);
            let blocked = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
            assert_eq!(blocked.actionable_count(), 0);
            assert!(
                blocked.items()[0]
                    .reason
                    .as_deref()
                    .unwrap()
                    .contains("Album B")
            );
            let both = preview_photo_cleanup(&path, kind, vec![hidden, selected]).unwrap();
            assert_eq!(both.actionable_count(), 0);

            let backend = Arc::new(MockFeMaintenanceBackend::default());
            let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
            let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
            assert!(matches!(
                apply_photo_cleanup_preview(&path, "", Some(&gp), approved, None, false),
                Err(w2g_sync::maint::MaintError::Validation(_))
            ));
            assert!(
                apply_photo_cleanup_preview(&path, "", Some(&gp), blocked, None, false).is_err()
            );
            assert_eq!(
                *backend.trashed.lock().unwrap(),
                Vec::<String>::new(),
                "unexpected Google Photos Trash RPCs"
            );
            assert_eq!(
                *backend.archived.lock().unwrap(),
                Vec::<(Vec<String>, bool)>::new(),
                "unexpected Google Photos Archive RPCs"
            );
        }
    }

    #[test]
    fn selected_cleanup_checks_the_effective_binding_even_without_other_album_photos() {
        use w2g_sync::maint::photo_actions::{
            PhotoActionKind, apply_photo_cleanup_preview, preview_photo_cleanup,
        };

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("shared-binding.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let selected = cleanup_fixture(&db, "100", "photo-a", "Album A", Some("dk"), "mk");
        for (album, uid) in [("Album B", "200"), ("Album C", "300")] {
            db.albums
                .upsert_album_entry(
                    None,
                    w2g_core::config_profiles::AlbumEntry::new(album, vec![uid.to_owned()]),
                )
                .unwrap();
        }
        db.albums.set_album_id("Album B", "id-Album A").unwrap();
        let kind = PhotoActionKind::Trash;
        let primary = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
        assert_eq!(primary.actionable_count(), 0);
        assert!(
            primary.items()[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("Album B")
        );

        // The photo is dated 2023. The old, shared primary is no longer its effective route.
        db.albums
            .upsert_album_shard("Album A", 2023, 2023, "target-year", false)
            .unwrap();
        let approved = preview_photo_cleanup(&path, kind, vec![selected.clone()]).unwrap();
        assert_eq!(approved.actionable_count(), 1);

        // Other slots still own their IDs, regardless of which year they serve.
        db.albums
            .upsert_album_shard("Album B", 2020, 2020, "target-year", false)
            .unwrap();
        db.albums.set_album_id("Album C", "target-year").unwrap();
        let blocked = preview_photo_cleanup(&path, kind, vec![selected]).unwrap();
        assert_eq!(blocked.actionable_count(), 0);
        let reason = blocked.items()[0].reason.as_deref().unwrap();
        assert!(reason.contains("Album B (shard starting in 2020)") && reason.contains("Album C"));

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);
        assert!(matches!(
            apply_photo_cleanup_preview(&path, "", Some(&gp), approved, None, false),
            Err(w2g_sync::maint::MaintError::Validation(_))
        ));
        assert_eq!(
            *backend.trashed.lock().unwrap(),
            Vec::<String>::new(),
            "unexpected Google Photos Trash RPCs"
        );
    }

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
        for (uid, album, pid, key) in [("u1", "Alb1", "pid1", "dk1"), ("u2", "Alb2", "pid2", "dk2")]
        {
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
            PhotoActionKind, PhotoActionOutcome, PhotoTargetSpec,
            apply_photo_action_pass_with_sleep,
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
            PhotoActionKind, PhotoActionOutcome, PhotoTargetSpec,
            apply_photo_action_pass_with_sleep,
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
}
