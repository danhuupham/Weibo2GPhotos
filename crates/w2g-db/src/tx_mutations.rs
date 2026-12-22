//! Shared SQL mutation helpers: upserts with equality short-circuit and
//! batch staging/merge logic.
//!
//! Secondary indexes and aggregate counters need no maintenance here: SQLite
//! maintains indexes transactionally, and counters are computed aggregates.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use w2g_core::models::{CaptionStatus, PhotoStatus, PostStatus};

use crate::error::DbError;
use crate::records::{PendingPhoto, PhotoRecord, PostRecord};
use crate::rows::{
    StoredPhoto, StoredPost, StoredUser, get_photo, get_post, get_user, insert_photo, insert_post,
    insert_user, query_one,
};
use crate::schema::{META_NEXT_ALBUM_NUM, META_NEXT_RUN_ID};
use crate::values::{normalize_ext, now_local_rfc3339, now_utc_sql, resolve_ts};

/// Normalize an upload key: an empty string counts as absent.
fn nonempty_key(key: Option<String>) -> Option<String> {
    key.filter(|k| !k.is_empty())
}

/// Merge one upload key: an explicit `Pending` record replaces the stored key
/// outright (`None` clears it); other statuses keep the stored key as fallback.
fn merged_upload_key(
    incoming: Option<String>,
    previous: Option<String>,
    explicit: bool,
) -> Option<String> {
    let incoming = nonempty_key(incoming);
    if explicit {
        incoming
    } else {
        incoming.or_else(|| nonempty_key(previous))
    }
}

/// Deduplicate IDs, drop empty strings, and preserve first-occurrence order.
#[must_use]
pub(crate) fn unique_ids(values: &[impl AsRef<str>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for val in values {
        let s = val.as_ref();
        if !s.is_empty() && seen.insert(s.to_owned()) {
            out.push(s.to_owned());
        }
    }
    out
}

/// Read an integer meta value.
pub(crate) fn get_meta_i64(conn: &Connection, key: &str) -> Result<Option<i64>, DbError> {
    query_one(
        conn,
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| {
            let text: String = row.get(0)?;
            Ok(text.trim().parse::<i64>().ok())
        },
    )
    .map(Option::flatten)
}

/// Strict variant of [`get_meta_i64`] for ID allocators: a present but
/// unparseable value is corruption, never a silent reset to `None`.
/// (Feed watermarks keep the lenient reader: corrupt means rescan, which
/// is safe there; a reused album/run id would overwrite live rows.)
pub(crate) fn get_meta_i64_strict(conn: &Connection, key: &str) -> Result<Option<i64>, DbError> {
    query_one(
        conn,
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| {
            let text: String = row.get(0)?;
            text.trim().parse::<i64>().map(Some).map_err(|err| {
                DbError::Corrupt(format!("meta {key} is not an integer ({text:?}): {err}"))
            })
        },
    )
    .map(Option::flatten)
}

/// Write an integer meta value.
pub(crate) fn set_meta_i64(conn: &Connection, key: &str, value: i64) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value.to_string()],
    )?;
    Ok(())
}

/// Allocate the next monotonic `u32` album surrogate ID from meta.
/// Never reuses an existing `album_num` even if the counter was lowered.
pub(crate) fn allocate_album_num(conn: &Connection) -> Result<u32, DbError> {
    let meta_next = get_meta_i64_strict(conn, META_NEXT_ALBUM_NUM)?.unwrap_or(1);
    let max_existing: i64 = conn.query_row(
        "SELECT COALESCE(MAX(album_num), 0) FROM albums",
        [],
        |row| row.get(0),
    )?;
    let raw_next = meta_next.max(1).max(max_existing + 1);
    let album_num = u32::try_from(raw_next)
        .map_err(|err| DbError::Corrupt(format!("album_num overflow ({raw_next}): {err}")))?;
    set_meta_i64(conn, META_NEXT_ALBUM_NUM, i64::from(album_num) + 1)?;
    Ok(album_num)
}

