//! Two-stage per-candidate download, screening, EXIF pinning, Live mux, and pHash reservation.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use w2g_core::config_profiles::MetadataMode;
use w2g_core::constants::SCREEN_VERSION;
use w2g_core::logging::{log_debug, log_warn};
use w2g_core::models::PhotoStatus;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::{is_sina_gif_pid, parse_sina_pid_dimensions};
use w2g_db::core::SyncDatabase;
use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use w2g_media::aspect_ratio::{AspectRatioFilter, get_image_dimensions_from_bytes};
use w2g_media::decode::{decode_oriented_dimensions, decode_rgb8, is_structurally_valid_image};
use w2g_media::exif_mutate::pin_jpeg_exif_time;
use w2g_media::face_filter::{FacePolicy, is_long_vertical};
use w2g_media::gif_filter::GifFilter;
use w2g_media::phash::compute_phash_from_rgb;
use w2g_media::phash_index::{AlbumHashIndex, Reservation};
use w2g_media::quality::{PhotoQuality, effective_post_ts};
use w2g_weibo::cdn::{IMAGE_MAX_BYTES, MediaFetchError, PreviewFetch, generate_photo_filename};

use crate::cpu::CpuLimiter;
use crate::dedup::arbitrate::{
    AlbumCollisionCtx, CollisionProbe, is_guaranteed_losing_duplicate, resolve_displaced_photos,
};
use crate::models::{Candidate, CandidateResult, DisplacedPhoto, FailureKind, ScreenOutcome};
use crate::ports::{FaceAnalyzer, MediaDownloader};
use crate::screen::live::mux_live_photo_with_prefetched;
use crate::screen::{ScreenResult, screen_rgb};

/// Skip the intermediate `mw1024` preview download when PID base-36 dimensions are already at or below this bound.
const SMALL_ORIGINAL_PREVIEW_SKIP_DIM: u32 = 1280;

pub(crate) type MediaByteFetch = Result<Option<Vec<u8>>, MediaFetchError>;

/// Complete output from screening one candidate photo.
#[derive(Debug)]
pub struct ProcessedCandidate {
    pub result: CandidateResult,
    pub reservation: Option<Reservation>,
    pub bytes_downloaded: u64,
    pub quality: Option<PhotoQuality>,
    pub phash_u64: Option<u64>,
    pub deferred_matches: Vec<u64>,
}

impl ProcessedCandidate {
    /// Construct a rejected candidate outcome with optional download byte accounting.
    #[must_use]
    pub fn rejected(cand: Candidate, status: ScreenOutcome, bytes_downloaded: u64) -> Self {
        Self {
            result: CandidateResult::new(cand, status),
            reservation: None,
            bytes_downloaded,
            quality: None,
            phash_u64: None,
            deferred_matches: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_filename(mut self, filename: impl Into<String>) -> Self {
        self.result.filename = Some(filename.into());
        self
    }

    #[must_use]
    pub fn with_dims(mut self, dims: Option<(u32, u32)>) -> Self {
        self.result.width = dims.map(|d| d.0);
        self.result.height = dims.map(|d| d.1);
        self
    }

    #[must_use]
    pub fn with_screen(
        mut self,
        scr: &ScreenResult,
        fallback_dims: Option<(u32, u32)>,
        screened: bool,
    ) -> Self {
        self.result.photo_score = scr.photo_score;
        self.result.width = scr.width.or_else(|| fallback_dims.map(|d| d.0));
        self.result.height = scr.height.or_else(|| fallback_dims.map(|d| d.1));
        self.result.face_count = scr.face_count;
        self.result.face_confidence = scr.face_confidence;
        self.result.face_box_norm = scr.analysis.as_ref().and_then(|a| a.best_box_norm);
        self.result.screened = screened;
        if let Some(ref err) = scr.error {
            self.result.error = Some(err.clone());
        }
        self
    }

    #[must_use]
    pub fn with_error(mut self, error: Option<String>) -> Self {
        self.result.error = error;
        self
    }

    #[must_use]
    pub const fn with_permanent_failure(mut self) -> Self {
        self.result.failure_kind = FailureKind::Permanent;
        self
    }
}

/// Configuration snapshot used while screening a single candidate.
pub struct ScreeningContext<'a> {
    pub uid: &'a str,
    pub uid_rank: usize,
    pub album_num: Option<u32>,
    pub album_name: &'a str,
    pub scoped_run: bool,
    pub album_uids: &'a [String],
    pub db: &'a SyncDatabase,
    pub media: &'a dyn MediaDownloader,
    pub face_filter: Option<&'a dyn FaceAnalyzer>,
    /// Resolved per-album face thresholds for the one shared detector.
    pub face_policy: FacePolicy,
    pub metadata_mode: MetadataMode,
    pub aspect_ratio_filter: &'a AspectRatioFilter,
    pub gif_filter: &'a GifFilter,
    pub hash_index: Option<&'a AlbumHashIndex>,
    pub stop_event: Option<&'a StopEvent>,
    pub defer_collision_arbitration: bool,
    pub cpu_limiter: Option<&'a CpuLimiter>,
}

impl fmt::Debug for ScreeningContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreeningContext")
            .field("uid", &self.uid)
            .field("uid_rank", &self.uid_rank)
            .field("album_num", &self.album_num)
            .field("album_name", &self.album_name)
            .field("album_uids", &self.album_uids)
            .field("hash_index", &self.hash_index)
            .field(
                "defer_collision_arbitration",
                &self.defer_collision_arbitration,
            )
            .finish_non_exhaustive()
    }
}

