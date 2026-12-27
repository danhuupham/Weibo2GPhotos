//! Photo browsing, filtering, cursor/reverse pagination, single-photo detail, and progress counters.
//!
//! All ordering/keyset semantics:
//! Newest = taken DESC NULLS LAST (uid, pid ASC); Oldest (no-search) = taken ASC
//! NULLS LAST with (uid, pid) DESC ties; Uploads/Score are two-phase
//! (indexed phase first, unindexed tail by newest order).
//!
//! Key items: `PhotoFilterParams`, `PhotoCursorKey`, `PhotosPage`, `PhotoDetail`.

use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use w2g_core::constants::{PHOTO_DUPLICATE, PHOTO_TRASHED, PHOTO_UPLOADED};
use w2g_core::models::{NormalizedFaceBox, PhotoStatus};
use w2g_core::text::vietnamese_fold;

use crate::error::DbError;
use crate::metadata::resolve_user_album_name;
use crate::records::ProgressCounters;
use crate::rows::{
    PHOTO_COLUMNS, StoredPhoto, get_photo, get_post, get_user, photo_from_row, query_one,
};
use crate::values::{
    f64_from_rev_bits, iso_to_epoch_ms, rev_epoch_ms_to_i64, rev_epoch_ms_u64, rev_f64_bits,
};

pub const DEFAULT_PER_PAGE: i64 = 18;
pub const MAX_PER_PAGE: i64 = 200;

/// Sort order supported by `/api/photos` and Desktop Studio `Photos`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhotoSortOrder {
    #[default]
    Newest,
    Oldest,
    Uploads,
    Score,
}

/// Keyset boundary identifying one item in a sorted photo result stream.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PhotoCursorKey {
    Taken {
        rev_taken: u64,
        uid: String,
        pid: String,
    },
    Uploaded {
        rev_up: u64,
        rev_taken: u64,
        uid: String,
        pid: String,
    },
    Score {
        rev_score: u64,
        rev_taken: u64,
        uid: String,
        pid: String,
    },
}

/// Direction to advance relative to a [`PhotoCursorKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhotoCursorDirection {
    After,
    Before,
}

/// Keyset cursor hint passed to [`crate::ReadOnlyPool::query_photos_with_cursor`].
#[derive(Debug, Clone, Copy)]
pub struct PhotoCursorHint<'a> {
    pub direction: PhotoCursorDirection,
    pub key: &'a PhotoCursorKey,
}

/// First and last keyset boundaries of one non-empty [`PhotosPage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoPageBoundary {
    pub first: PhotoCursorKey,
    pub last: PhotoCursorKey,
}

/// Paginated photo page paired with its optional keyset boundaries for O(log N) Next/Prev seeks.
#[derive(Debug, Clone)]
pub struct PhotosPageWithBoundary {
    pub page: PhotosPage,
    pub boundary: Option<PhotoPageBoundary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhotoItem {
    pub uid: String,
    pub pid: String,
    pub post_id: String,
    pub pic_idx: i64,
    pub total_pics: i64,
    pub ext: String,
    pub status: String,
    pub taken_at: Option<String>,
    pub taken_ts: Option<f64>,
    pub uploaded_at: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
    #[serde(skip)]
    pub has_faces: bool,
    pub face_confidence: Option<f64>,
    pub face_box_norm: Option<NormalizedFaceBox>,
    pub photo_score: f64,
    pub live_video_url: Option<String>,
    pub live_embedded: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub final_bytes: Option<i64>,
    pub filename: Option<String>,
    pub caption_status: String,
    pub is_favorite: i64,
    pub album_name: Option<String>,
}

/// Full single-photo record returned by `/api/photo/{uid}/{pid}`.
#[derive(Debug, Clone, Serialize)]
pub struct PhotoDetail {
    #[serde(flatten)]
    pub item: PhotoItem,
    pub discovered_at: String,
    pub processed_at: Option<String>,
    pub phash: Option<String>,
    pub face_count: Option<i64>,
    pub live_bytes: Option<i64>,
    pub screen_version: Option<i32>,
    pub mux_version: Option<i32>,
    pub media_key: Option<String>,
    pub dedup_key: Option<String>,
    pub caption_attempts: i64,
    pub updated_at: String,
    pub post_content: Option<String>,
    pub posted_at: Option<String>,
    pub bid: Option<String>,
    pub post_pic_count: Option<i64>,
    pub post_live_count: Option<i64>,
    pub post_status: Option<String>,
    pub screen_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhotosPage {
    pub items: Vec<PhotoItem>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
    pub pages: i64,
}

#[derive(Debug, Default)]
pub struct PhotoFilterParams<'a> {
    pub album: Option<&'a str>,
    pub uid: Option<&'a str>,
    pub status: Option<&'a str>,
    pub q: Option<&'a str>,
    pub order: PhotoSortOrder,
    pub page: i64,
    pub per_page: i64,
}

#[derive(Clone, Copy)]
pub(crate) struct QueryScope<'a> {
    pub(crate) album_num: Option<u32>,
    pub(crate) album_missing: bool,
    pub(crate) uid: Option<&'a str>,
    pub(crate) parsed_status: Option<PhotoStatus>,
}

fn is_uploaded_at_status(status: &str) -> bool {
    matches!(status, PHOTO_UPLOADED | PHOTO_TRASHED | PHOTO_DUPLICATE)
}

pub(crate) fn resolve_query_scope<'a>(
    conn: &Connection,
    filter: &PhotoFilterParams<'a>,
) -> Result<(QueryScope<'a>, Option<&'a str>, bool), DbError> {
    let album = filter.album.filter(|s| !s.is_empty());
    let album_num = match album {
        Some(name) => crate::albums::album_num_for_name_tx(conn, name)?,
        None => None,
    };
    let album_missing = album.is_some() && album_num.is_none();
    let uid = filter.uid.filter(|s| !s.is_empty());
    let status_opt = filter.status.filter(|s| !s.is_empty());
    let invalid_status = status_opt.is_some_and(|s| s.parse::<PhotoStatus>().is_err());
    let parsed_status = status_opt.and_then(|s| s.parse::<PhotoStatus>().ok());
    Ok((
        QueryScope {
            album_num,
            album_missing,
            uid,
            parsed_status,
        },
        status_opt,
        invalid_status,
    ))
}

