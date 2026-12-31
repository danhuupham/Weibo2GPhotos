//! Port traits decoupling sync orchestration and maintenance from live HTTP and ML adapters.

use std::collections::HashSet;

use w2g_core::pacing::sleep_with_stop;
use w2g_core::shutdown::StopEvent;
use w2g_media::face_filter::{ClearFaceFilter, YunetDetector};
pub use w2g_media::face_filter::{FaceAnalysis, FacePolicy};
use w2g_weibo::cdn::{IMAGE_MAX_BYTES, MediaFetchError, PreviewFetch, ReqwestTransport};
use w2g_weibo::client::WeiboClient;
use w2g_weibo::models::{FeedGroup, FeedTimelinePage, ImageWallPage, Post, User, WeiboError};

/// Abstract Weibo API surface for discovery, profile lookups, and post refreshes.
pub trait WeiboClientOps: Send + Sync {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError>;
    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError>;
    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError>;

    /// Return `true` when this client can run logged-in chronological feed discovery.
    fn supports_feed_discovery(&self) -> bool {
        false
    }

    /// Fetch available feed groups (`ajax/feed/allGroups`).
    fn get_feed_groups(&self) -> Result<Vec<FeedGroup>, WeiboError> {
        Ok(Vec::new())
    }

    /// Fetch one page of a feed timeline (`ajax/feed/friendstimeline` or `groupstimeline`).
    fn get_group_timeline(
        &self,
        _list_id: &str,
        _max_id: Option<&str>,
        _count: usize,
    ) -> Result<FeedTimelinePage, WeiboError> {
        Ok(FeedTimelinePage::default())
    }

    /// Fetch the set of followed UIDs from `ajax/profile/followContent`, stopping early once
    /// all UIDs in `wanted` are seen or `stop_event` triggers.
    fn fetch_followed_uids(
        &self,
        _wanted: &HashSet<String>,
        _stop_event: Option<&StopEvent>,
    ) -> Result<HashSet<String>, WeiboError> {
        Ok(HashSet::new())
    }
}

impl WeiboClientOps for WeiboClient {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        Self::get_image_wall(self, uid, since_id)
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        Self::get_post_detail(self, post_id)
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        Self::get_user_by_uid(self, uid)
    }

    fn supports_feed_discovery(&self) -> bool {
        self.has_personal_cookie()
    }

    fn get_feed_groups(&self) -> Result<Vec<FeedGroup>, WeiboError> {
        Self::get_feed_groups(self)
    }

    fn get_group_timeline(
        &self,
        list_id: &str,
        max_id: Option<&str>,
        count: usize,
    ) -> Result<FeedTimelinePage, WeiboError> {
        Self::get_group_timeline(self, list_id, max_id, count)
    }

    fn fetch_followed_uids(
        &self,
        wanted: &HashSet<String>,
        stop_event: Option<&StopEvent>,
    ) -> Result<HashSet<String>, WeiboError> {
        let map = self.fetch_followed_accounts_until(
            Some(wanted),
            &mut |dur| {
                let _ = sleep_with_stop(dur.as_secs_f64(), stop_event);
            },
            || stop_event.is_some_and(StopEvent::is_set),
        )?;
        Ok(map.into_keys().collect())
    }
}

/// Abstract media CDN downloader for previews, `/large` originals, and Live Photo clips.
pub trait MediaDownloader: Send + Sync {
    fn fetch_preview_bytes(&self, url: &str, stop_event: Option<&StopEvent>) -> Option<Vec<u8>>;
    fn fetch_preview_checked(
        &self,
        url: &str,
        reject_gif: bool,
        stop_event: Option<&StopEvent>,
    ) -> PreviewFetch {
        let _ = reject_gif;
        match self.fetch_preview_bytes(url, stop_event) {
            Some(bytes) => PreviewFetch::Bytes(bytes),
            None => PreviewFetch::Unavailable,
        }
    }
    fn fetch_image_bytes(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError>;
    fn fetch_live_video_bytes(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError>;
}

impl MediaDownloader for ReqwestTransport {
    fn fetch_preview_bytes(&self, url: &str, stop_event: Option<&StopEvent>) -> Option<Vec<u8>> {
        self.fetch_preview_bytes_routed(url, stop_event)
    }

    fn fetch_preview_checked(
        &self,
        url: &str,
        reject_gif: bool,
        stop_event: Option<&StopEvent>,
    ) -> PreviewFetch {
        self.fetch_preview_bytes_routed_checked(url, reject_gif, stop_event)
    }

    fn fetch_image_bytes(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        self.fetch_image_bytes_routed(url, IMAGE_MAX_BYTES, stop_event)
    }

    fn fetch_live_video_bytes(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        self.fetch_live_video_gated(url, stop_event).map(Some)
    }
}

/// Abstract `YuNet` face detector and quality scorer. One detector is shared per run;
/// the resolved per-album [`FacePolicy`] travels with each analysis.
pub trait FaceAnalyzer: Send + Sync {
    /// Nonblocking device summary when the detector exposes its current session.
    fn session_device(&self) -> Option<String> {
        None
    }

    fn analyze_rgb(&self, rgb: &[u8], orig_w: u32, orig_h: u32, policy: FacePolicy)
    -> FaceAnalysis;
}

impl<D: YunetDetector + Send + Sync> FaceAnalyzer for ClearFaceFilter<D> {
    fn session_device(&self) -> Option<String> {
        Self::session_device(self)
    }

    fn analyze_rgb(
        &self,
        rgb: &[u8],
        orig_w: u32,
        orig_h: u32,
        policy: FacePolicy,
    ) -> FaceAnalysis {
        Self::analyze_rgb_with_policy(self, rgb, orig_w, orig_h, policy)
    }
}
