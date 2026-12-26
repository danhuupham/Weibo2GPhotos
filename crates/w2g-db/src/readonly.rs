//! Strictly read-only SQLite handles (`ReadOnlyDb`, `ReadOnlyPool`), schema gate,
//! and file-metadata revision tokens for the state database.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use blake2::digest::consts::U12;
use blake2::{Blake2b, Digest};
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::paths::resolve_path;

use crate::album_covers::{
    PRIMARY_START_YEAR, cover_slot_from_detail_tx, get_cover_tx, list_covers_tx,
    pinned_cover_matches_tx,
};
use crate::album_shards::{
    count_primary_uploaded_tx, get_album_shards_tx, list_album_uploaded_items_tx,
    resolve_photo_cover_target_tx, resolve_shard_cover_target_tx, unsorted_album_shards_tx,
};
use crate::albums::{
    AlbumsStore, album_num_for_name_tx, album_uploaded_count_tx, conflicting_album_binding_tx,
    list_configured_albums_tx, uid_to_album_map_tx,
};
use crate::core::{DbHandle, ReadPool, ResetAccountOutcome, ResetMode, SyncDatabase};
use crate::discovery::DiscoveryStore;
use crate::error::DbError;
use crate::metadata::MetadataStore;
use crate::photos::PhotosStore;
use crate::queries::{
    self, AlbumRow, CoverTargetRow, FailuresPayload, OverviewSummary, PhotoCursorHint, PhotoDetail,
    PhotoFilterParams, PhotoItem, PhotosPage, PhotosPageWithBoundary, UploadSeries, UserRow,
};
use crate::records::{
    AccountSummary, AlbumCoverRecord, AlbumShardRecord, AlbumUploadedItem, CoverCandidate,
    CoverSlotSnapshot, DbStats, FeedWatermark, JobRunRecord, ProgressCounters, SyncRunRecord,
    TopFailure, UploadedMediaRow,
};
use crate::runs::RunsStore;
use crate::schema::{open_reader, verify_sqlite_schema};

type VersionHasher = Blake2b<U12>;

fn mtime_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    // WAL sidecars append to the full filename (`<db>-wal`), whatever its extension.
    let mut sidecar_os = path.as_os_str().to_os_string();
    sidecar_os.push(suffix);
    PathBuf::from(sidecar_os)
}

/// `(main len, main mtime_ns, wal len, wal mtime_ns)` signature keying the
/// memoized revision token below.
type TokenSig = (u64, u128, u64, u128);