/// Build an [`AspectRatioFilter`] from configured ratio strings.
#[must_use]
pub fn build_aspect_ratio_filter(
    ratios: &[String],
    enabled: bool,
    auto_orient: bool,
) -> AspectRatioFilter {
    AspectRatioFilter::new((!ratios.is_empty()).then_some(ratios), enabled, auto_orient)
}

pub(crate) struct PreviewMatch {
    pub(crate) screen: ScreenResult,
    pub(crate) phash_u64: Option<u64>,
}

pub(crate) struct PreparedCandidateMeta {
    pub(crate) cand: Candidate,
    pub(crate) cand_uid: String,
    pub(crate) cand_uid_rank: usize,
    pub(crate) filename: String,
    pub(crate) skip_preview: bool,
}

fn check_pre_large_phash_duplicate(
    cand: &Candidate,
    cand_uid: &str,
    ctx: &ScreeningContext<'_>,
    filename: &str,
    scr: &ScreenResult,
    phash_u64: Option<u64>,
    bytes_downloaded: u64,
) -> Result<(), Box<ProcessedCandidate>> {
    let (Some(h), Some(index), Some(orig_dims)) = (
        phash_u64,
        ctx.hash_index,
        parse_sina_pid_dimensions(&cand.pid),
    ) else {
        return Ok(());
    };
    let stop_flag = ctx.stop_event.map(StopEvent::flag);
    let collision_ctx = AlbumCollisionCtx {
        db: ctx.db,
        album_name: ctx.album_name,
        scoped_run: ctx.scoped_run,
        album_uids: ctx.album_uids,
        hash_index: index,
        batch_qualities: None,
        batch_in_flight: None,
        stop_flag,
    };
    if is_guaranteed_losing_duplicate(cand, cand_uid, h, orig_dims, &collision_ctx) {
        log_debug(
            "screen.candidate",
            None,
            &[],
            &format!(
                "Skipping /large fetch for {filename}: pHash {h:016x} loses to uploaded copy in '{}'.",
                ctx.album_name
            ),
        );
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Duplicate, bytes_downloaded)
                .with_filename(filename)
                .with_screen(scr, Some(orig_dims), true),
        ));
    }
    Ok(())
}

// Header-only format checks generally suffice; PNG/WebP fast paths report raw
// dimensions, so resolve orientation of extreme aspect ratios before deciding
// whether face screening requires the full original. An unreadable header here
// leaves dimensions unknown until the bounded pixel decode.
fn screening_header_dims(data: &[u8], face_screening: bool) -> Option<(u32, u32)> {
    let (w, h) = get_image_dimensions_from_bytes(data)?;
    if face_screening && (is_long_vertical(w, h) || is_long_vertical(h, w)) {
        decode_oriented_dimensions(data)
    } else {
        Some((w, h))
    }
}

