//! Offline ownership changes at remote mutation boundaries during an album repair.

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_db::{RepairJobsStore, RepairJournal, SyncDatabase};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_sync::maint::album_split::{RepairRunCtx, repair_album_now};

    struct Takeover(RepairJobsStore);

    impl Takeover {
        fn replace_owner(&self) {
            let job = self.0.get_by_album_name("Album").unwrap().unwrap();
            assert_eq!(job.lease_owner, "first", "mutation after takeover");
            assert!(
                self.0
                    .fail(job.job_id, "first", job.generation, "interrupted")
                    .unwrap()
            );
            let next = self.0.enqueue("Album", "resume").unwrap();
            self.0
                .claim(next.job_id, next.generation, "second")
                .unwrap()
                .unwrap();
        }
    }

    impl RpcBackend for Takeover {
        fn get_collection_page(&self, _: &str, _: &str) -> Result<Value, RpcError> {
            Ok(json!([
                null,
                [["item", ["https://lh3/t"], "100", "dedup-2019"]],
                null,
                []
            ]))
        }
        fn create_album(&self, album_name: &str, _: &[String]) -> Result<String, RpcError> {
            Ok(album_name.to_owned())
        }
        fn reorder_collection_by_timestamp(&self, id: &str, _: bool) -> Result<Value, RpcError> {
            if id != "Album" {
                self.replace_owner();
            }
            Ok(json!([]))
        }
        fn remove_items_from_album(&self, _: &[String]) -> Result<(), RpcError> {
            self.replace_owner();
            Ok(())
        }
        fn remove_collections(&self, _: &[String]) -> Result<(), RpcError> {
            self.replace_owner();
            Ok(())
        }
        fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }
        fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
            Err(RpcError::Other(
                "unexpected find_remote_media_by_hash in test mock".to_owned(),
            ))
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
        fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected add_media_to_album in test mock".to_owned(),
            ))
        }
        fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected set_item_caption in test mock".to_owned(),
            ))
        }
        fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected set_favorite in test mock".to_owned(),
            ))
        }
        fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected set_favorites in test mock".to_owned(),
            ))
        }
        fn move_remote_media_to_trash(&self, _: &[String]) -> Result<(), RpcError> {
            Err(RpcError::Other(
                "unexpected move_remote_media_to_trash in test mock".to_owned(),
            ))
        }
    }

    fn interrupted_repair(db: &SyncDatabase) -> RepairJournal {
        let gp =
            GPhotosClient::with_backend("auth=mock", Arc::new(Takeover(db.repair_jobs.clone())))
                .with_retry_sleeps(false);
        let ctx = RepairRunCtx {
            gp_client: &gp,
            db,
            owner: "first",
            stop_event: None,
            threshold: 2,
            force_rebalance: true,
            force_rebuild: true,
        };
        let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
        assert!(err.to_string().contains("fenced out"), "{err}");
        let job = db.repair_jobs.get_by_album_name("Album").unwrap().unwrap();
        assert_eq!(job.lease_owner, "second");
        job.parsed_journal()
    }

    fn upload(db: &SyncDatabase, year: i32) {
        let id = year.to_string();
        let mut photo = PhotoRecord::new(&id, &id, PhotoStatus::Uploaded);
        photo.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 100.0);
        photo.media_key = Some(format!("media-{year}"));
        photo.dedup_key = Some(format!("dedup-{year}"));
        db.photos
            .record_batch_sync(
                "u",
                1,
                std::slice::from_ref(&id),
                &[photo],
                Some("Album"),
                &[PostRecord::new(&id)],
            )
            .unwrap();
    }

    #[test]
    fn lost_journal_write_stops_before_tracking_or_publishing_created_shard() {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("repair.sqlite3")).unwrap();
        upload(&db, 2019);
        upload(&db, 2024);
        assert_eq!(interrupted_repair(&db), RepairJournal::default());
        assert_eq!(db.albums.get_album_shards("Album").unwrap().len(), 0);
        assert_eq!(
            db.repair_jobs.physical_state("Album 2019").unwrap(),
            (None, false)
        );
    }

    #[test]
    fn lost_completion_preserves_cleanup_with_created_or_absent_primary() {
        for create_primary in [false, true] {
            let dir = TempDir::new().unwrap();
            let db = SyncDatabase::open(dir.path().join("repair.sqlite3")).unwrap();
            db.albums
                .upsert_album_shard("Album", 2019, 2019, "old", true)
                .unwrap();
            if create_primary {
                upload(&db, 2024);
            }
            let journal = interrupted_repair(&db);
            assert!(journal.swap_done);
            assert_eq!(journal.pending_removals.len(), 0);
            assert_eq!(journal.superseded_shells, ["old"]);
            assert_eq!(db.albums.get_album_shards("Album").unwrap().len(), 0);
            assert_eq!(
                db.albums.get_album_id("Album").unwrap().as_deref(),
                create_primary.then_some("Album")
            );
        }
    }

    #[test]
    fn lost_ownership_during_resumed_primary_removal_cannot_report_success() {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("repair.sqlite3")).unwrap();
        db.albums.set_album_id("Album", "primary").unwrap();
        upload(&db, 2019);
        db.albums
            .upsert_album_shard("Album", 2019, 2019, "archive", true)
            .unwrap();
        let jobs = &db.repair_jobs;
        let seed = jobs.enqueue("Album", "seed").unwrap();
        jobs.claim(seed.job_id, seed.generation, "seed")
            .unwrap()
            .unwrap();
        let journal = RepairJournal {
            swap_done: true,
            pending_removals: vec!["dedup-2019".to_owned()],
            pending_primary_id: Some("primary".to_owned()),
            ..RepairJournal::default()
        };
        assert!(
            jobs.set_journal(seed.job_id, "seed", seed.generation, &journal)
                .unwrap()
        );
        assert!(
            jobs.fail(seed.job_id, "seed", seed.generation, "resume")
                .unwrap()
        );
        assert_eq!(interrupted_repair(&db), journal);
    }
}