static TOKEN_CACHE: LazyLock<Mutex<HashMap<PathBuf, (TokenSig, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Compute a revision token from the main file metadata plus a hash of the WAL
/// content. Pure reads create an empty WAL file, which must not churn the token
/// (dashboard caches key on it); committed writes append frames and do.
///
/// The full-WAL hash is memoized per path on the file-stat signature so the
/// 250–450 ms UI/IPC polls do not re-read the whole WAL every tick; any stat
/// change (a committed append changes WAL len+mtime) recomputes it.
#[must_use]
pub fn db_version_token(db_path: &Path) -> String {
    let wal_path = sidecar_path(db_path, "-wal");
    let Ok(meta) = fs::metadata(db_path) else {
        // Missing main file: preserve the legacy constant token.
        let mut hasher = VersionHasher::new();
        hasher.update(b"main:missing;");
        return finalize_token(hasher);
    };
    let wal = fs::metadata(&wal_path).map_or((0, 0), |m| (m.len(), mtime_ns(&m)));
    let sig: TokenSig = (meta.len(), mtime_ns(&meta), wal.0, wal.1);
    let cache_key = resolve_path(db_path);
    {
        let cache = w2g_core::lock_mutex(&TOKEN_CACHE);
        if let Some((cached_sig, token)) = cache.get(&cache_key)
            && *cached_sig == sig
        {
            return token.clone();
        }
    }

    let mut hasher = VersionHasher::new();
    hasher.update(format!("main:{}:{};", sig.0, sig.1).as_bytes());
    // Absent and empty WAL hash identically: opening a reader may create
    // the empty file without changing any data.
    if let Ok(mut wal) = fs::File::open(&wal_path) {
        use std::io::Read as _;
        let mut buf = vec![0_u8; 65_536];
        loop {
            match wal.read(&mut buf) {
                Ok(n) if n > 0 => hasher.update(&buf[..n]),
                _ => break,
            }
        }
    }
    let token = finalize_token(hasher);
    let mut cache = w2g_core::lock_mutex(&TOKEN_CACHE);
    if cache.len() >= 8 && !cache.contains_key(&cache_key) {
        cache.clear();
    }
    cache.insert(cache_key, (sig, token.clone()));
    token
}

fn finalize_token(hasher: VersionHasher) -> String {
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Open and schema-verify a read-only SQLite connection (internal helper).
pub(crate) fn open_verified_read_only_connection(
    db_path: &Path,
    actor: &str,
) -> Result<rusqlite::Connection, DbError> {
    let resolved = resolve_path(db_path);
    let conn = open_reader(&resolved)?;
    verify_sqlite_schema(&conn, &resolved, actor)?;
    Ok(conn)
}

/// Open `db_path` read-only and reject any database whose schema version differs.
pub fn require_current_schema(db_path: &Path, actor: &str) -> Result<(), DbError> {
    let _ = open_verified_read_only_connection(db_path, actor)?;
    Ok(())
}

macro_rules! impl_readonly_queries {
    () => {
        /// Aggregate run-wide overview counters, 7-day backlog forecast, and recent runs.
        pub fn query_overview_summary(&self) -> Result<OverviewSummary, DbError> {
            self.with_read(queries::overview::query_overview_summary)
        }

        /// Bucket uploaded and processed counts across the requested chart window.
        pub fn query_upload_series(
            &self,
            days: i64,
            hours: Option<i64>,
        ) -> Result<UploadSeries, DbError> {
            self.with_read(|conn| queries::overview::query_upload_series(conn, days, hours))
        }

        /// Group retrying pending rows and terminal `failed` rows by error class.
        pub fn query_failures(&self) -> Result<FailuresPayload, DbError> {
            self.with_read(queries::rollups::query_failures)
        }

        /// Group retrying pending rows and terminal `failed` rows by error class with a row cap.
        pub fn query_failures_with_cap(&self, max_rows: usize) -> Result<FailuresPayload, DbError> {
            self.with_read(|conn| queries::rollups::query_failures_with_cap(conn, max_rows))
        }

        /// List every album with its uploaded count and owning account UIDs.
        pub fn query_albums(&self) -> Result<Vec<AlbumRow>, DbError> {
            self.with_read(queries::rollups::query_albums)
        }

        /// Per-account discovery progress, photo counters, and committed album list.
        pub fn query_users(&self) -> Result<Vec<UserRow>, DbError> {
            self.with_read(queries::rollups::query_users)
        }

        /// Query one filtered, paginated page of photos plus the matching total count.
        pub fn query_photos(&self, filter: &PhotoFilterParams<'_>) -> Result<PhotosPage, DbError> {
            self.with_read(|conn| queries::photos::query_photos(conn, filter))
        }

        /// Query one photo joined with its post text and account screen name.
        pub fn query_photo_detail(
            &self,
            uid: &str,
            pid: &str,
        ) -> Result<Option<PhotoDetail>, DbError> {
            self.with_read(|conn| queries::photos::query_photo_detail(conn, uid, pid))
        }

        /// Look up the stored file extension for a photo ID (defaulting to `.jpg` when blank).
        pub fn query_photo_ext(&self, pid: &str) -> Result<Option<String>, DbError> {
            self.with_read(|conn| queries::photos::query_photo_ext(conn, pid))
        }

        /// Return sorted unique UIDs that own `pid`.
        pub fn query_photo_uids_by_pid(&self, pid: &str) -> Result<Vec<String>, DbError> {
            self.with_read(|conn| queries::photos::query_photo_uids_by_pid(conn, pid))
        }

        /// Return sorted unique `(uid, pid)` pairs belonging to `post_id` (optionally scoped to `uid`).
        pub fn query_photo_keys_by_post_id(
            &self,
            uid: Option<&str>,
            post_id: &str,
        ) -> Result<Vec<(String, String)>, DbError> {
            self.with_read(|conn| queries::photos::query_photo_keys_by_post_id(conn, uid, post_id))
        }

        /// Query filtered, paginated photos belonging to one `post_id`.
        pub fn query_photos_by_post(
            &self,
            filter: &PhotoFilterParams<'_>,
            post_id: &str,
        ) -> Result<PhotosPage, DbError> {
            self.with_read(|conn| queries::photos::query_photos_by_post(conn, filter, post_id))
        }

        /// List all configured albums sorted by name with Vietnamese collation.
        pub fn list_configured_albums(&self) -> Result<Vec<AlbumEntry>, DbError> {
            self.with_read(list_configured_albums_tx)
        }

        /// Return deterministic `uid -> album_name` mapping across all configured albums.
        pub fn uid_to_album_map(&self) -> Result<BTreeMap<String, String>, DbError> {
            self.with_read(uid_to_album_map_tx)
        }

        /// Resolve `album_num` for an album name.
        pub fn album_num_for_name(&self, name: &str) -> Result<Option<u32>, DbError> {
            self.with_read(|conn| album_num_for_name_tx(conn, name))
        }

        /// Count uploaded photos across all UIDs assigned to `name`.
        pub fn album_uploaded_count(&self, name: &str) -> Result<i64, DbError> {
            self.with_read(|conn| album_uploaded_count_tx(conn, name))
        }

        /// Return year-range overflow shards of `album_name`, ordered by `start_year` ascending.
        pub fn get_album_shards(&self, album_name: &str) -> Result<Vec<AlbumShardRecord>, DbError> {
            self.with_read(|conn| get_album_shards_tx(conn, album_name))
        }

        /// Resolve a year-shard title to its logical album name and Google Photos album ID.
        pub fn resolve_shard_cover_target(
            &self,
            title: &str,
        ) -> Result<Option<(String, String)>, DbError> {
            self.with_read(|conn| resolve_shard_cover_target_tx(conn, title))
        }

        /// Resolve one uploaded photo to its cover album title (main album or year shard) and media key.
        pub fn resolve_photo_cover_target(
            &self,
            uid: &str,
            pid: &str,
        ) -> Result<Option<(String, String)>, DbError> {
            self.with_read(|conn| resolve_photo_cover_target_tx(conn, uid, pid))
        }

        /// Read configured targets and the focused album's shortlists in one snapshot.
        pub fn query_cover_targets(
            &self,
            focus: Option<&str>,
            limit: usize,
        ) -> Result<Vec<CoverTargetRow>, DbError> {
            self.with_read(|conn| queries::covers::query_cover_targets(conn, focus, limit))
        }

        /// Return one album cover pick by target key (`start_year == i32::MIN` is the primary album).
        pub fn query_album_cover(
            &self,
            album_num: u32,
            start_year: i32,
        ) -> Result<Option<AlbumCoverRecord>, DbError> {
            self.with_read(|conn| get_cover_tx(conn, album_num, start_year))
        }

        /// List album cover picks, optionally filtered to one album.
        pub fn query_album_covers(
            &self,
            album_num: Option<u32>,
        ) -> Result<Vec<AlbumCoverRecord>, DbError> {
            self.with_read(|conn| list_covers_tx(conn, album_num))
        }

        /// Return `(album_name, start_year, end_year, album_id)` tuples for unsorted overflow shards.
        pub fn unsorted_album_shards(&self) -> Result<Vec<(String, i32, i32, String)>, DbError> {
            self.with_read(unsorted_album_shards_tx)
        }

        /// Count uploaded photos belonging to the primary (unsharded) portion of `album_name`.
        pub fn count_primary_uploaded(&self, album_name: &str) -> Result<usize, DbError> {
            self.with_read(|conn| count_primary_uploaded_tx(conn, album_name))
        }

        /// Return uploaded photo metadata of `album_name` ordered newest-first with display years.
        pub fn list_album_uploaded_items(
            &self,
            album_name: &str,
        ) -> Result<Vec<AlbumUploadedItem>, DbError> {
            self.with_read(|conn| list_album_uploaded_items_tx(conn, album_name))
        }
    };
}

/// Type-safe strictly read-only handle over the SQLite state database.
#[derive(Debug)]
pub struct ReadOnlyDb {
    pub db_path: PathBuf,
    handle: Arc<DbHandle>,
    albums: AlbumsStore,
    discovery: DiscoveryStore,
    metadata: MetadataStore,
    photos: PhotosStore,
    runs: RunsStore,
}

impl ReadOnlyDb {
    /// Read plan inputs in one transaction; counts are unnecessary on the execution path.
    pub fn sync_plan_inventory(
        &self,
        count_pending: bool,
        watch: Option<&crate::PendingAttemptsByUid>,
    ) -> Result<crate::plan_inventory::PlanInventory, DbError> {
        self.with_read(|conn| crate::plan_inventory::read(conn, count_pending, watch))
    }

    /// Read the clicked photo only if the pick and its exclusive binding still match.
    pub fn pinned_cover_detail(
        &self,
        name: &str,
        pick: &AlbumCoverRecord,
        album_id: &str,
    ) -> Result<Option<PhotoDetail>, DbError> {
        self.with_read(|conn| {
            let shard = (pick.start_year != PRIMARY_START_YEAR).then_some(pick.start_year);
            if album_num_for_name_tx(conn, name)? != Some(pick.album_num)
                || !pinned_cover_matches_tx(conn, pick, album_id)?
                || conflicting_album_binding_tx(conn, album_id, Some((name, shard)))?.is_some()
            {
                return Ok(None);
            }
            queries::photos::query_photo_detail(conn, &pick.uid, &pick.pid)
        })
    }

    /// Open an existing SQLite state database in strict read-only mode.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_for(db_path, "build")
    }

    /// Open an existing SQLite state database in strict read-only mode with an actor label for diagnostics.
    pub fn open_for(db_path: impl AsRef<Path>, actor: &str) -> Result<Self, DbError> {
        let path = db_path.as_ref().to_path_buf();
        let _ = open_verified_read_only_connection(&path, actor)?;
        let pool = Arc::new(ReadPool::new(path.clone(), actor));
        let handle = Arc::new(DbHandle::ReadOnly { pool });
        Ok(Self::from_handle(path, handle))
    }

    pub(crate) fn from_handle(db_path: PathBuf, handle: Arc<DbHandle>) -> Self {
        Self {
            albums: AlbumsStore::new(Arc::clone(&handle)),
            discovery: DiscoveryStore::new(Arc::clone(&handle)),
            metadata: MetadataStore::new(Arc::clone(&handle)),
            photos: PhotosStore::new(Arc::clone(&handle)),
            runs: RunsStore::new(Arc::clone(&handle)),
            db_path,
            handle,
        }
    }

    fn with_read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, DbError>,
    {
        self.handle.with_read(f)
    }

    /// Run the SQLite quick structural parity check.
    pub fn check_integrity(&self) -> Result<bool, DbError> {
        match self.with_read(crate::core::verify_structural_parity) {
            Ok(ok) => Ok(ok),
            Err(DbError::Corrupt(_)) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Return human-readable cross-table state inconsistencies.
    pub fn check_consistency(&self) -> Result<Vec<String>, DbError> {
        self.with_read(crate::core::check_consistency_tx)
    }

    /// Return aggregate database summary statistics.
    pub fn get_stats(&self) -> Result<DbStats, DbError> {
        self.runs.get_stats()
    }

    /// Return the most recent sync-run audit rows, newest first.
    pub fn get_recent_runs(&self, limit: usize) -> Result<Vec<SyncRunRecord>, DbError> {
        self.runs.get_recent_runs(limit)
    }

    /// Return the most recent Studio job history rows, newest first.
    pub fn get_recent_job_runs(&self, limit: usize) -> Result<Vec<JobRunRecord>, DbError> {
        self.with_read(|conn| crate::job_runs::recent_job_runs(conn, limit))
    }

    /// Return the most frequent retrying and terminal photo failures.
    pub fn get_top_failures(&self, limit: usize) -> Result<Vec<TopFailure>, DbError> {
        self.runs.get_top_failures(limit)
    }

    /// Return stored progress and row counts for one account, or `None` when unknown.
    pub fn summarize_account(&self, uid: &str) -> Result<Option<AccountSummary>, DbError> {
        self.discovery.summarize_account(uid)
    }

    /// Preview a dry-run account reset without mutating the state database.
    pub fn preview_reset_account(
        &self,
        uid: &str,
        mode: ResetMode,
    ) -> Result<ResetAccountOutcome, DbError> {
        let Some(summary) = self.discovery.summarize_account(uid)? else {
            return Err(DbError::NotFound(format!(
                "Account UID(s) not found in state database: {uid}"
            )));
        };
        Ok(ResetAccountOutcome {
            uid: uid.to_owned(),
            mode,
            dry_run: true,
            summary,
            updated: None,
            wiped: None,
        })
    }

    /// Read selected rows and their known remote aliases in one local snapshot.
    pub fn query_photo_cleanup_rows(
        &self,
        targets: &[(String, String)],
    ) -> Result<Vec<crate::PhotoCleanupRow>, DbError> {
        self.handle
            .with_read(|conn| crate::photo_cleanup::query_rows(conn, targets))
    }

    /// Find a conflicting binding across all saved album and shard slots.
    pub fn conflicting_album_binding(
        &self,
        album_id: &str,
        expected: Option<(&str, Option<i32>)>,
    ) -> Result<Option<String>, DbError> {
        self.albums.conflicting_album_binding(album_id, expected)
    }

    /// Return the stored Google Photos album ID, or `None` when unknown/empty.
    pub fn get_album_id(&self, album_name: &str) -> Result<Option<String>, DbError> {
        self.albums.get_album_id(album_name)
    }

    /// Return `(album_name, album_id)` pairs that still need their sort order applied.
    pub fn unsorted_albums(&self) -> Result<Vec<(String, String)>, DbError> {
        self.albums.unsorted_albums()
    }

    /// Return uploaded rows of one album carrying `media_key`.
    pub fn find_uploaded_by_media_key(
        &self,
        album_name: &str,
        media_key: &str,
    ) -> Result<Vec<UploadedMediaRow>, DbError> {
        self.photos
            .find_uploaded_by_media_key(album_name, media_key)
    }

    /// Return album names holding at least one uploaded photo, sorted by name.
    pub fn list_albums_with_uploaded_photos(&self) -> Result<Vec<String>, DbError> {
        self.photos.list_albums_with_uploaded_photos()
    }

    /// Return cover candidate photos of `album_name` ordered best-first.
    pub fn get_cover_candidates(
        &self,
        album_name: &str,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.photos.get_cover_candidates(album_name, limit, since)
    }

    /// Return cover candidates of `album_name` taken in one year-shard range.
    pub fn get_cover_candidates_in_years(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.photos
            .get_cover_candidates_in_years(album_name, start_year, end_year, limit, since)
    }

    /// Return the Google Photos dedup keys of active uploaded photos in the named albums.
    pub fn dedup_keys_for_albums(
        &self,
        album_names: &[impl AsRef<str>],
    ) -> Result<HashSet<String>, DbError> {
        self.photos.dedup_keys_for_albums(album_names)
    }

    /// Return candidate keys whose tracked album owners stay inside the supplied scope.
    pub fn dedup_keys_owned_by_albums(
        &self,
        keys: &HashSet<&str>,
        included: Option<&[String]>,
        excluded: &[String],
    ) -> Result<HashSet<String>, DbError> {
        self.photos
            .dedup_keys_owned_by_albums(keys, included, excluded)
    }

    /// Return `true` when this library already stores Google Photos destinations, upload history,
    /// covers, unfinished repair jobs, or queued photos that must not silently switch accounts.
    pub fn has_google_photos_account_state(&self) -> Result<bool, DbError> {
        self.with_read(|conn| {
            let has_state: i64 = conn.query_row(
                "SELECT
                    EXISTS(SELECT 1 FROM albums WHERE album_id <> '')
                    OR EXISTS(SELECT 1 FROM album_shards WHERE album_id <> '')
                    OR EXISTS(SELECT 1 FROM album_covers)
                    OR EXISTS(SELECT 1 FROM album_repair_jobs WHERE state IN ('pending', 'running', 'failed'))
                    OR EXISTS(SELECT 1 FROM photos WHERE media_key IS NOT NULL AND media_key <> '')
                    OR EXISTS(SELECT 1 FROM photos WHERE dedup_key IS NOT NULL AND dedup_key <> '')
                    OR EXISTS(SELECT 1 FROM photos WHERE status IN ('uploaded', 'trashed', 'pending'))",
                [],
                |row| row.get(0),
            )?;
            Ok(has_state != 0)
        })
    }

    /// Return true when any currently uploaded photo still references `dedup_key`.
    pub fn has_uploaded_dedup_key(&self, dedup_key: &str) -> Result<bool, DbError> {
        self.photos.has_uploaded_dedup_key(dedup_key)
    }

    /// Return existing `last_error` notes keyed by `dedup_key` for active `uploaded` rows.
    pub fn uploaded_notes_for_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<HashMap<String, Option<String>>, DbError> {
        self.photos.uploaded_notes_for_dedup_keys(dedup_keys)
    }

    /// Read distinct non-empty library keys and their notes for trashed rows.
    pub fn trashed_key_notes(&self) -> Result<Vec<(String, String)>, DbError> {
        self.photos.trashed_key_notes()
    }

    /// Return distinct non-empty dedup keys of trashed rows matching `note` exactly.
    pub fn trashed_dedup_keys_with_note(&self, note: &str) -> Result<Vec<String>, DbError> {
        self.photos.trashed_dedup_keys_with_note(note)
    }

    /// Count uploaded photos whose Google Photos caption is not applied yet.
    pub fn count_photos_needing_caption(&self) -> Result<i64, DbError> {
        self.metadata.count_photos_needing_caption()
    }

    /// Query periodic progress counters for the sync progress reporter.
    pub fn query_progress_counters(&self, since_iso: &str) -> Result<ProgressCounters, DbError> {
        self.with_read(|conn| queries::photos::query_progress_counters(conn, since_iso))
    }

    /// Read the persisted chronological feed watermark (`group_id`, `post_id`, `posted_ts`), if valid.
    pub fn get_feed_watermark(&self) -> Result<Option<FeedWatermark>, DbError> {
        self.discovery.get_feed_watermark()
    }

    /// Load the bounded set of due Live Watch rechecks without changing queue state.
    pub fn due_watch_rechecks(
        &self,
        configured_uids: &HashSet<String>,
        now: i64,
        limit: usize,
    ) -> Result<Vec<crate::watch_rechecks::WatchRecheck>, DbError> {
        self.discovery
            .due_watch_rechecks(configured_uids, now, limit)
    }

    /// Return `true` when `(uid, post_id)` is known and not in `Failed` status.
    pub fn is_post_known(&self, uid: &str, post_id: &str) -> Result<bool, DbError> {
        self.discovery.is_post_known(uid, post_id)
    }

    /// Count queued `pending` photos, optionally scoped to one account.
    pub fn count_pending_photos(&self, uid: Option<&str>) -> Result<i64, DbError> {
        self.discovery.count_pending_photos(uid)
    }

    /// Whether a submitted post still needs its first queue attempt for any photo.
    pub fn has_unattempted_post_photos(&self, uid: &str, post_id: &str) -> Result<bool, DbError> {
        self.with_read(|conn| {
            Ok(conn
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM photos WHERE uid = ?1 AND post_id = ?2 \
                 AND status = 'pending' AND attempts = 0)",
                )?
                .query_row([uid, post_id], |row| row.get(0))?)
        })
    }

    /// Accounts with retryable pending photos, including work from previous sessions.
    pub fn pending_retry_uids(&self, max_attempts: i32) -> Result<HashSet<String>, DbError> {
        self.watch_queue_uids(max_attempts, false)
    }

    /// Accounts with retryable photos or a durable, untouched Watch PID, including after restart.
    pub fn pending_watch_uids(&self, max_attempts: i32) -> Result<HashSet<String>, DbError> {
        self.watch_queue_uids(max_attempts, true)
    }

    fn watch_queue_uids(
        &self,
        max_attempts: i32,
        include_first_attempts: bool,
    ) -> Result<HashSet<String>, DbError> {
        self.with_read(|conn| {
            // Restate the partial index predicate so SQLite can use the failure index.
            let sql = "SELECT DISTINCT p.uid FROM photos p INDEXED BY idx_photos_failures
                WHERE p.status = 'pending' AND p.attempts BETWEEN 1 AND ?1
                AND ((p.status = 'pending' AND p.attempts > 0) OR p.status = 'failed')
                UNION
                SELECT p.uid FROM meta m CROSS JOIN photos p
                WHERE ?2 AND ?1 >= 0 AND (m.key GLOB 'watch_first_attempt:*' OR m.key GLOB 'watch_add_only:*')
                AND p.uid = json_extract(substr(m.key, instr(m.key, ':') + 1), '$[0]')
                AND p.pid = json_extract(substr(m.key, instr(m.key, ':') + 1), '$[1]')
                AND p.status = 'pending' AND p.attempts = 0";
            let mut stmt = conn.prepare_cached(sql)?;
            let rows = stmt.query_map(rusqlite::params![max_attempts, include_first_attempts], |row| row.get(0))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Count queued `pending` photos for `uids`, optionally capped at `attempts <= max_attempts`
    /// and early-exiting once `cap` eligible photos have been found.
    pub fn count_pending_photos_for_uids_filtered(
        &self,
        uids: &[impl AsRef<str>],
        max_attempts: Option<i32>,
        cap: Option<i64>,
    ) -> Result<i64, DbError> {
        self.discovery
            .count_pending_photos_for_uids_filtered(uids, max_attempts, cap)
    }

    impl_readonly_queries!();
}

/// Owned state-database session opened either strictly read-only (`read_only = true`, e.g. dry-runs)
/// or read-write (`read_only = false`) on an existing database file.
#[derive(Debug)]
pub struct DbAccess {
    reader: ReadOnlyDb,
    writer: Option<SyncDatabase>,
}

impl DbAccess {
    /// Open an existing state database in read-only or read-write mode. Never creates a missing file.
    pub fn open_existing(db_path: impl AsRef<Path>, read_only: bool) -> Result<Self, DbError> {
        let path = db_path.as_ref();
        if read_only {
            let reader = ReadOnlyDb::open(path)?;
            Ok(Self {
                reader,
                writer: None,
            })
        } else {
            let writer = SyncDatabase::open_existing(path)?;
            let reader = writer.read_view();
            Ok(Self {
                reader,
                writer: Some(writer),
            })
        }
    }

    /// Borrow the read-only query view over this session without reopening the file.
    #[must_use]
    pub const fn reader(&self) -> &ReadOnlyDb {
        &self.reader
    }

    /// Borrow the underlying read-write [`SyncDatabase`] when opened with `read_only = false`.
    #[must_use]
    pub const fn writer(&self) -> Option<&SyncDatabase> {
        self.writer.as_ref()
    }
}

/// Shared, strictly read-only handle for concurrent Studio and HTTP queries.
///
/// Backed by a bounded pool of read-only WAL connections; each checkout runs
/// its queries inside a read transaction snapshot.
#[derive(Clone)]
pub struct ReadOnlyPool {
    db_path: PathBuf,
    handle: Arc<DbHandle>,
}

impl fmt::Debug for ReadOnlyPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadOnlyPool")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

impl ReadOnlyPool {
    /// Create a read-only dashboard pool pointing at `db_path`.
    #[must_use]
    pub fn new(db_path: impl AsRef<Path>) -> Self {
        Self::with_actor(db_path, "dashboard")
    }

    /// Create a read-only pool with an explicit actor label for schema-version diagnostics.
    #[must_use]
    pub fn with_actor(db_path: impl AsRef<Path>, actor: &'static str) -> Self {
        let path = db_path.as_ref().to_path_buf();
        Self {
            handle: Arc::new(DbHandle::ReadOnly {
                pool: Arc::new(ReadPool::new(path.clone(), actor)),
            }),
            db_path: path,
        }
    }

    #[cfg(test)]
    pub(crate) fn invalidate_handle(&self) -> Result<(), DbError> {
        match &*self.handle {
            DbHandle::ReadOnly { pool, .. } => pool.invalidate(),
            DbHandle::ReadWrite { .. } => Ok(()),
        }
    }

    fn with_read<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&rusqlite::Connection) -> Result<T, DbError>,
    {
        self.handle.with_read(f)
    }

    /// Read a Loupe photo and its eligible cover slot in one SQLite snapshot.
    pub fn query_photo_detail_with_cover_slot(
        &self,
        uid: &str,
        pid: &str,
    ) -> Result<Option<(PhotoDetail, Option<CoverSlotSnapshot>)>, DbError> {
        self.with_read(|conn| {
            let Some(detail) = queries::photos::query_photo_detail(conn, uid, pid)? else {
                return Ok(None);
            };
            let slot = cover_slot_from_detail_tx(conn, &detail)?;
            Ok(Some((detail, slot)))
        })
    }

    /// Fetch optional overview summary plus upload series using a single read transaction.
    pub fn query_overview_bundle(
        &self,
        days: i64,
        hours: Option<i64>,
        include_summary: bool,
    ) -> Result<(Option<OverviewSummary>, UploadSeries), DbError> {
        self.with_read(|conn| {
            let summary = if include_summary {
                Some(queries::overview::query_overview_summary(conn)?)
            } else {
                None
            };
            let series = queries::overview::query_upload_series(conn, days, hours)?;
            Ok((summary, series))
        })
    }

    /// Query one filtered, paginated page of photos, reusing `known_total` when provided.
    pub fn query_photos_with_total(
        &self,
        filter: &PhotoFilterParams<'_>,
        known_total: Option<i64>,
    ) -> Result<PhotosPage, DbError> {
        self.with_read(|conn| queries::photos::query_photos_with_total(conn, filter, known_total))
    }

    /// Query one filtered, paginated page of photos with optional keyset cursor hint and boundary.
    pub fn query_photos_with_cursor(
        &self,
        filter: &PhotoFilterParams<'_>,
        known_total: Option<i64>,
        cursor_hint: Option<PhotoCursorHint<'_>>,
    ) -> Result<PhotosPageWithBoundary, DbError> {
        self.with_read(|conn| {
            queries::photos::query_photos_with_cursor(conn, filter, known_total, cursor_hint)
        })
    }

    /// Search matching `(uid, pid)` keys for `filter` (including `filter.q`) in sorted order.
    pub fn search_photo_keys(
        &self,
        filter: &PhotoFilterParams<'_>,
    ) -> Result<Vec<(String, String)>, DbError> {
        self.with_read(|conn| queries::photos::search_photo_keys(conn, filter))
    }

    /// Hydrate a slice of `(uid, pid)` pairs into full [`PhotoItem`] rows in a single read snapshot.
    pub fn load_photo_page_items(
        &self,
        pairs: &[(String, String)],
    ) -> Result<Vec<PhotoItem>, DbError> {
        self.with_read(|conn| queries::photos::load_page_items(conn, pairs))
    }

    impl_readonly_queries!();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn readonly_pool_shares_reads_concurrently_and_invalidates_on_removal() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("shared_ro.sqlite3");
        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums.set_album_id("Alb1", "ga-1").unwrap();
        db.close();

        let pool = ReadOnlyPool::new(&db_path);
        assert_eq!(pool.query_albums().unwrap().len(), 1);

        let barrier = Arc::new(Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let p = pool.clone();
                let b = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    p.with_read(|conn| {
                        b.wait();
                        queries::rollups::query_albums(conn)
                    })
                })
            })
            .collect();
        for thread in threads {
            let albums = thread.join().unwrap().unwrap();
            assert_eq!(albums.len(), 1);
            assert_eq!(albums[0].album_name, "Alb1");
        }

        pool.invalidate_handle().unwrap();
        fs::remove_file(&db_path).unwrap();
        assert!(matches!(pool.query_albums(), Err(DbError::NotFound(_))));

        let fresh = SyncDatabase::open(&db_path).unwrap();
        fresh.albums.set_album_id("Alb2", "ga-2").unwrap();
        fresh.close();
        let reopened = pool.query_albums().unwrap();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened[0].album_name, "Alb2");
    }

    #[test]
    fn db_access_and_read_view_share_live_state_without_reopening() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("access.sqlite3");

        assert!(matches!(
            DbAccess::open_existing(&db_path, true),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            DbAccess::open_existing(&db_path, false),
            Err(DbError::NotFound(_))
        ));

        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums.set_album_id("ViewAlb", "ga-1").unwrap();
        assert_eq!(
            db.read_view().get_album_id("ViewAlb").unwrap().as_deref(),
            Some("ga-1")
        );
        db.close();

        let ro = DbAccess::open_existing(&db_path, true).unwrap();
        assert!(ro.writer().is_none());
        assert_eq!(
            ro.reader().get_album_id("ViewAlb").unwrap().as_deref(),
            Some("ga-1")
        );
        drop(ro);

        let rw = DbAccess::open_existing(&db_path, false).unwrap();
        rw.writer()
            .unwrap()
            .albums
            .set_album_id("ViewAlb", "ga-2")
            .unwrap();
        assert_eq!(
            rw.reader().get_album_id("ViewAlb").unwrap().as_deref(),
            Some("ga-2")
        );
    }

    #[test]
    fn has_google_photos_account_state_tracks_bindings_shards_and_photos() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("account_state.sqlite3");

        // Fresh DB with only an unbound local album profile has no Google Photos account state.
        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums
            .create_album_entry(&AlbumEntry {
                name: "Unbound".to_owned(),
                han: None,
                uids: vec!["1000000001".to_owned()],
                overrides: w2g_core::config_profiles::AlbumOverrides::default(),
            })
            .unwrap();
        assert!(!db.read_view().has_google_photos_account_state().unwrap());

        // Binding a Google Photos album ID marks account-specific state present.
        db.albums.set_album_id("Unbound", "ga-bound-1").unwrap();
        assert!(db.read_view().has_google_photos_account_state().unwrap());
        db.close();

        // A queued pending photo also marks account-specific state present.
        let db2_path = dir.path().join("pending_state.sqlite3");
        let db2 = SyncDatabase::open(&db2_path).unwrap();
        db2.discovery
            .add_pending(
                "1000000001",
                &["post_1"],
                &[crate::records::PendingPhoto::new(
                    "pid_1", "post_1", None, 1, 1,
                )],
                &[],
            )
            .unwrap();
        assert!(db2.read_view().has_google_photos_account_state().unwrap());
        db2.close();

        // An album shard destination also marks account-specific state present.
        let db3_path = dir.path().join("shard_state.sqlite3");
        let db3 = SyncDatabase::open(&db3_path).unwrap();
        db3.albums
            .create_album_entry(&AlbumEntry {
                name: "Sharded".to_owned(),
                han: None,
                uids: vec!["1000000002".to_owned()],
                overrides: w2g_core::config_profiles::AlbumOverrides::default(),
            })
            .unwrap();
        db3.albums
            .upsert_album_shard("Sharded", 2024, 2024, "ga-shard-2024", false)
            .unwrap();
        assert!(db3.read_view().has_google_photos_account_state().unwrap());
        db3.close();

        // A failed album repair job still holds retryable journal state until completed.
        let db4_path = dir.path().join("repair_state.sqlite3");
        let db4 = SyncDatabase::open(&db4_path).unwrap();
        db4.albums
            .create_album_entry(&AlbumEntry {
                name: "Repairing".to_owned(),
                han: None,
                uids: vec!["1000000001".to_owned()],
                overrides: w2g_core::config_profiles::AlbumOverrides::default(),
            })
            .unwrap();
        let job = db4.repair_jobs.enqueue("Repairing", "split").unwrap();
        assert!(db4.read_view().has_google_photos_account_state().unwrap());
        let claimed = db4
            .repair_jobs
            .claim(job.job_id, job.generation, "worker-1")
            .unwrap()
            .unwrap();
        assert!(
            db4.repair_jobs
                .fail(claimed.job_id, "worker-1", claimed.generation, "transient")
                .unwrap()
        );
        assert!(db4.read_view().has_google_photos_account_state().unwrap());
        let re_enqueued = db4.repair_jobs.enqueue("Repairing", "split").unwrap();
        let reclaimed = db4
            .repair_jobs
            .claim(re_enqueued.job_id, re_enqueued.generation, "worker-2")
            .unwrap()
            .unwrap();
        assert!(
            db4.repair_jobs
                .complete(reclaimed.job_id, "worker-2", reclaimed.generation)
                .unwrap()
        );
        assert!(!db4.read_view().has_google_photos_account_state().unwrap());
        db4.close();
    }
}