/// Allocate the next monotonic sync-run ID from meta.
/// Never reuses an existing `run_id` even if the counter was lowered.
pub(crate) fn allocate_run_id(conn: &Connection) -> Result<i64, DbError> {
    let meta_next = get_meta_i64_strict(conn, META_NEXT_RUN_ID)?.unwrap_or(1);
    let max_existing: i64 = conn.query_row(
        "SELECT COALESCE(MAX(run_id), 0) FROM sync_runs",
        [],
        |row| row.get(0),
    )?;
    let next = meta_next.max(1).max(max_existing + 1);
    set_meta_i64(conn, META_NEXT_RUN_ID, next + 1)?;
    Ok(next)
}

/// Insert or update a post row; identical rows are not rewritten.
pub(crate) fn put_post(
    conn: &Connection,
    uid: &str,
    post_id: &str,
    post: &StoredPost,
) -> Result<(), DbError> {
    if get_post(conn, uid, post_id)?.as_ref() == Some(post) {
        return Ok(());
    }
    insert_post(conn, uid, post_id, post)
}

/// Insert or update a photo row; identical rows are not rewritten.
pub(crate) fn put_photo(
    conn: &Connection,
    uid: &str,
    pid: &str,
    photo: &StoredPhoto,
) -> Result<(), DbError> {
    let previous = get_photo(conn, uid, pid)?;
    if previous.as_ref() == Some(photo) {
        return Ok(());
    }
    let untouched = |row: &StoredPhoto| row.status == PhotoStatus::Pending && row.attempts == 0;
    if previous.is_some_and(|old| untouched(&old) != untouched(photo)) {
        // Settling consumes eligibility; manually requeuing an older terminal row must not restore it.
        crate::watch_rechecks::forget_first_attempt(conn, uid, pid)?;
    }
    insert_photo(conn, uid, pid, photo)
}

/// Ensure a `users` entry exists and touch `updated_at`.
pub(crate) fn ensure_user(conn: &Connection, uid: &str) -> Result<(), DbError> {
    let now = now_utc_sql();
    let mut user = get_user(conn, uid)?.unwrap_or_else(|| StoredUser::new_with_now(&now));
    user.updated_at = now;
    insert_user(conn, uid, &user)
}

/// Insert unknown posts of one account as `Pending`.
pub(crate) fn ensure_posts(
    conn: &Connection,
    uid: &str,
    post_ids: &[impl AsRef<str>],
) -> Result<(), DbError> {
    let ids = unique_ids(post_ids);
    if ids.is_empty() {
        return Ok(());
    }
    let now = now_utc_sql();
    for post_id in ids {
        if get_post(conn, uid, &post_id)?.is_none() {
            put_post(conn, uid, &post_id, &StoredPost::new_pending(&now))?;
        }
    }
    Ok(())
}

/// Insert unknown photos of one account as `Pending`, returning the count of newly inserted rows.
pub(crate) fn ensure_photos(
    conn: &Connection,
    uid: &str,
    photos: &[PendingPhoto],
) -> Result<usize, DbError> {
    if photos.is_empty() {
        return Ok(0);
    }
    let now = now_utc_sql();
    let mut inserted = 0_usize;
    for photo in photos {
        if get_photo(conn, uid, &photo.pid)?.is_some() {
            continue;
        }
        let stored = StoredPhoto {
            post_id: photo.post_id.clone(),
            pic_idx: i64::from(photo.pic_idx),
            total_pics: i64::from(photo.total_pics),
            ext: normalize_ext(Some(&photo.ext)),
            status: PhotoStatus::Pending,
            taken_at: photo.taken_at.clone(),
            taken_ts: resolve_ts(photo.taken_ts, photo.taken_at.as_deref()),
            discovered_at: now.clone(),
            processed_at: None,
            uploaded_at: None,
            attempts: 0,
            last_error: None,
            phash: None,
            width: None,
            height: None,
            face_count: None,
            face_confidence: None,
            face_box_norm: None,
            photo_score: 0.0,
            live_video_url: photo.live_video_url.clone(),
            live_embedded: false,
            live_bytes: None,
            final_bytes: None,
            screen_version: None,
            mux_version: None,
            media_key: None,
            filename: None,
            dedup_key: None,
            caption_status: CaptionStatus::Pending,
            caption_attempts: 0,
            is_favorite: false,
            updated_at: now.clone(),
        };
        put_photo(conn, uid, &photo.pid, &stored)?;
        inserted += 1;
    }
    Ok(inserted)
}

