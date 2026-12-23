//! Read-write SQLite database lifecycle, schema gate, integrity/consistency checks, and `SyncDatabase`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use w2g_core::models::PhotoStatus;

use crate::album_covers::{PRIMARY_START_YEAR, list_covers_tx};
use crate::album_shards::effective_photo_year;
use crate::albums::AlbumsStore;
use crate::discovery::{DiscoveryStore, reset_account_discovery_tx, wipe_account_tx};
use crate::error::{DbError, lock_db_mutex};
use crate::job_runs::JobRunsStore;
use crate::metadata::MetadataStore;
use crate::photos::PhotosStore;
use crate::queries::{self, PhotoDetail};
use crate::readonly::ReadOnlyDb;
use crate::records::{AccountSummary, DbStats, ProgressCounters, WipeResult};
use crate::repair_jobs::RepairJobsStore;
use crate::rows::{get_album_by_num, get_photo, get_user};
use crate::runs::RunsStore;
use crate::schema::{
    META_NEXT_ALBUM_NUM, META_NEXT_RUN_ID, create_fresh, ensure_indexes, migrate_to_current,
    open_reader, open_writer, open_writer_existing, verify_sqlite_schema,
};
use crate::tx_mutations::set_meta_i64;

const VACUUM_RETRY_BUDGET: Duration = Duration::from_secs(8);
const VACUUM_MAX_BACKOFF: Duration = Duration::from_millis(200);
const READ_POOL_MAX: usize = 8;

/// Bounded pool of read-only WAL connections shared by [`DbHandle::ReadOnly`].
pub(crate) struct ReadPool {
    path: PathBuf,
    actor: String,
    state: Mutex<PoolState>,
    cond: Condvar,
}

struct PoolState {
    idle: Vec<Connection>,
    total: usize,
    generation: u64,
    verified: bool,
}

pub(crate) struct PooledConn {
    pool: Arc<ReadPool>,
    conn: Option<Connection>,
    generation: u64,
}

impl PooledConn {
    pub(crate) fn conn(&self) -> Result<&Connection, DbError> {
        self.conn
            .as_ref()
            .ok_or_else(|| DbError::Runtime("pooled connection already returned".to_owned()))
    }
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let Ok(mut state) = self.pool.state.lock() else {
            return;
        };
        if state.generation == self.generation && state.idle.len() < READ_POOL_MAX {
            state.idle.push(conn);
        } else {
            state.total = state.total.saturating_sub(1);
        }
        self.pool.cond.notify_one();
    }
}

impl fmt::Debug for ReadPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadPool")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ReadPool {
    pub(crate) fn new(path: PathBuf, actor: &str) -> Self {
        Self {
            path,
            actor: actor.to_owned(),
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                total: 0,
                generation: 0,
                verified: false,
            }),
            cond: Condvar::new(),
        }
    }

    /// Drop idle connections and forget the schema verification (file removed/replaced).
    pub(crate) fn invalidate(&self) -> Result<(), DbError> {
        let mut state = lock_db_mutex(&self.state)?;
        state.generation = state.generation.wrapping_add(1);
        state.verified = false;
        state.total = state.total.saturating_sub(state.idle.len());
        state.idle.clear();
        self.cond.notify_all();
        Ok(())
    }

    fn clear_locked(state: &mut PoolState) {
        state.generation = state.generation.wrapping_add(1);
        state.verified = false;
        state.total = state.total.saturating_sub(state.idle.len());
        state.idle.clear();
    }

    fn verify_once(&self, state: &mut PoolState) -> Result<(), DbError> {
        if state.verified {
            return Ok(());
        }
        let conn = open_reader(&self.path)?;
        verify_sqlite_schema(&conn, &self.path, &self.actor)?;
        state.verified = true;
        Ok(())
    }

    pub(crate) fn checkout(self: &Arc<Self>) -> Result<PooledConn, DbError> {
        let mut state = lock_db_mutex(&self.state)?;
        loop {
            if !self.path.is_file() {
                Self::clear_locked(&mut state);
                self.cond.notify_all();
                return Err(DbError::NotFound(self.path.display().to_string()));
            }
            self.verify_once(&mut state)?;
            if let Some(conn) = state.idle.pop() {
                return Ok(PooledConn {
                    pool: Arc::clone(self),
                    conn: Some(conn),
                    generation: state.generation,
                });
            }
            if state.total < READ_POOL_MAX {
                state.total += 1;
                let generation = state.generation;
                drop(state);
                match open_reader(&self.path) {
                    Ok(conn) => {
                        return Ok(PooledConn {
                            pool: Arc::clone(self),
                            conn: Some(conn),
                            generation,
                        });
                    }
                    Err(err) => {
                        let mut state = lock_db_mutex(&self.state)?;
                        state.total = state.total.saturating_sub(1);
                        self.cond.notify_one();
                        return Err(err);
                    }
                }
            }
            state = self
                .cond
                .wait(state)
                .map_err(|_poisoned| DbError::LockPoisoned)?;
        }
    }
}

