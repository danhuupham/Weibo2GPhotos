//! SQLite schema (WAL, STRICT tables), connection pragmas, and derived-column helpers.
//!
//! Tables are STRICT; secondary indexes are native SQLite indexes, and
//! counters are `COUNT`/`SUM` aggregates over the tables.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use w2g_core::text::vietnamese_fold;

use crate::error::DbError;
use crate::rows::StoredPhoto;
use crate::values::iso_to_epoch_ms;
use w2g_core::constants::SCHEMA_VERSION;

/// `PRAGMA user_version` stamped into SQLite state databases.
pub(crate) const SQLITE_USER_VERSION: i32 = SCHEMA_VERSION;

/// Meta keys stored in the `meta` table.
pub(crate) const META_NEXT_RUN_ID: &str = "next_run_id";
pub(crate) const META_NEXT_ALBUM_NUM: &str = "next_album_num";
pub(crate) const META_FEED_WATERMARK_GID: &str = "feed_watermark_gid";
pub(crate) const META_FEED_WATERMARK_ID: &str = "feed_watermark_id";
pub(crate) const META_FEED_WATERMARK_TS: &str = "feed_watermark_ts";

/// Tables every valid state database must contain.
pub(crate) const REQUIRED_TABLES: [&str; 10] = [
    "meta",
    "albums",
    "album_shards",
    "album_covers",
    "users",
    "posts",
    "photos",
    "sync_runs",
    "album_repair_jobs",
    "job_runs",
];

/// Busy timeout applied to every connection (sync writer, readers, short writers).
/// Generous on purpose: short-lived writers run alongside sync and must wait
/// out the current batch transaction instead of failing with `SQLITE_BUSY`.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn sql_err(err: rusqlite::Error) -> DbError {
    err.into()
}

fn exec_batch(conn: &Connection, sql: &str) -> Result<(), DbError> {
    conn.execute_batch(sql).map_err(sql_err)
}

/// Apply the shared connection pragmas. WAL is a persistent file property and
/// is (re)asserted on writer connections; read-only opens must not try to
/// change it, only to tolerate it.
pub(crate) fn apply_pragmas(conn: &Connection, writer: bool) -> Result<(), DbError> {
    if writer {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(sql_err)?;
    }
    conn.busy_timeout(BUSY_TIMEOUT).map_err(sql_err)?;
    // Writer commits must be durable across power loss; NORMAL would
    // silently weaken that, so FULL is deliberate here.
    let synchronous = if writer { "FULL" } else { "NORMAL" };
    conn.pragma_update(None, "synchronous", synchronous)
        .map_err(sql_err)?;
    let cache_kib = if writer { -1_048_576 } else { -262_144 };
    conn.pragma_update(None, "cache_size", cache_kib)
        .map_err(sql_err)?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(sql_err)?;
    conn.pragma_update(None, "wal_autocheckpoint", 1000)
        .map_err(sql_err)?;
    Ok(())
}

/// Open a read-write connection (creating the file if needed).
pub(crate) fn open_writer(db_path: &Path) -> Result<Connection, DbError> {
    let conn = Connection::open(db_path).map_err(sql_err)?;
    apply_pragmas(&conn, true)?;
    Ok(conn)
}

pub(crate) fn not_sqlite_database(db_path: &Path) -> DbError {
    DbError::SchemaVersion(format!(
        "{} is not a SQLite database; move it aside or restore a backup.",
        db_path.display()
    ))
}

/// Open a read-write connection to an existing database; never creates the file.
pub(crate) fn open_writer_existing(db_path: &Path) -> Result<Connection, DbError> {
    let conn =
        Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|err| {
            match err {
                rusqlite::Error::SqliteFailure(code, _)
                    if code.code == rusqlite::ErrorCode::CannotOpen
                        && std::fs::metadata(db_path)
                            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
                {
                    DbError::NotFound(db_path.display().to_string())
                }
                err => err.into(),
            }
        })?;
    // Validate using SQLite's own file descriptors: closing a raw descriptor to
    // the main file can silently release other connections' POSIX locks.
    conn.busy_timeout(BUSY_TIMEOUT).map_err(sql_err)?;
    let pages: i64 = conn
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(|err| {
            if err.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase) {
                not_sqlite_database(db_path)
            } else {
                err.into()
            }
        })?;
    // Very short non-database files can report zero pages rather than NOTADB.
    // Refuse both before journal_mode could initialize or modify the file.
    if pages == 0 {
        return Err(not_sqlite_database(db_path));
    }
    apply_pragmas(&conn, true)?;
    Ok(conn)
}