pub(crate) fn screen_preview_bytes(
    cand: &Candidate,
    cand_uid: &str,
    ctx: &ScreeningContext<'_>,
    filename: &str,
    preview_bytes: &[u8],
    bytes_downloaded: u64,
) -> Result<Option<PreviewMatch>, Box<ProcessedCandidate>> {
    if ctx.gif_filter.is_gif_bytes(preview_bytes) {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Gif, bytes_downloaded)
                .with_filename(filename),
        ));
    }
    let face_screening = ctx.face_filter.is_some();
    let preview_dims = ctx
        .aspect_ratio_filter
        .enabled
        .then(|| screening_header_dims(preview_bytes, face_screening))
        .flatten();
    // A tall preview may show only part of the strip, including a different
    // aspect ratio from the original. Never reject it on that provisional ratio.
    if face_screening && preview_dims.is_some_and(|(w, h)| is_long_vertical(w, h)) {
        return Ok(None);
    }
    if preview_dims.is_some_and(|(w, h)| !ctx.aspect_ratio_filter.matches(w, h)) {
        return Err(Box::new(
            ProcessedCandidate::rejected(
                cand.clone(),
                ScreenOutcome::InvalidRatio,
                bytes_downloaded,
            )
            .with_filename(filename)
            .with_dims(preview_dims),
        ));
    }
    let _cpu_permit = ctx.cpu_limiter.map(CpuLimiter::acquire);
    let Some((rgb, pw, ph)) = decode_rgb8(preview_bytes) else {
        log_warn(
            "screen.candidate",
            None,
            &[],
            &format!("Image decode failed during preview for {filename}"),
        );
        return Ok(None);
    };
    // The strip may be cropped or lack detail. Use the existing original-only path:
    // one face pass and one pHash over the same oriented frame that supplies the bounds.
    if face_screening && is_long_vertical(pw, ph) {
        return Ok(None);
    }
    let scr = screen_rgb(
        &rgb,
        pw,
        ph,
        ctx.face_filter,
        ctx.face_policy,
        filename,
        "preview",
    );
    if scr.status == ScreenOutcome::Matched {
        let phash_u64 = compute_phash_from_rgb(&rgb, pw as usize, ph as usize);
        check_pre_large_phash_duplicate(
            cand,
            cand_uid,
            ctx,
            filename,
            &scr,
            phash_u64,
            bytes_downloaded,
        )?;
        Ok(Some(PreviewMatch {
            screen: scr,
            phash_u64,
        }))
    } else if scr.status == ScreenOutcome::Failed {
        Ok(None)
    } else {
        Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), scr.status, bytes_downloaded)
                .with_filename(filename)
                .with_screen(&scr, preview_dims.or(Some((pw, ph))), true),
        ))
    }
}

fn screen_preview_stage(
    cand: &Candidate,
    cand_uid: &str,
    ctx: &ScreeningContext<'_>,
    filename: &str,
    bytes_downloaded: &mut u64,
) -> Result<Option<PreviewMatch>, Box<ProcessedCandidate>> {
    if cand.preview_url.is_empty() || cand.preview_url == cand.large_url {
        return Ok(None);
    }
    let preview_bytes = match ctx.media.fetch_preview_checked(
        &cand.preview_url,
        ctx.gif_filter.enabled,
        ctx.stop_event,
    ) {
        PreviewFetch::Bytes(bytes) => bytes,
        PreviewFetch::Gif => {
            return Err(Box::new(
                ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Gif, *bytes_downloaded)
                    .with_filename(filename),
            ));
        }
        PreviewFetch::Unavailable => return Ok(None),
    };
    *bytes_downloaded += preview_bytes.len() as u64;
    screen_preview_bytes(
        cand,
        cand_uid,
        ctx,
        filename,
        &preview_bytes,
        *bytes_downloaded,
    )
}

fn fetch_original_and_optional_live(
    cand: &Candidate,
    ctx: &ScreeningContext<'_>,
    fetch_live_concurrently: bool,
) -> (MediaByteFetch, Option<MediaByteFetch>) {
    if fetch_live_concurrently && let Some(ref live_url) = cand.live_video_url {
        return std::thread::scope(|scope| {
            let live_handle =
                scope.spawn(|| ctx.media.fetch_live_video_bytes(live_url, ctx.stop_event));
            let large_res = ctx.media.fetch_image_bytes(&cand.large_url, ctx.stop_event);
            let live_res = live_handle.join().unwrap_or_else(|_| {
                Err(MediaFetchError::Network {
                    message: "Live Photo fetch worker panicked".to_owned(),
                    status_code: None,
                    retry_after_secs: None,
                    source: None,
                })
            });
            (large_res, Some(live_res))
        });
    }
    (
        ctx.media.fetch_image_bytes(&cand.large_url, ctx.stop_event),
        None,
    )
}

