//! Album-scoped pending queue chunking and per-post caption assembly.

use std::collections::HashMap;

use w2g_core::logging::log_warn;
use w2g_db::records::PostMetadataRow;
use w2g_db::{DbError, PendingAttemptsByUid, SyncDatabase};

use crate::commit::caption_format::{
    DEFAULT_CAPTION_MAX_LENGTH, build_caption, format_posted_at, weibo_post_url,
};
use crate::discovery::candidate_from_pending;
use crate::models::{AlbumFilters, Candidate};
use crate::scheduler::state::AlbumRunState;

/// Build formatted captions keyed by `post_id` from `MetadataStore::get_post_metadata` rows.
#[must_use]
pub fn build_captions_by_post(
    uid: &str,
    raw_post_fields: &HashMap<String, PostMetadataRow>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (post_id, fields) in raw_post_fields {
        let formatted_time = format_posted_at(fields.posted_at.as_deref());
        let url = weibo_post_url(Some(uid), fields.bid.as_deref());
        let caption = build_caption(
            fields.content.as_deref(),
            formatted_time.as_deref(),
            fields.source.as_deref(),
            url.as_deref(),
            DEFAULT_CAPTION_MAX_LENGTH,
        );
        out.insert(post_id.clone(), caption);
    }
    out
}

/// Target number of photos packed into a single upload batch.
#[must_use]
pub fn photos_per_batch(filters: &AlbumFilters) -> usize {
    filters.photos_per_batch.max(1)
}

/// `(posts, candidates)` pair returned by [`next_album_pending_chunk`].
pub type PendingChunk = (Vec<(String, String)>, Vec<Candidate>);

/// Load formatted captions keyed by `(uid, post_id)` for a multi-UID post batch.
pub fn build_album_captions(
    db: &SyncDatabase,
    posts: &[(String, String)],
) -> Result<HashMap<(String, String), String>, DbError> {
    let mut by_uid: HashMap<&str, Vec<String>> = HashMap::new();
    for (uid, post_id) in posts {
        let entry = by_uid.entry(uid.as_str()).or_default();
        if !entry.contains(post_id) {
            entry.push(post_id.clone());
        }
    }
    let mut out = HashMap::new();
    for (uid, post_ids) in by_uid {
        let raw = db.metadata.get_post_metadata(uid, &post_ids)?;
        for (post_id, caption) in build_captions_by_post(uid, &raw) {
            out.insert((uid.to_owned(), post_id), caption);
        }
    }
    Ok(out)
}

/// Pop the next coalesced multi-UID pending post chunk for `state` fitting within `budget` photos.
pub fn next_album_pending_chunk_with_budget(
    db: &SyncDatabase,
    state: &mut AlbumRunState,
    budget: usize,
    attempts_by_uid: Option<&PendingAttemptsByUid>,
    scoped_run: bool,
) -> Result<Option<PendingChunk>, DbError> {
    let budget = budget.max(1);
    let chunk = db.discovery.collect_album_pending_chunk_filtered(
        state.album_num,
        budget,
        &[&state.attempted_posts, &state.in_flight_posts],
        attempts_by_uid,
        scoped_run.then_some(state.uids.as_slice()),
    )?;
    if chunk.is_empty() {
        return Ok(None);
    }

    let uid_rank_map: HashMap<&str, usize> = state
        .uids
        .iter()
        .enumerate()
        .map(|(rank, uid)| (uid.as_str(), rank))
        .collect();

    let chunk_posts: Vec<(String, String)> = chunk
        .iter()
        .map(|(post, _)| (post.uid.clone(), post.post_id.clone()))
        .collect();
    let captions = build_album_captions(db, &chunk_posts).unwrap_or_else(|err| {
        log_warn(
            "scheduler.queue",
            Some("album_captions_failed"),
            &[],
            &format!("Could not load post captions for a pending batch: {err}"),
        );
        HashMap::new()
    });

    let mut candidates = Vec::new();
    for (post, photos) in chunk {
        let uid_rank = uid_rank_map
            .get(post.uid.as_str())
            .copied()
            .unwrap_or(usize::MAX);
        let key = (post.uid.clone(), post.post_id.clone());
        state.in_flight_posts.insert(key.clone());
        state.attempted_posts.insert(key);

        for row in photos {
            // Absent or empty metadata stays `None` so the caption is retried, not marked applied.
            let caption = captions
                .get(&(post.uid.clone(), row.post_id.clone()))
                .filter(|caption| !caption.is_empty())
                .cloned();
            let cand =
                candidate_from_pending(&row, caption.as_deref()).with_uid(&post.uid, uid_rank);
            candidates.push(cand);
        }
    }

    Ok(if candidates.is_empty() {
        None
    } else {
        Some((chunk_posts, candidates))
    })
}

/// Pop the next coalesced multi-UID pending post chunk for `state` fitting within `photos_per_batch`.
pub fn next_album_pending_chunk(
    db: &SyncDatabase,
    state: &mut AlbumRunState,
) -> Option<PendingChunk> {
    let budget = photos_per_batch(&state.filters);
    // Compat/test wrapper: the streaming feeder uses the Result form so DB
    // errors become recorded aborts instead of a silent "no work".
    next_album_pending_chunk_with_budget(db, state, budget, None, false)
        .ok()
        .flatten()
}
