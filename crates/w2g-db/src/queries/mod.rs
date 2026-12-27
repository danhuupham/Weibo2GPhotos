//! Typed read-only dashboard and progress queries owned by `w2g-db`.

pub mod covers;
pub mod overview;
pub mod photos;
pub mod rollups;

pub use covers::{CoverTargetRow, SavedCoverPhoto};
pub use overview::{
    BacklogSummary, CaptionsSummary, DEFAULT_CHART_DAYS, LiveSummary, MAX_CHART_DAYS,
    MAX_CHART_HOURS, OverviewPayload, OverviewSummary, PendingSummary, SyncRunRow, UploadBucket,
    UploadSeries, upload_step_minutes, upload_window_minutes, uploads_axis, uploads_axis_at,
};
pub use photos::{
    DEFAULT_PER_PAGE, MAX_PER_PAGE, PhotoCursorDirection, PhotoCursorHint, PhotoCursorKey,
    PhotoDetail, PhotoFilterParams, PhotoItem, PhotoPageBoundary, PhotoSortOrder, PhotosPage,
    PhotosPageWithBoundary,
};
pub use rollups::{
    AlbumRow, FAILURE_EXAMPLES, FailureClass, FailureExample, FailuresPayload, MAX_FAILURE_ROWS,
    PhotoAccount, UserRow, classify_error,
};