/// Open a strictly read-only connection. Missing files are never created.
pub(crate) fn open_reader(db_path: &Path) -> Result<Connection, DbError> {
    if !db_path.is_file() {
        return Err(DbError::NotFound(db_path.display().to_string()));
    }
    let conn =
        Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql_err)?;
    apply_pragmas(&conn, false)?;
    Ok(conn)
}

/// Return `PRAGMA user_version` for an existing SQLite file, or `None`.
#[must_use]
pub fn read_user_version(db_path: &Path) -> Option<i32> {
    let meta = std::fs::metadata(db_path).ok()?;
    if meta.len() == 0 {
        return None;
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row("PRAGMA user_version;", [], |row| row.get::<_, i32>(0))
        .ok()
}

/// Explain why `db_path` at `version` cannot be opened by this `actor`.
#[must_use]
pub fn schema_version_message(db_path: &Path, version: i32, actor: &str) -> String {
    let hint = if version > SCHEMA_VERSION {
        "Use a newer build of Weibo2GPhotos to read it.".to_owned()
    } else if version == SCHEMA_VERSION - 1 {
        format!(
            "Back up the database, then open Desktop Studio or run rebuild-indexes to upgrade it to v{SCHEMA_VERSION}."
        )
    } else {
        format!(
            "Only v{} can be upgraded. Keep this file and restore a supported backup.",
            SCHEMA_VERSION - 1
        )
    };
    format!(
        "{} uses schema v{version}; this {actor} requires v{SCHEMA_VERSION}. {hint}",
        db_path.display()
    )
}

/// Verify that every required table exists on an open connection.
pub(crate) fn verify_required_tables(conn: &Connection, db_path: &Path) -> Result<(), DbError> {
    let present = {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<std::collections::HashSet<_>, _>>()?
    };
    let mut missing: Vec<&str> = REQUIRED_TABLES
        .iter()
        .copied()
        .filter(|t| !present.contains(*t))
        .collect();
    missing.sort_unstable();
    if !missing.is_empty() {
        return Err(DbError::SchemaVersion(format!(
            "{} claims schema v{SCHEMA_VERSION} but is missing table(s): {}. \
             The file is corrupt or belongs to an incompatible build.",
            db_path.display(),
            missing.join(", ")
        )));
    }
    Ok(())
}

/// Verify `PRAGMA user_version` and required tables on an open connection.
pub(crate) fn verify_sqlite_schema(
    conn: &Connection,
    db_path: &Path,
    actor: &str,
) -> Result<(), DbError> {
    let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(DbError::SchemaVersion(schema_version_message(
            db_path, version, actor,
        )));
    }
    verify_required_tables(conn, db_path)
}

/// Apply one forward migration step for a database at `from`.
///
/// Callers must ensure `from` is exactly the previous version.
/// Add one arm per released schema version and never renumber existing arms.
pub(crate) fn migrate_step(conn: &Connection, from: i32) -> Result<(), DbError> {
    match from {
        // v20 -> v21: bounded Studio job history.
        20 => exec_batch(conn, JOB_RUNS_TABLE_SQL),
        _ => Err(DbError::SchemaVersion(format!(
            "No migration step from schema v{from}; open it with the release that supports that version first."
        ))),
    }
}