/// Upsert post metadata, preserving existing values on conflict.
pub(crate) fn upsert_posts(
    conn: &Connection,
    uid: &str,
    posts: &[PostRecord],
) -> Result<(), DbError> {
    if posts.is_empty() {
        return Ok(());
    }
    let now = now_utc_sql();
    for post in posts {
        let posted_ts = resolve_ts(post.posted_ts, post.posted_at.as_deref());
        let existing = get_post(conn, uid, &post.post_id)?;
        let next = if let Some(prev) = existing {
            StoredPost {
                bid: post.bid.clone().or(prev.bid),
                posted_at: post.posted_at.clone().or(prev.posted_at),
                posted_ts: posted_ts.or(prev.posted_ts),
                content: post
                    .content
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or(prev.content),
                source: post
                    .source
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or(prev.source),
                is_original: post.is_original,
                is_long_text: post.is_long_text,
                pic_count: post.pic_count.max(prev.pic_count),
                live_count: post.live_count.max(prev.live_count),
                status: prev.status,
                attempts: prev.attempts,
                last_error: prev.last_error,
                discovered_at: prev.discovered_at,
                updated_at: now.clone(),
            }
        } else {
            StoredPost {
                bid: post.bid.clone(),
                posted_at: post.posted_at.clone(),
                posted_ts,
                content: post.content.clone(),
                source: post.source.clone(),
                is_original: post.is_original,
                is_long_text: post.is_long_text,
                pic_count: post.pic_count,
                live_count: post.live_count,
                status: post.status.unwrap_or(PostStatus::Pending),
                attempts: 0,
                last_error: None,
                discovered_at: now.clone(),
                updated_at: now.clone(),
            }
        };
        put_post(conn, uid, &post.post_id, &next)?;
    }
    Ok(())
}

fn new_stored_photo_from_record(
    photo: &PhotoRecord,
    pic_idx: i64,
    total_pics: i64,
    ext: String,
    taken_ts: Option<f64>,
    incoming_processed: Option<String>,
    incoming_uploaded: Option<String>,
    incoming_caption: CaptionStatus,
    now_utc: &str,
) -> StoredPhoto {
    StoredPhoto {
        post_id: photo.post_id.clone(),
        pic_idx,
        total_pics,
        ext,
        status: photo.status,
        taken_at: photo.taken_at.clone(),
        taken_ts,
        discovered_at: now_utc.to_owned(),
        processed_at: incoming_processed,
        uploaded_at: incoming_uploaded,
        attempts: i64::from(photo.status == PhotoStatus::Failed),
        last_error: photo.last_error.clone(),
        phash: photo.phash,
        width: photo.width,
        height: photo.height,
        face_count: photo.face_count,
        face_confidence: photo.face_confidence,
        face_box_norm: photo.face_box_norm,
        photo_score: photo.photo_score,
        live_video_url: photo.live_video_url.clone(),
        live_embedded: photo.live_embedded,
        live_bytes: photo.live_bytes,
        final_bytes: photo.final_bytes,
        screen_version: photo.screen_version,
        mux_version: photo.mux_version,
        media_key: nonempty_key(photo.media_key.clone()),
        filename: photo.filename.clone(),
        dedup_key: nonempty_key(photo.dedup_key.clone()),
        caption_status: incoming_caption,
        caption_attempts: 0,
        is_favorite: false,
        updated_at: now_utc.to_owned(),
    }
}