pub(crate) struct ScreenedOriginal {
    pub(crate) large_bytes: Vec<u8>,
    pub(crate) large_dims: Option<(u32, u32)>,
    pub(crate) final_screen: ScreenResult,
    pub(crate) phash_u64: Option<u64>,
    pub(crate) phash_hex: Option<String>,
}

fn decode_fetched_large_bytes(
    cand: &Candidate,
    large_res: MediaByteFetch,
    filename: &str,
    bytes_downloaded: &mut u64,
) -> Result<Vec<u8>, Box<ProcessedCandidate>> {
    match large_res {
        Ok(Some(bytes)) => {
            *bytes_downloaded += bytes.len() as u64;
            Ok(bytes)
        }
        Ok(None) => Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Failed, *bytes_downloaded)
                .with_filename(filename)
                .with_error(Some(format!(
                    "Image exceeds {IMAGE_MAX_BYTES} byte cap: {}",
                    cand.large_url
                )))
                .with_permanent_failure(),
        )),
        Err(MediaFetchError::Aborted) => Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Failed, *bytes_downloaded)
                .with_filename(filename)
                .with_error(Some("Download aborted by shutdown".to_owned())),
        )),
        Err(err) => {
            let mut rejected = ProcessedCandidate::rejected(
                cand.clone(),
                ScreenOutcome::Failed,
                *bytes_downloaded,
            )
            .with_filename(filename)
            .with_error(Some(err.to_string()));
            if err.is_permanent_image_error() {
                rejected = rejected.with_permanent_failure();
            }
            Err(Box::new(rejected))
        }
    }
}

