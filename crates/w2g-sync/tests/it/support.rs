//! Shared offline mock adapters and synthetic image builders for `w2g-sync` tests.

#![expect(dead_code, reason = "shared integration test support module")]

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use w2g_core::config::Settings;
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::records::PhotoRecord;
use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
use w2g_media::aspect_ratio::AspectRatioFilter;
use w2g_media::face_filter::{FaceAnalysis, FacePolicy, FaceVerdict};
use w2g_media::gif_filter::GifFilter;
use w2g_media::phash_index::AlbumHashIndex;
use w2g_sync::commit::batch::BatchCommitter;
use w2g_sync::models::{Candidate, CandidateResult, ScreenOutcome};
use w2g_sync::ports::{FaceAnalyzer, MediaDownloader, WeiboClientOps};
use w2g_sync::post_batch::PostBatchWorker;
use w2g_sync::screen::candidate::ScreeningContext;
use w2g_weibo::cdn::MediaFetchError;
use w2g_weibo::models::{ImageWallItem, ImageWallPage, Post, User, WeiboError};

/// Serialize captures of the process-wide logger and tag the calling thread's records.
pub(crate) fn capture_fixture_log<T>(
    dir: &Path,
    regression: &str,
    run: impl FnOnce() -> T,
) -> (T, String) {
    use w2g_core::logging::{
        LogFieldValue, LoggerInitOptions, setup_logging, shutdown_logging, with_log_context,
    };

    static CAPTURE: Mutex<()> = Mutex::new(());
    let _capture = w2g_core::lock_mutex(&CAPTURE);
    let log_file = setup_logging(&LoggerInitOptions {
        log_dir: Some(&dir.join("logs")),
        ..Default::default()
    })
    .unwrap();
    struct Shutdown;
    impl Drop for Shutdown {
        fn drop(&mut self) {
            shutdown_logging();
        }
    }
    let guard = Shutdown;
    let out = with_log_context(&[("regression", LogFieldValue::from(regression))], run);
    drop(guard);
    (out, std::fs::read_to_string(log_file).unwrap())
}

/// Build a valid solid-colored JPEG of size `(width, height)` in memory.
pub(crate) fn make_test_jpeg(width: u32, height: u32, red: u8, green: u8, blue: u8) -> Vec<u8> {
    let img = RgbImage::from_fn(width, height, |x, y| {
        Rgb([
            red.wrapping_add((x % 17) as u8),
            green.wrapping_add((y % 17) as u8),
            blue,
        ])
    });
    let mut buf = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
        .expect("encode test jpeg");
    buf
}

/// Build a valid gradient JPEG with distinct pHash by seed.
pub(crate) fn make_patterned_jpeg(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let img = RgbImage::from_fn(width, height, |x, y| {
        let v = (((x * 13 + y * 29 + u32::from(seed) * 7) % 255) as u8).saturating_add(1);
        let c = if ((x + u32::from(seed)) / 8 + y / 8).is_multiple_of(2) {
            v
        } else {
            255u8.saturating_sub(v)
        };
        Rgb([c, v, seed])
    });
    let mut buf = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
        .expect("encode patterned jpeg");
    buf
}

pub(crate) type ScriptedWallPage = (Option<String>, Vec<ImageWallItem>, Option<String>);
pub(crate) type ScriptedMediaResult = Result<Option<Vec<u8>>, MediaFetchError>;

/// Minimal mock `WeiboClientOps` driven by per-UID wall pages, post map, and user profiles.
#[derive(Default)]
pub(crate) struct MockWeibo {
    pub(crate) wall_pages: Mutex<HashMap<String, Vec<ScriptedWallPage>>>,
    pub(crate) wall_errors: Mutex<HashMap<String, WeiboError>>,
    pub(crate) posts: Mutex<HashMap<String, Result<Post, WeiboError>>>,
    pub(crate) users: Mutex<HashMap<String, Result<User, WeiboError>>>,
    pub(crate) wall_calls: AtomicUsize,
    pub(crate) detail_calls: AtomicUsize,
    pub(crate) stop_after_details: Option<(usize, StopEvent)>,
}

