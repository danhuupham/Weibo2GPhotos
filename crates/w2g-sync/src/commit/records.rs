//! Photo/post record building and grouped per-UID commit persistence.

use std::collections::HashMap;

use w2g_core::constants::{MUX_VERSION, SCREEN_VERSION};
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_core::shutdown::StopEvent;
use w2g_db::PhotoFailureParams;
use w2g_db::core::SyncDatabase;
use w2g_db::records::{PhotoRecord, PostRecord, UidBatchCommit};
use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;
use w2g_gphotos::uploader::UploadResult;
use w2g_media::phash_index::Reservation;
use w2g_weibo::cdn::photo_ext;

use crate::commit::batch::{BatchCommitter, InternalBatchInput, UidUploadFailCounts};
use crate::error::SyncError;
use crate::models::{CandidateResult, ScreenOutcome, SyncStats};

pub(super) fn partition_results(
    results: &[CandidateResult],
) -> (Vec<CandidateResult>, Vec<CandidateResult>) {
    let mut matched = Vec::new();
    let mut non_upload = Vec::new();
    for r in results {
        if r.status == ScreenOutcome::Matched && r.data.is_some() && r.filename.is_some() {
            matched.push(r.clone());
        } else {
            non_upload.push(r.clone());
        }
    }
    (matched, non_upload)
}

fn committed_with_caption(force_upload: bool, r: &CandidateResult) -> bool {
    match r.cand.caption.as_deref() {
        Some("") => true,
        Some(_) => force_upload,
        None => false,
    }
}

pub(super) fn resolve_cand_uid<'a>(r: &'a CandidateResult, fallback_uid: &'a str) -> &'a str {
    if r.cand.uid.is_empty() {
        fallback_uid
    } else {
        r.cand.uid.as_str()
    }
}

fn parse_phash_hex(phash: Option<&str>) -> Option<u64> {
    phash
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| u64::from_str_radix(s, 16).ok())
}

pub(super) fn photo_record_from_result(
    r: &CandidateResult,
    status: PhotoStatus,
    media_key: Option<String>,
    dedup_key: Option<String>,
    last_error: Option<String>,
    caption_applied: bool,
) -> PhotoRecord {
    let taken_at = r
        .cand
        .created_at
        .map(w2g_core::datetime::ArchiveTimestamp::to_rfc3339);
    let ext = photo_ext(&r.cand.large_url);
    PhotoRecord {
        pid: r.cand.pid.clone(),
        post_id: r.cand.post_id.clone(),
        status,
        media_key,
        taken_at,
        photo_score: r.photo_score,
        filename: r.filename.clone(),
        ext,
        pic_idx: r.cand.pic_idx,
        total_pics: r.cand.total_pics,
        taken_ts: r.cand.post_ts,
        live_video_url: r.cand.live_video_url.clone(),
        phash: parse_phash_hex(r.phash.as_deref()),
        width: r.width.map(i64::from),
        height: r.height.map(i64::from),
        face_count: r.face_count.map(i64::from),
        face_confidence: r.face_confidence,
        face_box_norm: r.face_box_norm,
        live_embedded: r.live_embedded,
        live_bytes: r.live_bytes.and_then(|v| i64::try_from(v).ok()),
        final_bytes: r.final_bytes.and_then(|v| i64::try_from(v).ok()),
        screen_version: r.screened.then_some(SCREEN_VERSION),
        mux_version: r.live_embedded.then_some(MUX_VERSION),
        dedup_key,
        caption_status: if status == PhotoStatus::Uploaded && caption_applied {
            CaptionStatus::Applied
        } else {
            CaptionStatus::Pending
        },
        last_error,
    }
}

#[derive(Debug)]
pub(super) struct OwnedPhotoFailure {
    uid: String,
    pid: String,
    post_id: String,
    error: String,
    pic_idx: i32,
    total_pics: i32,
    ext: String,
    taken_at: Option<String>,
    taken_ts: Option<f64>,
    live_video_url: Option<String>,
}

