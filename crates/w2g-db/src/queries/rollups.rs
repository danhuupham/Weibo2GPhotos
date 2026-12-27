//! Failure triage, album/user rollups, and error classification over SQLite.

use std::collections::HashMap;
use std::sync::LazyLock;

use rusqlite::Connection;
use serde::Serialize;
use w2g_core::models::PhotoStatus;
use w2g_core::text::vietnamese_sort_key;

use crate::error::DbError;
use crate::rows::{PHOTO_COLUMNS, StoredPhoto, photo_from_row};

pub const MAX_FAILURE_ROWS: usize = 20_000;
pub const FAILURE_EXAMPLES: usize = 3;
/// Error-class fallback names truncate to this many chars; grouping keys depend on it, so keep stable.
pub const ERROR_CLASS_MAX_CHARS: usize = 64;

static HTTP_STATUS_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| w2g_core::compile_regex(r"(?i)\b(?:http(?: error)?|status)[ =]+([45]\d\d)\b"));
static URL_RE: LazyLock<regex::Regex> = LazyLock::new(|| w2g_core::compile_regex(r"https?://\S+"));
static DIGITS_RE: LazyLock<regex::Regex> = LazyLock::new(|| w2g_core::compile_regex(r"\d+"));
static SPACE_RE: LazyLock<regex::Regex> = LazyLock::new(|| w2g_core::compile_regex(r"\s+"));

const ERROR_CLASS_SPECS: [(&str, &str); 5] = [
    (
        "(?i)live photo video unavailable",
        "live photo clip unavailable",
    ),
    (
        "(?i)blackboxprotobuf|encoding field|protobuf",
        "upload protobuf encode",
    ),
    ("(?i)timed? ?out|timeout", "timeout"),
    (
        "(?i)connection|refused|reset by peer|unreachable",
        "connection error",
    ),
    (
        "(?i)shutdown|interrupted|stop requested|cancelling",
        "stopped mid-run",
    ),
];

static ERROR_CLASS_SET: LazyLock<regex::RegexSet> =
    LazyLock::new(|| w2g_core::compile_regex_set(ERROR_CLASS_SPECS.iter().map(|(p, _)| *p)));

