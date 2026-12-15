//! Leaf constants and pipeline version markers shared across crates.

pub use crate::sina_cdn::DESKTOP_USER_AGENT;

/// State database schema version opened and created by this build.
pub const SCHEMA_VERSION: i32 = 19;

/// Screening algorithm version stored on processed photo rows.
pub const SCREEN_VERSION: i32 = 1;

/// Live Photo / Google Motion Photo mux layout version stored on photo rows.
pub const MUX_VERSION: i32 = 4;

/// Default minimum aesthetic score required to mark an uploaded photo as favorite.
pub const DEFAULT_FAVORITE_MIN_SCORE: f64 = 75.0;

// Photo status strings shared between database literals, domain enums, and reports.
pub const PHOTO_PENDING: &str = "pending";
pub const PHOTO_UPLOADED: &str = "uploaded";
pub const PHOTO_TRASHED: &str = "trashed";
pub const PHOTO_DUPLICATE: &str = "duplicate";
pub const PHOTO_GIF: &str = "gif";
pub const PHOTO_NO_FACE: &str = "no_face";
pub const PHOTO_MULTI_FACE: &str = "multi_face";
pub const PHOTO_INVALID_RATIO: &str = "invalid_ratio";
pub const PHOTO_FAILED: &str = "failed";

// Post status strings stored in `posts.status`.
pub const POST_PENDING: &str = "pending";
pub const POST_DONE: &str = "done";
pub const POST_SKIPPED: &str = "skipped";
pub const POST_FAILED: &str = "failed";

/// Maximum character count stored in `last_error` columns.
pub const MAX_ERROR_TEXT: usize = 500;

/// `last_error` tag persisted on a `pending` row whose library commit succeeded but album attach needs retry.
pub const ATTACH_PENDING_ERROR: &str = "attach-pending";

// Caption lifecycle values stored in `photos.caption_status`.
pub const CAPTION_APPLIED: &str = "applied";
pub const CAPTION_FAILED: &str = "failed";

/// Non-retryable Google client/auth HTTP status codes.
pub const GOOGLE_AUTH_STATUSES: [u16; 3] = [400, 401, 403];

/// Largest Hamming distance supported by the 9-way Pigeonhole pHash index.
pub const PIGEONHOLE_MAX_DISTANCE: u32 = 8;

/// Default photographic aspect ratios (auto-orient supplies the reciprocal).
pub const DEFAULT_ASPECT_RATIOS: &[&str] = &["1:1", "2:3", "3:4", "4:5", "5:7", "9:16"];

/// Primary album uploaded-photo threshold that triggers automatic year-shard splitting.
pub const ALBUM_SPLIT_THRESHOLD: usize = 18_000;

/// Default number of prefetched album batches kept in flight by the scheduler.
pub const DEFAULT_PIPELINE_DEPTH: usize = 3;

/// Target number of photos grouped into one coalesced album batch before screening.
pub const DEFAULT_PHOTOS_PER_BATCH: usize = 55;

/// Default in-memory byte cap (MiB) for the upload-ready screened photo pool (`ReadyPool`).
pub const DEFAULT_READY_POOL_MB: usize = 1024;

/// Upper bound on `[runtime].ready_pool_mb` in `config.toml` (16 GiB).
pub const MAX_READY_POOL_MB: usize = 16_384;

/// Upper bounds on `[runtime]` concurrency ceilings and thread counts in `config.toml` (typo guard; `0` = automatic).
pub const MAX_DOWNLOAD_CEILING: usize = 256;
/// Upper bound on `[runtime].upload_ceiling` (see [`MAX_DOWNLOAD_CEILING`]).
pub const MAX_UPLOAD_CEILING: usize = 256;
/// Upper bound on `[runtime].cpu_threads` (see [`MAX_DOWNLOAD_CEILING`]).
pub const MAX_CPU_THREADS: usize = 256;

/// Automatic download concurrency ceiling when `[runtime].download_ceiling = 0`.
pub const DEFAULT_AUTO_DOWNLOAD_CEILING: usize = 12;

/// Automatic upload concurrency ceiling when `[runtime].upload_ceiling = 0`.
pub const DEFAULT_AUTO_UPLOAD_CEILING: usize = 8;

/// Maximum chronological feed pages scanned before falling back to full wall walks.
pub const DEFAULT_MAX_FEED_PAGES: u32 = 30;

/// Base interval in hours between slow periodic image-wall reconciliations for followed accounts.
pub const DEFAULT_FEED_RECONCILE_HOURS: u32 = 24;

/// Fixed display UTC offset in seconds (`+07:00`, matching EXIF timestamp anchoring).
pub const DISPLAY_UTC_OFFSET_SECS: i32 = 7 * 3600;

/// EXIF `OffsetTime*` ASCII bytes for [`DISPLAY_UTC_OFFSET_SECS`].
pub const DISPLAY_EXIF_OFFSET: &[u8] = b"+07:00";

/// NUL-terminated [`DISPLAY_EXIF_OFFSET`] for TIFF ASCII entries.
pub const DISPLAY_EXIF_OFFSET_NUL: &[u8] = b"+07:00\x00";