pub(crate) fn screen_fetched_original(
    cand: &Candidate,
    ctx: &ScreeningContext<'_>,
    filename: &str,
    large_res: MediaByteFetch,
    preview_matched: Option<PreviewMatch>,
    bytes_downloaded: &mut u64,
) -> Result<ScreenedOriginal, Box<ProcessedCandidate>> {
    let large_bytes = decode_fetched_large_bytes(cand, large_res, filename, bytes_downloaded)?;

    if ctx.gif_filter.is_gif_bytes(&large_bytes) {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Gif, *bytes_downloaded)
                .with_filename(filename),
        ));
    }

    let face_screening = ctx.face_filter.is_some();
    let header_dims = screening_header_dims(&large_bytes, face_screening);
    if header_dims.is_some_and(|(w, h)| !ctx.aspect_ratio_filter.matches(w, h)) {
        return Err(Box::new(
            ProcessedCandidate::rejected(
                cand.clone(),
                ScreenOutcome::InvalidRatio,
                *bytes_downloaded,
            )
            .with_filename(filename)
            .with_dims(header_dims),
        ));
    }

    if preview_matched
        .as_ref()
        .is_some_and(|pm| pm.phash_u64.is_some())
        && let Some((orig_w, orig_h)) = header_dims
        // A formerly ordinary-looking preview might have been cropped.
        && !(face_screening && is_long_vertical(orig_w, orig_h))
        && is_structurally_valid_image(&large_bytes)
        && let Some(mut pm) = preview_matched
    {
        pm.screen.width = Some(orig_w);
        pm.screen.height = Some(orig_h);
        pm.screen.photo_score = pm.screen.rescore_for_dimensions(orig_w, orig_h);
        let phash_u64 = pm.phash_u64;
        let phash_hex = phash_u64.map(|h| format!("{h:016x}"));
        return Ok(ScreenedOriginal {
            large_bytes,
            large_dims: Some((orig_w, orig_h)),
            final_screen: pm.screen,
            phash_u64,
            phash_hex,
        });
    }

    let cpu_permit = ctx.cpu_limiter.map(CpuLimiter::acquire);
    let Some((rgb, orig_w, orig_h)) = decode_rgb8(&large_bytes) else {
        drop(cpu_permit);
        log_warn(
            "screen.candidate",
            None,
            &[],
            &format!("Image decode failed during original for {filename}"),
        );
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Failed, *bytes_downloaded)
                .with_filename(filename)
                .with_dims(header_dims)
                .with_error(Some("Image decode failed during original".to_owned()))
                .with_permanent_failure(),
        ));
    };
    let large_dims = Some((orig_w, orig_h));
    if face_screening
        && is_long_vertical(orig_w, orig_h)
        && !ctx.aspect_ratio_filter.matches(orig_w, orig_h)
    {
        return Err(Box::new(
            ProcessedCandidate::rejected(
                cand.clone(),
                ScreenOutcome::InvalidRatio,
                *bytes_downloaded,
            )
            .with_filename(filename)
            .with_dims(large_dims),
        ));
    }

    let final_screen = if let Some(mut pm) =
        preview_matched.filter(|_| !(face_screening && is_long_vertical(orig_w, orig_h)))
    {
        // Preview already passed YuNet at <=1024px; avoid re-running ONNX on /large.
        pm.screen.width = Some(orig_w);
        pm.screen.height = Some(orig_h);
        pm.screen.photo_score = pm.screen.rescore_for_dimensions(orig_w, orig_h);
        pm.screen
    } else {
        let scr = screen_rgb(
            &rgb,
            orig_w,
            orig_h,
            ctx.face_filter,
            ctx.face_policy,
            filename,
            "original",
        );
        if scr.status != ScreenOutcome::Matched {
            drop(cpu_permit);
            return Err(Box::new(
                ProcessedCandidate::rejected(cand.clone(), scr.status, *bytes_downloaded)
                    .with_filename(filename)
                    .with_screen(&scr, large_dims, scr.status != ScreenOutcome::Failed),
            ));
        }
        scr
    };

    // Compute pHash from the decoded still pixels so Live Photo trailers never perturb pHash.
    let phash_u64 = compute_phash_from_rgb(&rgb, orig_w as usize, orig_h as usize);
    let phash_hex = phash_u64.map(|h| format!("{h:016x}"));
    drop(rgb);
    drop(cpu_permit);

    Ok(ScreenedOriginal {
        large_bytes,
        large_dims,
        final_screen,
        phash_u64,
        phash_hex,
    })
}

struct PhashClaim {
    reservation: Option<Reservation>,
    displaced: Vec<DisplacedPhoto>,
    deferred_matches: Vec<u64>,
}

struct PhashClaimInput<'a> {
    cand: &'a Candidate,
    cand_uid: &'a str,
    filename: &'a str,
    phash_u64: Option<u64>,
    phash_hex: Option<&'a str>,
    quality: &'a PhotoQuality,
    final_screen: &'a ScreenResult,
    large_dims: Option<(u32, u32)>,
    bytes_downloaded: u64,
    stop_flag: Option<&'a AtomicBool>,
}