impl WeiboClientOps for MockWeibo {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        self.wall_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(err) = self.wall_errors.lock().expect("mock wall err").get(uid) {
            return Err(err.clone());
        }
        let guard = self.wall_pages.lock().expect("mock wall mutex");
        let Some(pages) = guard.get(uid) else {
            return Ok(ImageWallPage::default());
        };
        for (req_cursor, items, next_cursor) in pages {
            if req_cursor.as_deref() == since_id {
                return Ok(ImageWallPage {
                    items: items.clone(),
                    next_cursor: next_cursor.clone(),
                });
            }
        }
        Ok(ImageWallPage::default())
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        let count = self.detail_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((limit, stop)) = &self.stop_after_details
            && count == *limit
        {
            stop.set();
        }
        let guard = self.posts.lock().expect("mock posts mutex");
        guard
            .get(post_id)
            .cloned()
            .unwrap_or_else(|| Err(WeiboError::parse(format!("Post {post_id} not found"))))
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        let guard = self.users.lock().expect("mock users mutex");
        guard.get(uid).cloned().unwrap_or_else(|| {
            Ok(User {
                id: uid.to_owned(),
                screen_name: format!("User-{uid}"),
                ..User::default()
            })
        })
    }
}

/// Mock `MediaDownloader` tracking requested URLs and returning scripted byte payloads.
#[derive(Default)]
pub(crate) struct MockMedia {
    pub(crate) previews: Mutex<HashMap<String, Vec<u8>>>,
    pub(crate) originals: Mutex<HashMap<String, ScriptedMediaResult>>,
    pub(crate) live_clips: Mutex<HashMap<String, ScriptedMediaResult>>,
    pub(crate) fetched_urls: Mutex<Vec<String>>,
}

impl MediaDownloader for MockMedia {
    fn fetch_preview_bytes(&self, url: &str, _stop_event: Option<&StopEvent>) -> Option<Vec<u8>> {
        self.fetched_urls
            .lock()
            .expect("urls mutex")
            .push(url.to_owned());
        self.previews
            .lock()
            .expect("previews mutex")
            .get(url)
            .cloned()
    }

    fn fetch_image_bytes(
        &self,
        url: &str,
        _stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        self.fetched_urls
            .lock()
            .expect("urls mutex")
            .push(url.to_owned());
        let guard = self.originals.lock().expect("originals mutex");
        match guard.get(url) {
            Some(Ok(opt)) => Ok(opt.clone()),
            Some(Err(MediaFetchError::DisallowedHost(s))) => {
                Err(MediaFetchError::DisallowedHost(s.clone()))
            }
            Some(Err(MediaFetchError::LiveClipGone(s))) => {
                Err(MediaFetchError::LiveClipGone(s.clone()))
            }
            Some(Err(MediaFetchError::LiveClipTooLarge(s))) => {
                Err(MediaFetchError::LiveClipTooLarge(s.clone()))
            }
            Some(Err(MediaFetchError::ResponseTooLarge(s))) => {
                Err(MediaFetchError::ResponseTooLarge(s.clone()))
            }
            Some(Err(MediaFetchError::GifPayload(s))) => {
                Err(MediaFetchError::GifPayload(s.clone()))
            }
            Some(Err(MediaFetchError::Network {
                message,
                status_code,
                retry_after_secs,
                source,
            })) => Err(MediaFetchError::Network {
                message: message.clone(),
                status_code: *status_code,
                retry_after_secs: *retry_after_secs,
                source: source.clone(),
            }),
            Some(Err(MediaFetchError::InvalidPolicy(s))) => {
                Err(MediaFetchError::InvalidPolicy(s.clone()))
            }
            Some(Err(MediaFetchError::Aborted)) => Err(MediaFetchError::Aborted),
            None => Err(MediaFetchError::Network {
                message: format!("Missing mock image for {url}"),
                status_code: None,
                retry_after_secs: None,
                source: None,
            }),
        }
    }

