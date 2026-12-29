//! Internal persisted row types plus `rusqlite` row mapping and upsert helpers.
//!
//! The `Stored*` structs mirror the tables in `schema.rs` one-to-one; they are
//! the in-memory form of a database row.

use std::str::FromStr;
use std::sync::LazyLock;

use rusqlite::{Connection, Row, params};
use w2g_core::config_profiles::{AlbumEntry, AlbumOverrides};
use w2g_core::models::{CaptionStatus, NormalizedFaceBox, PhotoStatus, PostStatus, RunStatus};

use crate::error::DbError;
use crate::queries::photos::PhotoItem;
use crate::records::{AlbumCoverRecord, SyncRunRecord};
use crate::schema::{note_fold_of, processed_ms_of, score_sort_of, text_to_phash, uploaded_ms_of};

/// Persisted `albums` row (keyed by `album_num`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StoredAlbum {
    pub name: String,
    pub han: Option<String>,
    pub uids: Vec<String>,
    pub overrides: AlbumOverrides,
    pub configured: bool,
    pub album_id: String,
    pub cover_pid: Option<String>,
    pub cover_score: f64,
    pub cover_synced: bool,
    pub sort_synced: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl StoredAlbum {
    #[must_use]
    pub(crate) fn new_unconfigured(name: &str, album_id: &str, now: &str) -> Self {
        Self {
            name: name.to_owned(),
            han: None,
            uids: Vec::new(),
            overrides: AlbumOverrides::default(),
            configured: false,
            album_id: album_id.to_owned(),
            cover_pid: None,
            cover_score: 0.0,
            cover_synced: false,
            sort_synced: false,
            created_at: now.to_owned(),
            updated_at: now.to_owned(),
        }
    }

    #[must_use]
    pub(crate) fn to_album_entry(&self) -> AlbumEntry {
        AlbumEntry {
            name: self.name.clone(),
            han: self.han.clone(),
            uids: self.uids.clone(),
            overrides: self.overrides.clone(),
        }
    }
}

