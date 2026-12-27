use rusqlite::Connection;
use rusqlite::types::Value;
use w2g_core::constants::{PHOTO_DUPLICATE, PHOTO_TRASHED, PHOTO_UPLOADED};
use w2g_core::models::PhotoStatus;

use super::PhotoFilterParams;
use crate::error::DbError;

#[derive(Clone, Copy)]
pub(crate) struct QueryScope<'a> {
    pub(crate) album_num: Option<u32>,
    pub(crate) album_missing: bool,
    pub(crate) uid: Option<&'a str>,
    pub(crate) parsed_status: Option<PhotoStatus>,
}

pub(super) fn is_uploaded_at_status(status: &str) -> bool {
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
pub(super) struct ScopeSql {
    pub(super) from: String,
    pub(super) conds: Vec<String>,
    pub(super) values: Vec<Value>,
    pub(super) indexed_by: Option<String>,
}

pub(super) fn build_scope(scope: QueryScope<'_>) -> ScopeSql {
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
    pub(super) fn where_clause(&self, extra: &[String]) -> String {
        let mut all: Vec<String> = self.conds.clone();
        all.extend(extra.iter().cloned());
        if all.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", all.join(" AND "))
        }
    }
}

pub(super) fn count_scope(
    conn: &Connection,
    scope: QueryScope<'_>,
    extra_conds: &[String],
    extra_values: &[Value],
) -> Result<i64, DbError> {
    if scope.album_missing {
        return Ok(0);
    }
    count_built_scope(conn, &build_scope(scope), extra_conds, extra_values)
}

pub(super) fn count_built_scope(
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