fn reserve_or_arbitrate_phash(
    ctx: &ScreeningContext<'_>,
    input: &PhashClaimInput<'_>,
) -> Result<PhashClaim, Box<ProcessedCandidate>> {
    let (Some(index), Some(h)) = (ctx.hash_index, input.phash_u64) else {
        return Ok(PhashClaim {
            reservation: None,
            displaced: Vec::new(),
            deferred_matches: Vec::new(),
        });
    };

    let initial_res = index.reserve(&input.cand.pid, Some(h), Some(input.cand_uid));
    if !initial_res.duplicate {
        return Ok(PhashClaim {
            reservation: Some(initial_res),
            displaced: Vec::new(),
            deferred_matches: Vec::new(),
        });
    }

    let matched = initial_res.matched_hashes.clone();
    if ctx.defer_collision_arbitration {
        log_debug(
            "screen.candidate",
            None,
            &[],
            &format!(
                "Deferring batch collision arbitration for {}",
                input.filename
            ),
        );
        return Ok(PhashClaim {
            reservation: None,
            displaced: Vec::new(),
            deferred_matches: matched,
        });
    }

    let probe = CollisionProbe {
        cand: input.cand,
        cand_uid: input.cand_uid,
        phash_int: h,
        cand_quality: input.quality,
        matched_hashes: &matched,
    };
    let collision_ctx = AlbumCollisionCtx {
        db: ctx.db,
        album_name: ctx.album_name,
        scoped_run: ctx.scoped_run,
        album_uids: ctx.album_uids,
        hash_index: index,
        batch_qualities: None,
        batch_in_flight: None,
        stop_flag: input.stop_flag,
    };
    let decision = resolve_displaced_photos(&probe, &collision_ctx);
    if !decision.accepted {
        if decision.missing_dedup_key {
            log_debug(
                "screen.candidate",
                None,
                &[],
                &format!(
                    "Deferring {}: winning candidate displaced uploaded duplicate without dedup_key.",
                    input.filename
                ),
            );
            return Err(Box::new(
                ProcessedCandidate::rejected(
                    input.cand.clone(),
                    ScreenOutcome::Failed,
                    input.bytes_downloaded,
                )
                .with_filename(input.filename)
                .with_error(Some(
                    "Uploaded duplicate missing dedup_key; waiting for backfill".to_owned(),
                ))
                .with_dims(input.large_dims),
            ));
        }
        log_debug(
            "screen.candidate",
            None,
            &[],
            &format!(
                "Skipping {}: pHash {} duplicates existing photo in '{}'.",
                input.filename,
                input.phash_hex.unwrap_or(""),
                ctx.album_name
            ),
        );
        return Err(Box::new(
            ProcessedCandidate::rejected(
                input.cand.clone(),
                ScreenOutcome::Duplicate,
                input.bytes_downloaded,
            )
            .with_filename(input.filename)
            .with_screen(input.final_screen, input.large_dims, true),
        ));
    }

    Ok(PhashClaim {
        reservation: decision.reservation,
        displaced: decision.displaced,
        deferred_matches: Vec::new(),
    })
}

const fn verdict_to_screen_outcome(status: PhotoStatus) -> Option<ScreenOutcome> {
    match status {
        PhotoStatus::Uploaded | PhotoStatus::Duplicate | PhotoStatus::Trashed => {
            Some(ScreenOutcome::Duplicate)
        }
        PhotoStatus::Gif => Some(ScreenOutcome::Gif),
        PhotoStatus::NoFace => Some(ScreenOutcome::NoFace),
        PhotoStatus::MultiFace => Some(ScreenOutcome::MultiFace),
        PhotoStatus::InvalidRatio => Some(ScreenOutcome::InvalidRatio),
        PhotoStatus::Pending | PhotoStatus::Failed => None,
    }
}

fn short_circuit_same_album_pid(
    cand: &Candidate,
    ctx: &ScreeningContext<'_>,
) -> Option<ScreenOutcome> {
    if cand.pid.is_empty() {
        return None;
    }
    let album_num = ctx.album_num.or_else(|| {
        ctx.db
            .albums
            .album_num_for_name(ctx.album_name)
            .ok()
            .flatten()
    })?;
    let verdict = ctx
        .db
        .photos
        .find_same_album_pid_verdict(album_num, &cand.pid, SCREEN_VERSION)
        .ok()??;
    verdict_to_screen_outcome(verdict)
}

fn build_matched_candidate(
    cand: Candidate,
    filename: String,
    final_data: Vec<u8>,
    final_bytes: u64,
    sha1_digest: Vec<u8>,
    bytes_downloaded: u64,
    original: ScreenedOriginal,
    live_embedded: bool,
    live_bytes: Option<u64>,
    quality: PhotoQuality,
    claim: PhashClaim,
) -> ProcessedCandidate {
    let mut res = CandidateResult::new(cand, ScreenOutcome::Matched);
    res.filename = Some(filename);
    res.data = Some(Arc::from(final_data));
    res.phash = original.phash_hex;
    res.live_embedded = live_embedded;
    res.live_bytes = live_bytes;
    res.final_bytes = Some(final_bytes);
    res.sha1 = Some(sha1_digest);
    res.displaced = claim.displaced;

    ProcessedCandidate {
        result: res,
        reservation: claim.reservation,
        bytes_downloaded,
        quality: Some(quality),
        phash_u64: original.phash_u64,
        deferred_matches: claim.deferred_matches,
    }
    .with_screen(&original.final_screen, original.large_dims, true)
}