impl fmt::Debug for PooledConn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PooledConn").finish_non_exhaustive()
    }
}

pub(crate) enum DbHandle {
    ReadWrite { conn: Mutex<Connection> },
    ReadOnly { pool: Arc<ReadPool> },
}

impl fmt::Debug for DbHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadWrite { .. } => f
                .debug_struct("DbHandle::ReadWrite")
                .finish_non_exhaustive(),
            Self::ReadOnly { .. } => f.debug_tuple("DbHandle::ReadOnly").finish(),
        }
    }
}

impl DbHandle {
    pub(crate) fn with_read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Connection) -> Result<T, DbError>,
    {
        match self {
            Self::ReadWrite { conn, .. } => {
                let conn = lock_db_mutex(conn)?;
                let tx = conn.unchecked_transaction()?;
                let out = f(&tx)?;
                tx.commit()?;
                Ok(out)
            }
            Self::ReadOnly { pool, .. } => {
                let guard = pool.checkout()?;
                let conn = guard.conn()?;
                let tx = conn.unchecked_transaction()?;
                match f(&tx) {
                    Ok(out) => match tx.commit() {
                        Ok(()) => Ok(out),
                        Err(err) => {
                            let _ = pool.invalidate();
                            Err(err.into())
                        }
                    },
                    Err(err) => {
                        let _ = pool.invalidate();
                        Err(err)
                    }
                }
            }
        }
    }

    pub(crate) fn with_write<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Connection) -> Result<T, DbError>,
    {
        match self {
            Self::ReadWrite { conn, .. } => {
                let mut conn = lock_db_mutex(conn)?;
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let out = f(&tx)?;
                tx.commit()?;
                Ok(out)
            }
            Self::ReadOnly { .. } => Err(DbError::Runtime(
                "Cannot mutate state database through a read-only handle".to_owned(),
            )),
        }
    }
}

/// Mode for [`SyncDatabase::reset_account`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetMode {
    Discovery,
    Wipe,
}

impl ResetMode {
    /// Return the canonical CLI/wire string for this reset mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Wipe => "wipe",
        }
    }
}

impl fmt::Display for ResetMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResetMode {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "discovery" => Ok(Self::Discovery),
            "wipe" => Ok(Self::Wipe),
            other => Err(DbError::InvalidInput(format!(
                "Unknown reset mode: {other} (expected 'discovery' or 'wipe')"
            ))),
        }
    }
}

fn missing_account_error(uid: &str) -> DbError {
    DbError::NotFound(format!("Account UID(s) not found in state database: {uid}"))
}

/// Outcome of [`SyncDatabase::reset_account`] or [`crate::ReadOnlyDb::preview_reset_account`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetAccountOutcome {
    pub uid: String,
    pub mode: ResetMode,
    pub dry_run: bool,
    pub summary: AccountSummary,
    pub updated: Option<bool>,
    pub wiped: Option<WipeResult>,
}

/// Read-write facade over the SQLite state database and its five domain stores.
///
/// For read-only access (stats, status, check-db, dashboard, progress reporter, dry-runs),
/// use [`crate::ReadOnlyDb`] or [`crate::ReadOnlyPool`].
#[derive(Debug)]
pub struct SyncDatabase {
    pub db_path: PathBuf,
    pub(crate) handle: Arc<DbHandle>,
    pub albums: AlbumsStore,
    pub metadata: MetadataStore,
    pub discovery: DiscoveryStore,
    pub photos: PhotosStore,
    pub runs: RunsStore,
    pub job_runs: JobRunsStore,
    pub repair_jobs: RepairJobsStore,
}

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