    fn fetch_live_video_bytes(
        &self,
        url: &str,
        _stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        self.fetched_urls
            .lock()
            .expect("urls mutex")
            .push(url.to_owned());
        let guard = self.live_clips.lock().expect("clips mutex");
        match guard.get(url) {
            Some(Ok(opt)) => Ok(opt.clone()),
            Some(Err(MediaFetchError::LiveClipGone(s))) => {
                Err(MediaFetchError::LiveClipGone(s.clone()))
            }
            Some(Err(MediaFetchError::LiveClipTooLarge(s))) => {
                Err(MediaFetchError::LiveClipTooLarge(s.clone()))
            }
            _ => Ok(None),
        }
    }
}

/// Deterministic `FaceAnalyzer` keyed by image dimensions or fixed verdict.
pub(crate) struct MockFaceAnalyzer {
    pub(crate) verdict_by_width: Mutex<HashMap<u32, FaceVerdict>>,
    pub(crate) default_verdict: FaceVerdict,
    pub(crate) default_score: f64,
}

impl Default for MockFaceAnalyzer {
    fn default() -> Self {
        Self {
            verdict_by_width: Mutex::new(HashMap::new()),
            default_verdict: FaceVerdict::Ok,
            default_score: 88.0,
        }
    }
}

impl FaceAnalyzer for MockFaceAnalyzer {
    fn analyze_rgb(
        &self,
        _rgb: &[u8],
        orig_w: u32,
        orig_h: u32,
        _policy: FacePolicy,
    ) -> FaceAnalysis {
        if orig_w == 0 || orig_h == 0 {
            return FaceAnalysis {
                verdict: FaceVerdict::DecodeError,
                ..Default::default()
            };
        }
        self.analyze_for_width(orig_w)
    }
}

impl MockFaceAnalyzer {
    fn analyze_for_width(&self, w: u32) -> FaceAnalysis {
        let verdict = self
            .verdict_by_width
            .lock()
            .expect("verdict mutex")
            .get(&w)
            .copied()
            .unwrap_or(self.default_verdict);
        FaceAnalysis {
            verdict,
            photo_score: if verdict == FaceVerdict::Ok {
                self.default_score
            } else {
                0.0
            },
            face_count: match verdict {
                FaceVerdict::Ok => 1,
                FaceVerdict::MultiFace => 2,
                _ => 0,
            },
            face_confidence: if verdict == FaceVerdict::Ok {
                0.96
            } else {
                0.0
            },
            best_box_norm: None,
            is_monochrome: false,
        }
    }
}

/// Offline `RpcBackend` mock simulating Google Photos uploads, albums, captions, favorites, and trash.
type RpcPause = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