fn merge_photo_record(
    prev: Option<StoredPhoto>,
    photo: &PhotoRecord,
    now_utc: &str,
    now_local: &str,
) -> StoredPhoto {
    let taken_ts = resolve_ts(photo.taken_ts, photo.taken_at.as_deref());
    let incoming_processed = photo.status.is_terminal().then(|| now_local.to_owned());
    let incoming_uploaded = if photo.status == PhotoStatus::Uploaded {
        incoming_processed.clone()
    } else {
        None
    };
    let incoming_caption = if photo.status == PhotoStatus::Uploaded {
        photo.caption_status
    } else {
        CaptionStatus::Pending
    };
    let pic_idx = i64::from(if photo.pic_idx == 0 { 1 } else { photo.pic_idx });
    let total_pics = i64::from(if photo.total_pics == 0 {
        1
    } else {
        photo.total_pics
    });
    let ext = normalize_ext(Some(&photo.ext));

    let Some(old) = prev else {
        return new_stored_photo_from_record(
            photo,
            pic_idx,
            total_pics,
            ext,
            taken_ts,
            incoming_processed,
            incoming_uploaded,
            incoming_caption,
            now_utc,
        );
    };

    let final_status = if old.status == PhotoStatus::Uploaded {
        PhotoStatus::Uploaded
    } else {
        photo.status
    };
    let final_caption = if (old.status == PhotoStatus::Uploaded
        && old.caption_status == CaptionStatus::Applied)
        || (photo.status == PhotoStatus::Uploaded && incoming_caption == CaptionStatus::Applied)
    {
        CaptionStatus::Applied
    } else if photo.status != PhotoStatus::Uploaded {
        CaptionStatus::Pending
    } else if incoming_caption != CaptionStatus::Pending {
        incoming_caption
    } else {
        old.caption_status
    };

    let attempts = if final_status == PhotoStatus::Failed && old.status != PhotoStatus::Failed {
        old.attempts + 1
    } else {
        old.attempts
    };

    StoredPhoto {
        post_id: photo.post_id.clone(),
        pic_idx,
        total_pics,
        ext: if ext.is_empty() { old.ext } else { ext },
        status: final_status,
        taken_at: photo.taken_at.clone().or(old.taken_at),
        taken_ts: taken_ts.or(old.taken_ts),
        discovered_at: old.discovered_at,
        processed_at: incoming_processed.or(old.processed_at),
        uploaded_at: incoming_uploaded.or(old.uploaded_at),
        attempts,
        last_error: if old.status == PhotoStatus::Uploaded {
            photo.last_error.clone().or(old.last_error)
        } else {
            photo.last_error.clone()
        },
        phash: photo.phash.or(old.phash),
        width: photo.width.or(old.width),
        height: photo.height.or(old.height),
        face_count: photo.face_count.or(old.face_count),
        face_confidence: photo.face_confidence.or(old.face_confidence),
        face_box_norm: if photo.face_count.is_some() || photo.screen_version.is_some() {
            photo.face_box_norm
        } else {
            photo.face_box_norm.or(old.face_box_norm)
        },
        photo_score: if photo.photo_score > 0.0 {
            photo.photo_score
        } else {
            old.photo_score
        },
        live_video_url: photo.live_video_url.clone().or(old.live_video_url),
        live_embedded: old.live_embedded || photo.live_embedded,
        live_bytes: photo.live_bytes.or(old.live_bytes),
        final_bytes: photo.final_bytes.or(old.final_bytes),
        screen_version: photo.screen_version.or(old.screen_version),
        mux_version: photo.mux_version.or(old.mux_version),
        media_key: merged_upload_key(
            photo.media_key.clone(),
            old.media_key,
            final_status == PhotoStatus::Pending,
        ),
        filename: photo.filename.clone().or(old.filename),
        dedup_key: merged_upload_key(
            photo.dedup_key.clone(),
            old.dedup_key,
            final_status == PhotoStatus::Pending,
        ),
        caption_status: final_caption,
        caption_attempts: old.caption_attempts,
        is_favorite: old.is_favorite,
        updated_at: now_utc.to_owned(),
    }
}

/// Write photo results of one batch, preserving existing uploaded state on conflict.
pub(crate) fn upsert_photos(
    conn: &Connection,
    uid: &str,
    photos: &[PhotoRecord],
) -> Result<(), DbError> {
    if photos.is_empty() {
        return Ok(());
    }
    let now_utc = now_utc_sql();
    let now_local = now_local_rfc3339();
    for photo in photos {
        let existing = get_photo(conn, uid, &photo.pid)?;
        let merged = merge_photo_record(existing, photo, &now_utc, &now_local);
        put_photo(conn, uid, &photo.pid, &merged)?;
    }
    Ok(())
}

