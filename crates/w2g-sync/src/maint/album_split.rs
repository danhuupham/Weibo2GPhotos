//! Year-sharded overflow album planning, inspection, and live Google Photos split/rebalance.

#![expect(
    clippy::self_named_module_files,
    reason = "album_split.rs is the documented public module path; submodules live in album_split/ per the module split"
)]

mod exec;
mod membership;
mod plan;
mod resume;

use serde::{Deserialize, Serialize};
use w2g_core::datetime::format_album_shard_title;
use w2g_db::AlbumShardRecord;

pub use exec::{
    AlbumRepairSummary, RepairRunCtx, enqueue_album_repair, enqueue_drifted_album_repairs,
    repair_album_now, run_pending_repairs, split_albums_pass, split_albums_pass_with_client,
};
pub(crate) use exec::{check_repair_bindings, enqueue_selected_album_repairs};
pub use membership::{MembershipReport, repair_shard_membership};
pub use plan::{
    count_years, inspect_album_shards, plan_album_split_ro, plan_year_ranges,
    shard_layout_needs_rebalance,
};

/// Per-year uploaded count entry returned by [`inspect_album_shards`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YearCount {
    pub year: i32,
    pub count: usize,
}

/// Stored overflow shard view formatted with its Google Photos title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumShardView {
    pub start_year: i32,
    pub end_year: i32,
    pub title: String,
    pub album_id: String,
    pub sort_synced: bool,
}

impl AlbumShardView {
    fn from_record(album_name: &str, rec: &AlbumShardRecord) -> Self {
        Self {
            start_year: rec.start_year,
            end_year: rec.end_year,
            title: format_album_shard_title(album_name, rec.start_year, rec.end_year),
            album_id: rec.album_id.clone(),
            sort_synced: rec.sort_synced,
        }
    }
}

/// Inspection status for one album (`album shards`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumShardsInfo {
    pub album_name: String,
    pub han: Option<String>,
    pub primary_album_id: Option<String>,
    pub total_uploaded: usize,
    pub primary_uploaded: usize,
    pub needs_split: bool,
    pub shards: Vec<AlbumShardView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub years: Option<Vec<YearCount>>,
}

/// One planned overflow shard before or after live creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedShard {
    pub start_year: i32,
    pub end_year: i32,
    pub title: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
}

/// Complete split or rebalance plan for one album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumSplitPlan {
    pub album_name: String,
    pub rebalance: bool,
    pub total_uploaded: usize,
    pub previous_primary_album_id: Option<String>,
    pub previous_primary_uploaded: usize,
    pub previous_shards: Vec<AlbumShardView>,
    pub kept_shards: Vec<AlbumShardView>,
    pub new_shards: Vec<PlannedShard>,
    pub new_primary_uploaded: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_primary_album_id: Option<String>,
    pub removed_album_ids: Vec<String>,
}

/// Summary returned by [`split_albums_pass`] and [`split_albums_pass_with_client`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitAlbumsSummary {
    pub threshold: usize,
    pub rebalance: bool,
    pub dry_run: bool,
    pub evaluated_albums: usize,
    pub planned_count: usize,
    pub split_count: usize,
    pub plans: Vec<AlbumSplitPlan>,
    pub failed: Vec<(String, String)>,
}

impl SplitAlbumsSummary {
    /// Return `true` when any album failed during split execution.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }
}
