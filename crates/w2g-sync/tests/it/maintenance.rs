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

    include!("maintenance/service_operations.inc.rs");
    include!("maintenance/cover_scope.inc.rs");
    include!("maintenance/cover_progress.inc.rs");
    include!("maintenance/archive_workflows.inc.rs");
    include!("maintenance/restore_listing.inc.rs");
    include!("maintenance/restore_provenance.inc.rs");
    include!("maintenance/search_fixtures.inc.rs");
    include!("maintenance/search_budget.inc.rs");
    include!("maintenance/search_continuation.inc.rs");
    include!("maintenance/search_ownership.inc.rs");
    include!("maintenance/scheduled_cleanup.inc.rs");
    mod split_repair;
    include!("maintenance/prune_shells.inc.rs");
    include!("maintenance/selected_cleanup.inc.rs");
    include!("maintenance/photo_actions.inc.rs");
}