fn has_sqlite_magic(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0_u8; 16];
    file.read_exact(&mut buf).is_ok() && &buf == SQLITE_MAGIC
}

impl SyncDatabase {
    /// Open or create the SQLite state database at `db_path`. Hold the run
    /// lock for shared files, as this may upgrade the previous schema.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_mode(db_path.as_ref(), true, true)
    }

    /// Open an existing state database at the current schema, never creating
    /// or migrating the file.
    pub fn open_existing(db_path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_mode(db_path.as_ref(), false, false)
    }

    /// Open an existing database and upgrade it when it is one version behind.
    ///
    /// Only call this while holding the database run lock: callers that merely
    /// read or finish a job must use [`Self::open_existing`].
    pub fn open_existing_for_upgrade(db_path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_mode(db_path.as_ref(), false, true)
    }

    fn open_mode(path: &Path, allow_create: bool, upgrade: bool) -> Result<Self, DbError> {
        let path = path.to_path_buf();
        if allow_create
            && let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let existing_meta = fs::metadata(&path).ok();
        if existing_meta.as_ref().is_some_and(|meta| meta.len() == 0) {
            return Err(DbError::Corrupt(format!(
                "{} exists but is empty (0 bytes); refusing to initialize over it. \
                 Restore a backup or move it aside first.",
                path.display()
            )));
        }
        let existed_non_empty = existing_meta.is_some_and(|meta| meta.len() > 0);
        if !allow_create && !existed_non_empty {
            return Err(DbError::NotFound(path.display().to_string()));
        }
        if existed_non_empty && !has_sqlite_magic(&path) {
            return Err(DbError::SchemaVersion(format!(
                "{} is not a SQLite database; move it aside or restore a backup.",
                path.display()
            )));
        }

        // Existing-only mode opens without CREATE, so a file removed after the
        // check above is reported as missing instead of being recreated.
        let mut conn = if allow_create {
            open_writer(&path)?
        } else {
            open_writer_existing(&path)?
        };
        if existed_non_empty {
            if upgrade {
                migrate_to_current(&mut conn, &path)?;
            } else {
                verify_sqlite_schema(&conn, &path, "build")?;
                ensure_indexes(&conn)?;
            }
        } else {
            // One transaction: a crash before COMMIT leaves no stamped,
            // half-built database; the next open simply retries creation.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            create_fresh(&tx)?;
            set_meta_i64(&tx, META_NEXT_RUN_ID, 1)?;
            set_meta_i64(&tx, META_NEXT_ALBUM_NUM, 1)?;
            tx.commit()?;
        }
        Ok(Self::from_connection(path, conn))
    }

    /// Open `db_path`, rebuild all SQLite indexes in place, and close the handle.
    /// Returns the photo row count.
    pub fn rebuild_photos_indexes_at(db_path: impl AsRef<Path>) -> Result<u64, DbError> {
        let db = Self::open(db_path.as_ref())?;
        let count = db.rebuild_photos_indexes()?;
        db.close();
        Ok(count)
    }

    fn from_connection(db_path: PathBuf, conn: Connection) -> Self {
        let handle = Arc::new(DbHandle::ReadWrite {
            conn: Mutex::new(conn),
        });
        Self {
            db_path,
            albums: AlbumsStore::new(Arc::clone(&handle)),
            metadata: MetadataStore::new(Arc::clone(&handle)),
            discovery: DiscoveryStore::new(Arc::clone(&handle)),
            photos: PhotosStore::new(Arc::clone(&handle)),
            runs: RunsStore::new(Arc::clone(&handle)),
            job_runs: JobRunsStore::new(Arc::clone(&handle)),
            repair_jobs: RepairJobsStore::new(Arc::clone(&handle)),
            handle,
        }
    }

    /// Verify SQLite integrity (`integrity_check`) and shard structural parity.
    ///
    /// Returns `Ok(false)` when the file checks out corrupt or shard ranges drift.
    pub fn check_integrity(&self) -> Result<bool, DbError> {
        let DbHandle::ReadWrite { conn, .. } = &*self.handle else {
            return Err(DbError::Runtime("expected writable handle".to_owned()));
        };
        let conn = lock_db_mutex(conn)?;
        let mut stmt = conn.prepare("PRAGMA integrity_check")?;
        let mut rows = stmt.query([])?;
        let mut ok = true;
        while let Some(row) = rows.next()? {
            let message: String = row.get(0)?;
            if message != "ok" {
                ok = false;
                break;
            }
        }
        drop(rows);
        drop(stmt);
        if !ok {
            return Ok(false);
        }
        verify_structural_parity(&conn)
    }

    /// Return human-readable cross-table state inconsistencies.
    pub fn check_consistency(&self) -> Result<Vec<String>, DbError> {
        self.handle.with_read(check_consistency_tx)
    }

    /// Checkpoint the WAL and `VACUUM` the database file with bounded backoff under load.
    pub fn vacuum(&self) -> Result<(), DbError> {
        let DbHandle::ReadWrite { conn, .. } = &*self.handle else {
            return Err(DbError::Runtime("expected writable handle".to_owned()));
        };
        let conn = lock_db_mutex(conn)?;
        let deadline = Instant::now() + VACUUM_RETRY_BUDGET;
        let mut delay = Duration::from_millis(10);
        loop {
            match conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;") {
                Ok(()) => return Ok(()),
                Err(err)
                    if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(VACUUM_MAX_BACKOFF);
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Convenience facade for [`RunsStore::get_stats`].
    pub fn get_stats(&self) -> Result<DbStats, DbError> {
        self.runs.get_stats()
    }

    /// Query one photo joined with its post text and account screen name.
    pub fn query_photo_detail(&self, uid: &str, pid: &str) -> Result<Option<PhotoDetail>, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_photo_detail(conn, uid, pid))
    }

    /// Query periodic progress counters for the sync progress reporter.
    pub fn query_progress_counters(&self, since_iso: &str) -> Result<ProgressCounters, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_progress_counters(conn, since_iso))
    }

    /// Reset discovery or cascade-wipe local posts/photos for one UID while preserving `albums`.
    pub fn reset_account(
        &self,
        uid: &str,
        mode: ResetMode,
        dry_run: bool,
    ) -> Result<ResetAccountOutcome, DbError> {
        let Some(summary) = self.discovery.summarize_account(uid)? else {
            return Err(DbError::NotFound(format!(
                "Account UID(s) not found in state database: {uid}"
            )));
        };
        if dry_run {
            return Ok(ResetAccountOutcome {
                uid: uid.to_owned(),
                mode,
                dry_run: true,
                summary,
                updated: None,
                wiped: None,
            });
        }
        match mode {
            ResetMode::Discovery => {
                let updated = self.discovery.reset_account_discovery(uid)?;
                Ok(ResetAccountOutcome {
                    uid: uid.to_owned(),
                    mode,
                    dry_run: false,
                    summary,
                    updated: Some(updated),
                    wiped: None,
                })
            }
            ResetMode::Wipe => {
                let wiped = self.discovery.wipe_account(uid)?;
                Ok(ResetAccountOutcome {
                    uid: uid.to_owned(),
                    mode,
                    dry_run: false,
                    summary,
                    updated: None,
                    wiped,
                })
            }
        }
    }

    /// Reset discovery or wipe posts/photos for multiple UIDs in one write transaction.
    ///
    /// Every UID is validated before any mutation: a missing UID fails the whole call with
    /// [`DbError::NotFound`] and leaves the database unchanged.
    pub fn reset_accounts(
        &self,
        uids: &[String],
        mode: ResetMode,
        dry_run: bool,
    ) -> Result<Vec<ResetAccountOutcome>, DbError> {
        let mut seen = HashSet::new();
        let unique: Vec<&str> = uids
            .iter()
            .map(String::as_str)
            .filter(|uid| seen.insert(*uid))
            .collect();

        let mut summaries = Vec::with_capacity(unique.len());
        let mut missing = Vec::new();
        for uid in unique {
            match self.discovery.summarize_account(uid)? {
                Some(summary) => summaries.push((uid.to_owned(), summary)),
                None => missing.push(uid.to_owned()),
            }
        }
        if !missing.is_empty() {
            return Err(DbError::NotFound(format!(
                "Account UID(s) not found in state database: {}",
                missing.join(", ")
            )));
        }

        if dry_run {
            return Ok(summaries
                .into_iter()
                .map(|(uid, summary)| ResetAccountOutcome {
                    uid,
                    mode,
                    dry_run: true,
                    summary,
                    updated: None,
                    wiped: None,
                })
                .collect());
        }

        self.handle.with_write(|conn| {
            let mut outcomes = Vec::with_capacity(summaries.len());
            for (uid, summary) in &summaries {
                let (updated, wiped) = match mode {
                    ResetMode::Discovery => {
                        if !reset_account_discovery_tx(conn, uid)? {
                            return Err(missing_account_error(uid));
                        }
                        (Some(true), None)
                    }
                    ResetMode::Wipe => {
                        let Some(wiped) = wipe_account_tx(conn, uid)? else {
                            return Err(missing_account_error(uid));
                        };
                        (None, Some(wiped))
                    }
                };
                outcomes.push(ResetAccountOutcome {
                    uid: uid.clone(),
                    mode,
                    dry_run: false,
                    summary: summary.clone(),
                    updated,
                    wiped,
                });
            }
            Ok(outcomes)
        })
    }

    /// Rebuild all SQLite indexes in place (recreate missing, then `REINDEX` + `ANALYZE`).
    /// Returns the photo row count.
    pub fn rebuild_photos_indexes(&self) -> Result<u64, DbError> {
        self.handle.with_write(|conn| {
            conn.execute_batch(crate::schema::INDEX_SQL)?;
            conn.execute_batch("REINDEX; ANALYZE;")?;
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM photos", [], |row| row.get(0))?;
            Ok(count.max(0).cast_unsigned())
        })
    }

    /// Borrow a lightweight read-only view sharing this database's underlying handle.
    #[must_use]
    pub fn read_view(&self) -> ReadOnlyDb {
        ReadOnlyDb::from_handle(self.db_path.clone(), Arc::clone(&self.handle))
    }

    /// Explicitly close this `SyncDatabase` handle.
    pub fn close(self) {
        drop(self);
    }
}