/// Upgrade an existing database that is exactly one version behind.
///
/// The version is re-read inside the write transaction, so a concurrent
/// upgrader that already committed is a no-op instead of a duplicate DDL
/// error. The version stamp is written only after the required tables are
/// verified and missing indexes repaired, so a failed step rolls back to
/// the previous version. An already-current database only needs these checks
/// and index healing.
pub(crate) fn migrate_to_current(conn: &mut Connection, db_path: &Path) -> Result<(), DbError> {
    let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        verify_sqlite_schema(conn, db_path, "build")?;
        return ensure_indexes(conn);
    }
    if version != SCHEMA_VERSION - 1 {
        return Err(DbError::SchemaVersion(schema_version_message(
            db_path, version, "build",
        )));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: i32 = tx.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
    if current != SCHEMA_VERSION {
        if current != SCHEMA_VERSION - 1 {
            return Err(DbError::SchemaVersion(schema_version_message(
                db_path, current, "build",
            )));
        }
        migrate_step(&tx, current)?;
    }
    verify_required_tables(&tx, db_path)?;
    ensure_indexes(&tx)?;
    if current != SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SQLITE_USER_VERSION)
            .map_err(sql_err)?;
    }
    tx.commit()?;
    Ok(())
}

/// Create all primary tables (no secondary indexes) and stamp the schema version.
pub(crate) fn create_tables(conn: &Connection) -> Result<(), DbError> {
    exec_batch(conn, TABLE_SQL)?;
    exec_batch(conn, JOB_RUNS_TABLE_SQL)?;
    conn.pragma_update(None, "user_version", SQLITE_USER_VERSION)
        .map_err(sql_err)?;
    Ok(())
}

/// Create all secondary indexes and refresh planner statistics.
pub(crate) fn create_indexes(conn: &Connection) -> Result<(), DbError> {
    exec_batch(conn, INDEX_SQL)?;
    exec_batch(conn, "ANALYZE;")?;
    Ok(())
}

/// Create a fresh database file with tables, indexes, and the version stamp.
pub(crate) fn create_fresh(conn: &Connection) -> Result<(), DbError> {
    create_tables(conn)?;
    create_indexes(conn)
}

fn index_count(conn: &Connection) -> Result<i64, DbError> {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
         AND name NOT LIKE 'sqlite_autoindex_%'",
        [],
        |row| row.get(0),
    )
    .map_err(sql_err)
}

/// Create any missing secondary indexes (heals a database whose first
/// creation was interrupted before indexes existed); refresh planner
/// statistics only when an index was actually created.
pub(crate) fn ensure_indexes(conn: &Connection) -> Result<(), DbError> {
    let before = index_count(conn)?;
    exec_batch(conn, INDEX_SQL)?;
    if index_count(conn)? != before {
        exec_batch(conn, "ANALYZE;")?;
    }
    Ok(())
}

/// `score_sort` derived column: only positive finite scores participate in Score order.
#[must_use]
pub(crate) fn score_sort_of(score: f64) -> Option<f64> {
    (score > 0.0 && score.is_finite()).then_some(score)
}

/// `note_fold` derived column: Vietnamese-folded `last_error`, `None` when empty.
#[must_use]
pub(crate) fn note_fold_of(last_error: Option<&str>) -> Option<String> {
    last_error.filter(|s| !s.is_empty()).map(vietnamese_fold)
}

/// `uploaded_ms` derived column (epoch ms of `uploaded_at`).
#[must_use]
pub(crate) fn uploaded_ms_of(photo: &StoredPhoto) -> Option<i64> {
    iso_to_epoch_ms(photo.uploaded_at.as_deref())
}

/// `processed_ms` derived column (epoch ms of `processed_at`).
#[must_use]
pub(crate) fn processed_ms_of(photo: &StoredPhoto) -> Option<i64> {
    iso_to_epoch_ms(photo.processed_at.as_deref())
}

/// Decode a stored pHash text back to `u64`.
pub(crate) fn text_to_phash(text: Option<String>) -> Result<Option<u64>, DbError> {
    match text {
        None => Ok(None),
        Some(s) => u64::from_str_radix(s.trim(), 16)
            .map(Some)
            .map_err(|e| DbError::Corrupt(format!("invalid phash text {s:?}: {e}"))),
    }
}