impl OwnedPhotoFailure {
    fn from_candidate(uid: &str, res: &CandidateResult, fallback_error: &str) -> Self {
        Self {
            uid: uid.to_owned(),
            pid: res.cand.pid.clone(),
            post_id: res.cand.post_id.clone(),
            error: res
                .error
                .clone()
                .unwrap_or_else(|| fallback_error.to_owned()),
            pic_idx: res.cand.pic_idx,
            total_pics: res.cand.total_pics,
            ext: photo_ext(&res.cand.large_url),
            taken_at: res
                .cand
                .created_at
                .map(w2g_core::datetime::ArchiveTimestamp::to_rfc3339),
            taken_ts: res.cand.post_ts,
            live_video_url: res.cand.live_video_url.clone(),
        }
    }

    fn as_params(&self) -> PhotoFailureParams<'_> {
        PhotoFailureParams {
            uid: &self.uid,
            pid: &self.pid,
            post_id: &self.post_id,
            error: &self.error,
            pic_idx: self.pic_idx,
            total_pics: self.total_pics,
            ext: &self.ext,
            taken_at: self.taken_at.as_deref(),
            taken_ts: self.taken_ts,
            live_video_url: self.live_video_url.as_deref(),
        }
    }
}

/// Record per-photo download/screening failure while keeping it pending up to retry limits.
pub fn record_photo_failure(
    db: &SyncDatabase,
    uid: &str,
    res: &CandidateResult,
) -> Result<(), SyncError> {
    let owned = OwnedPhotoFailure::from_candidate(uid, res, "Processing failed before upload");
    db.photos.record_photo_failure(&owned.as_params())?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct PartitionedOutcome<'a> {
    pub(super) fallback_uid: &'a str,
    pub(super) force_upload: bool,
    pub(super) matched: &'a [CandidateResult],
    pub(super) non_upload: &'a [CandidateResult],
    pub(super) upload_res: &'a UploadResult,
}

pub(super) struct CollectedBatchRecords {
    pub(super) record_uids: Vec<String>,
    pub(super) records: Vec<PhotoRecord>,
    pub(super) failures: Vec<OwnedPhotoFailure>,
}

pub(super) fn collect_records(
    committer: &BatchCommitter<'_>,
    outcome: PartitionedOutcome<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> CollectedBatchRecords {
    let mut record_uids = Vec::new();
    let mut records = Vec::new();
    let mut failures = Vec::new();

    let reservation_by_pid: HashMap<String, usize> = reservations
        .iter()
        .enumerate()
        .map(|(idx, r)| (r.pid().to_owned(), idx))
        .collect();

    for r in outcome.non_upload {
        let uid = resolve_cand_uid(r, outcome.fallback_uid);
        if r.status == ScreenOutcome::Failed {
            if r.failure_kind.is_permanent() {
                record_uids.push(uid.to_owned());
                records.push(photo_record_from_result(
                    r,
                    PhotoStatus::Failed,
                    None,
                    None,
                    r.error
                        .clone()
                        .or_else(|| Some("Permanent image failure".to_owned())),
                    false,
                ));
            } else {
                failures.push(OwnedPhotoFailure::from_candidate(
                    uid,
                    r,
                    "Processing failed before upload",
                ));
            }
            stats.failed += 1;
        } else {
            let dedup_key = if r.status == ScreenOutcome::Trashed {
                r.sha1.as_deref().map(sha1_bytes_to_dedup_key)
            } else {
                None
            };
            record_uids.push(uid.to_owned());
            records.push(photo_record_from_result(
                r,
                PhotoStatus::try_from(r.status).unwrap_or(PhotoStatus::Failed),
                None,
                dedup_key,
                r.error.clone(),
                false,
            ));
        }
    }

    for r in outcome.matched {
        let uid = resolve_cand_uid(r, outcome.fallback_uid);
        let fname = r.filename.as_deref().unwrap_or("");
        if let Some(mk) = outcome.upload_res.media_keys.get(fname) {
            let dk = outcome.upload_res.dedup_keys.get(fname).cloned();
            record_uids.push(uid.to_owned());
            records.push(photo_record_from_result(
                r,
                PhotoStatus::Uploaded,
                Some(mk.clone()),
                dk,
                None,
                committed_with_caption(outcome.force_upload, r),
            ));
            stats.uploaded += 1;
        } else {
            if let Some(&res_idx) = reservation_by_pid.get(r.cand.pid.as_str()) {
                reservations[res_idx].release();
            }
            if committer.stop_event.is_some_and(StopEvent::is_set) && r.error.is_none() {
                continue;
            }
            let fallback_error = outcome.upload_res.item_errors.get(fname).map_or(
                "Google Photos upload did not return media_key",
                String::as_str,
            );
            failures.push(OwnedPhotoFailure::from_candidate(uid, r, fallback_error));
            stats.failed += 1;
        }
    }

    CollectedBatchRecords {
        record_uids,
        records,
        failures,
    }
}

pub(super) struct GroupedUidCommit {
    pub(super) uid: String,
    pub(super) post_ids: Vec<String>,
    pub(super) photos: Vec<PhotoRecord>,
    pub(super) failures: Vec<OwnedPhotoFailure>,
    pub(super) posts: Vec<PostRecord>,
}

fn bucket_for_uid<'a>(
    uid_order: &mut Vec<String>,
    by_uid: &'a mut HashMap<String, GroupedUidCommit>,
    uid: &str,
) -> &'a mut GroupedUidCommit {
    by_uid.entry(uid.to_owned()).or_insert_with(|| {
        uid_order.push(uid.to_owned());
        GroupedUidCommit {
            uid: uid.to_owned(),
            post_ids: Vec::new(),
            photos: Vec::new(),
            failures: Vec::new(),
            posts: Vec::new(),
        }
    })
}