/// Persisted `album_shards` row (keyed by `(album_num, start_year)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredAlbumShard {
    pub end_year: i32,
    pub album_id: String,
    pub sort_synced: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Persisted `users` row (keyed by `uid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredUser {
    pub album_num: Option<u32>,
    pub uid_rank: u16,
    pub screen_name: Option<String>,
    pub full_sync_completed: bool,
    pub discovery_completed: bool,
    pub discovery_cursor: Option<String>,
    pub batches_synced: i64,
    pub last_checked_ts: Option<i64>,
    pub empty_streak: u32,
    pub created_at: String,
    pub updated_at: String,
    pub full_synced_at: Option<String>,
}

impl StoredUser {
    #[must_use]
    pub(crate) fn new_with_now(now: &str) -> Self {
        Self {
            album_num: None,
            uid_rank: u16::MAX,
            screen_name: None,
            full_sync_completed: false,
            discovery_completed: false,
            discovery_cursor: None,
            batches_synced: 0,
            last_checked_ts: None,
            empty_streak: 0,
            created_at: now.to_owned(),
            updated_at: now.to_owned(),
            full_synced_at: None,
        }
    }
}

/// Persisted `posts` row (keyed by `(uid, post_id)`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StoredPost {
    pub bid: Option<String>,
    pub posted_at: Option<String>,
    pub posted_ts: Option<f64>,
    pub content: Option<String>,
    pub source: Option<String>,
    pub is_original: bool,
    pub is_long_text: bool,
    pub pic_count: i64,
    pub live_count: i64,
    pub status: PostStatus,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub discovered_at: String,
    pub updated_at: String,
}

impl StoredPost {
    #[must_use]
    pub(crate) fn new_pending(now: &str) -> Self {
        Self {
            bid: None,
            posted_at: None,
            posted_ts: None,
            content: None,
            source: None,
            is_original: true,
            is_long_text: false,
            pic_count: 0,
            live_count: 0,
            status: PostStatus::Pending,
            attempts: 0,
            last_error: None,
            discovered_at: now.to_owned(),
            updated_at: now.to_owned(),
        }
    }
}

/// Persisted `photos` row (keyed by `(uid, pid)`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StoredPhoto {
    pub post_id: String,
    pub pic_idx: i64,
    pub total_pics: i64,
    pub ext: String,
    pub status: PhotoStatus,
    pub taken_at: Option<String>,
    pub taken_ts: Option<f64>,
    pub discovered_at: String,
    pub processed_at: Option<String>,
    pub uploaded_at: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub phash: Option<u64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub face_count: Option<i64>,
    pub face_confidence: Option<f64>,
    pub face_box_norm: Option<NormalizedFaceBox>,
    pub photo_score: f64,
    pub live_video_url: Option<String>,
    pub live_embedded: bool,
    pub live_bytes: Option<i64>,
    pub final_bytes: Option<i64>,
    pub screen_version: Option<i32>,
    pub mux_version: Option<i32>,
    pub media_key: Option<String>,
    pub filename: Option<String>,
    pub dedup_key: Option<String>,
    pub caption_status: CaptionStatus,
    pub caption_attempts: i64,
    pub is_favorite: bool,
    pub updated_at: String,
}

impl StoredPhoto {
    #[must_use]
    pub(crate) fn to_photo_item(
        &self,
        uid: &str,
        pid: &str,
        album_name: Option<String>,
    ) -> PhotoItem {
        PhotoItem {
            uid: uid.to_owned(),
            pid: pid.to_owned(),
            post_id: self.post_id.clone(),
            pic_idx: self.pic_idx,
            total_pics: self.total_pics,
            ext: self.ext.clone(),
            status: self.status.as_str().to_owned(),
            taken_at: self.taken_at.clone(),
            taken_ts: self.taken_ts,
            uploaded_at: self.uploaded_at.clone(),
            attempts: self.attempts,
            last_error: self.last_error.clone(),
            has_faces: self.face_count.is_some_and(|count| count > 0),
            face_confidence: self.face_confidence,
            face_box_norm: self.face_box_norm,
            photo_score: self.photo_score,
            live_video_url: self.live_video_url.clone(),
            live_embedded: i64::from(self.live_embedded),
            width: self.width,
            height: self.height,
            final_bytes: self.final_bytes,
            filename: self.filename.clone(),
            caption_status: self.caption_status.as_str().to_owned(),
            is_favorite: i64::from(self.is_favorite),
            album_name,
        }
    }
}

/// Persisted `sync_runs` row (keyed by `run_id`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StoredSyncRun {
    pub started_at: String,
    pub completed_at: Option<String>,
    pub duration_sec: Option<f64>,
    pub mode: Option<String>,
    pub status: Option<RunStatus>,
    pub batches_synced: i64,
    pub wall_pages: i64,
    pub photos_discovered: i64,
    pub photos_matched: i64,
    pub photos_uploaded: i64,
    pub photos_rejected: i64,
    pub photos_failed: i64,
    pub bytes_downloaded: i64,
    pub error_message: Option<String>,
}

impl StoredSyncRun {
    #[must_use]
    pub(crate) fn to_record(&self, run_id: i64) -> SyncRunRecord {
        SyncRunRecord {
            run_id,
            started_at: self.started_at.clone(),
            completed_at: self.completed_at.clone(),
            duration_sec: self.duration_sec,
            mode: self.mode.clone(),
            status: self.status,
            batches_synced: self.batches_synced,
            wall_pages: self.wall_pages,
            photos_discovered: self.photos_discovered,
            photos_matched: self.photos_matched,
            photos_uploaded: self.photos_uploaded,
            photos_rejected: self.photos_rejected,
            photos_failed: self.photos_failed,
            error_message: self.error_message.clone(),
        }
    }
}

/// Full `photos` column list in row-mapping order.
pub(crate) const PHOTO_COLUMNS: &str = "uid, pid, post_id, pic_idx, total_pics, ext, status, \
    taken_at, taken_ts, discovered_at, processed_at, uploaded_at, attempts, last_error, phash, \
    width, height, face_count, face_confidence, photo_score, live_video_url, live_embedded, \
    live_bytes, final_bytes, screen_version, mux_version, media_key, filename, dedup_key, \
    caption_status, caption_attempts, is_favorite, updated_at, uploaded_ms, processed_ms, \
    score_sort, note_fold, face_x, face_y, face_w, face_h";

/// Full `posts` column list in row-mapping order (starts with the `(uid, post_id)` key).
pub(crate) const POST_COLUMNS: &str = "uid, post_id, bid, posted_at, posted_ts, content, source, \
    is_original, is_long_text, pic_count, live_count, status, attempts, last_error, discovered_at, \
    updated_at";

/// Full `users` column list in row-mapping order (starts with `uid`).
pub(crate) const USER_COLUMNS: &str = "uid, album_num, uid_rank, screen_name, full_sync_completed, \
    discovery_completed, discovery_cursor, batches_synced, last_checked_ts, empty_streak, \
    created_at, updated_at, full_synced_at";

/// Full `albums` column list in row-mapping order (starts with `album_num`).
pub(crate) const ALBUM_COLUMNS: &str = "album_num, name, han, uids, overrides, configured, \
    album_id, cover_pid, cover_score, cover_synced, sort_synced, created_at, updated_at";

/// Full `sync_runs` column list in row-mapping order (starts with `run_id`).
pub(crate) const RUN_COLUMNS: &str = "run_id, started_at, completed_at, duration_sec, mode, \
    status, batches_synced, wall_pages, photos_discovered, photos_matched, photos_uploaded, \
    photos_rejected, photos_failed, bytes_downloaded, error_message";

/// Full `album_covers` column list in row-mapping order.
pub(crate) const COVER_COLUMNS: &str = "album_num, start_year, uid, pid, media_key, dedup_key, \
    picked_at, updated_at, applied_cover_id, applied_album_id, applied_at, last_error";

fn parse_status<T>(text: &str) -> Result<T, DbError>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    T::from_str(text).map_err(|e| DbError::Corrupt(format!("bad status {text:?}: {e}")))
}

pub(crate) fn photo_from_row(row: &Row<'_>) -> Result<StoredPhoto, DbError> {
    let status: String = row.get(6)?;
    let caption: String = row.get(29)?;
    Ok(StoredPhoto {
        post_id: row.get(2)?,
        pic_idx: row.get(3)?,
        total_pics: row.get(4)?,
        ext: row.get(5)?,
        status: parse_status(&status)?,
        taken_at: row.get(7)?,
        taken_ts: row.get(8)?,
        discovered_at: row.get(9)?,
        processed_at: row.get(10)?,
        uploaded_at: row.get(11)?,
        attempts: row.get(12)?,
        last_error: row.get(13)?,
        phash: text_to_phash(row.get(14)?)?,
        width: row.get(15)?,
        height: row.get(16)?,
        face_count: row.get(17)?,
        face_confidence: row.get(18)?,
        face_box_norm: match (row.get(37)?, row.get(38)?, row.get(39)?, row.get(40)?) {
            (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, w, h)),
            (None, None, None, None) => None,
            _ => return Err(DbError::Corrupt("incomplete photo face box".to_owned())),
        },
        photo_score: row.get(19)?,
        live_video_url: row.get(20)?,
        live_embedded: row.get::<_, i64>(21)? != 0,
        live_bytes: row.get(22)?,
        final_bytes: row.get(23)?,
        screen_version: row.get(24)?,
        mux_version: row.get(25)?,
        media_key: row.get(26)?,
        filename: row.get(27)?,
        dedup_key: row.get(28)?,
        caption_status: parse_status(&caption)?,
        caption_attempts: row.get(30)?,
        is_favorite: row.get::<_, i64>(31)? != 0,
        updated_at: row.get(32)?,
    })
}

pub(crate) fn post_from_row(row: &Row<'_>) -> Result<StoredPost, DbError> {
    let status: String = row.get(11)?;
    Ok(StoredPost {
        bid: row.get(2)?,
        posted_at: row.get(3)?,
        posted_ts: row.get(4)?,
        content: row.get(5)?,
        source: row.get(6)?,
        is_original: row.get::<_, i64>(7)? != 0,
        is_long_text: row.get::<_, i64>(8)? != 0,
        pic_count: row.get(9)?,
        live_count: row.get(10)?,
        status: parse_status(&status)?,
        attempts: row.get(12)?,
        last_error: row.get(13)?,
        discovered_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

pub(crate) fn user_from_row(row: &Row<'_>) -> Result<StoredUser, DbError> {
    Ok(StoredUser {
        album_num: row.get(1)?,
        uid_rank: row.get(2)?,
        screen_name: row.get(3)?,
        full_sync_completed: row.get::<_, i64>(4)? != 0,
        discovery_completed: row.get::<_, i64>(5)? != 0,
        discovery_cursor: row.get(6)?,
        batches_synced: row.get(7)?,
        last_checked_ts: row.get(8)?,
        empty_streak: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        full_synced_at: row.get(12)?,
    })
}

pub(crate) fn album_from_row(row: &Row<'_>) -> Result<StoredAlbum, DbError> {
    let uids_text: String = row.get(3)?;
    let overrides_text: String = row.get(4)?;
    Ok(StoredAlbum {
        name: row.get(1)?,
        han: row.get(2)?,
        uids: serde_json::from_str(&uids_text)
            .map_err(|e| DbError::Corrupt(format!("bad albums.uids json: {e}")))?,
        overrides: serde_json::from_str(&overrides_text)
            .map_err(|e| DbError::Corrupt(format!("bad albums.overrides json: {e}")))?,
        configured: row.get::<_, i64>(5)? != 0,
        album_id: row.get(6)?,
        cover_pid: row.get(7)?,
        cover_score: row.get(8)?,
        cover_synced: row.get::<_, i64>(9)? != 0,
        sort_synced: row.get::<_, i64>(10)? != 0,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

pub(crate) fn shard_from_row(row: &Row<'_>) -> Result<StoredAlbumShard, DbError> {
    Ok(StoredAlbumShard {
        end_year: row.get(2)?,
        album_id: row.get(3)?,
        sort_synced: row.get::<_, i64>(4)? != 0,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

pub(crate) fn cover_from_row(row: &Row<'_>) -> Result<AlbumCoverRecord, DbError> {
    Ok(AlbumCoverRecord {
        album_num: row.get(0)?,
        start_year: row.get(1)?,
        uid: row.get(2)?,
        pid: row.get(3)?,
        media_key: row.get(4)?,
        dedup_key: row.get(5)?,
        picked_at: row.get(6)?,
        updated_at: row.get(7)?,
        applied_cover_id: row.get(8)?,
        applied_album_id: row.get(9)?,
        applied_at: row.get(10)?,
        last_error: row.get(11)?,
    })
}

pub(crate) fn run_from_row(row: &Row<'_>) -> Result<StoredSyncRun, DbError> {
    let status_text: Option<String> = row.get(5)?;
    Ok(StoredSyncRun {
        started_at: row.get(1)?,
        completed_at: row.get(2)?,
        duration_sec: row.get(3)?,
        mode: row.get(4)?,
        status: match status_text {
            None => None,
            Some(s) => Some(parse_status(&s)?),
        },
        batches_synced: row.get(6)?,
        wall_pages: row.get(7)?,
        photos_discovered: row.get(8)?,
        photos_matched: row.get(9)?,
        photos_uploaded: row.get(10)?,
        photos_rejected: row.get(11)?,
        photos_failed: row.get(12)?,
        bytes_downloaded: row.get(13)?,
        error_message: row.get(14)?,
    })
}

/// Fetch zero or one row with `query_row_and_then`, mapping the no-rows
/// error to `None`.
pub(crate) fn query_one<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    f: impl FnOnce(&Row<'_>) -> Result<T, DbError>,
) -> Result<Option<T>, DbError> {
    conn.query_row_and_then(sql, params, f)
        .map(Some)
        .or_else(|err| match err {
            DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            err => Err(err),
        })
}

/// Fetch one photo row by primary key.
pub(crate) fn get_photo(
    conn: &Connection,
    uid: &str,
    pid: &str,
) -> Result<Option<StoredPhoto>, DbError> {
    static SQL: LazyLock<String> =
        LazyLock::new(|| format!("SELECT {PHOTO_COLUMNS} FROM photos WHERE uid = ?1 AND pid = ?2"));
    let mut stmt = conn.prepare_cached(&SQL)?;
    let mut rows = stmt.query(params![uid, pid])?;
    rows.next()?.map(photo_from_row).transpose()
}

/// Fetch one post row by primary key.
pub(crate) fn get_post(
    conn: &Connection,
    uid: &str,
    post_id: &str,
) -> Result<Option<StoredPost>, DbError> {
    let sql = format!("SELECT {POST_COLUMNS} FROM posts WHERE uid = ?1 AND post_id = ?2");
    query_one(conn, &sql, params![uid, post_id], post_from_row)
}

/// Fetch one user row by primary key.
pub(crate) fn get_user(conn: &Connection, uid: &str) -> Result<Option<StoredUser>, DbError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE uid = ?1");
    query_one(conn, &sql, params![uid], user_from_row)
}

/// Fetch one album row by surrogate number.
pub(crate) fn get_album_by_num(
    conn: &Connection,
    album_num: u32,
) -> Result<Option<StoredAlbum>, DbError> {
    let sql = format!("SELECT {ALBUM_COLUMNS} FROM albums WHERE album_num = ?1");
    query_one(conn, &sql, params![i64::from(album_num)], album_from_row)
}

/// Fetch one sync-run row by id.
pub(crate) fn get_run(conn: &Connection, run_id: i64) -> Result<Option<StoredSyncRun>, DbError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM sync_runs WHERE run_id = ?1");
    query_one(conn, &sql, params![run_id], run_from_row)
}

fn json_text<T: serde::Serialize>(value: &T) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|e| DbError::Corrupt(format!("json encode: {e}")))
}

// SQLite binds NaN as NULL. Discard unusable detections as a whole.
pub(crate) fn valid_face_box(&(x, y, w, h): &NormalizedFaceBox) -> bool {
    [x, y, w, h].into_iter().all(f64::is_finite) && w > 0.0 && h > 0.0
}

/// Upsert one photo row (all columns; derived columns recomputed here).
pub(crate) fn insert_photo(
    conn: &Connection,
    uid: &str,
    pid: &str,
    p: &StoredPhoto,
) -> Result<(), DbError> {
    let face = p.face_box_norm.filter(valid_face_box);
    let mut stmt = conn.prepare_cached(
        "INSERT INTO photos (uid, pid, post_id, pic_idx, total_pics, ext, status, taken_at, \
         taken_ts, discovered_at, processed_at, uploaded_at, attempts, last_error, phash, width, \
         height, face_count, face_confidence, photo_score, live_video_url, live_embedded, \
         live_bytes, final_bytes, screen_version, mux_version, media_key, filename, dedup_key, \
         caption_status, caption_attempts, is_favorite, updated_at, uploaded_ms, processed_ms, \
         score_sort, note_fold, face_x, face_y, face_w, face_h) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, \
         ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, \
         ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41) \
         ON CONFLICT(uid, pid) DO UPDATE SET post_id = excluded.post_id, pic_idx = excluded.pic_idx, \
         total_pics = excluded.total_pics, ext = excluded.ext, status = excluded.status, \
         taken_at = excluded.taken_at, taken_ts = excluded.taken_ts, \
         discovered_at = excluded.discovered_at, processed_at = excluded.processed_at, \
         uploaded_at = excluded.uploaded_at, attempts = excluded.attempts, \
         last_error = excluded.last_error, phash = excluded.phash, width = excluded.width, \
         height = excluded.height, face_count = excluded.face_count, \
         face_confidence = excluded.face_confidence, photo_score = excluded.photo_score, \
         face_x = excluded.face_x, face_y = excluded.face_y, \
         face_w = excluded.face_w, face_h = excluded.face_h, \
         live_video_url = excluded.live_video_url, live_embedded = excluded.live_embedded, \
         live_bytes = excluded.live_bytes, final_bytes = excluded.final_bytes, \
         screen_version = excluded.screen_version, mux_version = excluded.mux_version, \
         media_key = excluded.media_key, filename = excluded.filename, \
         dedup_key = excluded.dedup_key, caption_status = excluded.caption_status, \
         caption_attempts = excluded.caption_attempts, is_favorite = excluded.is_favorite, \
         updated_at = excluded.updated_at, uploaded_ms = excluded.uploaded_ms, \
         processed_ms = excluded.processed_ms, score_sort = excluded.score_sort, \
         note_fold = excluded.note_fold",
    )?;
    stmt.execute(params![
        uid,
        pid,
        p.post_id,
        p.pic_idx,
        p.total_pics,
        p.ext,
        p.status.as_str(),
        p.taken_at,
        p.taken_ts,
        p.discovered_at,
        p.processed_at,
        p.uploaded_at,
        p.attempts,
        p.last_error,
        // u64 pHash as zero-padded 16-hex text (exceeds SQLite INTEGER).
        p.phash.map(|h| format!("{h:016x}")),
        p.width,
        p.height,
        p.face_count,
        p.face_confidence,
        // SQLite binds NaN as NULL, which would violate the NOT NULL column.
        if p.photo_score.is_nan() {
            0.0
        } else {
            p.photo_score
        },
        p.live_video_url,
        i64::from(p.live_embedded),
        p.live_bytes,
        p.final_bytes,
        p.screen_version.map(i64::from),
        p.mux_version.map(i64::from),
        p.media_key,
        p.filename,
        p.dedup_key,
        p.caption_status.as_str(),
        p.caption_attempts,
        i64::from(p.is_favorite),
        p.updated_at,
        uploaded_ms_of(p),
        processed_ms_of(p),
        score_sort_of(p.photo_score),
        note_fold_of(p.last_error.as_deref()),
        face.map(|b| b.0),
        face.map(|b| b.1),
        face.map(|b| b.2),
        face.map(|b| b.3),
    ])?;
    Ok(())
}

/// Upsert one post row.
pub(crate) fn insert_post(
    conn: &Connection,
    uid: &str,
    post_id: &str,
    p: &StoredPost,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO posts (uid, post_id, bid, posted_at, posted_ts, content, source, is_original, \
         is_long_text, pic_count, live_count, status, attempts, last_error, discovered_at, \
         updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16) \
         ON CONFLICT(uid, post_id) DO UPDATE SET bid = excluded.bid, posted_at = excluded.posted_at, \
         posted_ts = excluded.posted_ts, content = excluded.content, source = excluded.source, \
         is_original = excluded.is_original, is_long_text = excluded.is_long_text, \
         pic_count = excluded.pic_count, live_count = excluded.live_count, \
         status = excluded.status, attempts = excluded.attempts, last_error = excluded.last_error, \
         discovered_at = excluded.discovered_at, updated_at = excluded.updated_at",
        params![
            uid,
            post_id,
            p.bid,
            p.posted_at,
            p.posted_ts,
            p.content,
            p.source,
            i64::from(p.is_original),
            i64::from(p.is_long_text),
            p.pic_count,
            p.live_count,
            p.status.as_str(),
            p.attempts,
            p.last_error,
            p.discovered_at,
            p.updated_at,
        ],
    )?;
    Ok(())
}

/// Upsert one user row.
pub(crate) fn insert_user(conn: &Connection, uid: &str, u: &StoredUser) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO users (uid, album_num, uid_rank, screen_name, full_sync_completed, \
         discovery_completed, discovery_cursor, batches_synced, last_checked_ts, empty_streak, \
         created_at, updated_at, full_synced_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
         ?11, ?12, ?13) \
         ON CONFLICT(uid) DO UPDATE SET album_num = excluded.album_num, \
         uid_rank = excluded.uid_rank, screen_name = excluded.screen_name, \
         full_sync_completed = excluded.full_sync_completed, \
         discovery_completed = excluded.discovery_completed, \
         discovery_cursor = excluded.discovery_cursor, batches_synced = excluded.batches_synced, \
         last_checked_ts = excluded.last_checked_ts, empty_streak = excluded.empty_streak, \
         created_at = excluded.created_at, updated_at = excluded.updated_at, \
         full_synced_at = excluded.full_synced_at",
        params![
            uid,
            u.album_num.map(i64::from),
            i64::from(u.uid_rank),
            u.screen_name,
            i64::from(u.full_sync_completed),
            i64::from(u.discovery_completed),
            u.discovery_cursor,
            u.batches_synced,
            u.last_checked_ts,
            i64::from(u.empty_streak),
            u.created_at,
            u.updated_at,
            u.full_synced_at,
        ],
    )?;
    Ok(())
}

/// Upsert one album row by surrogate number.
pub(crate) fn insert_album(
    conn: &Connection,
    album_num: u32,
    a: &StoredAlbum,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO albums (album_num, name, han, uids, overrides, configured, album_id, \
         cover_pid, cover_score, cover_synced, sort_synced, created_at, updated_at) VALUES \
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
         ON CONFLICT(album_num) DO UPDATE SET name = excluded.name, han = excluded.han, \
         uids = excluded.uids, overrides = excluded.overrides, \
         configured = excluded.configured, album_id = excluded.album_id, \
         cover_pid = excluded.cover_pid, cover_score = excluded.cover_score, \
         cover_synced = excluded.cover_synced, sort_synced = excluded.sort_synced, \
         created_at = excluded.created_at, updated_at = excluded.updated_at",
        params![
            i64::from(album_num),
            a.name,
            a.han,
            json_text(&a.uids)?,
            json_text(&a.overrides)?,
            i64::from(a.configured),
            a.album_id,
            a.cover_pid,
            a.cover_score,
            i64::from(a.cover_synced),
            i64::from(a.sort_synced),
            a.created_at,
            a.updated_at,
        ],
    )?;
    Ok(())
}

/// Upsert one cover pick row.
pub(crate) fn insert_cover(conn: &Connection, c: &AlbumCoverRecord) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO album_covers (album_num, start_year, uid, pid, media_key, dedup_key, \
         picked_at, updated_at, applied_cover_id, applied_album_id, applied_at, last_error) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT(album_num, start_year) DO UPDATE SET uid = excluded.uid, \
         pid = excluded.pid, media_key = excluded.media_key, \
         dedup_key = excluded.dedup_key, picked_at = excluded.picked_at, \
         updated_at = excluded.updated_at, applied_cover_id = excluded.applied_cover_id, \
         applied_album_id = excluded.applied_album_id, applied_at = excluded.applied_at, \
         last_error = excluded.last_error",
        params![
            i64::from(c.album_num),
            i64::from(c.start_year),
            c.uid,
            c.pid,
            c.media_key,
            c.dedup_key,
            c.picked_at,
            c.updated_at,
            c.applied_cover_id,
            c.applied_album_id,
            c.applied_at,
            c.last_error,
        ],
    )?;
    Ok(())
}

/// Upsert one sync-run row by id.
pub(crate) fn insert_run(conn: &Connection, run_id: i64, r: &StoredSyncRun) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO sync_runs (run_id, started_at, completed_at, duration_sec, mode, status, \
         batches_synced, wall_pages, photos_discovered, photos_matched, photos_uploaded, \
         photos_rejected, photos_failed, bytes_downloaded, error_message) VALUES \
         (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
         ON CONFLICT(run_id) DO UPDATE SET started_at = excluded.started_at, \
         completed_at = excluded.completed_at, duration_sec = excluded.duration_sec, \
         mode = excluded.mode, status = excluded.status, \
         batches_synced = excluded.batches_synced, wall_pages = excluded.wall_pages, \
         photos_discovered = excluded.photos_discovered, \
         photos_matched = excluded.photos_matched, photos_uploaded = excluded.photos_uploaded, \
         photos_rejected = excluded.photos_rejected, photos_failed = excluded.photos_failed, \
         bytes_downloaded = excluded.bytes_downloaded, error_message = excluded.error_message",
        params![
            run_id,
            r.started_at,
            r.completed_at,
            r.duration_sec,
            r.mode,
            r.status.map(|s| s.as_str().to_owned()),
            r.batches_synced,
            r.wall_pages,
            r.photos_discovered,
            r.photos_matched,
            r.photos_uploaded,
            r.photos_rejected,
            r.photos_failed,
            r.bytes_downloaded,
            r.error_message,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rusqlite::hooks::{AuthContext, Authorization};

    use super::*;
    use crate::PhotoRecord;
    use crate::tx_mutations::{put_photo, upsert_photos};

    #[test]
    fn photo_batches_reuse_statements_without_reusing_values() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        // SQLite invokes the authorizer during preparation, not on every execution.
        let callbacks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&callbacks);
        conn.authorizer(Some(move |_: AuthContext<'_>| {
            counter.fetch_add(1, Ordering::Relaxed);
            Authorization::Allow
        }))
        .unwrap();

        let mut first = PhotoRecord::new("p1", "post", PhotoStatus::Uploaded);
        first.media_key = Some("original".into());
        upsert_photos(&conn, "u", std::slice::from_ref(&first)).unwrap();
        let warmed = callbacks.load(Ordering::Relaxed);
        assert!(warmed > 0);

        first.media_key = Some("updated".into());
        let second = PhotoRecord::new("p2", "post", PhotoStatus::Pending);
        upsert_photos(&conn, "u", &[first, second]).unwrap();
        let updated = get_photo(&conn, "u", "p1").unwrap().unwrap();
        assert_eq!(updated.media_key.as_deref(), Some("updated"));
        let pending = get_photo(&conn, "u", "p2").unwrap().unwrap();
        assert_eq!(pending.media_key, None);
        assert!(get_photo(&conn, "other", "p1").unwrap().is_none());
        let changes = conn.total_changes();
        put_photo(&conn, "u", "p1", &updated).unwrap();
        assert_eq!(conn.total_changes(), changes);
        assert_eq!(callbacks.load(Ordering::Relaxed), warmed);
    }
}