struct ReorderedAttachFailure {
    paused_filename: String,
    failed_filename: String,
    failed_media_keys: HashSet<String>,
    wait_for_attach: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    resume_on_attach: Option<std::sync::mpsc::Sender<Vec<String>>>,
    first_attach_keys: Option<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct MockRpcBackend {
    pub(crate) existing_by_hash: Mutex<HashMap<Vec<u8>, String>>,
    pub(crate) fixed_media_key: Mutex<Option<String>>,
    pub(crate) created_albums: Mutex<Vec<(String, String)>>,
    pub(crate) inaccessible_album_ids: Mutex<HashSet<String>>,
    pub(crate) collection_error: Mutex<Option<RpcError>>,
    pub(crate) checked_album_ids: Mutex<Vec<String>>,
    collection_pause: Mutex<Option<RpcPause>>,
    commit_reply_pause: Mutex<Option<RpcPause>>,
    reordered_attach_failure: Mutex<Option<ReorderedAttachFailure>>,
    pub(crate) stage_upload_calls: AtomicUsize,
    pub(crate) added_to_album: Mutex<Vec<(String, Vec<String>)>>,
    /// Opt-in collections use the dedup key as the mock media key.
    pub(crate) album_members: Mutex<HashMap<String, HashSet<String>>>,
    pub(crate) ignore_add: AtomicBool,
    pub(crate) ignore_remove: AtomicBool,
    pub(crate) removed_items: Mutex<Vec<String>>,
    pub(crate) reordered_albums: Mutex<Vec<(String, bool)>>,
    pub(crate) trashed_keys: Mutex<Vec<String>>,
    pub(crate) restored_keys: Mutex<Vec<String>>,
    pub(crate) archived_keys: Mutex<Vec<(Vec<String>, bool)>>,
    pub(crate) restore_error: Mutex<Option<String>>,
    pub(crate) captioned_items: Mutex<Vec<(String, String)>>,
    pub(crate) rejected_caption_key: Mutex<Option<String>>,
    pub(crate) committed_timestamps: Mutex<Vec<(String, Option<i64>)>>,
    pub(crate) committed_items: Mutex<Vec<(String, Option<String>)>>,
    pub(crate) favorited_keys: Mutex<Vec<(String, bool)>>,
    pub(crate) trash_error: Mutex<Option<String>>,
    pub(crate) auth_expire_on_trash: AtomicBool,
    pub(crate) fail_album_attach: AtomicBool,
    pub(crate) fail_album_attach_404: AtomicBool,
    pub(crate) fail_attach_404_keys: Mutex<HashSet<String>>,
    pub(crate) auth_expire_on_attach_from_call: AtomicUsize,
    pub(crate) fail_commit_from_call: AtomicUsize,
    /// Lose the commit reply from this `commit_uploads` batch call on (0 = never).
    pub(crate) lose_commit_reply_from_call: AtomicUsize,
    /// Ignore `fixed_media_key` from this per-item `commit_upload` call on (0 = never).
    pub(crate) unfixed_from_commit_call: AtomicUsize,
    pub(crate) fail_hash_lookup: AtomicBool,
    pub(crate) upload_results: Mutex<Vec<Result<ScottyTicket, RpcError>>>,
    pub(crate) reject_filenames: Mutex<HashSet<String>>,
    commit_call_count: AtomicUsize,
    commit_uploads_call_count: AtomicUsize,
    pub(crate) attach_call_count: AtomicUsize,
    pub(crate) next_id: AtomicUsize,
}

pub(crate) type MockMobileBackend = MockRpcBackend;

impl MockRpcBackend {
    pub(crate) fn pause_next_collection(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, observed) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *self.collection_pause.lock().unwrap() = Some((entered, resume));
        (observed, release)
    }

    /// Pause after Stage 2 has returned keys internally, but before they reach the worker.
    pub(crate) fn pause_next_commit_reply(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, observed) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *self.commit_reply_pause.lock().unwrap() = Some((entered, resume));
        (observed, release)
    }

    /// Reject only the named file's attach, holding the other commit reply until the
    /// first attach arrives so the test exercises workers completing out of order.
    pub(crate) fn fail_attach_with_reordered_commit(
        &self,
        paused_filename: &str,
        failed_filename: &str,
    ) {
        let (resume, wait) = std::sync::mpsc::channel();
        *self.reordered_attach_failure.lock().unwrap() = Some(ReorderedAttachFailure {
            paused_filename: paused_filename.to_owned(),
            failed_filename: failed_filename.to_owned(),
            failed_media_keys: HashSet::new(),
            wait_for_attach: Some(wait),
            resume_on_attach: Some(resume),
            first_attach_keys: None,
        });
    }

    pub(crate) fn first_attach_before_paused_commit(&self) -> Option<Vec<String>> {
        self.reordered_attach_failure
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|fixture| fixture.first_attach_keys.clone())
    }

    pub(crate) fn client(backend: Arc<Self>) -> Arc<GPhotosClient> {
        Arc::new(GPhotosClient::with_backend("auth=mock", backend).with_retry_sleeps(false))
    }
}

