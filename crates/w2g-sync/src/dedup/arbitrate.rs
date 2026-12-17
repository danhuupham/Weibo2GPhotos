//! Cross-batch and deterministic intra-batch pHash collision arbitration.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use w2g_core::logging::{log_info, log_warn};
use w2g_db::core::SyncDatabase;
use w2g_db::records::UploadedPhotoMatch;
use w2g_media::phash_index::{AlbumHashIndex, Reservation, UidPidKey, hamming_distance};
use w2g_media::quality::{PhotoQuality, QUALITY_MARGIN_PCT, select_best_copy};

use crate::models::{Candidate, DisplacedPhoto, ScreenOutcome};
use crate::screen::candidate::ProcessedCandidate;

/// Candidate-specific inputs for pHash collision arbitration.
#[derive(Debug)]
pub struct CollisionProbe<'a> {
    pub cand: &'a Candidate,
    pub cand_uid: &'a str,
    pub phash_int: u64,
    pub cand_quality: &'a PhotoQuality,
    pub matched_hashes: &'a [u64],
}

/// Album-scoped context and in-flight batch state for pHash collision arbitration.
pub struct AlbumCollisionCtx<'a> {
    pub db: &'a SyncDatabase,
    pub album_name: &'a str,
    pub scoped_run: bool,
    pub album_uids: &'a [String],
    pub hash_index: &'a AlbumHashIndex,
    pub batch_qualities: Option<&'a HashMap<UidPidKey, PhotoQuality>>,
    pub batch_in_flight: Option<&'a HashSet<UidPidKey>>,
    pub stop_flag: Option<&'a AtomicBool>,
}

impl fmt::Debug for AlbumCollisionCtx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlbumCollisionCtx")
            .field("album_name", &self.album_name)
            .field("album_uids", &self.album_uids)
            .field("hash_index", &self.hash_index)
            .finish_non_exhaustive()
    }
}

/// Result of arbitrating a pHash collision against uploaded album photos and same-batch peers.
#[derive(Debug)]
pub struct DisplacementDecision {
    pub accepted: bool,
    pub missing_dedup_key: bool,
    pub reservation: Option<Reservation>,
    pub displaced: Vec<DisplacedPhoto>,
    pub displaced_batch_keys: Vec<UidPidKey>,
}

impl DisplacementDecision {
    const fn rejected() -> Self {
        Self {
            accepted: false,
            missing_dedup_key: false,
            reservation: None,
            displaced: Vec::new(),
            displaced_batch_keys: Vec::new(),
        }
    }

    const fn rejected_missing_dedup() -> Self {
        Self {
            accepted: false,
            missing_dedup_key: true,
            reservation: None,
            displaced: Vec::new(),
            displaced_batch_keys: Vec::new(),
        }
    }
}

struct CollisionCompetitors {
    candidates_to_beat: Vec<PhotoQuality>,
    replaceable_keys: HashSet<UidPidKey>,
    displaced_items: Vec<DisplacedPhoto>,
    displaced_batch_keys: Vec<UidPidKey>,
    saw_missing_dedup: bool,
}

fn reserve_uncontested(
    probe: &CollisionProbe<'_>,
    ctx: &AlbumCollisionCtx<'_>,
) -> DisplacementDecision {
    let reservation =
        ctx.hash_index
            .reserve(&probe.cand.pid, Some(probe.phash_int), Some(probe.cand_uid));
    let accepted = !reservation.duplicate;
    DisplacementDecision {
        accepted,
        missing_dedup_key: false,
        reservation: accepted.then_some(reservation),
        displaced: Vec::new(),
        displaced_batch_keys: Vec::new(),
    }
}