#[derive(Debug, Clone, Serialize)]
pub struct FailureExample {
    pub uid: String,
    pub pid: String,
    pub filename: Option<String>,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub updated_at: String,
    pub taken_ts: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailureClass {
    pub class: String,
    pub count: i64,
    pub retrying: i64,
    pub dead: i64,
    pub worst_attempts: i64,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
    pub examples: Vec<FailureExample>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailuresPayload {
    pub retrying_total: i64,
    pub dead_total: i64,
    pub truncated: bool,
    pub classes: Vec<FailureClass>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlbumRow {
    pub album_name: String,
    pub uploaded: i64,
    pub uids: Option<String>,
}

/// Account fields displayed by the Photos filter; no progress rollups are needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoAccount {
    pub uid: String,
    pub screen_name: Option<String>,
    pub album: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserRow {
    pub uid: String,
    pub screen_name: Option<String>,
    pub discovery_completed: i64,
    pub full_sync_completed: i64,
    pub discovery_cursor: Option<String>,
    pub batches_synced: i64,
    pub updated_at: String,
    pub full_synced_at: Option<String>,
    pub posts_total: i64,
    pub posts_pending: i64,
    pub photos_pending: i64,
    pub photos_uploaded: i64,
    pub albums: Option<String>,
}

/// Fold a raw `last_error` string into a stable failure bucket name.
pub fn classify_error(message: Option<&str>) -> String {
    let text = message.unwrap_or("").trim();
    if text.is_empty() {
        return "unknown".to_owned();
    }
    if let Some(caps) = HTTP_STATUS_RE.captures(text) {
        return format!("http {}", &caps[1]);
    }
    if let Some(idx) = ERROR_CLASS_SET.matches(text).iter().next() {
        return ERROR_CLASS_SPECS[idx].1.to_owned();
    }
    let first_line = text.lines().next().unwrap_or("");
    let no_urls = URL_RE.replace_all(first_line, "<url>");
    let no_digits = DIGITS_RE.replace_all(&no_urls, "#");
    let collapsed = SPACE_RE.replace_all(&no_digits, " ");
    let truncated: String = collapsed.chars().take(ERROR_CLASS_MAX_CHARS).collect();
    let trimmed = truncated.trim();
    if trimmed.is_empty() {
        "unknown".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Per-group counters accumulated across failure rows.
#[derive(Default)]
pub(crate) struct FailureGroupStats {
    pub(crate) count: i64,
    pub(crate) retrying: i64,
    pub(crate) dead: i64,
    pub(crate) worst_attempts: i64,
    pub(crate) first_seen: Option<String>,
    pub(crate) last_seen: Option<String>,
}

impl FailureGroupStats {
    fn record(&mut self, ph: &StoredPhoto) {
        self.count += 1;
        if ph.status == PhotoStatus::Pending {
            self.retrying += 1;
        } else if ph.status == PhotoStatus::Failed {
            self.dead += 1;
        }
        self.worst_attempts = self.worst_attempts.max(ph.attempts);
        if !ph.updated_at.is_empty() {
            let seen = &ph.updated_at;
            self.first_seen = Some(match self.first_seen.take() {
                Some(prev) if prev.as_str() <= seen.as_str() => prev,
                _ => seen.clone(),
            });
            self.last_seen = Some(match self.last_seen.take() {
                Some(prev) if prev.as_str() >= seen.as_str() => prev,
                _ => seen.clone(),
            });
        }
    }
}

/// Scan failure rows (attempts DESC, taken DESC), decode each photo, and group by `key_fn`.
pub(crate) fn group_photo_failures<K, V>(
    conn: &Connection,
    mut key_fn: impl FnMut(&StoredPhoto) -> K,
    mut on_row: impl FnMut(&str, &str, StoredPhoto, &mut V),
) -> Result<HashMap<K, (FailureGroupStats, V)>, DbError>
where
    K: Eq + std::hash::Hash,
    V: Default,
{
    let sql = format!(
        "SELECT {PHOTO_COLUMNS} FROM photos \
         WHERE (status = 'pending' AND attempts > 0) OR status = 'failed' \
         ORDER BY attempts DESC, taken_ts DESC, uid ASC, pid ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut groups: HashMap<K, (FailureGroupStats, V)> = HashMap::new();
    while let Some(row) = rows.next()? {
        let uid: String = row.get(0)?;
        let pid: String = row.get(1)?;
        let ph = photo_from_row(row)?;
        let key = key_fn(&ph);
        let (stats, extra) = groups.entry(key).or_default();
        stats.record(&ph);
        on_row(&uid, &pid, ph, extra);
    }
    Ok(groups)
}

/// Group retrying pending rows (`attempts > 0`) and terminal `failed` rows by error class.
pub(crate) fn query_failures(conn: &Connection) -> Result<FailuresPayload, DbError> {
    query_failures_with_cap(conn, MAX_FAILURE_ROWS)
}

pub(crate) fn query_failures_with_cap(
    conn: &Connection,
    max_rows: usize,
) -> Result<FailuresPayload, DbError> {
    let mut retrying_total = 0_i64;
    let mut dead_total = 0_i64;
    let mut total_rows = 0_usize;

    let groups = group_photo_failures(
        conn,
        |ph| classify_error(ph.last_error.as_deref()),
        |uid, pid, ph, examples: &mut Vec<FailureExample>| {
            total_rows += 1;
            if ph.status == PhotoStatus::Failed {
                dead_total += 1;
            } else {
                retrying_total += 1;
            }
            if total_rows <= max_rows && examples.len() < FAILURE_EXAMPLES {
                examples.push(FailureExample {
                    uid: uid.to_owned(),
                    pid: pid.to_owned(),
                    filename: ph.filename,
                    status: ph.status.as_str().to_owned(),
                    attempts: ph.attempts,
                    last_error: ph.last_error,
                    updated_at: ph.updated_at,
                    taken_ts: ph.taken_ts,
                });
            }
        },
    )?;

    let truncated = total_rows > max_rows;
    let mut sorted_classes: Vec<FailureClass> = groups
        .into_iter()
        .map(|(class, (stats, examples))| FailureClass {
            class,
            count: stats.count,
            retrying: stats.retrying,
            dead: stats.dead,
            worst_attempts: stats.worst_attempts,
            first_seen: stats.first_seen,
            last_seen: stats.last_seen,
            examples,
        })
        .collect();
    sorted_classes.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.class.cmp(&b.class)));

    Ok(FailuresPayload {
        retrying_total,
        dead_total,
        truncated,
        classes: sorted_classes,
    })
}

/// List every album with its uploaded count and owning account UIDs.
pub(crate) fn query_albums(conn: &Connection) -> Result<Vec<AlbumRow>, DbError> {
    let mut by_album: HashMap<i64, (Vec<String>, i64)> = HashMap::new();
    {
        // Count each UID's contiguous uploaded index range without passing every
        // photo through GROUP BY or reading the ordered account roster twice.
        let mut stmt = conn.prepare(
            "SELECT u.uid, u.album_num, (SELECT COUNT(*) FROM photos p \
             WHERE p.uid = u.uid AND p.status = 'uploaded') \
             FROM users u WHERE u.album_num IS NOT NULL ORDER BY u.album_num, u.uid_rank, u.uid",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let group = by_album.entry(row.get(1)?).or_default();
            group.0.push(row.get(0)?);
            group.1 += row.get::<_, i64>(2)?;
        }
    }
    let mut stmt = conn.prepare("SELECT album_num, name FROM albums ORDER BY album_num")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let album_num: i64 = row.get(0)?;
        let (uids, uploaded) = by_album.remove(&album_num).unwrap_or_default();
        out.push(AlbumRow {
            album_name: row.get(1)?,
            uploaded,
            uids: (!uids.is_empty()).then(|| uids.join(",")),
        });
    }
    out.sort_by_key(|row| vietnamese_sort_key(&row.album_name));
    Ok(out)
}

/// Project account-picker rows without visiting the photo or post tables.
pub(crate) fn query_photo_accounts(conn: &Connection) -> Result<Vec<PhotoAccount>, DbError> {
    let mut statement = conn.prepare(
        "SELECT u.uid, u.screen_name, NULLIF(a.name, '') FROM users u \
         LEFT JOIN albums a ON a.album_num = u.album_num \
         ORDER BY u.updated_at DESC, u.uid",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(PhotoAccount {
            uid: row.get(0)?,
            screen_name: row.get(1)?,
            album: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Per-account discovery progress, photo counters, and owning album name.
pub(crate) fn query_users(conn: &Connection) -> Result<Vec<UserRow>, DbError> {
    let mut album_names: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT album_num, name FROM albums WHERE name <> ''")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            album_names.insert(row.get(0)?, row.get(1)?);
        }
    }
    let mut posts_total: HashMap<String, i64> = HashMap::new();
    let mut posts_pending: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT uid, status, COUNT(*) FROM posts GROUP BY uid, status")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let uid: String = row.get(0)?;
            let status: String = row.get(1)?;
            let count: i64 = row.get(2)?;
            *posts_total.entry(uid.clone()).or_insert(0) += count;
            if status == "pending" {
                posts_pending.insert(uid, count);
            }
        }
    }
    let mut photos_pending: HashMap<String, i64> = HashMap::new();
    let mut photos_uploaded: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT uid, status, COUNT(*) FROM photos \
             WHERE status IN ('pending', 'uploaded') GROUP BY uid, status",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let uid: String = row.get(0)?;
            let status: String = row.get(1)?;
            let count: i64 = row.get(2)?;
            if status == "pending" {
                photos_pending.insert(uid, count);
            } else {
                photos_uploaded.insert(uid, count);
            }
        }
    }

    let sql = format!(
        "SELECT {} FROM users ORDER BY uid ASC",
        crate::rows::USER_COLUMNS
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let uid: String = row.get(0)?;
        let u = crate::rows::user_from_row(row)?;
        out.push(UserRow {
            albums: u
                .album_num
                .and_then(|num| album_names.get(&i64::from(num)).cloned()),
            posts_total: posts_total.get(&uid).copied().unwrap_or(0),
            posts_pending: posts_pending.get(&uid).copied().unwrap_or(0),
            photos_pending: photos_pending.get(&uid).copied().unwrap_or(0),
            photos_uploaded: photos_uploaded.get(&uid).copied().unwrap_or(0),
            uid,
            screen_name: u.screen_name,
            discovery_completed: i64::from(u.discovery_completed),
            full_sync_completed: i64::from(u.full_sync_completed),
            discovery_cursor: u.discovery_cursor,
            batches_synced: u.batches_synced,
            updated_at: u.updated_at,
            full_synced_at: u.full_synced_at,
        });
    }
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.uid.cmp(&b.uid))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_account_choices_need_no_photo_or_post_table() {
        // If this label-only path ever starts reading library-wide rollups,
        // it must fail here rather than silently scaling with library size.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE albums(album_num INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE users(uid TEXT PRIMARY KEY, screen_name TEXT, album_num INTEGER, updated_at TEXT);
             INSERT INTO albums VALUES (7, 'Biển');
             INSERT INTO users VALUES
                 ('u2', 'Hải', 7, '2024-03-01'),
                 ('u1', NULL, NULL, '2024-03-01'),
                 ('u3', '', NULL, '2024-02-01');",
        )
        .unwrap();
        let choices = query_photo_accounts(&conn).unwrap();
        let rows: Vec<_> = choices
            .iter()
            .map(|account| {
                (
                    account.uid.as_str(),
                    account.screen_name.as_deref(),
                    account.album.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("u1", None, None),
                ("u2", Some("Hải"), Some("Biển")),
                ("u3", Some(""), None)
            ]
        );
    }