/// Quick structural parity: `quick_check` clean and shard ranges consistent
/// (existing albums, sorted non-overlapping ranges).
pub(crate) fn verify_structural_parity(conn: &Connection) -> Result<bool, DbError> {
    {
        let mut stmt = conn.prepare("PRAGMA quick_check")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let message: String = row.get(0)?;
            if message != "ok" {
                return Ok(false);
            }
        }
    }
    let album_nums: HashSet<i64> = {
        let mut stmt = conn.prepare("SELECT album_num FROM albums")?;
        stmt.query_map([], |row| row.get::<_, i64>(0))?
            .collect::<Result<HashSet<_>, _>>()?
    };
    let mut stmt = conn.prepare(
        "SELECT album_num, start_year, end_year FROM album_shards \
         ORDER BY album_num ASC, start_year ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut prev: HashMap<i64, i32> = HashMap::new();
    while let Some(row) = rows.next()? {
        let album_num: i64 = row.get(0)?;
        let start_year: i32 = row.get(1)?;
        let end_year: i32 = row.get(2)?;
        if !album_nums.contains(&album_num) || start_year > end_year {
            return Ok(false);
        }
        if let Some(&prev_end) = prev.get(&album_num)
            && prev_end >= start_year
        {
            return Ok(false);
        }
        prev.insert(album_num, end_year);
    }
    Ok(true)
}