fn collect_collision_competitors(
    colliding_keys: &HashSet<UidPidKey>,
    exclude: &UidPidKey,
    uploaded_rows: &[UploadedPhotoMatch],
    ctx: &AlbumCollisionCtx<'_>,
) -> Option<CollisionCompetitors> {
    let mut uploaded_by_key: HashMap<UidPidKey, &UploadedPhotoMatch> = HashMap::new();
    for row in uploaded_rows {
        uploaded_by_key.insert((Some(row.uid.clone()), row.pid.clone()), row);
    }

    let mut competitors = CollisionCompetitors {
        candidates_to_beat: Vec::new(),
        replaceable_keys: HashSet::new(),
        displaced_items: Vec::new(),
        displaced_batch_keys: Vec::new(),
        saw_missing_dedup: false,
    };

    for key in colliding_keys {
        if key == exclude {
            continue;
        }
        if let Some(u) = uploaded_by_key.get(key) {
            let uid_rank = ctx.album_uids.iter().position(|id| id == &u.uid);
            // A scoped run can detect a sibling's copy without permission to replace it.
            if ctx.scoped_run && uid_rank.is_none() {
                return None;
            }
            let uid_rank = uid_rank.unwrap_or(usize::MAX);
            competitors.candidates_to_beat.push(PhotoQuality {
                uid: u.uid.clone(),
                pid: u.pid.clone(),
                live_embedded: u.live_embedded,
                width: u.width.and_then(|v| u32::try_from(v).ok()),
                height: u.height.and_then(|v| u32::try_from(v).ok()),
                final_bytes: u.final_bytes.and_then(|v| u64::try_from(v).ok()),
                live_bytes: u.live_bytes.and_then(|v| u64::try_from(v).ok()),
                uid_rank,
                posted_ts: u.posted_ts,
                pic_idx: usize::try_from(u.pic_idx.max(1)).unwrap_or(1),
            });
            competitors.replaceable_keys.insert(key.clone());
            let Some(ref dedup_key) = u.dedup_key else {
                competitors.saw_missing_dedup = true;
                continue;
            };
            if dedup_key.is_empty() || u.media_key.is_empty() {
                competitors.saw_missing_dedup = true;
                continue;
            }
            competitors.displaced_items.push(DisplacedPhoto {
                uid: u.uid.clone(),
                pid: u.pid.clone(),
                dedup_key: dedup_key.clone(),
                media_key: u.media_key.clone(),
            });
        } else if let Some(batch_map) = ctx.batch_qualities
            && let Some(other_q) = batch_map.get(key)
        {
            competitors.candidates_to_beat.push(other_q.clone());
            competitors.replaceable_keys.insert(key.clone());
            competitors.displaced_batch_keys.push(key.clone());
        } else {
            return None;
        }
    }
    Some(competitors)
}

