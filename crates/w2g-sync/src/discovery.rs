//! Incremental wall discovery, cursor resumption, retryable failures, and page budgeting.

pub mod candidates;
pub mod feed;
mod wall;
pub mod watch;

use std::collections::HashSet;
use std::fmt;

use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;

pub use crate::discovery::candidates::{
    candidate_from_pending, collect_candidates, pending_from_candidates, pending_from_post,
    post_record_from_post,
};
pub use crate::ports::WeiboClientOps;

/// Number of consecutive distinct known posts needed before incremental discovery stops.
pub const WALL_KNOWN_STREAK_LIMIT: usize = 3;

/// Callback invoked after each discovered wall page is persisted.
pub type PageCommittedCallback<'a> = &'a (dyn Fn(&str, usize) + Send + Sync);

/// Shared runtime dependencies for Weibo discovery passes.
pub struct DiscoveryEnv<'a> {
    pub db: &'a SyncDatabase,
    pub weibo: &'a dyn WeiboClientOps,
    pub stop_event: Option<&'a StopEvent>,
    pub on_page_committed: Option<PageCommittedCallback<'a>>,
    pub sleep_enabled: bool,
}

impl fmt::Debug for DiscoveryEnv<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscoveryEnv")
            .field("db_path", &self.db.db_path)
            .field("has_stop_event", &self.stop_event.is_some())
            .field("has_page_callback", &self.on_page_committed.is_some())
            .field("sleep_enabled", &self.sleep_enabled)
            .finish_non_exhaustive()
    }
}

/// Terminal or in-progress status of one UID's discovery pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscoveryStatus {
    #[default]
    InProgress,
    Exhausted,
    HitKnownPost,
    Interrupted,
}

/// In-memory cursor and seen-ID tracker for one UID's discovery pass.
#[derive(Debug, Clone)]
pub struct DiscoveryState {
    pub uid: String,
    pub screen_name: String,
    pub seen_post_ids: HashSet<String>,
    pub seen_pids: HashSet<String>,
    pub initial_discovery_completed: bool,
    pub resume_cursor: Option<String>,
    pub(crate) previous_wall_check: Option<i64>,
    pub total_pages_fetched: u64,
    pub total_new_posts: usize,
    pub total_new_photos: usize,
    pub status: DiscoveryStatus,
    pub next_cursor: Option<String>,
    /// Consecutive distinct known posts seen while paging the wall (tracked across pages).
    pub known_post_streak: usize,
    /// Distinct known post IDs making up the current streak.
    pub known_streak_ids: HashSet<String>,
}

impl DiscoveryState {
    /// Return `true` when discovery reached either the end of the wall or a known post.
    #[must_use]
    pub const fn is_exhausted(&self) -> bool {
        matches!(
            self.status,
            DiscoveryStatus::Exhausted | DiscoveryStatus::HitKnownPost
        )
    }

    /// Return `true` when incremental discovery stopped at an already-indexed post.
    #[must_use]
    pub const fn hit_known_post(&self) -> bool {
        matches!(self.status, DiscoveryStatus::HitKnownPost)
    }

    /// Return `true` when discovery stopped early because shutdown was requested.
    #[must_use]
    pub const fn is_interrupted(&self) -> bool {
        matches!(self.status, DiscoveryStatus::Interrupted)
    }
}

pub use self::wall::{
    discover_pages, discover_uid, discover_uid_with_options, finalize_discovery,
    open_discovery_state, post_fetch_jitter, retry_discovery_failures,
};
pub(crate) use self::wall::{
    fetch_post_detail_with_client, map_weibo_retry_err, sleep_for_discovery,
};