/// Write one upload-progress checkpoint inside the caller's transaction.
///
/// Returns `true` when the row settled `Trashed` (the caller refreshes its
/// post). A stored terminal row is never undone: only `Pending` rows accept a
/// `Pending`/`Trashed` checkpoint and `Trashed` rows accept a repeat `Trashed`
/// checkpoint; anything else is rejected and rolls back the caller's batch.
pub(crate) fn checkpoint_photo_tx(
    conn: &Connection,
    uid: &str,
    photo: &PhotoRecord,
    now_utc: &str,
    now_local: &str,
) -> Result<bool, DbError> {
    let existing = get_photo(conn, uid, &photo.pid)?;
    if let Some(prev) = &existing {
        let allowed = matches!(
            (prev.status, photo.status),
            (
                PhotoStatus::Pending,
                PhotoStatus::Pending | PhotoStatus::Trashed
            ) | (PhotoStatus::Trashed, PhotoStatus::Trashed)
        );
        if !allowed {
            return Err(DbError::InvalidInput(format!(
                "upload checkpoint for {uid}/{} cannot move '{}' row to '{}'",
                photo.pid,
                prev.status.as_str(),
                photo.status.as_str()
            )));
        }
    }
    let merged = merge_photo_record(existing, photo, now_utc, now_local);
    put_photo(conn, uid, &photo.pid, &merged)?;
    Ok(photo.status == PhotoStatus::Trashed)
}

/// Stage post stubs and upsert post metadata inside the caller's transaction.
pub(crate) fn stage_post_metadata<'a>(
    conn: &Connection,
    uid: &str,
    post_ids: &[impl AsRef<str>],
    photo_post_ids: impl Iterator<Item = &'a str>,
    posts: &[PostRecord],
) -> Result<Vec<String>, DbError> {
    let mut combined: Vec<String> = post_ids.iter().map(|s| s.as_ref().to_owned()).collect();
    combined.extend(photo_post_ids.map(ToOwned::to_owned));
    combined.extend(posts.iter().map(|p| p.post_id.clone()));
    let all_post_ids = unique_ids(&combined);

    let upsert_ids: HashSet<&str> = posts
        .iter()
        .filter(|p| !p.post_id.is_empty())
        .map(|p| p.post_id.as_str())
        .collect();
    let stub_ids: Vec<String> = all_post_ids
        .iter()
        .filter(|id| !upsert_ids.contains(id.as_str()))
        .cloned()
        .collect();
    ensure_posts(conn, uid, &stub_ids)?;
    upsert_posts(conn, uid, posts)?;
    Ok(all_post_ids)
}

/// Return true if `(uid, post_id)` owns at least one `Pending` photo.
pub(crate) fn post_has_pending_photo(
    conn: &Connection,
    uid: &str,
    post_id: &str,
) -> Result<bool, DbError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE uid = ?1 AND post_id = ?2 AND status = 'pending'",
        params![uid, post_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn post_has_any_photo(conn: &Connection, uid: &str, post_id: &str) -> Result<bool, DbError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE uid = ?1 AND post_id = ?2",
        params![uid, post_id],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Recompute `posts.status` from its photos for the given post IDs.
pub(crate) fn refresh_post_statuses(
    conn: &Connection,
    uid: &str,
    post_ids: &[impl AsRef<str>],
) -> Result<(), DbError> {
    let ids = unique_ids(post_ids);
    if ids.is_empty() {
        return Ok(());
    }
    let now = now_utc_sql();
    for post_id in ids {
        let Some(mut post) = get_post(conn, uid, &post_id)? else {
            continue;
        };
        post.status = if !post.is_original || !post_has_any_photo(conn, uid, &post_id)? {
            PostStatus::Skipped
        } else if post_has_pending_photo(conn, uid, &post_id)? {
            PostStatus::Pending
        } else {
            PostStatus::Done
        };
        post.last_error = None;
        post.updated_at.clone_from(&now);
        put_post(conn, uid, &post_id, &post)?;
    }
    Ok(())
}

/// Guarded status transition on a single photo row.
pub(crate) fn move_photo_status(
    conn: &Connection,
    uid: &str,
    pid: &str,
    from_status: PhotoStatus,
    to_status: PhotoStatus,
    error: Option<&str>,
) -> Result<bool, DbError> {
    let Some(mut photo) = get_photo(conn, uid, pid)? else {
        return Ok(false);
    };
    if photo.status != from_status {
        return Ok(false);
    }
    photo.status = to_status;
    photo.last_error = error.map(ToOwned::to_owned);
    photo.updated_at = now_utc_sql();
    put_photo(conn, uid, pid, &photo)?;
    Ok(true)
}

/// Delete cover picks whose photo is missing or no longer `Uploaded`.
pub(crate) fn clear_stale_album_covers(conn: &Connection) -> Result<(), DbError> {
    let _ = crate::album_covers::clear_stale_covers_tx(conn)?;
    Ok(())
}
