use rusqlite::Connection;
use rusqlite::types::Value;
use w2g_core::models::PhotoStatus;
use w2g_core::text::vietnamese_fold;

use super::cursor::{
    CursorMaker, NEWEST_ORDER, OLDEST_TOTAL_ORDER, PairKind, RowOut, fetch_oldest_page,
    fetch_pair_page, fetch_rows, fetch_taken_page, is_global_scope, make_score_cursor,
    make_taken_cursor, make_uploaded_cursor, page_count,
};
use super::scope::{build_scope, count_scope, is_uploaded_at_status};
use super::{
    MAX_PER_PAGE, PhotoCursorHint, PhotoFilterParams, PhotoItem, PhotoPageBoundary, PhotoSortOrder,
    PhotosPage, PhotosPageWithBoundary, QueryScope, resolve_query_scope,
};
use crate::error::DbError;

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
            None => count_scope(conn, scope, &conds, &values)?,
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
        None => count_scope(conn, scope, &[], &[])?,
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
    let total = count_scope(conn, scope, &conds, &values)?;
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