/// FROM clause + conditions + bind values for a photo browse scope (alias `p`).
struct ScopeSql {
    from: String,
    conds: Vec<String>,
    values: Vec<Value>,
    indexed_by: Option<String>,
}

fn build_scope(scope: QueryScope<'_>) -> ScopeSql {
    let mut values: Vec<Value> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    let from = if scope.album_num.is_some() {
        "photos p JOIN users u ON u.uid = p.uid".to_owned()
    } else {
        "photos p".to_owned()
    };
    if let Some(alb) = scope.album_num {
        values.push(Value::Integer(i64::from(alb)));
        conds.push("u.album_num = ?".to_owned());
    }
    if let Some(u) = scope.uid {
        values.push(Value::Text(u.to_owned()));
        conds.push("p.uid = ?".to_owned());
    }
    if let Some(st) = scope.parsed_status {
        values.push(Value::Text(st.as_str().to_owned()));
        conds.push("p.status = ?".to_owned());
    }
    ScopeSql {
        from,
        conds,
        values,
        indexed_by: None,
    }
}

impl ScopeSql {
    fn where_clause(&self, extra: &[String]) -> String {
        let mut all: Vec<String> = self.conds.clone();
        all.extend(extra.iter().cloned());
        if all.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", all.join(" AND "))
        }
    }
}

fn count_scope(
    conn: &Connection,
    scope: QueryScope<'_>,
    extra_conds: &[String],
    extra_values: Vec<Value>,
) -> Result<i64, DbError> {
    if scope.album_missing {
        return Ok(0);
    }
    count_built_scope(conn, &build_scope(scope), extra_conds, &extra_values)
}

fn count_built_scope(
    conn: &Connection,
    built: &ScopeSql,
    extra_conds: &[String],
    extra_values: &[Value],
) -> Result<i64, DbError> {
    let sql = format!(
        "SELECT COUNT(*) FROM {}{}",
        built.from,
        built.where_clause(extra_conds)
    );
    let values = built.values.iter().chain(extra_values);
    Ok(conn.query_row(&sql, rusqlite::params_from_iter(values), |row| row.get(0))?)
}

type CursorMaker = Box<dyn Fn(&RowOut) -> PhotoCursorKey>;

struct RowOut {
    uid: String,
    pid: String,
    photo: StoredPhoto,
    album_name: Option<String>,
    uploaded_ms: Option<i64>,
    score_sort: Option<f64>,
}

fn row_out(row: &rusqlite::Row<'_>) -> Result<RowOut, DbError> {
    Ok(RowOut {
        uid: row.get(0)?,
        pid: row.get(1)?,
        photo: photo_from_row(row)?,
        album_name: row.get("name")?,
        uploaded_ms: row.get("uploaded_ms")?,
        score_sort: row.get("score_sort")?,
    })
}

