//! SQLite (WAL) state database, read-only handles/pool, and domain stores.

#![forbid(unsafe_code)]
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

pub(crate) mod album_covers;
pub(crate) mod album_shards;
pub mod albums;
pub mod core;
#[cfg(any(test, feature = "demo"))]
pub mod demo;
pub mod discovery;
pub mod error;
pub mod job_runs;
pub mod metadata;
mod photo_cleanup;
pub mod photos;
pub mod plan_inventory;
pub mod queries;
pub mod readonly;
pub mod records;
pub mod repair_jobs;
pub(crate) mod rows;
pub mod runs;
pub mod schema;
pub(crate) mod tx_mutations;
pub(crate) mod values;
pub mod watch_rechecks;

pub use album_covers::CoverRemapStats;
pub use albums::AlbumsStore;
pub use core::{ResetAccountOutcome, ResetMode, SyncDatabase};
pub use discovery::{DiscoveryStore, PendingAttempts, PendingAttemptsByUid};
pub use error::DbError;
pub use job_runs::{JOB_RUNS_RETENTION, JobRunsStore};
pub use metadata::MetadataStore;
pub use photo_cleanup::{PhotoCleanupRow, canonical_cleanup_key};
pub use photos::{
    ArchiveKeyMatches, CleanupKeyMatches, DISPLACED_TRASH_PENDING_PREFIX, PendingUpload,
    PhotoFailureParams, PhotosStore, RequeueStatusSummary, UploadCheckpoint,
};
pub use queries::{
    AlbumRow, BacklogSummary, CaptionsSummary, CoverTargetRow, DEFAULT_CHART_DAYS,
    DEFAULT_PER_PAGE, FAILURE_EXAMPLES, FailureClass, FailureExample, FailuresPayload, LiveSummary,
    MAX_CHART_DAYS, MAX_CHART_HOURS, MAX_FAILURE_ROWS, MAX_PER_PAGE, OverviewPayload,
    OverviewSummary, PendingSummary, PhotoCursorDirection, PhotoCursorHint, PhotoCursorKey,
    PhotoDetail, PhotoFilterParams, PhotoItem, PhotoPageBoundary, PhotoSortOrder, PhotosPage,
    PhotosPageWithBoundary, SavedCoverPhoto, SyncRunRow, UploadBucket, UploadSeries, UserRow,
    classify_error, upload_step_minutes, upload_window_minutes, uploads_axis, uploads_axis_at,
};
pub use readonly::{DbAccess, ReadOnlyDb, ReadOnlyPool, db_version_token, require_current_schema};
pub use records::{
    AccountSummary, AlbumCoverRecord, AlbumPendingPost, AlbumShardRecord, AlbumUploadedItem,
    CaptionPhotoRow, CoverCandidate, CoverPickStatus, DbStats, FavoritePhotoRow, FeedWatermark,
    JobRunRecord, MissingDedupPhotoRow, NewJobRun, PendingPhoto, PhotoRecord, PostMetadataRow,
    PostRecord, ProgressCounters, SyncRunRecord, TopFailure, UidBatchCommit, UploadedMediaRow,
    UploadedPhotoMatch, UserState, WipeResult,
};
pub use repair_jobs::{AlbumRepairJob, REPAIR_LEASE_SECS, RepairJobsStore, RepairJournal};
pub use runs::{FinishSyncRunParams, RunsStore, UpdateSyncRunProgressParams};
pub use schema::{read_user_version, schema_version_message};