/// Arbitrate a pHash match against committed (and optional same-batch in-flight) photos.
///
/// The candidate must beat *every* colliding photo that can be resolved; otherwise it is
/// rejected as a duplicate without claiming any reservation.
#[must_use]
pub fn resolve_displaced_photos(
    probe: &CollisionProbe<'_>,
    ctx: &AlbumCollisionCtx<'_>,
) -> DisplacementDecision {
    let exclude: UidPidKey = (Some(probe.cand_uid.to_owned()), probe.cand.pid.clone());

    if !ctx.hash_index.wait_until_settled(
        probe.matched_hashes,
        ctx.stop_flag,
        Duration::from_millis(250),
        |key| key == &exclude || ctx.batch_in_flight.is_some_and(|keys| keys.contains(key)),
    ) {
        return DisplacementDecision::rejected();
    }

    let fresh_hashes = ctx
        .hash_index
        .find_duplicates(Some(probe.phash_int), Some(probe.cand_uid));
    if fresh_hashes.is_empty() {
        return reserve_uncontested(probe, ctx);
    }

    let colliding_keys =
        ctx.hash_index
            .colliding_keys_for(probe.phash_int, Some(probe.cand_uid), &fresh_hashes);
    let uploaded_rows = match ctx
        .db
        .albums
        .find_uploaded_photos_by_phashes(ctx.album_name, &fresh_hashes)
    {
        Ok(rows) => rows,
        Err(err) => {
            log_warn(
                "dedup.arbitrate",
                None,
                &[],
                &format!(
                    "Failed to query uploaded matches in {}: {err}",
                    ctx.album_name
                ),
            );
            return DisplacementDecision::rejected();
        }
    };

    let Some(competitors) =
        collect_collision_competitors(&colliding_keys, &exclude, &uploaded_rows, ctx)
    else {
        return DisplacementDecision::rejected();
    };
    if competitors.candidates_to_beat.is_empty() {
        return reserve_uncontested(probe, ctx);
    }
    if probe.cand.watch_add_only {
        return DisplacementDecision::rejected();
    }

    let mut all_copies: Vec<&PhotoQuality> =
        Vec::with_capacity(1 + competitors.candidates_to_beat.len());
    all_copies.push(probe.cand_quality);
    for other in &competitors.candidates_to_beat {
        all_copies.push(other);
    }
    let best = select_best_copy(&all_copies).unwrap_or(probe.cand_quality);
    if best.uid != probe.cand_quality.uid || best.pid != probe.cand_quality.pid {
        return DisplacementDecision::rejected();
    }
    if competitors.saw_missing_dedup {
        return DisplacementDecision::rejected_missing_dedup();
    }

    let reservation = ctx.hash_index.claim(
        &probe.cand.pid,
        probe.phash_int,
        Some(probe.cand_uid),
        Some(&competitors.replaceable_keys),
    );
    if reservation.duplicate {
        return DisplacementDecision::rejected();
    }

    if !competitors.displaced_items.is_empty() {
        let losers: Vec<String> = competitors
            .displaced_items
            .iter()
            .map(|d| format!("{}:{}", d.uid, d.pid))
            .collect();
        log_info(
            "dedup.arbitrate",
            None,
            &[],
            &format!(
                "Higher-quality {}:{} displaces {} in album '{}'.",
                probe.cand_uid,
                probe.cand.pid,
                losers.join(", "),
                ctx.album_name,
            ),
        );
    }

    DisplacementDecision {
        accepted: true,
        missing_dedup_key: false,
        reservation: Some(reservation),
        displaced: competitors.displaced_items,
        displaced_batch_keys: competitors.displaced_batch_keys,
    }
}

fn uploaded_row_pixels(row: &UploadedPhotoMatch) -> Option<u128> {
    let w = row
        .width
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)?;
    let h = row
        .height
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)?;
    Some(u128::from(w) * u128::from(h))
}

/// Return `true` when `cand` is guaranteed to lose pHash arbitration against already-committed
/// uploaded photos in `ctx.album_name`, allowing `/large` and Live Photo `.mov` fetches to be skipped.
///
/// Only short-circuits when every colliding key resolves to a committed `uploaded` photo row
/// (no unresolved in-flight uncertainty) and either:
/// - a committed photo has `live_embedded == true` while `cand.live_video_url` is `None`, or
/// - every Tier-1 survivor has positive dimensions and the highest pixel count exceeds `cand`
///   strictly beyond `QUALITY_MARGIN_PCT` (`cand_px * (100 + margin) < existing_px * 100`).
#[must_use]
pub fn is_guaranteed_losing_duplicate(
    cand: &Candidate,
    cand_uid: &str,
    phash_int: u64,
    cand_orig_dims: (u32, u32),
    ctx: &AlbumCollisionCtx<'_>,
) -> bool {
    let cand_px = u128::from(cand_orig_dims.0) * u128::from(cand_orig_dims.1);
    if cand_px == 0 {
        return false;
    }
    let fresh_hashes = ctx
        .hash_index
        .find_duplicates(Some(phash_int), Some(cand_uid));
    if fresh_hashes.is_empty() {
        return false;
    }
    let colliding_keys =
        ctx.hash_index
            .colliding_keys_for(phash_int, Some(cand_uid), &fresh_hashes);
    let Ok(uploaded_rows) = ctx
        .db
        .albums
        .find_uploaded_photos_by_phashes(ctx.album_name, &fresh_hashes)
    else {
        return false;
    };
    let uploaded_by_key: HashMap<UidPidKey, &UploadedPhotoMatch> = uploaded_rows
        .iter()
        .map(|row| ((Some(row.uid.clone()), row.pid.clone()), row))
        .collect();
    let exclude: UidPidKey = (Some(cand_uid.to_owned()), cand.pid.clone());
    let cand_has_live = cand.live_video_url.is_some();

    let mut committed = Vec::new();
    for key in &colliding_keys {
        if key == &exclude {
            continue;
        }
        let Some(&row) = uploaded_by_key.get(key) else {
            return false;
        };
        if row.live_embedded && !cand_has_live {
            return true;
        }
        committed.push(row);
    }
    if committed.is_empty() {
        return false;
    }

    let tier1_competitors: Vec<&UploadedPhotoMatch> = if cand_has_live {
        committed
            .into_iter()
            .filter(|row| row.live_embedded)
            .collect()
    } else {
        committed
    };
    if tier1_competitors.is_empty() {
        return false;
    }

    let mut max_existing_px = 0u128;
    for row in tier1_competitors {
        let Some(px) = uploaded_row_pixels(row) else {
            return false;
        };
        max_existing_px = max_existing_px.max(px);
    }
    cand_px * (100 + u128::from(QUALITY_MARGIN_PCT)) < max_existing_px * 100
}

