//! Strict public-service mocks for the synthetic first-profile Studio journey.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;
use w2g_core::net::sina_cdn::{CdnError, ThumbSize, sina_url};
use w2g_core::pacing::RETRY_MUTATION;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::RpcBackend;
use w2g_gphotos::rpc::protocol::{
    CommitItem, DocumentCluster, LibraryPage, ScottyTicket, UploadQuality,
};
use w2g_sync::maint::photo_actions::PhotoActionKind;
use w2g_weibo::{ImageWallItem, ImageWallPage, WeiboError};

use crate::desktop::dashboard_cache::CdnFetcher;

pub(super) const FIRST: &str = "First synthetic profile";
pub(super) const PEER: &str = "Peer synthetic profile";
pub(super) const SOURCE: &str = "123456";
pub(super) const PEER_SOURCE: &str = "123457";
pub(super) const DESTINATION: &str = "first-fixture-destination";
pub(super) const PEER_DESTINATION: &str = "peer-fixture-destination";
pub(super) const REFUSED: &str = "refused-fixture-destination";
pub(super) const MALFORMED: &str = "malformed-fixture-destination";
pub(super) const FIRST_PHOTO: &str = "first-fixture-photo";
pub(super) const PEER_ALIAS: &str = "peer-fixture-alias";
pub(super) const UNSELECTED: &str = "peer-fixture-unselected";
pub(super) const SHARED_KEY: &str = "fixture-shared-dedup";
pub(super) const SHARED_MEDIA: &str = "fixture-shared-media";
pub(super) const RESTORE_FAILURE: &str = "Synthetic restore batch failure";