pub(crate) fn scalar(conn: &Connection, sql: &str) -> Result<i64, DbError> {
    let count: i64 = conn.query_row(sql, [], |row| row.get(0))?;
    Ok(count)
}

fn cover_target_year_fits(
    album_num: u32,
    start_year: i32,
    year: i32,
    shard_ranges: &HashMap<u32, Vec<(i32, i32)>>,
    shard_ids: &HashMap<(u32, i32), (i32, String)>,
) -> bool {
    if start_year == PRIMARY_START_YEAR {
        !shard_ranges
            .get(&album_num)
            .is_some_and(|ranges| ranges.iter().any(|&(s, e)| year >= s && year <= e))
    } else {
        shard_ids
            .get(&(album_num, start_year))
            .is_some_and(|(end_year, _)| year >= start_year && year <= *end_year)
    }
}

fn check_cover_consistency_tx(conn: &Connection) -> Result<Vec<String>, DbError> {
    let covers = list_covers_tx(conn, None)?;
    if covers.is_empty() {
        return Ok(Vec::new());
    }
    let mut shard_ranges: HashMap<u32, Vec<(i32, i32)>> = HashMap::new();
    let mut shard_ids: HashMap<(u32, i32), (i32, String)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT album_num, start_year, end_year, album_id FROM album_shards \
             ORDER BY album_num ASC, start_year ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let album_num: u32 = row.get(0)?;
            let start_year: i32 = row.get(1)?;
            let end_year: i32 = row.get(2)?;
            let album_id: String = row.get(3)?;
            shard_ranges
                .entry(album_num)
                .or_default()
                .push((start_year, end_year));
            shard_ids.insert((album_num, start_year), (end_year, album_id));
        }
    }

    let (mut missing_target, mut wrong_owner, mut stale_photo) = (0_u32, 0_u32, 0_u32);
    let (mut stale_media_key, mut wrong_year, mut duplicate_ids) = (0_u32, 0_u32, 0_u32);
    let mut first_by_album_id: HashMap<String, (u32, i32)> = HashMap::new();

    for cover in &covers {
        let album_num = cover.album_num;
        let start_year = cover.start_year;
        let target_album_id = if start_year == PRIMARY_START_YEAR {
            if let Some(alb) = get_album_by_num(conn, album_num)? {
                alb.album_id
            } else {
                missing_target += 1;
                String::new()
            }
        } else if let Some((_, album_id)) = shard_ids.get(&(album_num, start_year)) {
            album_id.clone()
        } else {
            missing_target += 1;
            String::new()
        };
        if !target_album_id.trim().is_empty()
            && first_by_album_id
                .insert(target_album_id, (album_num, start_year))
                .is_some()
        {
            duplicate_ids += 1;
        }

        let owner_album = get_user(conn, &cover.uid)?.and_then(|u| u.album_num);
        if owner_album != Some(album_num) {
            wrong_owner += 1;
        }

        let Some(photo) =
            get_photo(conn, &cover.uid, &cover.pid)?.filter(|p| p.status == PhotoStatus::Uploaded)
        else {
            stale_photo += 1;
            continue;
        };
        if photo.media_key.as_deref() != Some(cover.media_key.as_str()) {
            stale_media_key += 1;
        }
        let year = effective_photo_year(&photo);
        if !cover_target_year_fits(album_num, start_year, year, &shard_ranges, &shard_ids) {
            wrong_year += 1;
        }
    }

    let mut issues = Vec::new();
    if missing_target > 0 {
        issues.push(format!(
            "{missing_target} cover target(s) reference missing album(s)"
        ));
    }
    if wrong_owner > 0 {
        issues.push(format!(
            "{wrong_owner} cover pick(s) belong to a photo of another album"
        ));
    }
    if stale_photo > 0 {
        issues.push(format!(
            "{stale_photo} cover pick(s) reference missing or non-uploaded photo(s)"
        ));
    }
    if stale_media_key > 0 {
        issues.push(format!(
            "{stale_media_key} cover pick(s) carry a stale media key"
        ));
    }
    if wrong_year > 0 {
        issues.push(format!(
            "{wrong_year} cover pick(s) sit outside their target year range"
        ));
    }
    if duplicate_ids > 0 {
        issues.push(format!("{duplicate_ids} cover target(s) share an album id"));
    }
    Ok(issues)
}