fn mark_rejected_and_release(
    item: &mut ProcessedCandidate,
    status: ScreenOutcome,
    error: Option<String>,
) {
    if let Some(mut res) = item.reservation.take() {
        res.release();
    }
    item.result.status = status;
    item.result.error = error;
    item.result.data = None;
    item.result.displaced.clear();
    item.deferred_matches.clear();
}

struct BatchArbitrationState {
    batch_qualities: HashMap<UidPidKey, PhotoQuality>,
    batch_in_flight: HashSet<UidPidKey>,
    key_to_idx: HashMap<UidPidKey, usize>,
}

fn resolve_deferred_collisions(
    processed: &mut [ProcessedCandidate],
    state: &mut BatchArbitrationState,
    hash_index: &AlbumHashIndex,
    album_name: &str,
    album_uids: &[String],
    db: &SyncDatabase,
    stop_flag: Option<&AtomicBool>,
) {
    for i in 0..processed.len() {
        if processed[i].result.status != ScreenOutcome::Matched
            || processed[i].deferred_matches.is_empty()
        {
            continue;
        }
        let Some(h) = processed[i].phash_u64 else {
            continue;
        };
        let Some(q) = processed[i].quality.clone() else {
            continue;
        };
        let deferred = std::mem::take(&mut processed[i].deferred_matches);
        let cand_uid = q.uid.clone();
        let cand_key: UidPidKey = (Some(cand_uid.clone()), q.pid.clone());

        let decision = {
            let probe = CollisionProbe {
                cand: &processed[i].result.cand,
                cand_uid: &cand_uid,
                phash_int: h,
                cand_quality: &q,
                matched_hashes: &deferred,
            };
            let ctx = AlbumCollisionCtx {
                db,
                album_name,
                // The stand-alone batch helper is unscoped; scoped sync uses streaming arbitration.
                scoped_run: false,
                album_uids,
                hash_index,
                batch_qualities: Some(&state.batch_qualities),
                batch_in_flight: Some(&state.batch_in_flight),
                stop_flag,
            };
            resolve_displaced_photos(&probe, &ctx)
        };

        if !decision.accepted {
            if decision.missing_dedup_key {
                mark_rejected_and_release(
                    &mut processed[i],
                    ScreenOutcome::Failed,
                    Some("Uploaded duplicate missing dedup_key; waiting for backfill".to_owned()),
                );
            } else {
                mark_rejected_and_release(&mut processed[i], ScreenOutcome::Duplicate, None);
            }
            continue;
        }

        processed[i].reservation = decision.reservation;
        processed[i].result.displaced = decision.displaced;
        if processed[i].reservation.is_some() {
            state.batch_in_flight.insert(cand_key);
        }

        for loser_key in decision.displaced_batch_keys {
            state.batch_in_flight.remove(&loser_key);
            if let Some(&loser_idx) = state.key_to_idx.get(&loser_key)
                && loser_idx != i
            {
                mark_rejected_and_release(
                    &mut processed[loser_idx],
                    ScreenOutcome::Duplicate,
                    None,
                );
            }
        }
    }
}