impl RpcBackend for MockRpcBackend {
    fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        if self.fail_hash_lookup.load(Ordering::SeqCst) {
            return Err(RpcError::Other("hash lookup unavailable".to_owned()));
        }
        Ok(self
            .existing_by_hash
            .lock()
            .expect("hash mutex")
            .get(sha1_hash)
            .cloned())
    }

    fn upload_file(
        &self,
        _data: &[u8],
        _sha_hash_b64: &str,
        _file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.stage_upload_calls.fetch_add(1, Ordering::SeqCst);
        let mut queue = self.upload_results.lock().expect("upload results mutex");
        if queue.is_empty() {
            Ok(ScottyTicket::default())
        } else {
            queue.remove(0)
        }
    }

    fn commit_upload(
        &self,
        item: &CommitItem,
        _quality: UploadQuality,
    ) -> Result<String, RpcError> {
        let fail_from = self.fail_commit_from_call.load(Ordering::SeqCst);
        let call_num = self.commit_call_count.fetch_add(1, Ordering::SeqCst) + 1;
        if fail_from > 0 && call_num >= fail_from {
            return Err(RpcError::Other("reupload failed".to_owned()));
        }
        self.committed_timestamps
            .lock()
            .expect("committed timestamps mutex")
            .push((item.file_name.clone(), item.upload_timestamp));
        self.committed_items
            .lock()
            .expect("committed mutex")
            .push((item.file_name.clone(), item.caption.clone()));
        // Take the receiver while locked, then wait without holding any mock mutex.
        let wait = self
            .reordered_attach_failure
            .lock()
            .expect("attach fixture mutex")
            .as_mut()
            .filter(|fixture| fixture.paused_filename == item.file_name)
            .and_then(|fixture| fixture.wait_for_attach.take());
        if let Some(wait) = wait {
            let first_attach = wait
                .recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|err| {
                    RpcError::Other(format!("mock commit pause missed the first attach: {err}"))
                })?;
            // Record the observed key only after a successful rendezvous, not on timeout.
            if let Some(fixture) = self
                .reordered_attach_failure
                .lock()
                .expect("attach fixture mutex")
                .as_mut()
            {
                fixture.first_attach_keys = Some(first_attach);
            }
        }
        let unfixed_from = self.unfixed_from_commit_call.load(Ordering::SeqCst);
        let mk = if (unfixed_from == 0 || call_num < unfixed_from)
            && let Some(ref fixed) = *self.fixed_media_key.lock().expect("fixed mk mutex")
        {
            fixed.clone()
        } else {
            let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
            let dedup = sha1_bytes_to_dedup_key(&item.sha1_hash);
            let prefix: String = dedup.chars().take(6).collect();
            format!("mk-{id}-{prefix}")
        };
        if let Some(fixture) = self
            .reordered_attach_failure
            .lock()
            .expect("attach fixture mutex")
            .as_mut()
            && fixture.failed_filename == item.file_name
        {
            fixture.failed_media_keys.insert(mk.clone());
        }
        Ok(mk)
    }

    fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        let rejected = self
            .reject_filenames
            .lock()
            .expect("rejected mutex")
            .clone();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if rejected.contains(&item.file_name) {
                out.push(None);
            } else {
                let mk = self.commit_upload(item, quality)?;
                out.push(Some(mk));
            }
        }
        let uploads_call = self
            .commit_uploads_call_count
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let lose_from = self.lose_commit_reply_from_call.load(Ordering::SeqCst);
        if lose_from > 0 && uploads_call >= lose_from {
            let mut remote = self.existing_by_hash.lock().unwrap();
            for (item, key) in items.iter().zip(&out) {
                if let Some(key) = key {
                    remote.insert(item.sha1_hash.clone(), key.clone());
                }
            }
            // Stop the current run after the remote write but before returning its keys.
            return Err(RpcError::GoogleAuthExpired {
                message: "interrupted after commit".to_owned(),
                status_code: Some(401),
            });
        }
        let pause = self.commit_reply_pause.lock().unwrap().take();
        if let Some((entered, resume)) = pause {
            entered
                .send(())
                .map_err(|err| RpcError::Other(err.to_string()))?;
            resume
                .recv_timeout(std::time::Duration::from_secs(15))
                .map_err(|err| RpcError::Other(format!("Mock commit reply pause: {err}")))?;
        }
        Ok(out)
    }

    fn create_album(&self, album_name: &str, _media_keys: &[String]) -> Result<String, RpcError> {
        let id = format!("alb-{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        self.created_albums
            .lock()
            .expect("albums mutex")
            .push((album_name.to_owned(), id.clone()));
        Ok(id)
    }

    fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        let attach_call = self.attach_call_count.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_named_attach = self
            .reordered_attach_failure
            .lock()
            .expect("attach fixture mutex")
            .as_mut()
            .is_some_and(|fixture| {
                if let Some(resume) = fixture.resume_on_attach.take() {
                    let _ = resume.send(media_keys.to_vec());
                }
                media_keys
                    .iter()
                    .any(|key| fixture.failed_media_keys.contains(key))
            });
        let auth_from = self.auth_expire_on_attach_from_call.load(Ordering::SeqCst);
        if auth_from > 0 && attach_call >= auth_from {
            return Err(RpcError::GoogleAuthExpired {
                message: "expired during attach".to_owned(),
                status_code: Some(401),
            });
        }
        if self.fail_album_attach_404.load(Ordering::SeqCst)
            || media_keys.iter().any(|k| {
                self.fail_attach_404_keys
                    .lock()
                    .expect("404 keys mutex")
                    .contains(k)
            })
        {
            return Err(RpcError::HttpStatus {
                status: 404,
                url: "https://photosdata-pa.googleapis.com/add".to_owned(),
                body: "media item not found".to_owned(),
                retry_after: None,
            });
        }
        if self.fail_album_attach.load(Ordering::SeqCst) || fail_named_attach {
            return Err(RpcError::HttpStatus {
                status: 503,
                url: "https://photosdata-pa.googleapis.com/add".to_owned(),
                body: "album temporarily unavailable".to_owned(),
                retry_after: None,
            });
        }
        self.added_to_album
            .lock()
            .expect("added mutex")
            .push((album_media_key.to_owned(), media_keys.to_vec()));
        if !self.ignore_add.load(Ordering::SeqCst)
            && let Some(members) = self.album_members.lock().unwrap().get_mut(album_media_key)
        {
            members.extend(media_keys.iter().cloned());
        }
        Ok(())
    }

    fn remove_items_from_album(&self, ids: &[String]) -> Result<(), RpcError> {
        self.removed_items.lock().unwrap().extend_from_slice(ids);
        if !self.ignore_remove.load(Ordering::SeqCst) {
            for (album, members) in self.album_members.lock().unwrap().iter_mut() {
                members.retain(|dk| !ids.contains(&format!("{album}/{dk}")));
            }
        }
        Ok(())
    }

    fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }

    fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }

    fn get_collection_page(
        &self,
        album_id: &str,
        _page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.checked_album_ids
            .lock()
            .unwrap()
            .push(album_id.to_owned());
        let pause = self.collection_pause.lock().unwrap().take();
        if let Some((entered, resume)) = pause {
            let _ = entered.send(());
            let _ = resume.recv_timeout(std::time::Duration::from_secs(10));
        }
        let collection_error = self.collection_error.lock().unwrap().clone();
        if let Some(err) = collection_error {
            return Err(err);
        }
        if self
            .inaccessible_album_ids
            .lock()
            .unwrap()
            .contains(album_id)
        {
            return Err(RpcError::HttpStatus {
                status: 404,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            });
        }
        let entries: Vec<_> = self
            .album_members
            .lock()
            .unwrap()
            .get(album_id)
            .into_iter()
            .flatten()
            .map(|key| serde_json::json!([format!("{album_id}/{key}"), [], null, key]))
            .collect();
        Ok(serde_json::json!([null, entries]))
    }

    fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        if self
            .rejected_caption_key
            .lock()
            .expect("caption rejection mutex")
            .as_deref()
            == Some(dedup_key)
        {
            return Err(RpcError::Other("mock caption refused".into()));
        }
        self.captioned_items
            .lock()
            .expect("captions mutex")
            .push((dedup_key.to_owned(), caption.to_owned()));
        Ok(())
    }

    fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        self.favorited_keys
            .lock()
            .expect("fav mutex")
            .push((dedup_key.to_owned(), is_favorite));
        Ok(())
    }

    fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        let mut guard = self.favorited_keys.lock().expect("fav mutex");
        for dk in dedup_keys {
            guard.push((dk.clone(), is_favorite));
        }
        Ok(())
    }

    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if self.auth_expire_on_trash.load(Ordering::SeqCst) {
            return Err(RpcError::GoogleAuthExpired {
                message: "Unauthorized".to_owned(),
                status_code: Some(401),
            });
        }
        if let Some(ref msg) = *self.trash_error.lock().expect("trash err mutex") {
            return Err(RpcError::Other(msg.clone()));
        }
        self.trashed_keys
            .lock()
            .expect("trash mutex")
            .extend(dedup_keys.iter().cloned());
        Ok(())
    }

    fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if let Some(message) = self.restore_error.lock().unwrap().as_ref() {
            return Err(RpcError::Other(message.clone()));
        }
        self.restored_keys
            .lock()
            .unwrap()
            .extend(dedup_keys.iter().cloned());
        Ok(())
    }

    fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        self.archived_keys
            .lock()
            .unwrap()
            .push((dedup_keys.to_vec(), is_archived));
        Ok(())
    }

    fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.reordered_albums
            .lock()
            .expect("reorder mutex")
            .push((album_id.to_owned(), descending));
        Ok(serde_json::json!([]))
    }
}