pub(crate) fn check_consistency_tx(conn: &Connection) -> Result<Vec<String>, DbError> {
    let mut issues = Vec::new();

    let orphan_pending = scalar(
        conn,
        "SELECT COUNT(*) FROM posts po WHERE po.status = 'pending' AND NOT EXISTS (\
             SELECT 1 FROM photos ph WHERE ph.uid = po.uid AND ph.post_id = po.post_id \
             AND ph.status = 'pending')",
    )?;
    if orphan_pending > 0 {
        issues.push(format!(
            "{orphan_pending} pending post(s) have no pending photo"
        ));
    }

    let done_with_pending = scalar(
        conn,
        "SELECT COUNT(*) FROM posts po WHERE po.status = 'done' AND EXISTS (\
             SELECT 1 FROM photos ph WHERE ph.uid = po.uid AND ph.post_id = po.post_id \
             AND ph.status = 'pending')",
    )?;
    if done_with_pending > 0 {
        issues.push(format!(
            "{done_with_pending} done post(s) still own pending photos"
        ));
    }

    let missing_user = scalar(
        conn,
        "SELECT COUNT(*) FROM photos p LEFT JOIN users u ON u.uid = p.uid \
         WHERE p.status = 'uploaded' AND u.uid IS NULL",
    )?;
    if missing_user > 0 {
        issues.push(format!(
            "{missing_user} uploaded photo(s) belong to unknown user(s)"
        ));
    }
    let no_album = scalar(
        conn,
        "SELECT COUNT(*) FROM photos p JOIN users u ON u.uid = p.uid \
         WHERE p.status = 'uploaded' AND u.album_num IS NULL",
    )?;
    if no_album > 0 {
        issues.push(format!(
            "{no_album} uploaded photo(s) belong to account(s) without an album"
        ));
    }
    let missing_album = scalar(
        conn,
        "SELECT COUNT(*) FROM photos p JOIN users u ON u.uid = p.uid \
         LEFT JOIN albums a ON a.album_num = u.album_num \
         WHERE p.status = 'uploaded' AND u.album_num IS NOT NULL AND a.album_num IS NULL",
    )?;
    if missing_album > 0 {
        issues.push(format!(
            "{missing_album} uploaded photo(s) reference missing album(s)"
        ));
    }

    let pending_without_post = scalar(
        conn,
        "SELECT COUNT(*) FROM photos p LEFT JOIN posts po ON po.uid = p.uid \
         AND po.post_id = p.post_id \
         WHERE p.status = 'pending' AND po.uid IS NULL",
    )?;
    if pending_without_post > 0 {
        issues.push(format!(
            "{pending_without_post} pending photo(s) reference missing post(s)"
        ));
    }

    issues.extend(check_cover_consistency_tx(conn)?);
    Ok(issues)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_mutex_returns_lock_poisoned_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("poison.sqlite3")).unwrap();
        let handle = Arc::clone(&db.handle);
        let thread = std::thread::spawn(move || {
            let DbHandle::ReadWrite { ref conn, .. } = *handle else {
                panic!("SyncDatabase::open always creates a ReadWrite handle");
            };
            let _guard = conn.lock().unwrap();
            panic!("intentional mutex poison");
        });
        assert!(thread.join().is_err());

        assert!(matches!(db.check_integrity(), Err(DbError::LockPoisoned)));
        assert!(matches!(
            db.albums.get_album_id("A"),
            Err(DbError::LockPoisoned)
        ));
    }

    #[test]
    fn concurrent_readers_and_writer_execute_cleanly_without_deadlock() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = Arc::new(SyncDatabase::open(dir.path().join("mvcc.sqlite3")).unwrap());
        db.albums.set_album_id("AlbumA", "id_init").unwrap();

        std::thread::scope(|scope| {
            for r in 0..4 {
                let db_r = Arc::clone(&db);
                scope.spawn(move || {
                    for _ in 0..40 {
                        let _ = db_r.albums.get_album_id("AlbumA").unwrap();
                        let _ = db_r.get_stats().unwrap();
                        if r == 0 {
                            let _ = db_r.query_photo_detail("100", "missing").unwrap();
                        }
                    }
                });
            }
            let db_w = Arc::clone(&db);
            scope.spawn(move || {
                for i in 0..20 {
                    db_w.albums
                        .set_album_id("AlbumA", &format!("id_{i}"))
                        .expect("concurrent write must succeed");
                }
            });
        });

        assert_eq!(
            db.albums.get_album_id("AlbumA").unwrap().as_deref(),
            Some("id_19")
        );
    }
}