fn dedup_active_batch_matches(
    processed: &mut [ProcessedCandidate],
    hash_index: &AlbumHashIndex,
    uid: &str,
) {
    let mut active_indices: Vec<usize> = processed
        .iter()
        .enumerate()
        .filter(|(_, p)| p.result.status == ScreenOutcome::Matched && p.phash_u64.is_some())
        .map(|(i, _)| i)
        .collect();
    active_indices.sort_by_key(|&i| processed[i].result.cand.pid.clone());

    let mut dropped: HashSet<usize> = HashSet::new();
    for a_pos in 0..active_indices.len() {
        let i = active_indices[a_pos];
        if dropped.contains(&i) {
            continue;
        }
        let Some(h_i) = processed[i].phash_u64 else {
            continue;
        };
        let uid_i = processed[i].quality.as_ref().map_or_else(
            || {
                let u = processed[i].result.cand.uid.as_str();
                if u.is_empty() { uid } else { u }
            },
            |q| q.uid.as_str(),
        );
        let mut group = vec![i];
        for &j in &active_indices[a_pos + 1..] {
            if dropped.contains(&j) {
                continue;
            }
            let uid_j = processed[j].quality.as_ref().map_or_else(
                || {
                    let u = processed[j].result.cand.uid.as_str();
                    if u.is_empty() { uid } else { u }
                },
                |q| q.uid.as_str(),
            );
            let limit = if uid_i == uid_j {
                hash_index.same_uid_limit_for(Some(uid_i))
            } else {
                hash_index.same_uid_limit_for(None)
            };
            if let Some(h_j) = processed[j].phash_u64
                && hamming_distance(h_i, h_j) <= limit
            {
                group.push(j);
            }
        }
        if group.len() <= 1 {
            continue;
        }
        if !group.iter().all(|&idx| processed[idx].quality.is_some()) {
            continue;
        }
        let ordinary_exists = group
            .iter()
            .any(|&idx| !processed[idx].result.cand.watch_add_only);
        let qualities: Vec<&PhotoQuality> = group
            .iter()
            .filter(|&&idx| !ordinary_exists || !processed[idx].result.cand.watch_add_only)
            .filter_map(|&idx| processed[idx].quality.as_ref())
            .collect();
        let Some(winner) = select_best_copy(&qualities) else {
            continue;
        };
        let winner_photo_id = winner.pid.clone();
        let winner_owner_uid = winner.uid.clone();
        for &idx in &group {
            let p = &processed[idx];
            let p_uid = p.quality.as_ref().map_or_else(
                || {
                    let u = p.result.cand.uid.as_str();
                    if u.is_empty() { uid } else { u }
                },
                |q| q.uid.as_str(),
            );
            if p.result.cand.pid != winner_photo_id || p_uid != winner_owner_uid {
                dropped.insert(idx);
            }
        }
    }

    for idx in dropped {
        mark_rejected_and_release(&mut processed[idx], ScreenOutcome::Duplicate, None);
    }
}

/// Arbitrate duplicates among candidates screened inside the same batch deterministically.
///
/// Callers must serialize per-album invocations behind the album's prepare lock so
/// cross-batch settlement and intra-batch arbitration preserve strict album ordering.
pub fn arbitrate_batch_matches(
    processed: &mut [ProcessedCandidate],
    hash_index: &AlbumHashIndex,
    uid: &str,
    album_name: &str,
    album_uids: &[String],
    db: &SyncDatabase,
    stop_flag: Option<&AtomicBool>,
) {
    let mut state = BatchArbitrationState {
        batch_qualities: HashMap::new(),
        batch_in_flight: HashSet::new(),
        key_to_idx: HashMap::new(),
    };

    for (idx, item) in processed.iter().enumerate() {
        if item.result.status == ScreenOutcome::Matched
            && let Some(ref q) = item.quality
        {
            let key = (Some(q.uid.clone()), q.pid.clone());
            state.batch_qualities.insert(key.clone(), q.clone());
            state.key_to_idx.insert(key.clone(), idx);
            if item.reservation.is_some() {
                state.batch_in_flight.insert(key);
            }
        }
    }

    resolve_deferred_collisions(
        processed, &mut state, hash_index, album_name, album_uids, db, stop_flag,
    );
    dedup_active_batch_matches(processed, hash_index, uid);
}