pub(super) fn build_grouped_uid_commits(
    input: &InternalBatchInput<'_>,
    collected: CollectedBatchRecords,
) -> Vec<GroupedUidCommit> {
    let mut uid_order: Vec<String> = Vec::new();
    let mut by_uid: HashMap<String, GroupedUidCommit> = HashMap::new();

    for (uid, post_id) in input.seen_posts {
        let bucket = bucket_for_uid(&mut uid_order, &mut by_uid, uid);
        if !bucket.post_ids.contains(post_id) {
            bucket.post_ids.push(post_id.clone());
        }
    }
    for (uid, rec) in collected.record_uids.into_iter().zip(collected.records) {
        bucket_for_uid(&mut uid_order, &mut by_uid, &uid)
            .photos
            .push(rec);
    }
    for failure in collected.failures {
        let uid = failure.uid.clone();
        bucket_for_uid(&mut uid_order, &mut by_uid, &uid)
            .failures
            .push(failure);
    }
    for &(uid, post_recs) in input.post_records_by_uid {
        bucket_for_uid(&mut uid_order, &mut by_uid, uid)
            .posts
            .extend_from_slice(post_recs);
    }

    uid_order
        .into_iter()
        .filter_map(|uid| by_uid.remove(&uid))
        .collect()
}

pub(super) fn persist_grouped_commits(
    db: &SyncDatabase,
    album_name: &str,
    grouped: &[GroupedUidCommit],
) -> Result<Vec<(String, i64)>, SyncError> {
    if grouped.is_empty() {
        return Ok(Vec::new());
    }
    let failure_vecs: Vec<Vec<PhotoFailureParams<'_>>> = grouped
        .iter()
        .map(|g| {
            g.failures
                .iter()
                .map(OwnedPhotoFailure::as_params)
                .collect()
        })
        .collect();
    let commits: Vec<UidBatchCommit<'_>> = grouped
        .iter()
        .zip(failure_vecs.iter())
        .map(|(g, fails)| UidBatchCommit {
            uid: &g.uid,
            post_ids: &g.post_ids,
            photos: &g.photos,
            failures: fails,
            posts: &g.posts,
        })
        .collect();
    Ok(db.photos.record_album_batch_sync(album_name, &commits)?)
}

pub(super) fn collect_uid_upload_fail_counts(grouped: &[GroupedUidCommit]) -> UidUploadFailCounts {
    let mut uid_counts: UidUploadFailCounts = HashMap::with_capacity(grouped.len());
    for g in grouped {
        let up = g
            .photos
            .iter()
            .filter(|r| r.status == PhotoStatus::Uploaded)
            .count() as u64;
        let fail = g.failures.len() as u64;
        uid_counts.insert(g.uid.clone(), (up, fail));
    }
    uid_counts
}
