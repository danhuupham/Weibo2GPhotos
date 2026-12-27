use rusqlite::Connection;
use rusqlite::types::Value;

use super::scope::{ScopeSql, build_scope, count_built_scope, count_scope};
use super::{PhotoCursorDirection, PhotoCursorHint, PhotoCursorKey, QueryScope};
use crate::error::DbError;
use crate::rows::{PHOTO_COLUMNS, StoredPhoto, photo_from_row};
use crate::values::{f64_from_rev_bits, rev_epoch_ms_to_i64, rev_epoch_ms_u64, rev_f64_bits};

pub(super) type CursorMaker = Box<dyn Fn(&RowOut) -> PhotoCursorKey>;

pub(super) struct RowOut {
    pub(super) uid: String,
    pub(super) pid: String,
    pub(super) photo: StoredPhoto,
    pub(super) album_name: Option<String>,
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

pub(super) fn fetch_rows(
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

pub(super) fn make_taken_cursor(row: &RowOut) -> PhotoCursorKey {
    PhotoCursorKey::Taken {
        rev_taken: rev_f64_bits(row.photo.taken_ts),
        uid: row.uid.clone(),
        pid: row.pid.clone(),
    }
}

pub(super) fn make_uploaded_cursor(row: &RowOut, global_scope: bool) -> PhotoCursorKey {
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

pub(super) fn make_score_cursor(row: &RowOut) -> PhotoCursorKey {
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
pub(super) enum PairKind {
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

pub(super) const NEWEST_ORDER: &str = "p.taken_ts DESC, p.uid ASC, p.pid ASC";
pub(super) const NEWEST_ORDER_REV: &str = "p.taken_ts ASC, p.uid DESC, p.pid DESC";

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
pub(super) const OLDEST_TOTAL_ORDER: &str = "(p.taken_ts IS NULL) ASC, p.taken_ts ASC, \
    CASE WHEN p.taken_ts IS NULL THEN p.uid END ASC, \
    CASE WHEN p.taken_ts IS NOT NULL THEN p.uid END DESC, \
    CASE WHEN p.taken_ts IS NULL THEN p.pid END ASC, \
    CASE WHEN p.taken_ts IS NOT NULL THEN p.pid END DESC";

/// Keyset predicate for the newest order (taken DESC NULLS LAST, uid/pid ASC).
pub(super) fn newest_keyset(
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

pub(super) fn page_count(total: i64, per_page: i64) -> i64 {
    let raw = total.unsigned_abs().div_ceil(per_page.unsigned_abs());
    i64::try_from(raw).unwrap_or(i64::MAX).max(1)
}

/// Two-phase Oldest fetch: non-NULL taken rows via the taken index (backward
/// scan), then the NULL tail in uid/pid ASC order. Both phases are index-served.
pub(super) fn fetch_oldest_page(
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

pub(super) fn fetch_taken_page(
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

pub(super) fn is_global_scope(scope: QueryScope<'_>) -> bool {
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

pub(super) fn fetch_pair_page(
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
        count_scope(conn, scope, &[phase1_cond(kind).to_owned()], &[])?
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
