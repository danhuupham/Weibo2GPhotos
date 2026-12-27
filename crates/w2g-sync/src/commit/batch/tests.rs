use std::sync::Arc;

use tempfile::TempDir;
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_core::models::PhotoStatus;
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::backend::RpcBackend;
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_media::phash_index::AlbumHashIndex;

use super::prepare::candidate_dedup_key;
use super::*;
use crate::models::{Candidate, CandidateResult, ScreenOutcome};

struct StubBackend;

impl RpcBackend for StubBackend {
    fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        Ok(None)
    }

    fn upload_file(
        &self,
        _data: &[u8],
        _sha_hash_b64: &str,
        _file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        Ok(ScottyTicket::default())
    }

    fn commit_upload(
        &self,
        _item: &CommitItem,
        _quality: UploadQuality,
    ) -> Result<String, RpcError> {
        Ok("mk-stub".to_owned())
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        _quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Ok(items.iter().map(|_| Some("mk-stub".to_owned())).collect())
    }

    fn create_album(&self, _album_name: &str, _media_keys: &[String]) -> Result<String, RpcError> {
        Ok("album-stub".to_owned())
    }

    fn add_media_to_album(
        &self,
        _album_media_key: &str,
        _media_keys: &[String],
    ) -> Result<(), RpcError> {
        Ok(())
    }

    fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }

    fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }

    fn set_item_caption(&self, _dedup_key: &str, _caption: &str) -> Result<(), RpcError> {
        Ok(())
    }

    fn set_favorite(&self, _dedup_key: &str, _is_favorite: bool) -> Result<(), RpcError> {
        Ok(())
    }

    fn set_favorites(&self, _dedup_keys: &[String], _is_favorite: bool) -> Result<(), RpcError> {
        Ok(())
    }

    fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
        Ok(())
    }
}

#[test]
fn split_prep_defers_trashed_reservation_release_until_finish() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap());
    let cand = Candidate::new(
        "post_trash",
        "pid_trash",
        "https://wx1.sinaimg.cn/large/pid_trash.jpg",
    )
    .with_uid("100", 0);
    let mut result = CandidateResult::new(cand, ScreenOutcome::Matched);
    result.filename = Some("u100-ppost_trash-i01.jpg".to_owned());
    result.data = Some(Arc::from(vec![1_u8, 2, 3, 4]));
    result.sha1 = Some(b"hash-trash".to_vec());
    let (dk, _) = candidate_dedup_key(&result).unwrap();

    let mut rec = PhotoRecord::new("pid_trash", "post_trash", PhotoStatus::Trashed);
    rec.dedup_key = Some(dk);
    rec.last_error = Some("trashed note".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_trash".to_owned()],
            &[rec],
            Some("Alb"),
            &[PostRecord::new("post_trash")],
        )
        .unwrap();

    let index = AlbumHashIndex::with_defaults("Alb");
    let reservation = index.reserve("pid_trash", Some(12345), Some("100"));
    assert!(
        format!("{reservation:?}").contains("owns: true"),
        "{reservation:?}"
    );

    let gp = GPhotosClient::with_backend("auth=mock", Arc::new(StubBackend));
    let committer = BatchCommitter {
        gp_client: &gp,
        db: &db,
        hash_index: None,
        post_batch: None,
        stop_event: None,
        trash_displaced_duplicates: true,
        split_threshold: ALBUM_SPLIT_THRESHOLD,
        curate_metadata: true,
        selected_album_uids: None,
    };
    let input = CommitAlbumBatchInput {
        album_name: "Alb",
        batch_num: 1,
        seen_posts: &[("100".to_owned(), "post_trash".to_owned())],
        results: std::slice::from_ref(&result),
        threads: 1,
        force_upload: true,
        staged: None,
        favorite_min_score: None,
    };

    let prep = prepare_single_album_batch(&committer, &input).unwrap();
    assert_eq!(prep.trashed_pids, vec!["pid_trash".to_owned()]);
    assert!(prep.upload_items.is_empty());
    assert_eq!(prep.upload_dedup_keys, Vec::<String>::new());
    // Deferred: the reservation still owns its index slot after prep.
    let still = index.reserve("pid_trash", Some(12345), Some("100"));
    assert!(format!("{still:?}").contains("owns: false"), "{still:?}");
    drop(still);

    let upload_res = UploadResult::default();
    let mut stats = SyncStats::default();
    let mut reservations = vec![reservation];
    let (uploaded, _) = finish_prepared_album_batch(
        &committer,
        &input,
        &prep,
        &upload_res,
        1,
        &mut stats,
        &mut reservations,
    )
    .unwrap();
    assert_eq!(uploaded, 0);

    // Released exactly at finish: the slot is free to reserve again.
    let after = index.reserve("pid_trash", Some(12345), Some("100"));
    assert!(format!("{after:?}").contains("owns: true"), "{after:?}");
}
