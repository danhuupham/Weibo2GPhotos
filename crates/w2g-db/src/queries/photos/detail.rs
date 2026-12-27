use std::collections::HashMap;

use rusqlite::{Connection, params};

use super::PhotoDetail;
use crate::error::DbError;
use crate::metadata::resolve_user_album_name;
use crate::records::ProgressCounters;
use crate::rows::{get_photo, get_post, get_user, query_one};
use crate::values::iso_to_epoch_ms;

/// Query one photo joined with its post text and account screen name.
pub(crate) fn query_photo_detail(
    conn: &Connection,
    uid: &str,
    pid: &str,
) -> Result<Option<PhotoDetail>, DbError> {
    let Some(ph) = get_photo(conn, uid, pid)? else {
        return Ok(None);
    };
    let mut album_cache = HashMap::new();
    let album_name = resolve_user_album_name(conn, uid, &mut album_cache)?;
    let item = ph.to_photo_item(uid, pid, album_name);
    let post_opt = get_post(conn, uid, &ph.post_id)?;
    let screen_name = get_user(conn, uid)?.and_then(|u| u.screen_name);

    Ok(Some(PhotoDetail {
        item,
        discovered_at: ph.discovered_at,
        processed_at: ph.processed_at,
        phash: ph.phash.map(|h| format!("{h:016x}")),
        face_count: ph.face_count,
        live_bytes: ph.live_bytes,
        screen_version: ph.screen_version,
        mux_version: ph.mux_version,
        media_key: ph.media_key,
        dedup_key: ph.dedup_key,
        caption_attempts: ph.caption_attempts,
        updated_at: ph.updated_at,
        post_content: post_opt.as_ref().and_then(|p| p.content.clone()),
        posted_at: post_opt.as_ref().and_then(|p| p.posted_at.clone()),
        bid: post_opt.as_ref().and_then(|p| p.bid.clone()),
        post_pic_count: post_opt.as_ref().map(|p| p.pic_count),
        post_live_count: post_opt.as_ref().map(|p| p.live_count),
        post_status: post_opt.map(|p| p.status.as_str().to_owned()),
        screen_name,
    }))
}

/// Look up the stored file extension for a photo ID (defaulting to `.jpg` when blank).
pub(crate) fn query_photo_ext(conn: &Connection, pid: &str) -> Result<Option<String>, DbError> {
    query_one(
        conn,
        "SELECT ext FROM photos WHERE pid = ?1 ORDER BY uid ASC LIMIT 1",
        params![pid],
        |row| {
            let ext: String = row.get(0)?;
            Ok(if ext.is_empty() {
                ".jpg".to_owned()
            } else {
                ext
            })
        },
    )
}

/// Query periodic progress counters: uploads since `since_iso`, pending photos, and non-failed posts.
pub(crate) fn query_progress_counters(
    conn: &Connection,
    since_iso: &str,
) -> Result<ProgressCounters, DbError> {
    let uploaded_since = match iso_to_epoch_ms(Some(since_iso)) {
        Some(since_ms) => {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE uploaded_ms >= ?1",
                params![since_ms],
                |row| row.get(0),
            )?;
            count
        }
        None => 0,
    };
    let queued_photos: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE status = 'pending'",
        [],
        |row| row.get(0),
    )?;
    let indexed_posts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM posts WHERE status <> 'failed'",
        [],
        |row| row.get(0),
    )?;
    Ok(ProgressCounters {
        uploaded_since,
        queued_photos,
        indexed_posts,
    })
}

/// Return sorted unique UIDs that own `pid`.
pub(crate) fn query_photo_uids_by_pid(
    conn: &Connection,
    pid: &str,
) -> Result<Vec<String>, DbError> {
    if pid.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt =
        conn.prepare("SELECT DISTINCT uid FROM photos WHERE pid = ?1 ORDER BY uid ASC")?;
    let uids = stmt
        .query_map(params![pid], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(uids)
}

/// Return sorted unique `(uid, pid)` pairs belonging to `post_id`.
pub(crate) fn query_photo_keys_by_post_id(
    conn: &Connection,
    uid: Option<&str>,
    post_id: &str,
) -> Result<Vec<(String, String)>, DbError> {
    if post_id.is_empty() {
        return Ok(Vec::new());
    }
    let uid_filter = uid.filter(|s| !s.is_empty());
    let sql = match uid_filter {
        Some(_) => {
            "SELECT uid, pid FROM photos WHERE post_id = ?1 AND uid = ?2 ORDER BY uid ASC, pid ASC"
        }
        None => "SELECT uid, pid FROM photos WHERE post_id = ?1 ORDER BY uid ASC, pid ASC",
    };
    let mut stmt = conn.prepare(sql)?;
    let keys = match uid_filter {
        Some(u) => stmt
            .query_map(params![post_id, u], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
        None => stmt
            .query_map(params![post_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(keys)
}