type Reply = (&'static str, Result<Value, RpcError>);

pub(super) struct FirstProfileFixture {
    replies: Mutex<VecDeque<Reply>>,
    reads: Mutex<Vec<(String, String)>>,
    preview_reads: Mutex<Vec<String>>,
    mutation_replies: Mutex<VecDeque<(PhotoActionKind, Result<(), RpcError>)>>,
    mutations: Mutex<Vec<(PhotoActionKind, Vec<String>)>>,
    artwork_reads: Mutex<Vec<String>>,
    unexpected: AtomicUsize,
}

impl FirstProfileFixture {
    pub(super) fn new() -> Self {
        use PhotoActionKind::{Archive, Restore, Trash, Unarchive};
        let mut mutation_replies =
            VecDeque::from([(Archive, Ok(())), (Unarchive, Ok(())), (Trash, Ok(()))]);
        mutation_replies.extend(std::iter::repeat_n(
            (Restore, Err(RpcError::Other(RESTORE_FAILURE.to_owned()))),
            RETRY_MUTATION.attempts,
        ));
        mutation_replies.push_back((Restore, Ok(())));
        Self {
            replies: Mutex::new(VecDeque::from([
                (
                    REFUSED,
                    Err(RpcError::Other("Fixture album is not readable".to_owned())),
                ),
                (MALFORMED, Ok(serde_json::json!([null, {}]))),
                (PEER_DESTINATION, Ok(serde_json::json!([null, []]))),
                (DESTINATION, Ok(serde_json::json!([null, []]))),
            ])),
            reads: Mutex::new(Vec::new()),
            preview_reads: Mutex::new(Vec::new()),
            mutation_replies: Mutex::new(mutation_replies),
            mutations: Mutex::new(Vec::new()),
            artwork_reads: Mutex::new(Vec::new()),
            unexpected: AtomicUsize::new(0),
        }
    }

    pub(super) fn assert_reads(&self, expected: &[&str]) {
        let reads = w2g_core::lock_mutex(&self.reads);
        assert_eq!(reads.len(), expected.len(), "{reads:?}");
        for ((id, cursor), expected_id) in reads.iter().zip(expected) {
            assert_eq!(id.as_str(), *expected_id);
            assert!(
                cursor.is_empty(),
                "only the exact first collection page is needed"
            );
        }
        assert_eq!(self.unexpected.load(Ordering::Relaxed), 0);
    }

    pub(super) fn assert_binding_exhausted(&self) {
        assert!(w2g_core::lock_mutex(&self.replies).is_empty());
    }

    pub(super) fn first_page(&self, uid: &str) -> Result<ImageWallPage, WeiboError> {
        w2g_core::lock_mutex(&self.preview_reads).push(uid.to_owned());
        if uid != SOURCE {
            self.unexpected.fetch_add(1, Ordering::Relaxed);
            return Err(WeiboError::network(
                "Unexpected source in first-profile fixture",
            ));
        }
        Ok(ImageWallPage {
            items: Vec::from(
                [
                    Some(FIRST_PHOTO),
                    Some("fixture-next-photo"),
                    Some(FIRST_PHOTO),
                    None,
                ]
                .map(|id| ImageWallItem {
                    post_id: "fixture-post".to_owned(),
                    pid_hint: id.map(str::to_owned),
                }),
            ),
            next_cursor: Some("must-not-follow-preview-cursor".to_owned()),
        })
    }

    pub(super) fn assert_preview_reads(&self, expected: &[&str]) {
        assert_eq!(
            w2g_core::lock_mutex(&self.preview_reads).as_slice(),
            expected
        );
        assert_eq!(self.unexpected.load(Ordering::Relaxed), 0);
    }

    pub(super) fn assert_mutations(&self, expected: &[PhotoActionKind]) {
        let mutations = w2g_core::lock_mutex(&self.mutations);
        assert_eq!(mutations.len(), expected.len(), "{mutations:?}");
        for ((action, keys), expected_action) in mutations.iter().zip(expected) {
            assert_eq!(action, expected_action);
            assert_eq!(keys.as_slice(), &[SHARED_KEY]);
        }
        assert_eq!(self.unexpected.load(Ordering::Relaxed), 0);
    }

    pub(super) fn assert_cleanup_exhausted(&self) {
        assert!(w2g_core::lock_mutex(&self.mutation_replies).is_empty());
        assert!(!w2g_core::lock_mutex(&self.artwork_reads).is_empty());
        assert_eq!(self.unexpected.load(Ordering::Relaxed), 0);
    }

    fn mutate(&self, action: PhotoActionKind, keys: &[String]) -> Result<(), RpcError> {
        w2g_core::lock_mutex(&self.mutations).push((action, keys.to_vec()));
        let reply = w2g_core::lock_mutex(&self.mutation_replies).pop_front();
        if let Some((expected, result)) = reply
            && expected == action
            && keys == [SHARED_KEY]
        {
            return result;
        }
        self.unexpected_rpc()
    }

    fn unexpected_rpc<T>(&self) -> Result<T, RpcError> {
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        Err(RpcError::Other(
            "Unexpected RPC in first-profile fixture".to_owned(),
        ))
    }
}

impl RpcBackend for FirstProfileFixture {
    fn get_collection_page(&self, album_id: &str, page_token: &str) -> Result<Value, RpcError> {
        w2g_core::lock_mutex(&self.reads).push((album_id.to_owned(), page_token.to_owned()));
        let reply = w2g_core::lock_mutex(&self.replies).pop_front();
        if let Some((expected_id, result)) = reply
            && album_id == expected_id
            && page_token.is_empty()
        {
            return result;
        }
        self.unexpected_rpc()
    }

    fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
        self.unexpected_rpc()
    }

    fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
        self.unexpected_rpc()
    }

    fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
        self.unexpected_rpc()
    }

    fn commit_uploads(
        &self,
        _: &[CommitItem],
        _: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        self.unexpected_rpc()
    }

    fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
        self.unexpected_rpc()
    }

    fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
        self.unexpected_rpc()
    }

    fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
        self.unexpected_rpc()
    }

    fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.mutate(PhotoActionKind::Trash, dedup_keys)
    }

    fn search_items_jspb(&self, _: &Value) -> Result<Value, RpcError> {
        self.unexpected_rpc()
    }

    fn search_items_proto(&self, _: &[u8]) -> Result<Vec<u8>, RpcError> {
        self.unexpected_rpc()
    }

    fn get_user_trash_page(&self, _: Option<&str>) -> Result<Value, RpcError> {
        self.unexpected_rpc()
    }

    fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.mutate(PhotoActionKind::Restore, dedup_keys)
    }

    fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        self.mutate(
            if is_archived {
                PhotoActionKind::Archive
            } else {
                PhotoActionKind::Unarchive
            },
            dedup_keys,
        )
    }

    fn get_user_archive_page(&self, _: Option<&str>, _: usize) -> Result<Value, RpcError> {
        self.unexpected_rpc()
    }

    fn set_collection_cover(&self, _: &str, _: &str, _: &str, _: &str) -> Result<Value, RpcError> {
        self.unexpected_rpc()
    }

    fn reorder_collection_by_timestamp(&self, _: &str, _: bool) -> Result<Value, RpcError> {
        self.unexpected_rpc()
    }

    fn remove_collections(&self, _: &[String]) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn remove_items_from_album(&self, _: &[String]) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn rename_album(&self, _: &str, _: &str) -> Result<(), RpcError> {
        self.unexpected_rpc()
    }

    fn get_document_cluster_filters(&self) -> Result<HashMap<String, DocumentCluster>, RpcError> {
        self.unexpected_rpc()
    }
}

impl CdnFetcher for FirstProfileFixture {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        if [FIRST_PHOTO, PEER_ALIAS, UNSELECTED].iter().any(|pid| {
            [ThumbSize::Small, ThumbSize::Grid, ThumbSize::Preview]
                .iter()
                .any(|size| url == sina_url(pid, ".jpg", size.dir()))
        }) {
            w2g_core::lock_mutex(&self.artwork_reads).push(url.to_owned());
            return Ok(crate::platform::assets::W2G_LOGO_PNG.to_vec());
        }
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        Err(CdnError::Fetch(
            "Unexpected artwork read in first-profile fixture".to_owned(),
        ))
    }
}