/// Build isolated `Settings` and `SyncDatabase` inside `dir`.
pub(crate) fn temp_settings_and_db(
    dir: &Path,
    albums: Vec<(String, Vec<String>)>,
) -> (Settings, Arc<SyncDatabase>) {
    test_settings_and_db_at(dir, &dir.join("state.sqlite3"), albums)
}

/// Use the supplied SQLite path without changing any of the normal mock settings.
pub(crate) fn test_settings_and_db_at(
    dir: &Path,
    db_path: &Path,
    albums: Vec<(String, Vec<String>)>,
) -> (Settings, Arc<SyncDatabase>) {
    let mut settings = Settings::with_defaults(albums, db_path.to_path_buf());
    settings.app_home = dir.to_path_buf();
    "auth=mock".clone_into(&mut settings.gp_auth_data);
    settings.screening.enable_aspect_ratio_filter = false;
    let db = Arc::new(SyncDatabase::open(db_path).expect("open temp db"));
    (settings, db)
}

/// Set synthetic explicit bindings for tests of the live entry point.
pub(crate) fn bind_test_destinations(settings: &Settings, db: &SyncDatabase) {
    if !settings.dry_run {
        for (name, _) in &settings.albums {
            if db.albums.get_album_id(name).unwrap().is_none() {
                db.albums
                    .set_album_id(name, &format!("mock-destination-{name}"))
                    .unwrap();
            }
        }
    }
}