fn select_columns() -> String {
    PHOTO_COLUMNS
        .split(", ")
        .map(|c| format!("p.{c}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fetch_rows(
    conn: &Connection,
    scope: &ScopeSql,
    extra_conds: &[String],
    extra_values: &[Value],
    order_sql: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<RowOut>, DbError> {
    let from_sql = match &scope.indexed_by {
        Some(idx) => scope
            .from
            .replacen("photos p", &format!("photos p INDEXED BY {idx}"), 1),
        None => scope.from.clone(),
    };
    let columns = select_columns();
    let conditions = scope.where_clause(extra_conds);
    let album_joins = " LEFT JOIN users uu ON uu.uid = p.uid \
                       LEFT JOIN albums a ON a.album_num = uu.album_num";
    let sql = if offset == 0 {
        format!(
            "SELECT {columns}, a.name FROM {from_sql}{album_joins}{conditions} \
             ORDER BY {order_sql} LIMIT ? OFFSET ?"
        )
    } else {
        // Skip over index keys first; hydrate photos and album names only for
        // the requested window. Reapply the full order to the bounded result.
        format!(
            "SELECT {columns}, a.name FROM (SELECT p.uid, p.pid FROM {from_sql}{conditions} \
             ORDER BY {order_sql} LIMIT ? OFFSET ?) page \
             CROSS JOIN photos p ON p.uid = page.uid AND p.pid = page.pid{album_joins} \
             ORDER BY {order_sql}"
        )
    };
    let mut values = scope.values.clone();
    values.extend(extra_values.iter().cloned());
    values.push(Value::Integer(limit));
    values.push(Value::Integer(offset));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_out(row)?);
    }
    Ok(out)
}

fn make_taken_cursor(row: &RowOut) -> PhotoCursorKey {
    PhotoCursorKey::Taken {
        rev_taken: rev_f64_bits(row.photo.taken_ts),
        uid: row.uid.clone(),
        pid: row.pid.clone(),
    }
}

fn make_uploaded_cursor(row: &RowOut, global_scope: bool) -> PhotoCursorKey {
    let rev_taken = rev_f64_bits(row.photo.taken_ts);
    match row.uploaded_ms {
        Some(ms) => PhotoCursorKey::Uploaded {
            rev_up: rev_epoch_ms_u64(ms),
            rev_taken: if global_scope { 0 } else { rev_taken },
            uid: row.uid.clone(),
            pid: row.pid.clone(),
        },
        None => PhotoCursorKey::Uploaded {
            rev_up: u64::MAX,
            rev_taken,
            uid: row.uid.clone(),
            pid: row.pid.clone(),
        },
    }
}

fn make_score_cursor(row: &RowOut) -> PhotoCursorKey {
    let rev_taken = rev_f64_bits(row.photo.taken_ts);
    match row.score_sort {
        Some(score) => PhotoCursorKey::Score {
            rev_score: rev_f64_bits(Some(score)),
            rev_taken,
            uid: row.uid.clone(),
            pid: row.pid.clone(),
        },
        None => PhotoCursorKey::Score {
            rev_score: u64::MAX,
            rev_taken,
            uid: row.uid.clone(),
            pid: row.pid.clone(),
        },
    }
}

fn taken_cursor_parts(
    hint: Option<PhotoCursorHint<'_>>,
) -> Option<(&str, &str, u64, PhotoCursorDirection)> {
    let h = hint?;
    match h.key {
        PhotoCursorKey::Taken {
            rev_taken,
            uid,
            pid,
        } => Some((uid.as_str(), pid.as_str(), *rev_taken, h.direction)),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum PairKind {
    Uploads,
    Score,
}

fn pair_cursor_parts(
    kind: PairKind,
    hint: Option<PhotoCursorHint<'_>>,
) -> Option<(&str, &str, u64, u64, PhotoCursorDirection)> {
    let h = hint?;
    match (kind, h.key) {
        (
            PairKind::Uploads,
            PhotoCursorKey::Uploaded {
                rev_up,
                rev_taken,
                uid,
                pid,
            },
        ) => Some((uid.as_str(), pid.as_str(), *rev_up, *rev_taken, h.direction)),
        (
            PairKind::Score,
            PhotoCursorKey::Score {
                rev_score,
                rev_taken,
                uid,
                pid,
            },
        ) => Some((
            uid.as_str(),
            pid.as_str(),
            *rev_score,
            *rev_taken,
            h.direction,
        )),
        _ => None,
    }
}

const NEWEST_ORDER: &str = "p.taken_ts DESC, p.uid ASC, p.pid ASC";
const NEWEST_ORDER_REV: &str = "p.taken_ts ASC, p.uid DESC, p.pid DESC";
/// Oldest non-NULL phase order (served by scanning `idx_photos_taken` backward).
const OLDEST_NONNULL_ORDER: &str = "p.taken_ts ASC, p.uid DESC, p.pid DESC";
/// Reverse of [`OLDEST_NONNULL_ORDER`] for Before-cursor fetches.
const OLDEST_NONNULL_REV: &str = "p.taken_ts DESC, p.uid ASC, p.pid ASC";
const NONNULL_TAKEN_COND: &str = "p.taken_ts IS NOT NULL";
const NULL_TAKEN_COND: &str = "p.taken_ts IS NULL";
/// Oldest NULL-tail order (uid/pid ASC).
const OLDEST_NULL_ORDER: &str = "p.uid ASC, p.pid ASC";
/// Reverse of [`OLDEST_NULL_ORDER`] for Before-cursor fetches.
const OLDEST_NULL_REV: &str = "p.uid DESC, p.pid DESC";
/// Single-query expression of the full Oldest order (used by search/by-post paths).
const OLDEST_TOTAL_ORDER: &str = "(p.taken_ts IS NULL) ASC, p.taken_ts ASC, \
    CASE WHEN p.taken_ts IS NULL THEN p.uid END ASC, \
    CASE WHEN p.taken_ts IS NOT NULL THEN p.uid END DESC, \
    CASE WHEN p.taken_ts IS NULL THEN p.pid END ASC, \
    CASE WHEN p.taken_ts IS NOT NULL THEN p.pid END DESC";

/// Keyset predicate for the newest order (taken DESC NULLS LAST, uid/pid ASC).
fn newest_keyset(
    dir: PhotoCursorDirection,
    ts: Option<f64>,
    cu: &str,
    cp: &str,
) -> (String, Vec<Value>) {
    let after = matches!(dir, PhotoCursorDirection::After);
    match (after, ts) {
        (true, Some(t)) => (
            "(p.taken_ts IS NULL OR p.taken_ts < ? OR (p.taken_ts = ? AND (p.uid > ? OR (p.uid = ? AND p.pid > ?))))"
                .to_owned(),
            vec![
                Value::Real(t),
                Value::Real(t),
                Value::Text(cu.to_owned()),
                Value::Text(cu.to_owned()),
                Value::Text(cp.to_owned()),
            ],
        ),
        (true, None) => (
            "(p.taken_ts IS NULL AND (p.uid > ? OR (p.uid = ? AND p.pid > ?)))".to_owned(),
            vec![
                Value::Text(cu.to_owned()),
                Value::Text(cu.to_owned()),
                Value::Text(cp.to_owned()),
            ],
        ),
        (false, Some(t)) => newer_taken_cond(t, cu, cp),
        (false, None) => (
            "(p.taken_ts IS NOT NULL OR (p.taken_ts IS NULL AND (p.uid < ? OR (p.uid = ? AND p.pid < ?))))"
                .to_owned(),
            vec![
                Value::Text(cu.to_owned()),
                Value::Text(cu.to_owned()),
                Value::Text(cp.to_owned()),
            ],
        ),
    }
}

// Give SQLite an inclusive index bound before resolving ties at the cursor.
fn newer_taken_cond(t: f64, cu: &str, cp: &str) -> (String, Vec<Value>) {
    (
        "p.taken_ts >= ? AND (p.taken_ts > ? OR (p.uid, p.pid) < (?, ?))".to_owned(),
        vec![
            Value::Real(t),
            Value::Real(t),
            Value::Text(cu.to_owned()),
            Value::Text(cp.to_owned()),
        ],
    )
}

fn older_taken_cond(t: f64, cu: &str, cp: &str) -> (String, Vec<Value>) {
    (
        "p.taken_ts <= ? AND (p.taken_ts < ? OR (p.uid, p.pid) > (?, ?))".to_owned(),
        vec![
            Value::Real(t),
            Value::Real(t),
            Value::Text(cu.to_owned()),
            Value::Text(cp.to_owned()),
        ],
    )
}

fn null_keyset_cond(after: bool, cu: &str, cp: &str) -> (String, Vec<Value>) {
    let op = if after { ">" } else { "<" };
    (
        format!("(p.uid {op} ? OR (p.uid = ? AND p.pid {op} ?))"),
        vec![
            Value::Text(cu.to_owned()),
            Value::Text(cu.to_owned()),
            Value::Text(cp.to_owned()),
        ],
    )
}

fn fetch_oldest_cursor_page(
    conn: &Connection,
    built: &ScopeSql,
    cu: &str,
    cp: &str,
    ts: Option<f64>,
    dir: PhotoCursorDirection,
    limit: i64,
) -> Result<Vec<RowOut>, DbError> {
    let after = matches!(dir, PhotoCursorDirection::After);
    match (after, ts) {
        (true, Some(t)) => {
            let (kcond, kvals) = newer_taken_cond(t, cu, cp);
            let mut rows = fetch_rows(
                conn,
                built,
                &[NONNULL_TAKEN_COND.to_owned(), kcond],
                &kvals,
                OLDEST_NONNULL_ORDER,
                limit,
                0,
            )?;
            if let Some(need) = remaining_limit(limit, rows.len()) {
                let tail = fetch_rows(
                    conn,
                    built,
                    &[NULL_TAKEN_COND.to_owned()],
                    &[],
                    OLDEST_NULL_ORDER,
                    need,
                    0,
                )?;
                rows.extend(tail);
            }
            Ok(rows)
        }
        (true, None) => {
            let (kcond, kvals) = null_keyset_cond(true, cu, cp);
            fetch_rows(
                conn,
                built,
                &[NULL_TAKEN_COND.to_owned(), kcond],
                &kvals,
                OLDEST_NULL_ORDER,
                limit,
                0,
            )
        }
        (false, Some(t)) => {
            let (kcond, kvals) = older_taken_cond(t, cu, cp);
            let mut rows = fetch_rows(
                conn,
                built,
                &[NONNULL_TAKEN_COND.to_owned(), kcond],
                &kvals,
                OLDEST_NONNULL_REV,
                limit,
                0,
            )?;
            rows.reverse();
            Ok(rows)
        }
        (false, None) => {
            let (kcond, kvals) = null_keyset_cond(false, cu, cp);
            let mut rows = fetch_rows(
                conn,
                built,
                &[NULL_TAKEN_COND.to_owned(), kcond],
                &kvals,
                OLDEST_NULL_REV,
                limit,
                0,
            )?;
            rows.reverse();
            if let Some(need) = remaining_limit(limit, rows.len()) {
                let mut head = fetch_rows(
                    conn,
                    built,
                    &[NONNULL_TAKEN_COND.to_owned()],
                    &[],
                    OLDEST_NONNULL_REV,
                    need,
                    0,
                )?;
                head.reverse();
                head.extend(rows);
                rows = head;
            }
            Ok(rows)
        }
    }
}

fn remaining_limit(limit: i64, fetched: usize) -> Option<i64> {
    let have = i64::try_from(fetched).unwrap_or(i64::MAX);
    (have < limit).then(|| limit - have)
}

fn page_count(total: i64, per_page: i64) -> i64 {
    let raw = total.unsigned_abs().div_ceil(per_page.unsigned_abs());
    i64::try_from(raw).unwrap_or(i64::MAX).max(1)
}

/// Two-phase Oldest fetch: non-NULL taken rows via the taken index (backward
/// scan), then the NULL tail in uid/pid ASC order. Both phases are index-served.
fn fetch_oldest_page(
    conn: &Connection,
    built: &ScopeSql,
    offset: i64,
    limit: i64,
    cursor_hint: Option<PhotoCursorHint<'_>>,
) -> Result<Vec<RowOut>, DbError> {
    if let Some((cu, cp, rev_ts, dir)) = taken_cursor_parts(cursor_hint) {
        let ts = f64_from_rev_bits(rev_ts);
        return fetch_oldest_cursor_page(conn, built, cu, cp, ts, dir, limit);
    }

    // A first page cannot skip past the first partition. Probe it directly
    // and fill any remaining slots from the tail, without counting millions.
    let nonnull_total = if offset == 0 {
        limit
    } else {
        count_built_scope(conn, built, &[NONNULL_TAKEN_COND.to_owned()], &[])?
    };
    if offset < nonnull_total {
        let take = limit.min(nonnull_total - offset);
        let mut rows = fetch_rows(
            conn,
            built,
            &[NONNULL_TAKEN_COND.to_owned()],
            &[],
            OLDEST_NONNULL_ORDER,
            take,
            offset,
        )?;
        if let Some(need) = remaining_limit(limit, rows.len()) {
            let tail = fetch_rows(
                conn,
                built,
                &[NULL_TAKEN_COND.to_owned()],
                &[],
                OLDEST_NULL_ORDER,
                need,
                0,
            )?;
            rows.extend(tail);
        }
        Ok(rows)
    } else {
        fetch_rows(
            conn,
            built,
            &[NULL_TAKEN_COND.to_owned()],
            &[],
            OLDEST_NULL_ORDER,
            limit,
            offset - nonnull_total,
        )
    }
}

fn fetch_taken_page(
    conn: &Connection,
    scope: QueryScope<'_>,
    oldest: bool,
    offset: i64,
    limit: i64,
    cursor_hint: Option<PhotoCursorHint<'_>>,
) -> Result<Vec<RowOut>, DbError> {
    let built = build_scope(scope);
    if oldest {
        return fetch_oldest_page(conn, &built, offset, limit, cursor_hint);
    }
    if let Some((cu, cp, rev_ts, dir)) = taken_cursor_parts(cursor_hint) {
        let ts = f64_from_rev_bits(rev_ts);
        if let (PhotoCursorDirection::After, Some(t)) = (dir, ts) {
            // A single "(taken < bound OR taken IS NULL)" predicate forces
            // SQLite to walk the whole index before deep cursors. Seek the
            // non-null range, then cross into the null partition if needed.
            let (predicate, values) = older_taken_cond(t, cu, cp);
            let mut rows = fetch_rows(conn, &built, &[predicate], &values, NEWEST_ORDER, limit, 0)?;
            if let Some(need) = remaining_limit(limit, rows.len()) {
                rows.extend(fetch_rows(
                    conn,
                    &built,
                    &[NULL_TAKEN_COND.to_owned()],
                    &[],
                    NEWEST_ORDER,
                    need,
                    0,
                )?);
            }
            return Ok(rows);
        }
        let (keyset_sql, keyset_values) = newest_keyset(dir, ts, cu, cp);
        let order = match dir {
            PhotoCursorDirection::After => NEWEST_ORDER,
            PhotoCursorDirection::Before => NEWEST_ORDER_REV,
        };
        // Before: fetch in reversed order, then flip back to forward order.
        let before = matches!(dir, PhotoCursorDirection::Before);
        let mut rows = fetch_rows(conn, &built, &[keyset_sql], &keyset_values, order, limit, 0)?;
        if before {
            rows.reverse();
        }
        return Ok(rows);
    }
    fetch_rows(conn, &built, &[], &[], NEWEST_ORDER, limit, offset)
}

fn is_global_scope(scope: QueryScope<'_>) -> bool {
    scope.album_num.is_none() && scope.uid.is_none() && scope.parsed_status.is_none()
}

fn phase1_cond(kind: PairKind) -> &'static str {
    match kind {
        PairKind::Uploads => "p.uploaded_ms IS NOT NULL",
        PairKind::Score => "p.score_sort IS NOT NULL",
    }
}

fn phase2_cond(kind: PairKind) -> &'static str {
    match kind {
        PairKind::Uploads => "p.uploaded_ms IS NULL",
        PairKind::Score => "p.score_sort IS NULL",
    }
}

fn phase1_order(kind: PairKind, global: bool, reversed: bool) -> String {
    match (kind, global, reversed) {
        (PairKind::Uploads, true, false) => "p.uploaded_ms DESC, p.uid ASC, p.pid ASC".to_owned(),
        (PairKind::Uploads, true, true) => "p.uploaded_ms ASC, p.uid DESC, p.pid DESC".to_owned(),
        (PairKind::Uploads, false, false) => {
            "p.uploaded_ms DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC".to_owned()
        }
        (PairKind::Uploads, false, true) => {
            "p.uploaded_ms ASC, p.taken_ts ASC, p.uid DESC, p.pid DESC".to_owned()
        }
        (PairKind::Score, _, false) => {
            "p.score_sort DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC".to_owned()
        }
        (PairKind::Score, _, true) => {
            "p.score_sort ASC, p.taken_ts ASC, p.uid DESC, p.pid DESC".to_owned()
        }
    }
}

/// Global uploads break ties by ID alone. All other pairs use the newest order.
fn pair_keyset(
    kind: PairKind,
    global: bool,
    dir: PhotoCursorDirection,
    c1: u64,
    c2: u64,
    cu: &str,
    cp: &str,
) -> (String, Vec<Value>) {
    let (column, value) = match kind {
        PairKind::Uploads => ("p.uploaded_ms", Value::Integer(rev_epoch_ms_to_i64(c1))),
        PairKind::Score => (
            "p.score_sort",
            Value::Real(f64_from_rev_bits(c1).unwrap_or(0.0)),
        ),
    };
    let (op, id_op) = match dir {
        PhotoCursorDirection::After => ("<", ">"),
        PhotoCursorDirection::Before => (">", "<"),
    };
    let (ties, tie_values) = if matches!(kind, PairKind::Uploads) && global {
        (
            format!("(p.uid, p.pid) {id_op} (?, ?)"),
            vec![Value::Text(cu.to_owned()), Value::Text(cp.to_owned())],
        )
    } else {
        newest_keyset(dir, f64_from_rev_bits(c2), cu, cp)
    };
    let mut values = vec![value.clone(), value];
    values.extend(tie_values);
    (
        format!("{column} {op}= ? AND ({column} {op} ? OR ({ties}))"),
        values,
    )
}

fn fetch_pair_cursor_page(
    conn: &Connection,
    kind: PairKind,
    built: &ScopeSql,
    global: bool,
    cu: &str,
    cp: &str,
    c1: u64,
    c2: u64,
    dir: PhotoCursorDirection,
    limit: i64,
) -> Result<Vec<RowOut>, DbError> {
    let after = matches!(dir, PhotoCursorDirection::After);
    if c1 == u64::MAX {
        // Cursor sits in the unindexed tail: newest-order keyset over phase 2.
        let ts = f64_from_rev_bits(c2);
        let (keyset_sql, values) = newest_keyset(dir, ts, cu, cp);
        let order = if after {
            NEWEST_ORDER
        } else {
            NEWEST_ORDER_REV
        };
        let mut rows = fetch_rows(
            conn,
            built,
            &[phase2_cond(kind).to_owned(), keyset_sql],
            &values,
            order,
            limit,
            0,
        )?;
        if !after {
            rows.reverse();
            if let Some(need) = remaining_limit(limit, rows.len()) {
                // Fill from the end of phase 1.
                let mut head = fetch_rows(
                    conn,
                    built,
                    &[phase1_cond(kind).to_owned()],
                    &[],
                    &phase1_order(kind, global, true),
                    need,
                    0,
                )?;
                head.reverse();
                head.extend(rows);
                rows = head;
            }
        }
        return Ok(rows);
    }
    let (keyset_sql, values) = pair_keyset(kind, global, dir, c1, c2, cu, cp);
    let order = phase1_order(kind, global, !after);
    let mut rows = fetch_rows(
        conn,
        built,
        &[phase1_cond(kind).to_owned(), keyset_sql],
        &values,
        &order,
        limit,
        0,
    )?;
    if !after {
        rows.reverse();
        return Ok(rows);
    }
    if let Some(need) = remaining_limit(limit, rows.len()) {
        let tail = fetch_rows(
            conn,
            built,
            &[phase2_cond(kind).to_owned()],
            &[],
            NEWEST_ORDER,
            need,
            0,
        )?;
        rows.extend(tail);
    }
    Ok(rows)
}

fn fetch_pair_page(
    conn: &Connection,
    kind: PairKind,
    scope: QueryScope<'_>,
    offset: i64,
    limit: i64,
    cursor_hint: Option<PhotoCursorHint<'_>>,
) -> Result<Vec<RowOut>, DbError> {
    let built = build_scope(scope);
    let global = is_global_scope(scope);

    if let Some((cu, cp, c1, c2, dir)) = pair_cursor_parts(kind, cursor_hint) {
        return fetch_pair_cursor_page(conn, kind, &built, global, cu, cp, c1, c2, dir, limit);
    }

    // Offset path: phase 1 slice first, then the phase-2 tail.
    // A first page cannot skip past the first partition. Probe it directly
    // and fill any remaining slots from the tail, without counting millions.
    let phase1_total = if offset == 0 {
        limit
    } else {
        count_scope(conn, scope, &[phase1_cond(kind).to_owned()], Vec::new())?
    };
    if offset < phase1_total {
        let take = limit.min(phase1_total - offset);
        let mut rows = fetch_rows(
            conn,
            &built,
            &[phase1_cond(kind).to_owned()],
            &[],
            &phase1_order(kind, global, false),
            take,
            offset,
        )?;
        if let Some(need) = remaining_limit(limit, rows.len()) {
            let tail = fetch_rows(
                conn,
                &built,
                &[phase2_cond(kind).to_owned()],
                &[],
                NEWEST_ORDER,
                need,
                0,
            )?;
            rows.extend(tail);
        }
        Ok(rows)
    } else {
        fetch_rows(
            conn,
            &built,
            &[phase2_cond(kind).to_owned()],
            &[],
            NEWEST_ORDER,
            limit,
            offset - phase1_total,
        )
    }
}

fn empty_page(page: i64, per_page: i64, total: i64, pages: i64) -> PhotosPageWithBoundary {
    PhotosPageWithBoundary {
        page: PhotosPage {
            items: Vec::new(),
            total,
            page,
            per_page,
            pages,
        },
        boundary: None,
    }
}

fn term_escape(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out.insert(0, '%');
    out
}

const NOTE_PREFIX: &str = "note:";

enum SearchSpec {
    None,
    AnyNote,
    NoteSubstring(String),
}

impl SearchSpec {
    fn from_raw(q: Option<&str>) -> Self {
        let term = q.map_or("", str::trim);
        if term.is_empty() {
            return Self::None;
        }
        let note_term = term
            .get(..NOTE_PREFIX.len())
            .filter(|p| p.eq_ignore_ascii_case(NOTE_PREFIX))
            .and_then(|_| term.get(NOTE_PREFIX.len()..))
            .unwrap_or(term)
            .trim();
        if note_term.is_empty() {
            Self::AnyNote
        } else {
            Self::NoteSubstring(vietnamese_fold(note_term))
        }
    }

    fn is_active(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn cond(&self) -> (Option<String>, Vec<Value>) {
        match self {
            Self::None => (None, Vec::new()),
            Self::AnyNote => (Some("p.note_fold IS NOT NULL".to_owned()), Vec::new()),
            Self::NoteSubstring(needle) => (
                Some("p.note_fold IS NOT NULL AND p.note_fold LIKE ? ESCAPE '\\'".to_owned()),
                vec![Value::Text(term_escape(needle))],
            ),
        }
    }
}

fn search_order_sql(order: PhotoSortOrder) -> &'static str {
    match order {
        PhotoSortOrder::Newest => NEWEST_ORDER,
        // Search path shares the browse Oldest total order (see OLDEST_TOTAL_ORDER).
        PhotoSortOrder::Oldest => OLDEST_TOTAL_ORDER,
        PhotoSortOrder::Uploads => "p.uploaded_ms DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC",
        PhotoSortOrder::Score => "p.score_sort DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC",
    }
}

fn rows_to_items(rows: Vec<RowOut>) -> Vec<PhotoItem> {
    rows.into_iter()
        .map(|r| r.photo.to_photo_item(&r.uid, &r.pid, r.album_name))
        .collect()
}

/// Query one filtered, paginated page of photos, returning optional keyset cursor boundaries.
pub(crate) fn query_photos_with_cursor(
    conn: &Connection,
    filter: &PhotoFilterParams<'_>,
    known_total: Option<i64>,
    cursor_hint: Option<PhotoCursorHint<'_>>,
) -> Result<PhotosPageWithBoundary, DbError> {
    let per_page = filter.per_page.clamp(1, MAX_PER_PAGE);
    let page = filter.page.max(1);
    let offset_i64 = page.saturating_sub(1).saturating_mul(per_page);

    let search = SearchSpec::from_raw(filter.q);
    if search.is_active() {
        let (scope, _, invalid_status) = resolve_query_scope(conn, filter)?;
        let (note_sql, values) = search.cond();
        let conds: Vec<String> = note_sql.into_iter().collect();
        let total = match known_total {
            Some(total) => total.max(0),
            None if invalid_status => 0,
            None => count_scope(conn, scope, &conds, values.clone())?,
        };
        let pages = page_count(total, per_page);
        if offset_i64 >= total || scope.album_missing || invalid_status {
            return Ok(empty_page(page, per_page, total, pages));
        }
        let mut built = build_scope(scope);
        let indexed_oldest = filter.order == PhotoSortOrder::Oldest && is_global_scope(scope);
        if filter.order == PhotoSortOrder::Newest || indexed_oldest {
            built.indexed_by = Some("idx_photos_note_taken".to_owned());
        }
        let rows = if indexed_oldest {
            // The note index has the same taken/UID/PID keys as global browsing.
            // Read dated matches in reverse, then the NULL tail in forward order.
            built.conds.extend(conds);
            built.values.extend(values);
            fetch_oldest_page(conn, &built, offset_i64, per_page, None)?
        } else {
            fetch_rows(
                conn,
                &built,
                &conds,
                &values,
                search_order_sql(filter.order),
                per_page,
                offset_i64,
            )?
        };
        return Ok(PhotosPageWithBoundary {
            page: PhotosPage {
                items: rows_to_items(rows),
                total,
                page,
                per_page,
                pages,
            },
            boundary: None,
        });
    }

    let (scope, status_opt, invalid_status) = resolve_query_scope(conn, filter)?;

    let total = match known_total {
        Some(total) => total.max(0),
        None => count_scope(conn, scope, &[], Vec::new())?,
    };
    let pages = page_count(total, per_page);
    if offset_i64 >= total
        || scope.album_missing
        || invalid_status
        || usize::try_from(offset_i64).is_err()
    {
        return Ok(empty_page(page, per_page, total, pages));
    }

    let limit = per_page;
    let status_non_uploaded = status_opt.is_some_and(|s| !is_uploaded_at_status(s));
    let (rows, make_cursor): (Vec<RowOut>, CursorMaker) = match filter.order {
        PhotoSortOrder::Newest => (
            fetch_taken_page(conn, scope, false, offset_i64, limit, cursor_hint)?,
            Box::new(|r: &RowOut| make_taken_cursor(r)),
        ),
        PhotoSortOrder::Oldest => (
            fetch_taken_page(conn, scope, true, offset_i64, limit, cursor_hint)?,
            Box::new(|r: &RowOut| make_taken_cursor(r)),
        ),
        PhotoSortOrder::Uploads if status_non_uploaded => (
            fetch_taken_page(conn, scope, false, offset_i64, limit, cursor_hint)?,
            Box::new(|r: &RowOut| make_taken_cursor(r)),
        ),
        PhotoSortOrder::Uploads => {
            let global = is_global_scope(scope);
            (
                fetch_pair_page(
                    conn,
                    PairKind::Uploads,
                    scope,
                    offset_i64,
                    limit,
                    cursor_hint,
                )?,
                Box::new(move |r: &RowOut| make_uploaded_cursor(r, global)),
            )
        }
        PhotoSortOrder::Score => (
            fetch_pair_page(conn, PairKind::Score, scope, offset_i64, limit, cursor_hint)?,
            Box::new(|r: &RowOut| make_score_cursor(r)),
        ),
    };

    let boundary = rows
        .first()
        .zip(rows.last())
        .map(|(f, l)| PhotoPageBoundary {
            first: make_cursor(f),
            last: make_cursor(l),
        });
    let items = rows_to_items(rows);
    Ok(PhotosPageWithBoundary {
        page: PhotosPage {
            items,
            total,
            page,
            per_page,
            pages,
        },
        boundary,
    })
}

/// Query one filtered, paginated page of photos, reusing `known_total` when provided.
pub(crate) fn query_photos_with_total(
    conn: &Connection,
    filter: &PhotoFilterParams<'_>,
    known_total: Option<i64>,
) -> Result<PhotosPage, DbError> {
    query_photos_with_cursor(conn, filter, known_total, None).map(|res| res.page)
}

/// Query one filtered, paginated page of photos plus the matching total count.
pub(crate) fn query_photos(
    conn: &Connection,
    filter: &PhotoFilterParams<'_>,
) -> Result<PhotosPage, DbError> {
    query_photos_with_total(conn, filter, None)
}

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

/// Query filtered, paginated photos belonging to one `post_id`.
pub(crate) fn query_photos_by_post(
    conn: &Connection,
    filter: &PhotoFilterParams<'_>,
    post_id: &str,
) -> Result<PhotosPage, DbError> {
    let per_page = filter.per_page.clamp(1, MAX_PER_PAGE);
    let page = filter.page.max(1);
    let empty = |total: i64| PhotosPage {
        items: Vec::new(),
        total,
        page,
        per_page,
        pages: 1,
    };

    let album = filter.album.filter(|s| !s.is_empty());
    let album_num = match album {
        Some(name) => crate::albums::album_num_for_name_tx(conn, name)?,
        None => None,
    };
    if album.is_some() && album_num.is_none() {
        return Ok(empty(0));
    }
    let status_opt = filter.status.filter(|s| !s.is_empty());
    let parsed_status = match status_opt {
        Some(raw) => match raw.parse::<PhotoStatus>() {
            Ok(st) => Some(st),
            Err(_) => return Ok(empty(0)),
        },
        None => None,
    };

    let scope = QueryScope {
        album_num,
        album_missing: false,
        uid: filter.uid.filter(|s| !s.is_empty()),
        parsed_status,
    };
    let built = build_scope(scope);
    let search = SearchSpec::from_raw(filter.q);
    let (note_cond, note_values) = search.cond();
    let mut conds: Vec<String> = vec!["p.post_id = ?".to_owned()];
    let mut values: Vec<Value> = vec![Value::Text(post_id.to_owned())];
    if let Some(c) = note_cond {
        conds.push(c);
        values.extend(note_values);
    }
    let total = count_scope(conn, scope, &conds, values.clone())?;
    let pages = page_count(total, per_page);
    let offset_i64 = page.saturating_sub(1).saturating_mul(per_page);
    if offset_i64 >= total {
        return Ok(PhotosPage {
            items: Vec::new(),
            total,
            page,
            per_page,
            pages,
        });
    }
    let order = match filter.order {
        PhotoSortOrder::Newest => NEWEST_ORDER,
        PhotoSortOrder::Oldest => OLDEST_TOTAL_ORDER,
        PhotoSortOrder::Uploads => "p.uploaded_ms DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC",
        PhotoSortOrder::Score => "p.score_sort DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC",
    };
    let rows = fetch_rows(conn, &built, &conds, &values, order, per_page, offset_i64)?;
    Ok(PhotosPage {
        items: rows_to_items(rows),
        total,
        page,
        per_page,
        pages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_note_first_page_only_reads_the_requested_index_window() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO albums(album_num,name) VALUES (1,'Album');
             INSERT INTO users(uid,album_num) VALUES ('u',1);
             WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold)
             SELECT 'u',printf('p%05d',n),'post',n,'synthetic note' FROM ids;
             ANALYZE;",
        )
        .unwrap();
        let mut callbacks = 0;
        conn.progress_handler(
            100,
            Some(move || {
                callbacks += 1;
                callbacks >= 80
            }),
        )
        .unwrap();
        let got = query_photos_with_cursor(
            &conn,
            &PhotoFilterParams {
                q: Some("note:"),
                order: PhotoSortOrder::Oldest,
                page: 1,
                per_page: 21,
                ..Default::default()
            },
            Some(10_000),
            None,
        )
        .unwrap()
        .page;
        assert_eq!((got.total, got.items.len()), (10_000, 21));
        assert_eq!(got.items[0].pid, "p00001");
        assert_eq!(got.items[20].pid, "p00021");
    }

    #[test]
    fn oldest_substring_pages_keep_dated_ties_and_matching_null_tail() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold) VALUES
               ('a','z','p',2,'red'),('b','a','p',2,'red'),('b','c','p',2,'red'),
               ('a','other','p',1,'blue'),('a','n','p',NULL,'red'),
               ('b','n','p',NULL,'red'),('a','skip','p',NULL,NULL);",
        )
        .unwrap();
        for (page, expected) in [
            (1, vec![("b", "c"), ("b", "a")]),
            (2, vec![("a", "z"), ("a", "n")]),
            (3, vec![("b", "n")]),
        ] {
            let got = query_photos_with_cursor(
                &conn,
                &PhotoFilterParams {
                    q: Some("rEd"),
                    order: PhotoSortOrder::Oldest,
                    page,
                    per_page: 2,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap()
            .page;
            assert_eq!(got.total, 5);
            assert_eq!(
                got.items
                    .iter()
                    .map(|p| (p.uid.as_str(), p.pid.as_str()))
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn deep_newest_page_stays_scoped_across_ties_and_the_null_partition() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO albums(album_num, name) VALUES(1, 'Album');
             INSERT INTO users(uid, album_num) VALUES('a',1),('b',1);
             INSERT INTO photos(uid,pid,post_id,taken_ts) VALUES
               ('a','z','post',3),('b','z','post',3),('a','a','post',2),
               ('b','b','post',2),('a','n','post',NULL),('b','n','post',NULL),
               ('other','hidden','post',2);",
        )
        .unwrap();
        let filter = PhotoFilterParams {
            album: Some("Album"),
            page: 2,
            per_page: 3,
            ..Default::default()
        };
        let jump = query_photos_with_cursor(&conn, &filter, None, None).unwrap();
        let first =
            query_photos_with_cursor(&conn, &PhotoFilterParams { page: 1, ..filter }, None, None)
                .unwrap();
        let next = query_photos_with_cursor(
            &conn,
            &filter,
            Some(6),
            Some(PhotoCursorHint {
                direction: PhotoCursorDirection::After,
                key: &first.boundary.unwrap().last,
            }),
        )
        .unwrap();
        for result in [jump, next] {
            let ids: Vec<_> = result
                .page
                .items
                .iter()
                .map(|p| (p.uid.as_str(), p.pid.as_str(), p.album_name.as_deref()))
                .collect();
            assert_eq!(
                ids,
                [
                    ("b", "b", Some("Album")),
                    ("a", "n", Some("Album")),
                    ("b", "n", Some("Album"))
                ]
            );
        }
    }

    #[test]
    fn first_sorted_page_fills_from_the_second_partition() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO photos(uid,pid,post_id,taken_ts,uploaded_ms,score_sort) VALUES
               ('u','dated','post',1,1000,1),('u','null','post',NULL,NULL,NULL);",
        )
        .unwrap();
        for order in [
            PhotoSortOrder::Oldest,
            PhotoSortOrder::Score,
            PhotoSortOrder::Uploads,
        ] {
            let filter = PhotoFilterParams {
                page: 1,
                per_page: 3,
                order,
                ..Default::default()
            };
            let page = query_photos_with_total(&conn, &filter, Some(2)).unwrap();
            assert_eq!(
                page.items
                    .iter()
                    .map(|p| p.pid.as_str())
                    .collect::<Vec<_>>(),
                ["dated", "null"]
            );
        }
    }

    #[test]
    fn deep_next_page_stays_within_a_bounded_sqlite_work_budget() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts)
             SELECT 'u',printf('p%05d',n),'post',n FROM seq;
             ANALYZE;",
        )
        .unwrap();
        // More than enough for a 21-item page, but an index walk through
        // the preceding 9,975 items exceeds this machine-independent budget.
        let mut batches = 0;
        conn.progress_handler(
            1000,
            Some(move || {
                batches += 1;
                batches >= 30
            }),
        )
        .unwrap();
        let key = PhotoCursorKey::Taken {
            rev_taken: rev_f64_bits(Some(26.0)),
            uid: "u".into(),
            pid: "p00026".into(),
        };
        let next = query_photos_with_cursor(
            &conn,
            &PhotoFilterParams {
                page: 476,
                per_page: 21,
                ..Default::default()
            },
            Some(10000),
            Some(PhotoCursorHint {
                direction: PhotoCursorDirection::After,
                key: &key,
            }),
        )
        .unwrap();
        assert_eq!(next.page.items.len(), 21);
        assert_eq!(next.page.items.first().unwrap().pid, "p00025");
        assert_eq!(next.page.items.last().unwrap().pid, "p00005");
    }

    #[test]
    fn known_note_count_limits_a_warm_search_to_the_requested_rows() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&db).unwrap();
        db.execute_batch(
            "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
             INSERT INTO photos(uid,pid,post_id,taken_ts,note_fold)
             SELECT 'u',printf('p%05d',n),'post',n,'synthetic note' FROM ids;
             ANALYZE;",
        )
        .unwrap();
        // A page and its small offset finish comfortably below this bound.
        // Counting every folded substring match again does not.
        db.progress_handler(12_000, Some(|| true)).unwrap();
        let result = query_photos_with_cursor(
            &db,
            &PhotoFilterParams {
                q: Some("note:synth"),
                page: 2,
                per_page: 21,
                ..Default::default()
            },
            Some(10000),
            None,
        )
        .unwrap();
        assert_eq!(result.page.total, 10000);
        assert_eq!(result.page.items.len(), 21);
        assert_eq!(result.page.items[0].pid, "p09979");
    }

    #[test]
    fn a_cached_note_count_never_fabricates_items_in_a_missing_scope_or_page() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO photos(uid,pid,post_id,note_fold) VALUES('u','real','post','example');",
        )
        .unwrap();
        let base = PhotoFilterParams {
            q: Some("note:example"),
            page: 1,
            per_page: 1,
            ..Default::default()
        };
        let valid = query_photos_with_total(&conn, &base, Some(10)).unwrap();
        assert_eq!(valid.items[0].pid, "real");
        for filter in [
            PhotoFilterParams { page: 2, ..base },
            PhotoFilterParams {
                album: Some("unknown"),
                ..base
            },
            PhotoFilterParams {
                status: Some("unknown"),
                ..base
            },
        ] {
            let result = query_photos_with_cursor(&conn, &filter, Some(10), None).unwrap();
            assert!(result.page.items.is_empty());
            assert_eq!(result.page.total, 10);
            assert!(result.boundary.is_none());
        }
    }

    #[test]
    fn previous_page_seeks_directly_to_the_taken_cursor() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&conn).unwrap();
        conn.execute_batch(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 1000)
             INSERT INTO photos (uid, pid, post_id, taken_ts)
             SELECT 'u', printf('p%04d', n), 'post', n / 2 FROM seq;",
        )
        .unwrap();
        let (predicate, values) =
            newest_keyset(PhotoCursorDirection::Before, Some(490.0), "u", "p0981");
        let mut stmt = conn
            .prepare(&format!(
                "SELECT p.pid FROM photos p WHERE {predicate} ORDER BY {NEWEST_ORDER_REV} LIMIT 21"
            ))
            .unwrap();
        let first: String = stmt
            .query_row(rusqlite::params_from_iter(values), |row| row.get(0))
            .unwrap();
        assert_eq!(first, "p0980");
        assert_eq!(stmt.get_status(rusqlite::StatementStatus::FullscanStep), 0);
    }
}
