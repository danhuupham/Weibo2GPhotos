//! Strict public-service mocks for the synthetic first-profile Studio journey.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use serde_json::Value;
use w2g_core::net::sina_cdn::{CdnError, ThumbSize, sina_url};
use w2g_core::pacing::RETRY_MUTATION;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::dedup::calculate_sha1_hash;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::RpcBackend;
use w2g_gphotos::rpc::protocol::{
    CommitItem, DocumentCluster, LibraryPage, ScottyTicket, UploadQuality,
};
use w2g_media::exif_mutate::pin_jpeg_exif_time;
use w2g_sync::maint::photo_actions::PhotoActionKind;
use w2g_sync::ports::{MediaDownloader, WeiboClientOps};
use w2g_weibo::{
    FeedGroup, FeedTimelinePage, ImageWallItem, ImageWallPage, MediaFetchError, Post, User,
    WeiboError,
};

use w2g_desktop::dashboard_cache::CdnFetcher;

pub(super) const FIRST: &str = "Aster Vale";
pub(super) const PEER: &str = "Cinder Ray";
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
pub(super) const SYNC_PHOTO: &str = "syncfixturephoto01";
const SYNC_POST: &str = "syncfixturepost01";
const SYNC_ORIGINAL: &str = "https://wx1.sinaimg.cn/large/syncfixturephoto01.jpg";
const SYNC_PREVIEW: &str = "https://wx1.sinaimg.cn/mw1024/syncfixturephoto01.jpg";
pub(super) const SYNC_MEDIA: &str = "fixture-first-upload";
pub(super) const RESTORE_FAILURE: &str = "Synthetic restore batch failure";

struct KeyboardSyncFixture {
    jpeg: Vec<u8>,
    upload_jpeg: Vec<u8>,
    wall_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    calls: Mutex<Vec<&'static str>>,
}

impl KeyboardSyncFixture {
    fn ticket() -> ScottyTicket {
        ScottyTicket {
            status: 1,
            session_token: b"synthetic-session".to_vec(),
            raw: b"synthetic-ticket".to_vec(),
        }
    }

    fn count(&self, name: &'static str) -> usize {
        let mut calls = w2g_core::lock_mutex(&self.calls);
        calls.push(name);
        calls.iter().filter(|&&call| call == name).count()
    }
}

type Reply = (&'static str, Result<Value, RpcError>);

pub(super) struct FirstProfileFixture {
    replies: Mutex<VecDeque<Reply>>,
    reads: Mutex<Vec<(String, String)>>,
    preview_reads: Mutex<Vec<String>>,
    mutation_replies: Mutex<VecDeque<(PhotoActionKind, Result<(), RpcError>)>>,
    mutations: Mutex<Vec<(PhotoActionKind, Vec<String>)>>,
    artwork_reads: Mutex<Vec<String>>,
    unexpected: AtomicUsize,
    sync: Option<KeyboardSyncFixture>,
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
            sync: None,
        }
    }

    /// One new, generated still photo. The real sync must reach the wall before
    /// the test releases it; the gate also exits if the test unwinds.
    pub(super) fn for_keyboard_sync() -> Result<(Self, Receiver<()>, Sender<()>), image::ImageError>
    {
        let (arrived, pending) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let image = image::RgbImage::from_fn(200, 200, |x, y| {
            let v = ((x * 13 + y * 29) % 255) as u8;
            image::Rgb([v, 255 - v, 31])
        });
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)?;
        let mut fixture = Self::new();
        fixture.replies = Mutex::new(VecDeque::from([
            (DESTINATION, Ok(serde_json::json!([null, []]))),
            (DESTINATION, Ok(serde_json::json!([null, []]))),
        ]));
        fixture.mutation_replies = Mutex::new(VecDeque::new());
        // Keep the downloaded image separate from its Weibo-normalized upload.
        let upload_jpeg = pin_jpeg_exif_time(&jpeg);
        assert_ne!(upload_jpeg, jpeg);
        fixture.sync = Some(KeyboardSyncFixture {
            jpeg,
            upload_jpeg,
            wall_gate: Mutex::new(Some((arrived, gate))),
            calls: Mutex::new(Vec::new()),
        });
        Ok((fixture, pending, release))
    }

    pub(super) fn assert_sync_calls(&self, expected: &[&str]) -> Result<(), String> {
        use super::require_equal;
        let sync = self.sync.as_ref().ok_or("keyboard sync fixture")?;
        let calls = w2g_core::lock_mutex(&sync.calls);
        require_equal(calls.as_slice(), expected)?;
        require_equal(&self.unexpected.load(Ordering::Relaxed), &0)
    }

    pub(super) fn sync_dedup_key(&self) -> Result<String, &'static str> {
        let sync = self.sync.as_ref().ok_or("keyboard sync fixture")?;
        Ok(w2g_gphotos::dedup::sha1_bytes_to_dedup_key(
            &calculate_sha1_hash(&sync.upload_jpeg).0,
        ))
    }

    fn sync_page() -> ImageWallPage {
        ImageWallPage {
            items: vec![ImageWallItem {
                post_id: SYNC_POST.to_owned(),
                pid_hint: Some(SYNC_PHOTO.to_owned()),
            }],
            next_cursor: None,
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
        if self.sync.is_some() {
            return Ok(Self::sync_page());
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

    fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        if let Some(sync) = &self.sync
            && data == sync.upload_jpeg
            && sha_hash_b64 == calculate_sha1_hash(&sync.upload_jpeg).1
            && file_size == sync.upload_jpeg.len()
            && sync.count("upload") == 1
        {
            return Ok(KeyboardSyncFixture::ticket());
        }
        self.unexpected_rpc()
    }

    fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
        self.unexpected_rpc()
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        if let Some(sync) = &self.sync
            && let [item] = items
            && quality == UploadQuality::Original
            && item.ticket == KeyboardSyncFixture::ticket()
            && item.file_name == format!("u{SOURCE}-p{SYNC_POST}-i01.jpg")
            && item.sha1_hash == calculate_sha1_hash(&sync.upload_jpeg).0
            && item.upload_timestamp == Some(1_775_008_800) // 2026-04-01 10:00 +08:00
            && item.caption.is_none()
            && sync.count("commit") == 1
        {
            return Ok(vec![Some(SYNC_MEDIA.to_owned())]);
        }
        self.unexpected_rpc()
    }

    fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
        self.unexpected_rpc()
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        if let Some(sync) = &self.sync
            && album_media_key == DESTINATION
            && media_keys == [SYNC_MEDIA]
            && sync.count("attach") == 1
        {
            return Ok(());
        }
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
        if let Some(sync) = &self.sync
            && [ThumbSize::Small, ThumbSize::Medium, ThumbSize::Loupe]
                .iter()
                .any(|size| url == sina_url(SYNC_PHOTO, ".jpg", size.dir()))
        {
            w2g_core::lock_mutex(&self.artwork_reads).push(url.to_owned());
            return Ok(sync.jpeg.clone());
        }
        if self.sync.is_none()
            && [FIRST_PHOTO, PEER_ALIAS, UNSELECTED].iter().any(|pid| {
                [ThumbSize::Small, ThumbSize::Medium, ThumbSize::Loupe]
                    .iter()
                    .any(|size| url == sina_url(pid, ".jpg", size.dir()))
            })
        {
            w2g_core::lock_mutex(&self.artwork_reads).push(url.to_owned());
            return Ok(w2g_studio_core::assets::W2G_LOGO_PNG.to_vec());
        }
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        Err(CdnError::Fetch(
            "Unexpected artwork read in first-profile fixture".to_owned(),
        ))
    }
}