const TABLE_SQL: &str = "
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE albums (
    album_num INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    han TEXT,
    uids TEXT NOT NULL DEFAULT '[]',
    overrides TEXT NOT NULL DEFAULT '{}',
    configured INTEGER NOT NULL DEFAULT 0 CHECK (configured IN (0, 1)),
    album_id TEXT NOT NULL DEFAULT '',
    cover_pid TEXT,
    cover_score REAL NOT NULL DEFAULT 0.0,
    cover_synced INTEGER NOT NULL DEFAULT 0 CHECK (cover_synced IN (0, 1)),
    sort_synced INTEGER NOT NULL DEFAULT 0 CHECK (sort_synced IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT ''
) STRICT, WITHOUT ROWID;

CREATE TABLE album_shards (
    album_num INTEGER NOT NULL,
    start_year INTEGER NOT NULL,
    end_year INTEGER NOT NULL,
    album_id TEXT NOT NULL DEFAULT '',
    sort_synced INTEGER NOT NULL DEFAULT 0 CHECK (sort_synced IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (album_num, start_year)
) STRICT, WITHOUT ROWID;

CREATE TABLE album_covers (
    album_num INTEGER NOT NULL,
    start_year INTEGER NOT NULL,
    uid TEXT NOT NULL,
    pid TEXT NOT NULL,
    media_key TEXT NOT NULL,
    dedup_key TEXT,
    picked_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT '',
    applied_cover_id TEXT,
    applied_album_id TEXT,
    applied_at TEXT,
    last_error TEXT,
    PRIMARY KEY (album_num, start_year)
) STRICT, WITHOUT ROWID;

CREATE TABLE users (
    uid TEXT PRIMARY KEY,
    album_num INTEGER,
    uid_rank INTEGER NOT NULL DEFAULT 65535,
    screen_name TEXT,
    full_sync_completed INTEGER NOT NULL DEFAULT 0 CHECK (full_sync_completed IN (0, 1)),
    discovery_completed INTEGER NOT NULL DEFAULT 0 CHECK (discovery_completed IN (0, 1)),
    discovery_cursor TEXT,
    batches_synced INTEGER NOT NULL DEFAULT 0,
    last_checked_ts INTEGER,
    empty_streak INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT '',
    full_synced_at TEXT
) STRICT, WITHOUT ROWID;

CREATE TABLE posts (
    uid TEXT NOT NULL,
    post_id TEXT NOT NULL,
    bid TEXT,
    posted_at TEXT,
    posted_ts REAL,
    content TEXT,
    source TEXT,
    is_original INTEGER NOT NULL DEFAULT 1 CHECK (is_original IN (0, 1)),
    is_long_text INTEGER NOT NULL DEFAULT 0 CHECK (is_long_text IN (0, 1)),
    pic_count INTEGER NOT NULL DEFAULT 0,
    live_count INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    discovered_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (uid, post_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE photos (
    uid TEXT NOT NULL,
    pid TEXT NOT NULL,
    post_id TEXT NOT NULL,
    pic_idx INTEGER NOT NULL DEFAULT 1,
    total_pics INTEGER NOT NULL DEFAULT 1,
    ext TEXT NOT NULL DEFAULT '.jpg',
    status TEXT NOT NULL DEFAULT 'pending',
    taken_at TEXT,
    taken_ts REAL,
    discovered_at TEXT NOT NULL DEFAULT '',
    processed_at TEXT,
    uploaded_at TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    phash TEXT,
    width INTEGER,
    height INTEGER,
    face_count INTEGER,
    face_confidence REAL,
    face_x REAL,
    face_y REAL,
    face_w REAL,
    face_h REAL,
    photo_score REAL NOT NULL DEFAULT 0.0,
    live_video_url TEXT,
    live_embedded INTEGER NOT NULL DEFAULT 0 CHECK (live_embedded IN (0, 1)),
    live_bytes INTEGER,
    final_bytes INTEGER,
    screen_version INTEGER,
    mux_version INTEGER,
    media_key TEXT,
    filename TEXT,
    dedup_key TEXT,
    caption_status TEXT NOT NULL DEFAULT '',
    caption_attempts INTEGER NOT NULL DEFAULT 0,
    is_favorite INTEGER NOT NULL DEFAULT 0 CHECK (is_favorite IN (0, 1)),
    updated_at TEXT NOT NULL DEFAULT '',
    uploaded_ms INTEGER,
    processed_ms INTEGER,
    score_sort REAL,
    note_fold TEXT,
    PRIMARY KEY (uid, pid)
) STRICT, WITHOUT ROWID;

CREATE TABLE sync_runs (
    run_id INTEGER PRIMARY KEY,
    started_at TEXT NOT NULL DEFAULT '',
    completed_at TEXT,
    duration_sec REAL,
    mode TEXT,
    status TEXT,
    batches_synced INTEGER NOT NULL DEFAULT 0,
    wall_pages INTEGER NOT NULL DEFAULT 0,
    photos_discovered INTEGER NOT NULL DEFAULT 0,
    photos_matched INTEGER NOT NULL DEFAULT 0,
    photos_uploaded INTEGER NOT NULL DEFAULT 0,
    photos_rejected INTEGER NOT NULL DEFAULT 0,
    photos_failed INTEGER NOT NULL DEFAULT 0,
    bytes_downloaded INTEGER NOT NULL DEFAULT 0,
    error_message TEXT
) STRICT;

CREATE TABLE album_repair_jobs (
    job_id INTEGER PRIMARY KEY,
    album_num INTEGER NOT NULL,
    album_name TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    generation INTEGER NOT NULL DEFAULT 1,
    handled_generation INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','running','done','failed')),
    lease_owner TEXT NOT NULL DEFAULT '',
    lease_expires_at TEXT NOT NULL DEFAULT '',
    journal TEXT NOT NULL DEFAULT '',
    last_error TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL DEFAULT ''
) STRICT;

CREATE VIEW pending_photos AS SELECT * FROM photos WHERE status = 'pending';
CREATE VIEW uploaded_photos AS SELECT * FROM photos WHERE status = 'uploaded';
CREATE VIEW pending_posts AS SELECT * FROM posts WHERE status = 'pending';
";

/// `job_runs` DDL shared by fresh creation and the forward migration, so the
/// migrated table cannot drift from the current definition.
pub(crate) const JOB_RUNS_TABLE_SQL: &str = "
CREATE TABLE job_runs (
    job_run_id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    outcome TEXT NOT NULL,
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    interrupted INTEGER NOT NULL DEFAULT 0 CHECK (interrupted IN (0, 1)),
    dry_run INTEGER NOT NULL DEFAULT 0 CHECK (dry_run IN (0, 1)),
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    error TEXT,
    scope TEXT,
    phase TEXT,
    processed INTEGER,
    skipped INTEGER,
    failed INTEGER,
    matched INTEGER,
    remaining INTEGER
) STRICT;
";

pub(crate) const INDEX_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_users_album ON users (album_num, uid_rank, uid);
CREATE INDEX IF NOT EXISTS idx_posts_uid_status_posted ON posts (uid, status, posted_ts DESC, post_id);
CREATE INDEX IF NOT EXISTS idx_posts_status ON posts (status, uid, post_id);
CREATE INDEX IF NOT EXISTS idx_photos_status_taken ON photos (status, taken_ts DESC, uid, pid);
CREATE INDEX IF NOT EXISTS idx_photos_taken ON photos (taken_ts DESC, uid, pid);
CREATE INDEX IF NOT EXISTS idx_photos_uid_status_taken ON photos (uid, status, taken_ts DESC, pid);
CREATE INDEX IF NOT EXISTS idx_photos_uid_taken ON photos (uid, taken_ts DESC, pid);
CREATE INDEX IF NOT EXISTS idx_photos_uid_status_post ON photos (uid, status, post_id, pid);
CREATE INDEX IF NOT EXISTS idx_photos_post_id ON photos (post_id, uid, pid);
CREATE INDEX IF NOT EXISTS idx_photos_pid_ext ON photos (pid, uid, ext);
CREATE INDEX IF NOT EXISTS idx_photos_uploaded_sort ON photos (uploaded_ms DESC, taken_ts DESC, uid, pid) WHERE uploaded_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_uid_uploaded ON photos (uid, uploaded_ms DESC, taken_ts DESC, pid) WHERE uploaded_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_score_sort ON photos (score_sort DESC, taken_ts DESC, uid, pid) WHERE score_sort IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_uid_score ON photos (uid, score_sort DESC, taken_ts DESC, pid) WHERE score_sort IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_dedup ON photos (dedup_key, status, uid, pid) WHERE dedup_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_media ON photos (media_key) WHERE media_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_phash ON photos (phash, uid, pid) WHERE phash IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_caption_pending ON photos ((COALESCE(taken_ts, 0.0)) DESC, uid, pid) WHERE status = 'uploaded' AND dedup_key IS NOT NULL AND caption_status <> 'applied';
CREATE INDEX IF NOT EXISTS idx_photos_favorite_cand ON photos (photo_score DESC, (COALESCE(taken_ts, 0.0)) DESC, uid, pid) WHERE status = 'uploaded' AND dedup_key IS NOT NULL AND is_favorite = 0;
CREATE INDEX IF NOT EXISTS idx_photos_missing_dedup ON photos (taken_ts DESC, uid, pid) WHERE status = 'uploaded' AND dedup_key IS NULL AND filename IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_failures ON photos (attempts DESC, updated_at DESC, uid, pid) WHERE (status = 'pending' AND attempts > 0) OR status = 'failed';
CREATE INDEX IF NOT EXISTS idx_photos_note ON photos (note_fold, status, uid, pid) WHERE note_fold IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_note_taken ON photos (taken_ts DESC, uid, pid, note_fold) WHERE note_fold IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_uploaded_series ON photos (uploaded_ms, status) WHERE uploaded_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_processed_series ON photos (processed_ms) WHERE processed_ms IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_photos_uploaded_cover ON photos (final_bytes, caption_status, live_embedded, is_favorite) WHERE status = 'uploaded';
CREATE INDEX IF NOT EXISTS idx_photos_live_url ON photos (uid) WHERE live_video_url IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_repair_jobs_album ON album_repair_jobs (album_num);
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_timestamp_columns_roundtrip_through_current_sqlite_schema() {
        use crate::queries::{PhotoFilterParams, PhotoSortOrder};
        use crate::rows::{get_photo, get_post, insert_photo};
        use crate::{PhotoRecord, PostRecord, ReadOnlyPool, SyncDatabase};
        use w2g_core::models::PhotoStatus;

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("archive.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let mut post = PostRecord::new("synth_post");
        post.posted_at = Some("1969-12-31T23:59:59.123456789Z".to_owned());
        let cases = [
            (
                "fraction",
                Some("1969-12-31T23:59:59.123456789Z"),
                None,
                Some(-877),
                Some(-1.0_f64 + 123_456_789.0 / 1e9),
            ),
            ("date", Some("1970-01-01"), None, Some(0), Some(0.0)),
            (
                "offset",
                Some("1970-01-01T08:00:00.1234+08:00"),
                Some(-43.5),
                Some(123),
                Some(-43.5),
            ),
            ("invalid", Some("invalid"), None, None, None),
            ("null", None, None, None, None),
        ];
        let records = cases.map(|(pid, stamp, explicit, _, _)| {
            let mut row = PhotoRecord::new(pid, "synth_post", PhotoStatus::Uploaded);
            row.taken_at = stamp.map(ToOwned::to_owned);
            row.taken_ts = explicit;
            row.media_key = Some(format!("synth_{pid}"));
            row.dedup_key = Some(format!("synth_dedup_{pid}"));
            row
        });
        db.photos
            .record_batch_sync(
                "synth_uid",
                1,
                &["synth_post"],
                &records,
                Some("Synthetic"),
                &[post],
            )
            .unwrap();
        db.close();

        // Use the real stored-row write helper with historical stamps. Derived
        // columns, indexes and the existing schema must stay compatible.
        let conn = open_writer_existing(&path).unwrap();
        let indexes = index_count(&conn).unwrap();
        let post = get_post(&conn, "synth_uid", "synth_post").unwrap().unwrap();
        assert_eq!(
            post.posted_at.as_deref(),
            Some("1969-12-31T23:59:59.123456789Z")
        );
        assert_eq!(
            post.posted_ts.map(f64::to_bits),
            Some((-1.0_f64 + 123_456_789.0 / 1e9).to_bits())
        );
        for (pid, stamp, _, millis, seconds) in cases {
            let mut photo = get_photo(&conn, "synth_uid", pid).unwrap().unwrap();
            assert_eq!(photo.taken_at.as_deref(), stamp);
            assert_eq!(photo.taken_ts.map(f64::to_bits), seconds.map(f64::to_bits));
            photo.uploaded_at = stamp.map(ToOwned::to_owned);
            photo.processed_at = stamp.map(ToOwned::to_owned);
            insert_photo(&conn, "synth_uid", pid, &photo).unwrap();
            let got: (Option<i64>, Option<i64>) = conn
                .query_row(
                    "SELECT uploaded_ms, processed_ms FROM photos WHERE uid=?1 AND pid=?2",
                    rusqlite::params!["synth_uid", pid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(got, (millis, millis), "{pid}");
        }
        drop(conn);

        let reopened = SyncDatabase::open_existing(&path).unwrap();
        assert!(reopened.check_integrity().unwrap());
        reopened.close();
        let conn = open_writer_existing(&path).unwrap();
        assert_eq!(index_count(&conn).unwrap(), indexes);
        assert_eq!(read_user_version(&path), Some(SQLITE_USER_VERSION));
        for (pid, stamp, _, millis, _) in cases {
            let photo = get_photo(&conn, "synth_uid", pid).unwrap().unwrap();
            assert_eq!(photo.uploaded_at.as_deref(), stamp);
            assert_eq!(photo.processed_at.as_deref(), stamp);
            let got: (Option<i64>, Option<i64>) = conn
                .query_row(
                    "SELECT uploaded_ms, processed_ms FROM photos WHERE uid=?1 AND pid=?2",
                    rusqlite::params!["synth_uid", pid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(got, (millis, millis));
        }
        drop(conn);
        let pool = ReadOnlyPool::new(&path);
        let page = pool
            .query_photos(&PhotoFilterParams {
                order: PhotoSortOrder::Uploads,
                page: 1,
                per_page: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.total, 5);
        assert_eq!(
            page.items
                .iter()
                .take(3)
                .map(|r| r.pid.as_str())
                .collect::<Vec<_>>(),
            ["offset", "date", "fraction"]
        );
    }

    #[test]
    fn failed_index_repair_rolls_back_upgrade() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("upgrade.sqlite3");
        crate::SyncDatabase::open(&path).unwrap().close();
        let mut conn = open_writer_existing(&path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_repair_jobs_album;
             WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM ids WHERE i < 6000)
             INSERT INTO album_repair_jobs (album_num) SELECT i FROM ids;
             DROP TABLE job_runs;
             PRAGMA user_version = 20;",
        )
        .unwrap();

        // The dropped table leaves room for its recreation, but not the populated index.
        let original_indexes = index_count(&conn).unwrap();
        let page_count: i64 = conn
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .unwrap();
        let max_pages: i64 = conn
            .pragma_query_value(None, "max_page_count", |row| row.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", page_count + 1)
            .unwrap();

        let result = migrate_to_current(&mut conn, &path);
        assert!(
            matches!(&result, Err(DbError::Sqlite(err)) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)),
            "{result:?}"
        );
        assert_eq!(read_user_version(&path), Some(20));
        let reader = open_reader(&path).unwrap();
        assert!(!reader.table_exists(None, "job_runs").unwrap());
        assert_eq!(index_count(&reader).unwrap(), original_indexes);
        let count: i64 = reader
            .query_row("SELECT COUNT(*) FROM album_repair_jobs", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 6000);
        let integrity: String = reader
            .pragma_query_value(None, "integrity_check", |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        drop(reader);

        conn.pragma_update(None, "max_page_count", max_pages)
            .unwrap();
        migrate_to_current(&mut conn, &path).unwrap();
        assert_eq!(read_user_version(&path), Some(SQLITE_USER_VERSION));
        assert!(conn.table_exists(None, "job_runs").unwrap());
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM album_repair_jobs INDEXED BY idx_repair_jobs_album",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 6000);
    }
}