    #[test]
    fn classify_error_matches_all_buckets_and_preserves_priority() {
        assert_eq!(classify_error(None), "unknown");
        assert_eq!(classify_error(Some("   ")), "unknown");
        assert_eq!(classify_error(Some("HTTP Error 429: Too Many")), "http 429");
        assert_eq!(classify_error(Some("status=502 bad gateway")), "http 502");

        assert_eq!(
            classify_error(Some("Live photo video unavailable for pid")),
            "live photo clip unavailable"
        );
        assert_eq!(
            classify_error(Some("blackboxprotobuf failed")),
            "upload protobuf encode"
        );
        assert_eq!(
            classify_error(Some("request timed out after 30s")),
            "timeout"
        );
        assert_eq!(
            classify_error(Some("tcp reset by peer")),
            "connection error"
        );
        assert_eq!(
            classify_error(Some("stop requested by user")),
            "stopped mid-run"
        );

        assert_eq!(
            classify_error(Some(
                "live photo video unavailable: protobuf connection timeout during shutdown"
            )),
            "live photo clip unavailable"
        );
        assert_eq!(
            classify_error(Some("protobuf encoding field timeout connection shutdown")),
            "upload protobuf encode"
        );
        assert_eq!(
            classify_error(Some(
                "operation timeout: connection refused during shutdown"
            )),
            "timeout"
        );
        assert_eq!(
            classify_error(Some("connection unreachable on shutdown")),
            "connection error"
        );
        assert_eq!(
            classify_error(Some("HTTP 503 timeout connection refused")),
            "http 503"
        );
    }
}