/// Build an uploaded [`PhotoRecord`] fixture for dedup/commit tests.
pub(crate) fn make_uploaded_record(
    pid: &str,
    post_id: &str,
    media_key: &str,
    dedup_key: &str,
    phash: Option<u64>,
    final_bytes: Option<i64>,
) -> PhotoRecord {
    PhotoRecord {
        pid: pid.to_owned(),
        post_id: post_id.to_owned(),
        status: PhotoStatus::Uploaded,
        media_key: Some(media_key.to_owned()),
        dedup_key: Some(dedup_key.to_owned()),
        taken_at: None,
        photo_score: 70.0,
        filename: Some(format!("u200-p{post_id}-i01.jpg")),
        ext: ".jpg".to_owned(),
        pic_idx: 1,
        total_pics: 1,
        taken_ts: Some(1_767_236_400.0),
        live_video_url: None,
        phash,
        width: Some(160),
        height: Some(160),
        face_count: Some(1),
        face_confidence: Some(0.95),
        face_box_norm: None,
        live_embedded: false,
        live_bytes: None,
        final_bytes,
        screen_version: Some(1),
        mux_version: None,
        caption_status: CaptionStatus::Pending,
        last_error: None,
    }
}

/// Build a matched [`CandidateResult`] ready for batch commit tests.
pub(crate) fn make_matched_result(
    post_id: &str,
    pid: &str,
    filename: &str,
    img: Vec<u8>,
    caption: Option<String>,
    score: f64,
) -> CandidateResult {
    let mut cand = Candidate::new(
        post_id,
        pid,
        format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
    );
    if caption.is_some() {
        cand = cand.with_caption(caption);
    }
    let mut res = CandidateResult::new(cand, ScreenOutcome::Matched);
    res.filename = Some(filename.to_owned());
    res.data = Some(Arc::from(img));
    res.screened = true;
    res.photo_score = score;
    res
}