impl FirstProfileFixture {
    fn unexpected_weibo<T>(&self) -> Result<T, WeiboError> {
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        Err(WeiboError::network("Unexpected Weibo sync fixture request"))
    }

    fn unexpected_media<T>(&self) -> Result<T, MediaFetchError> {
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        Err(MediaFetchError::DisallowedHost(
            "Unexpected sync fixture media".to_owned(),
        ))
    }
}

impl WeiboClientOps for FirstProfileFixture {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        if let Some(sync) = &self.sync
            && uid == SOURCE
            && since_id.is_none()
            && sync.count("wall") == 1
        {
            let gate = w2g_core::lock_mutex(&sync.wall_gate).take();
            if let Some((arrived, release)) = gate {
                // WorkerGuard owns the only release sender. It publishes
                // stop and drops the sender before draining, including on
                // assertion failure. Let the bounded UI wait own the
                // deadline; a second timer could expire before Activity settles.
                if arrived.send(()).is_err() || release.recv().is_err() {
                    return Err(WeiboError::aborted("Keyboard sync fixture disconnected"));
                }
                return Ok(Self::sync_page());
            }
        }
        self.unexpected_weibo()
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        if let Some(sync) = &self.sync
            && post_id == SYNC_POST
            && sync.count("detail") == 1
        {
            return Ok(Post {
                id: SYNC_POST.to_owned(),
                user_id: SOURCE.to_owned(),
                created_at: Some(
                    w2g_core::datetime::parse_offset_datetime("2026-04-01T10:00:00+08:00")
                        .ok_or_else(|| WeiboError::network("Invalid synthetic post timestamp"))?,
                ),
                pic_urls: vec![SYNC_ORIGINAL.to_owned()],
                ..Post::default()
            });
        }
        self.unexpected_weibo()
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        if let Some(sync) = &self.sync
            && uid == SOURCE
            && sync.count("user") == 1
        {
            return Ok(User {
                id: SOURCE.to_owned(),
                screen_name: "Aster Vale Studio".to_owned(),
                ..User::default()
            });
        }
        self.unexpected_weibo()
    }

    fn get_feed_groups(&self) -> Result<Vec<FeedGroup>, WeiboError> {
        self.unexpected_weibo()
    }

    fn get_group_timeline(
        &self,
        _: &str,
        _: Option<&str>,
        _: usize,
    ) -> Result<FeedTimelinePage, WeiboError> {
        self.unexpected_weibo()
    }

    fn fetch_followed_uids(
        &self,
        _: &HashSet<String>,
        _: Option<&StopEvent>,
    ) -> Result<HashSet<String>, WeiboError> {
        self.unexpected_weibo()
    }
}

impl MediaDownloader for FirstProfileFixture {
    fn fetch_preview_bytes(&self, url: &str, _: Option<&StopEvent>) -> Option<Vec<u8>> {
        if let Some(sync) = &self.sync
            && url == SYNC_PREVIEW
            && sync.count("preview") == 1
        {
            return Some(sync.jpeg.clone());
        }
        self.unexpected.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn fetch_image_bytes(
        &self,
        url: &str,
        _: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        if let Some(sync) = &self.sync
            && url == SYNC_ORIGINAL
            && sync.count("original") == 1
        {
            return Ok(Some(sync.jpeg.clone()));
        }
        self.unexpected_media()
    }

    fn fetch_live_video_bytes(
        &self,
        _: &str,
        _: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        self.unexpected_media()
    }
}