#[cfg(test)]
mod album_roster_tests {
    use super::*;

    #[test]
    fn album_upload_totals_preserve_ranked_owners_and_empty_historical_albums() {
        let db = Connection::open_in_memory().unwrap();
        crate::schema::create_fresh(&db).unwrap();
        db.execute_batch(
            "INSERT INTO albums(album_num, name, configured) VALUES
                (1, 'Alpha', 1), (2, 'Beta', 0), (3, 'Gamma', 1);
             INSERT INTO users(uid, album_num, uid_rank) VALUES
                ('z',1,0), ('b',1,1), ('a',1,1), ('n',3,0), ('orphan',NULL,0);
             INSERT INTO photos(uid,pid,post_id,status) VALUES
                ('a','1','s','uploaded'), ('a','2','s','uploaded'), ('b','3','s','uploaded'),
                ('z','4','s','pending'), ('n','5','s','failed'), ('orphan','6','s','uploaded');",
        )
        .unwrap();
        let albums = query_albums(&db).unwrap();
        let actual: Vec<_> = albums
            .iter()
            .map(|row| (row.album_name.as_str(), row.uploaded, row.uids.as_deref()))
            .collect();
        assert_eq!(
            actual,
            [
                ("Alpha", 3, Some("z,a,b")),
                ("Beta", 0, None),
                ("Gamma", 0, Some("n"))
            ]
        );
    }
}