/// Resize `base` to a square `size x size` JPEG buffer.
pub(crate) fn encode_resized_jpeg(base: &DynamicImage, size: u32) -> Vec<u8> {
    let img = base.resize_exact(size, size, image::imageops::FilterType::Triangle);
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
        .expect("encode resized jpeg");
    buf
}

/// Build an uploaded [`PhotoRecord`] with derived `mk-{pid}` and explicit `dedup_key`.
pub(crate) fn make_uploaded_dedup_photo(pid: &str, post_id: &str, dedup_key: &str) -> PhotoRecord {
    let mut pr = PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
    pr.media_key = Some(format!("mk-{pid}"));
    pr.dedup_key = Some(dedup_key.to_owned());
    pr
}

/// Build a [`BatchCommitter`] with `stop_event: None` for offline commit tests.
pub(crate) fn make_committer<'a>(
    gp_client: &'a GPhotosClient,
    db: &'a SyncDatabase,
    hash_index: Option<&'a AlbumHashIndex>,
    post_batch: Option<&'a PostBatchWorker>,
) -> BatchCommitter<'a> {
    BatchCommitter {
        gp_client,
        db,
        hash_index,
        post_batch,
        stop_event: None,
        trash_displaced_duplicates: true,
        split_threshold: w2g_core::constants::ALBUM_SPLIT_THRESHOLD,
        curate_metadata: true,
        selected_album_uids: None,
    }
}

/// Construct default permissive screening filters used across candidate screening tests.
pub(crate) fn default_screen_filters() -> (AspectRatioFilter, GifFilter) {
    (
        AspectRatioFilter::new::<&str>(None, false, true),
        GifFilter::new(true),
    )
}

/// Build a standard [`ScreeningContext`] for `"Album A"` / UID `"100"` screening tests.
pub(crate) fn screening_ctx<'a>(
    db: &'a SyncDatabase,
    media: &'a dyn MediaDownloader,
    face_filter: &'a dyn FaceAnalyzer,
    aspect_ratio_filter: &'a AspectRatioFilter,
    gif_filter: &'a GifFilter,
    hash_index: Option<&'a AlbumHashIndex>,
) -> ScreeningContext<'a> {
    ScreeningContext {
        uid: "100",
        uid_rank: 0,
        album_num: None,
        album_name: "Album A",
        scoped_run: false,
        album_uids: &[],
        db,
        media,
        face_filter: Some(face_filter),
        face_policy: FacePolicy::default(),
        metadata_mode: w2g_core::config_profiles::MetadataMode::default(),
        aspect_ratio_filter,
        gif_filter,
        hash_index,
        stop_event: None,
        defer_collision_arbitration: false,
        cpu_limiter: None,
    }
}
