//! Conversions between parsed Weibo `Post`s, durable `state.sqlite3` `PendingPhoto` rows, and in-memory `Candidate`s.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration as ChronoDuration};
use w2g_core::datetime::parse_offset_datetime;
use w2g_core::logging::log_debug;
use w2g_core::models::PostStatus;
use w2g_core::sina_cdn::{photo_id, sina_url, to_weibo_size};
use w2g_db::records::{PendingPhoto, PostRecord};
use w2g_weibo::cdn::photo_ext;
use w2g_weibo::models::Post;

use crate::models::Candidate;

/// Capture post metadata for the `posts` table.
#[must_use]
pub fn post_record_from_post(post: &Post, status: PostStatus) -> PostRecord {
    let posted_at = post.created_at.as_ref().map(DateTime::to_rfc3339);
    let posted_ts = post
        .created_at
        .as_ref()
        .map(|dt| dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1e9);
    PostRecord {
        post_id: post.id.clone(),
        bid: if post.bid.is_empty() {
            None
        } else {
            Some(post.bid.clone())
        },
        posted_at,
        posted_ts,
        content: if post.text.is_empty() {
            None
        } else {
            Some(post.text.clone())
        },
        source: if post.source.is_empty() {
            None
        } else {
            Some(post.source.clone())
        },
        is_original: post.is_original,
        is_long_text: post.is_long_text,
        pic_count: post.pic_urls.len() as i64,
        live_count: post.live_photo_urls.len() as i64,
        status: Some(status),
    }
}

/// Collect unsynced photo candidates across valid posts, reversing intra-post timestamps
/// so `i01` appears newest under Google Photos' newest-first album view.
#[must_use]
pub fn collect_candidates(valid_posts: &[Post], seen_pids: &HashSet<String>) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut by_pid_idx: HashMap<String, usize> = HashMap::new();

    for post in valid_posts {
        let total_pics = post.pic_urls.len();
        for (idx0, raw_pic_url) in post.pic_urls.iter().enumerate() {
            let pic_idx = idx0 + 1;
            let large_url = to_weibo_size(raw_pic_url, "large");
            let pid = photo_id(&large_url);

            if seen_pids.contains(&pid) {
                log_debug(
                    "discovery.candidates",
                    None,
                    &[],
                    &format!("Photo {pid} already seen, skipping."),
                );
                continue;
            }

            if let Some(&existing_idx) = by_pid_idx.get(&pid) {
                if candidates[existing_idx].live_video_url.is_none()
                    && let Some(new_live) = post.live_photo_urls.get(&pid)
                {
                    candidates[existing_idx].live_video_url = Some(new_live.clone());
                }
                continue;
            }

            // Reverse timestamps inside a post so the first picture (i01) becomes the newest
            // and the last picture keeps the post time under Google Photos' newest-first view.
            let offset_seconds = (total_pics - pic_idx) as i64;
            let cand_created_at = post
                .created_at
                .map(|dt| dt + ChronoDuration::seconds(offset_seconds));

            let cand = Candidate::new(post.id.clone(), pid.clone(), large_url)
                .with_preview_url(to_weibo_size(raw_pic_url, "mw1024"))
                .with_position(pic_idx as i32, total_pics as i32)
                .with_created_at(cand_created_at)
                .with_live_video_url(post.live_photo_urls.get(&pid).cloned());
            by_pid_idx.insert(pid, candidates.len());
            candidates.push(cand);
        }
    }

    candidates
}

/// Convert screened-ready `Candidate`s into minimal `PendingPhoto` rows for the durable queue.
#[must_use]
pub fn pending_from_candidates(candidates: &[Candidate]) -> Vec<PendingPhoto> {
    candidates
        .iter()
        .map(|cand| PendingPhoto {
            pid: cand.pid.clone(),
            post_id: cand.post_id.clone(),
            taken_at: cand.created_at.as_ref().map(DateTime::to_rfc3339),
            pic_idx: cand.pic_idx,
            total_pics: cand.total_pics,
            ext: photo_ext(&cand.large_url),
            live_video_url: cand.live_video_url.clone(),
            taken_ts: cand.post_ts,
            attempts: cand.attempts,
            watch_add_only: cand.watch_add_only,
        })
        .collect()
}

/// Reconstruct a `Candidate` from a durable `PendingPhoto` row fetched from `state.sqlite3`.
#[must_use]
pub fn candidate_from_pending(row: &PendingPhoto, caption: Option<&str>) -> Candidate {
    let large_url = sina_url(&row.pid, &row.ext, "large");
    let preview_url = sina_url(&row.pid, &row.ext, "mw1024");
    let mut candidate = Candidate::new(row.post_id.clone(), row.pid.clone(), large_url)
        .with_preview_url(preview_url)
        .with_position(row.pic_idx, row.total_pics)
        .with_created_at(row.taken_at.as_deref().and_then(parse_offset_datetime))
        .with_post_ts(row.taken_ts)
        .with_live_video_url(row.live_video_url.clone())
        .with_attempts(row.attempts)
        .with_caption(
            caption
                .filter(|_| !row.watch_add_only)
                .map(ToOwned::to_owned),
        );
    candidate.watch_add_only = row.watch_add_only;
    candidate
}

/// Build `PendingPhoto` records directly from parsed posts when discovering pages.
#[must_use]
pub fn pending_from_post(post: &Post) -> Vec<PendingPhoto> {
    let candidates = collect_candidates(std::slice::from_ref(post), &HashSet::new());
    pending_from_candidates(&candidates)
}