fn prefilter_candidate(
    cand: &Candidate,
    ctx: &ScreeningContext<'_>,
    filename: &str,
) -> Result<bool, Box<ProcessedCandidate>> {
    if ctx.stop_event.is_some_and(StopEvent::is_set) {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Failed, 0)
                .with_error(Some("Shutdown requested".to_owned())),
        ));
    }
    if ctx.gif_filter.is_gif_url(&cand.large_url)
        || ctx.gif_filter.is_gif_url(&cand.preview_url)
        || (ctx.gif_filter.enabled && is_sina_gif_pid(&cand.pid))
    {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::Gif, 0)
                .with_filename(filename),
        ));
    }
    if let Some(outcome) = short_circuit_same_album_pid(cand, ctx) {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), outcome, 0).with_filename(filename),
        ));
    }

    let pid_dims = parse_sina_pid_dimensions(&cand.pid);
    if ctx.aspect_ratio_filter.enabled
        && ctx.aspect_ratio_filter.auto_orient
        && let Some((pw, ph)) = pid_dims
        && !ctx.aspect_ratio_filter.matches(pw, ph)
    {
        return Err(Box::new(
            ProcessedCandidate::rejected(cand.clone(), ScreenOutcome::InvalidRatio, 0)
                .with_filename(filename)
                .with_dims(Some((pw, ph))),
        ));
    }
    // A tall original's mw1024 rendition may even look square. Do not use it
    // to reject the photo or transfer a face box into a different frame.
    let skip_preview = pid_dims.is_some_and(|(pw, ph)| {
        pw.max(ph) <= SMALL_ORIGINAL_PREVIEW_SKIP_DIM
            || (ctx.face_filter.is_some() && is_long_vertical(pw, ph))
    });
    Ok(skip_preview)
}

pub(crate) fn prefilter_candidate_meta(
    cand: Candidate,
    ctx: &ScreeningContext<'_>,
) -> Result<PreparedCandidateMeta, Box<ProcessedCandidate>> {
    let cand_uid = if cand.uid.is_empty() {
        ctx.uid.to_owned()
    } else {
        cand.uid.clone()
    };
    let cand_uid_rank = if cand.uid.is_empty() {
        ctx.uid_rank
    } else {
        cand.uid_rank
    };
    let filename = generate_photo_filename(
        &cand_uid,
        &cand.post_id,
        usize::try_from(cand.pic_idx.max(1)).unwrap_or(1),
        &cand.large_url,
    );
    let skip_preview = prefilter_candidate(&cand, ctx, &filename)?;
    Ok(PreparedCandidateMeta {
        cand,
        cand_uid,
        cand_uid_rank,
        filename,
        skip_preview,
    })
}

pub(crate) fn finalize_screened_original(
    mut cand: Candidate,
    cand_uid: &str,
    cand_uid_rank: usize,
    filename: String,
    mut original: ScreenedOriginal,
    prefetched_live: Option<MediaByteFetch>,
    ctx: &ScreeningContext<'_>,
    mut bytes_downloaded: u64,
) -> ProcessedCandidate {
    let stop_flag: Option<&AtomicBool> = ctx.stop_event.map(StopEvent::flag);

    let mut image = std::mem::take(&mut original.large_bytes);
    if ctx.metadata_mode.uses_weibo() {
        // Pin the Weibo offset before Live Photo muxing so the clip layout stays valid.
        image = pin_jpeg_exif_time(&image);
    }
    if ctx.scoped_run || !ctx.metadata_mode.uses_weibo() {
        // Scoped curation waits until tracked ownership can be checked after attachment.
        cand.caption = None;
    }
    let mux = mux_live_photo_with_prefetched(
        image,
        &filename,
        &cand,
        prefetched_live,
        ctx.media,
        ctx.stop_event,
    );
    if mux.fetch_failed {
        return ProcessedCandidate::rejected(cand, ScreenOutcome::Failed, bytes_downloaded)
            .with_filename(filename)
            .with_screen(&original.final_screen, original.large_dims, true)
            .with_error(mux.fetch_error);
    }
    if let Some(vid_bytes) = mux.video_size_bytes {
        bytes_downloaded += vid_bytes;
    }

    let final_data = mux.data;
    let final_bytes = final_data.len() as u64;
    let (sha1_digest, _) = calculate_sha1_hash(&final_data);
    let dedup_key = sha1_bytes_to_dedup_key(&sha1_digest);
    if let Ok(mut trashed) = ctx.db.photos.trashed_notes_for_dedup_keys(&[&dedup_key])
        && let Some(trash_note) = trashed.remove(&dedup_key)
    {
        log_debug(
            "screen.candidate",
            Some("dedup_key_already_trashed"),
            &[],
            &format!(
                "Skipping {cand_uid}:{} in album '{}': SHA-1 dedup_key {dedup_key} is already trashed ({}).",
                cand.pid,
                ctx.album_name,
                trash_note.as_deref().unwrap_or("trashed"),
            ),
        );
        let mut rejected =
            ProcessedCandidate::rejected(cand, ScreenOutcome::Trashed, bytes_downloaded)
                .with_filename(filename)
                .with_screen(&original.final_screen, original.large_dims, true)
                .with_error(trash_note);
        rejected.result.phash = original.phash_hex;
        rejected.result.live_embedded = mux.embedded;
        rejected.result.live_bytes = mux.video_size_bytes;
        rejected.result.final_bytes = Some(final_bytes);
        rejected.result.sha1 = Some(sha1_digest);
        return rejected;
    }
    let pic_idx = usize::try_from(cand.pic_idx.max(1)).unwrap_or(1);
    let total_pics = usize::try_from(cand.total_pics.max(1)).unwrap_or(1);
    let quality = PhotoQuality {
        uid: cand_uid.to_owned(),
        pid: cand.pid.clone(),
        live_embedded: mux.embedded,
        width: original
            .final_screen
            .width
            .or_else(|| original.large_dims.map(|d| d.0)),
        height: original
            .final_screen
            .height
            .or_else(|| original.large_dims.map(|d| d.1)),
        final_bytes: Some(final_bytes),
        live_bytes: mux.video_size_bytes,
        uid_rank: cand_uid_rank,
        posted_ts: effective_post_ts(cand.post_ts, pic_idx, total_pics),
        pic_idx,
    };

    let claim = match reserve_or_arbitrate_phash(
        ctx,
        &PhashClaimInput {
            cand: &cand,
            cand_uid,
            filename: &filename,
            phash_u64: original.phash_u64,
            phash_hex: original.phash_hex.as_deref(),
            quality: &quality,
            final_screen: &original.final_screen,
            large_dims: original.large_dims,
            bytes_downloaded,
            stop_flag,
        },
    ) {
        Ok(claim) => claim,
        Err(rejected) => return *rejected,
    };

    build_matched_candidate(
        cand,
        filename,
        final_data,
        final_bytes,
        sha1_digest,
        bytes_downloaded,
        original,
        mux.embedded,
        mux.video_size_bytes,
        quality,
        claim,
    )
}

/// Screen one candidate via two-stage preview -> `/large` pipeline.
#[must_use]
pub fn process_candidate(cand: Candidate, ctx: &ScreeningContext<'_>) -> ProcessedCandidate {
    let meta = match prefilter_candidate_meta(cand, ctx) {
        Ok(meta) => meta,
        Err(rejected) => return *rejected,
    };

    let mut bytes_downloaded: u64 = 0;
    let preview_matched = if meta.skip_preview {
        None
    } else {
        match screen_preview_stage(
            &meta.cand,
            &meta.cand_uid,
            ctx,
            &meta.filename,
            &mut bytes_downloaded,
        ) {
            Ok(matched) => matched,
            Err(rejected) => return *rejected,
        }
    };
    let (large_res, prefetched_live) =
        fetch_original_and_optional_live(&meta.cand, ctx, preview_matched.is_some());
    let original = match screen_fetched_original(
        &meta.cand,
        ctx,
        &meta.filename,
        large_res,
        preview_matched,
        &mut bytes_downloaded,
    ) {
        Ok(orig) => orig,
        Err(rejected) => return *rejected,
    };

    finalize_screened_original(
        meta.cand,
        &meta.cand_uid,
        meta.cand_uid_rank,
        meta.filename,
        original,
        prefetched_live,
        ctx,
        bytes_downloaded,
    )
}
