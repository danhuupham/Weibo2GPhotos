//! Version-cached synchronous dashboard queries and thumbnail URL resolution for Desktop Studio.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use w2g_core::lock_mutex;
use w2g_core::paths::write_json_atomic_existing_parent;
use w2g_db::queries::{
    AlbumRow, BacklogSummary, CaptionsSummary, DEFAULT_PER_PAGE, FailuresPayload, LiveSummary,
    MAX_PER_PAGE, OverviewPayload, OverviewSummary, PendingSummary, PhotoCursorDirection,
    PhotoCursorHint, PhotoCursorKey, PhotoDetail, PhotoFilterParams, PhotoPageBoundary,
    PhotoSortOrder, PhotosPage, UploadBucket, UploadSeries, UserRow, upload_window_minutes,
    uploads_axis,
};
use w2g_db::{DbError, ReadOnlyPool, db_version_token};

use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize, is_safe_path_segment, sina_url};

const OVERVIEW_CACHE_TTL: Duration = Duration::from_secs(60);
const ALLOWED_THUMB_EXTS: &[&str] = &[".jpg", ".jpeg", ".png", ".webp"];
const MAX_EXT_CACHE_ENTRIES: usize = 65_536;
const MAX_PHOTO_COUNT_CACHE_ENTRIES: usize = 1_024;
const MAX_PHOTOS_PAGE_CACHE_ENTRIES: usize = 256;
const MAX_PHOTOS_CURSOR_CACHE_ENTRIES: usize = 256;
const MAX_PHOTOS_SEARCH_CACHE_ENTRIES: usize = 8;
const MAX_PHOTOS_SEARCH_CACHE_TOTAL_KEYS: usize = 250_000;

/// Abstraction over synchronous Sina CDN fetches so tests can inject deterministic mock responses.
pub trait CdnFetcher: Send + Sync {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError>;
}

impl CdnFetcher for CdnClient {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        Self::fetch_bytes(self, url)
    }
}

struct SummaryCacheEntry {
    stored_at: Instant,
    version: String,
    summary: OverviewSummary,
}

struct OverviewCacheEntry {
    stored_at: Instant,
    version: String,
    payload: Arc<OverviewPayload>,
}

struct VersionedEntry<T> {
    version: String,
    payload: Arc<T>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PhotoCountCacheKey {
    album: Option<String>,
    uid: Option<String>,
    status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PhotosPageCacheKey {
    album: Option<String>,
    uid: Option<String>,
    status: Option<String>,
    q: Option<String>,
    order: PhotoSortOrder,
    page: i64,
    per_page: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PhotosCursorScopeKey {
    album: Option<String>,
    uid: Option<String>,
    status: Option<String>,
    order: PhotoSortOrder,
    per_page: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PhotosSearchCacheKey {
    album: Option<String>,
    uid: Option<String>,
    status: Option<String>,
    q: String,
    order: PhotoSortOrder,
}

type SearchKeyList = Arc<Vec<(String, String)>>;

#[derive(Debug)]
struct VersionedMapCache<K, V> {
    version: String,
    max_entries: usize,
    entries: HashMap<K, V>,
}

impl<K: Eq + std::hash::Hash, V> VersionedMapCache<K, V> {
    fn new(max_entries: usize) -> Self {
        Self {
            version: String::new(),
            max_entries,
            entries: HashMap::new(),
        }
    }

    fn get(&self, version: &str, key: &K) -> Option<&V> {
        (self.version == version)
            .then(|| self.entries.get(key))
            .flatten()
    }

    fn get_mut_for_version(&mut self, version: &str, key: &K) -> Option<&mut V> {
        (self.version == version)
            .then(|| self.entries.get_mut(key))
            .flatten()
    }

    fn insert(&mut self, version: String, key: K, value: V) {
        if self.version != version {
            self.version = version;
            self.entries.clear();
        } else if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries.insert(key, value);
    }
}

/// Search key-list cache bounded by both entry count and the total number of cached keys.
#[derive(Debug)]
struct SearchKeyCache {
    inner: VersionedMapCache<PhotosSearchCacheKey, SearchKeyList>,
    max_total_keys: usize,
}

impl SearchKeyCache {
    fn new(max_entries: usize, max_total_keys: usize) -> Self {
        Self {
            inner: VersionedMapCache::new(max_entries),
            max_total_keys,
        }
    }

    fn get(&self, version: &str, key: &PhotosSearchCacheKey) -> Option<SearchKeyList> {
        self.inner.get(version, key).cloned()
    }

    fn insert(&mut self, version: String, key: PhotosSearchCacheKey, keys: SearchKeyList) {
        let key_count = keys.len();
        if key_count > self.max_total_keys {
            return;
        }
        if self.inner.version != version {
            self.inner.version.clone_from(&version);
            self.inner.entries.clear();
        }
        let replaced: usize = self.inner.entries.get(&key).map_or(0, |old| old.len());
        let cached_total = self
            .inner
            .entries
            .values()
            .map(|list| list.len())
            .sum::<usize>()
            .saturating_sub(replaced);
        if cached_total.saturating_add(key_count) > self.max_total_keys {
            self.inner.entries.clear();
        }
        self.inner.insert(version, key, keys);
    }
}

#[derive(Debug)]
enum ThumbResolveError {
    BadRequest(&'static str),
    Db(DbError),
}

impl std::fmt::Display for ThumbResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg) => f.write_str(msg),
            Self::Db(err) => err.fmt(f),
        }
    }
}

fn normalize_opt_filter(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

const fn empty_failures_payload() -> FailuresPayload {
    FailuresPayload {
        retrying_total: 0,
        dead_total: 0,
        truncated: false,
        classes: Vec::new(),
    }
}

/// Shared version-cached read-only dashboard query engine for native `egui` Studio workers.
#[derive(Clone)]
pub struct DashboardState {
    pub db_path: PathBuf,
    pub cdn: Arc<dyn CdnFetcher>,
    pool: ReadOnlyPool,
    summary_cache: Arc<Mutex<Option<SummaryCacheEntry>>>,
    overview_cache: Arc<Mutex<HashMap<i64, OverviewCacheEntry>>>,
    albums_cache: Arc<Mutex<Option<VersionedEntry<Vec<AlbumRow>>>>>,
    users_cache: Arc<Mutex<Option<VersionedEntry<Vec<UserRow>>>>>,
    failures_cache: Arc<Mutex<Option<VersionedEntry<FailuresPayload>>>>,
    photo_count_cache: Arc<Mutex<VersionedMapCache<PhotoCountCacheKey, i64>>>,
    photos_page_cache: Arc<Mutex<VersionedMapCache<PhotosPageCacheKey, PhotosPage>>>,
    photos_cursor_cache:
        Arc<Mutex<VersionedMapCache<PhotosCursorScopeKey, HashMap<i64, PhotoPageBoundary>>>>,
    photos_search_cache: Arc<Mutex<SearchKeyCache>>,
    ext_cache: Arc<Mutex<HashMap<String, String>>>,
    overview_sync_flight: Arc<Mutex<()>>,
    albums_sync_flight: Arc<Mutex<()>>,
    users_sync_flight: Arc<Mutex<()>>,
    failures_sync_flight: Arc<Mutex<()>>,
}

impl std::fmt::Debug for DashboardState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardState")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

impl DashboardState {
    pub fn new(db_path: PathBuf, cdn: Arc<dyn CdnFetcher>) -> Self {
        let pool = ReadOnlyPool::new(&db_path);
        Self {
            db_path,
            cdn,
            pool,
            summary_cache: Arc::new(Mutex::new(None)),
            overview_cache: Arc::new(Mutex::new(HashMap::new())),
            albums_cache: Arc::new(Mutex::new(None)),
            users_cache: Arc::new(Mutex::new(None)),
            failures_cache: Arc::new(Mutex::new(None)),
            photo_count_cache: Arc::new(Mutex::new(VersionedMapCache::new(
                MAX_PHOTO_COUNT_CACHE_ENTRIES,
            ))),
            photos_page_cache: Arc::new(Mutex::new(VersionedMapCache::new(
                MAX_PHOTOS_PAGE_CACHE_ENTRIES,
            ))),
            photos_cursor_cache: Arc::new(Mutex::new(VersionedMapCache::new(
                MAX_PHOTOS_CURSOR_CACHE_ENTRIES,
            ))),
            photos_search_cache: Arc::new(Mutex::new(SearchKeyCache::new(
                MAX_PHOTOS_SEARCH_CACHE_ENTRIES,
                MAX_PHOTOS_SEARCH_CACHE_TOTAL_KEYS,
            ))),
            ext_cache: Arc::new(Mutex::new(HashMap::new())),
            overview_sync_flight: Arc::new(Mutex::new(())),
            albums_sync_flight: Arc::new(Mutex::new(())),
            users_sync_flight: Arc::new(Mutex::new(())),
            failures_sync_flight: Arc::new(Mutex::new(())),
        }
    }

    /// Query the cached overview summary and throughput series synchronously.
    pub fn overview_blocking(
        &self,
        days: i64,
        hours: Option<i64>,
        force: bool,
    ) -> Result<Arc<OverviewPayload>, DbError> {
        let resolved_hours = hours.filter(|&h| h > 0);
        if !self.db_path.is_file() {
            return Ok(Arc::new(empty_overview_payload(
                &self.db_path,
                days,
                resolved_hours,
            )));
        }

        let window_minutes = upload_window_minutes(days, resolved_hours);
        let _flight = lock_mutex(&self.overview_sync_flight);
        let version = db_version_token(&self.db_path);
        let now = Instant::now();

        if !force {
            let cached_payload = {
                let guard = lock_mutex(&self.overview_cache);
                guard.get(&window_minutes).and_then(|entry| {
                    (entry.version == version
                        && now.duration_since(entry.stored_at) < OVERVIEW_CACHE_TTL)
                        .then(|| Arc::clone(&entry.payload))
                })
            };
            if let Some(payload) = cached_payload {
                return Ok(payload);
            }
        }

        let cached_summary = if force {
            None
        } else {
            let guard = lock_mutex(&self.summary_cache);
            guard.as_ref().and_then(|entry| {
                (entry.version == version
                    && now.duration_since(entry.stored_at) < OVERVIEW_CACHE_TTL)
                    .then(|| entry.summary.clone())
            })
        };

        let (fetched_summary, series) =
            self.pool
                .query_overview_bundle(days, resolved_hours, cached_summary.is_none())?;
        let summary = if let Some(s) = cached_summary {
            s
        } else {
            let s = fetched_summary.ok_or_else(|| {
                DbError::Runtime("overview summary omitted unexpectedly".to_owned())
            })?;
            *lock_mutex(&self.summary_cache) = Some(SummaryCacheEntry {
                stored_at: Instant::now(),
                version: version.clone(),
                summary: s.clone(),
            });
            s
        };

        let db_size_bytes = std::fs::metadata(&self.db_path).ok().map(|m| m.len());
        let payload = Arc::new(OverviewPayload {
            summary,
            series,
            db_path: self.db_path.display().to_string(),
            db_size_bytes,
        });

        lock_mutex(&self.overview_cache).insert(
            window_minutes,
            OverviewCacheEntry {
                stored_at: Instant::now(),
                version,
                payload: Arc::clone(&payload),
            },
        );
        Ok(payload)
    }

    /// Query cached per-album rollups synchronously, invalidating automatically on DB version change.
    pub fn albums_blocking(&self, force: bool) -> Result<Arc<Vec<AlbumRow>>, DbError> {
        self.cached_for_version_blocking(
            &self.albums_cache,
            &self.albums_sync_flight,
            force,
            Vec::new,
            ReadOnlyPool::query_albums,
        )
    }

    /// Query cached per-UID account rollups synchronously, invalidating automatically on DB version change.
    pub fn users_blocking(&self, force: bool) -> Result<Arc<Vec<UserRow>>, DbError> {
        self.cached_for_version_blocking(
            &self.users_cache,
            &self.users_sync_flight,
            force,
            Vec::new,
            ReadOnlyPool::query_users,
        )
    }

    /// Query cached failure triage classes synchronously, invalidating automatically on DB version change.
    pub fn failures_blocking(&self, force: bool) -> Result<Arc<FailuresPayload>, DbError> {
        self.cached_for_version_blocking(
            &self.failures_cache,
            &self.failures_sync_flight,
            force,
            empty_failures_payload,
            ReadOnlyPool::query_failures,
        )
    }

    /// Query one filtered, paginated Photos page synchronously using versioned page, cursor, search, and count caches.
    pub fn photos_blocking(&self, params: &PhotoFilterParams<'_>) -> Result<PhotosPage, DbError> {
        let per_page = if params.per_page <= 0 {
            DEFAULT_PER_PAGE
        } else {
            params.per_page.clamp(1, MAX_PER_PAGE)
        };
        let page = params.page.max(1);
        if !self.db_path.is_file() {
            return Ok(PhotosPage {
                items: Vec::new(),
                total: 0,
                page: 1,
                per_page,
                pages: 1,
            });
        }

        let album = normalize_opt_filter(params.album);
        let uid = normalize_opt_filter(params.uid);
        let status = normalize_opt_filter(params.status);
        let q = normalize_opt_filter(params.q);
        let version = db_version_token(&self.db_path);

        let page_key = PhotosPageCacheKey {
            album,
            uid,
            status,
            q: q.clone(),
            order: params.order,
            page,
            per_page,
        };
        if let Some(cached_page) = lock_mutex(&self.photos_page_cache).get(&version, &page_key) {
            return Ok(cached_page.clone());
        }

        let page_res = if let Some(q_text) = q {
            self.photos_search_blocking(&version, &page_key, q_text)?
        } else {
            self.photos_indexed_blocking(&version, &page_key)?
        };

        lock_mutex(&self.photos_page_cache).insert(version, page_key, page_res.clone());
        Ok(page_res)
    }

    fn photos_search_blocking(
        &self,
        version: &str,
        page_key: &PhotosPageCacheKey,
        q_text: String,
    ) -> Result<PhotosPage, DbError> {
        let search_key = PhotosSearchCacheKey {
            album: page_key.album.clone(),
            uid: page_key.uid.clone(),
            status: page_key.status.clone(),
            q: q_text,
            order: page_key.order,
        };
        let normalized = PhotoFilterParams {
            album: page_key.album.as_deref(),
            uid: page_key.uid.as_deref(),
            status: page_key.status.as_deref(),
            q: Some(search_key.q.as_str()),
            order: page_key.order,
            page: page_key.page,
            per_page: page_key.per_page,
        };
        let cached_keys = lock_mutex(&self.photos_search_cache).get(version, &search_key);
        let keys = if let Some(hit) = cached_keys {
            hit
        } else {
            let loaded = Arc::new(self.pool.search_photo_keys(&normalized)?);
            lock_mutex(&self.photos_search_cache).insert(
                version.to_owned(),
                search_key.clone(),
                Arc::clone(&loaded),
            );
            loaded
        };

        let total = keys.len() as i64;
        let per_page = page_key.per_page;
        let page = page_key.page;
        let pages = (total.unsigned_abs().div_ceil(per_page.unsigned_abs()) as i64).max(1);
        let offset_i64 = page.saturating_sub(1).saturating_mul(per_page);
        let items = if offset_i64 >= total {
            Vec::new()
        } else {
            let start = offset_i64 as usize;
            let end = start.saturating_add(per_page as usize).min(keys.len());
            self.pool.load_photo_page_items(&keys[start..end])?
        };
        Ok(PhotosPage {
            items,
            total,
            page,
            per_page,
            pages,
        })
    }

    fn photos_indexed_blocking(
        &self,
        version: &str,
        page_key: &PhotosPageCacheKey,
    ) -> Result<PhotosPage, DbError> {
        let count_key = PhotoCountCacheKey {
            album: page_key.album.clone(),
            uid: page_key.uid.clone(),
            status: page_key.status.clone(),
        };
        let cached_total = lock_mutex(&self.photo_count_cache)
            .get(version, &count_key)
            .copied();
        let scope_key = PhotosCursorScopeKey {
            album: page_key.album.clone(),
            uid: page_key.uid.clone(),
            status: page_key.status.clone(),
            order: page_key.order,
            per_page: page_key.per_page,
        };
        let owned_hint: Option<(PhotoCursorDirection, PhotoCursorKey)> = {
            let guard = lock_mutex(&self.photos_cursor_cache);
            guard.get(version, &scope_key).and_then(|pages| {
                if page_key.page > 1
                    && let Some(prev) = pages.get(&(page_key.page - 1))
                {
                    Some((PhotoCursorDirection::After, prev.last.clone()))
                } else {
                    pages
                        .get(&(page_key.page + 1))
                        .map(|next| (PhotoCursorDirection::Before, next.first.clone()))
                }
            })
        };
        let hint_ref = owned_hint.as_ref().map(|(direction, key)| PhotoCursorHint {
            direction: *direction,
            key,
        });
        let normalized = PhotoFilterParams {
            album: page_key.album.as_deref(),
            uid: page_key.uid.as_deref(),
            status: page_key.status.as_deref(),
            q: None,
            order: page_key.order,
            page: page_key.page,
            per_page: page_key.per_page,
        };
        let res = self
            .pool
            .query_photos_with_cursor(&normalized, cached_total, hint_ref)?;
        if cached_total.is_none() {
            lock_mutex(&self.photo_count_cache).insert(
                version.to_owned(),
                count_key,
                res.page.total,
            );
        }
        if let Some(boundary) = res.boundary {
            let mut guard = lock_mutex(&self.photos_cursor_cache);
            if let Some(pages) = guard.get_mut_for_version(version, &scope_key) {
                if pages.len() >= MAX_PHOTOS_CURSOR_CACHE_ENTRIES
                    && !pages.contains_key(&page_key.page)
                {
                    pages.clear();
                }
                pages.insert(page_key.page, boundary);
            } else {
                let mut pages = HashMap::new();
                pages.insert(page_key.page, boundary);
                guard.insert(version.to_owned(), scope_key, pages);
            }
        }
        Ok(res.page)
    }

    /// Resolve a Sina CDN thumbnail URL using a caller-supplied extension when available,
    /// falling back to the DB/extension cache only when `ext` is absent or blank.
    pub fn resolve_thumb_url_with_ext_blocking(
        &self,
        pid: &str,
        ext: Option<&str>,
        size: ThumbSize,
    ) -> Result<Option<(String, String)>, String> {
        if !is_safe_path_segment(pid) {
            return Err("invalid size or pid".to_owned());
        }
        if let Some(raw_ext) = ext.map(str::trim).filter(|s| !s.is_empty()) {
            let dotted = if raw_ext.starts_with('.') {
                raw_ext.to_ascii_lowercase()
            } else {
                format!(".{}", raw_ext.to_ascii_lowercase())
            };
            if !ALLOWED_THUMB_EXTS.contains(&dotted.as_str()) {
                return Err("invalid photo extension".to_owned());
            }
            return Ok(Some((sina_url(pid, &dotted, size.dir()), dotted)));
        }
        self.resolve_thumb_url_inner(pid, size)
            .map_err(|err| err.to_string())
    }

    /// Query full metadata for a single `(uid, pid)` photo synchronously.
    pub fn photo_detail_blocking(
        &self,
        uid: &str,
        pid: &str,
    ) -> Result<Option<PhotoDetail>, DbError> {
        if uid.is_empty() || pid.is_empty() || !self.db_path.is_file() {
            return Ok(None);
        }
        self.pool.query_photo_detail(uid, pid)
    }

    fn cached_for_version_blocking<T, D, F>(
        &self,
        cache: &Mutex<Option<VersionedEntry<T>>>,
        sync_flight: &Mutex<()>,
        force: bool,
        empty_fn: D,
        query_fn: F,
    ) -> Result<Arc<T>, DbError>
    where
        D: FnOnce() -> T,
        F: FnOnce(&ReadOnlyPool) -> Result<T, DbError>,
    {
        if !self.db_path.is_file() {
            return Ok(Arc::new(empty_fn()));
        }
        let _flight = lock_mutex(sync_flight);
        let version = db_version_token(&self.db_path);
        if !force {
            let cached = {
                let guard = lock_mutex(cache);
                guard.as_ref().and_then(|entry| {
                    (entry.version == version).then(|| Arc::clone(&entry.payload))
                })
            };
            if let Some(payload) = cached {
                return Ok(payload);
            }
        }

        let value = Arc::new(query_fn(&self.pool)?);
        *lock_mutex(cache) = Some(VersionedEntry {
            version,
            payload: Arc::clone(&value),
        });
        Ok(value)
    }

    fn resolve_thumb_url_inner(
        &self,
        pid: &str,
        size: ThumbSize,
    ) -> Result<Option<(String, String)>, ThumbResolveError> {
        if !is_safe_path_segment(pid) {
            return Err(ThumbResolveError::BadRequest("invalid size or pid"));
        }

        let cached_ext = {
            let guard = lock_mutex(&self.ext_cache);
            guard.get(pid).cloned()
        };
        let ext = if let Some(hit) = cached_ext {
            hit
        } else {
            if !self.db_path.is_file() {
                return Ok(None);
            }
            let Some(resolved_ext) = self
                .pool
                .query_photo_ext(pid)
                .map_err(ThumbResolveError::Db)?
            else {
                return Ok(None);
            };
            let mut guard = lock_mutex(&self.ext_cache);
            if guard.len() >= MAX_EXT_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(pid.to_owned(), resolved_ext.clone());
            drop(guard);
            resolved_ext
        };

        let lower_ext = ext.to_ascii_lowercase();
        if !ALLOWED_THUMB_EXTS.contains(&lower_ext.as_str()) {
            return Err(ThumbResolveError::BadRequest("invalid photo extension"));
        }

        Ok(Some((sina_url(pid, &ext, size.dir()), lower_ext)))
    }
}

// Version 1 persisted recent runs, including their raw errors. Never reuse those entries.
const OVERVIEW_CACHE_VERSION: u8 = 2;
const MAX_OVERVIEW_CACHE_ENTRIES: usize = 8;

#[derive(Debug, Default, Deserialize, Serialize)]
struct OverviewCacheFile {
    version: u8,
    /// One payload per chart window in minutes.
    entries: BTreeMap<i64, OverviewPayload>,
}

fn read_overview_cache(path: &Path) -> OverviewCacheFile {
    std::fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .filter(|file: &OverviewCacheFile| file.version == OVERVIEW_CACHE_VERSION)
        .unwrap_or_default()
}

/// Last painted overview for this database and chart window, used as a placeholder
/// until the fresh query finishes.
#[must_use]
pub fn cached_overview(
    path: &Path,
    db_path: &Path,
    window_minutes: i64,
) -> Option<Arc<OverviewPayload>> {
    let payload = read_overview_cache(path).entries.remove(&window_minutes)?;
    (payload.db_path == db_path.display().to_string()).then(|| Arc::new(payload))
}

/// Remember a freshly loaded overview so the next launch paints it before the query
/// finishes. Failures are ignored: the cache is only a placeholder and must not
/// create an application home that was removed while a background query drained.
pub fn remember_overview(path: &Path, payload: &OverviewPayload) {
    static WRITES: Mutex<()> = Mutex::new(());
    let _write = lock_mutex(&WRITES);
    let window_minutes = payload.series.chart_window_minutes;
    let mut file = read_overview_cache(path);
    file.version = OVERVIEW_CACHE_VERSION;
    if file.entries.len() >= MAX_OVERVIEW_CACHE_ENTRIES
        && !file.entries.contains_key(&window_minutes)
    {
        file.entries.clear();
    }
    let mut placeholder = payload.clone();
    placeholder.summary.recent_runs.clear();
    file.entries.insert(window_minutes, placeholder);
    let _ = write_json_atomic_existing_parent(path, &file);
}

fn empty_overview_payload(db_path: &Path, days: i64, hours: Option<i64>) -> OverviewPayload {
    let (keys, _fmt, step) = uploads_axis(days, hours);
    let window = upload_window_minutes(days, hours);
    let uploads_per_day = keys
        .into_iter()
        .map(|day| UploadBucket {
            day,
            count: 0,
            processed: 0,
        })
        .collect();
    OverviewPayload {
        summary: OverviewSummary {
            photos_total: 0,
            photos_by_status: BTreeMap::new(),
            posts_total: 0,
            posts_pending: 0,
            albums_total: 0,
            users_total: 0,
            uploaded_bytes: 0,
            favorites: 0,
            pending: PendingSummary {
                stuck: 0,
                worst_attempts: 0,
            },
            live: LiveSummary {
                clips: 0,
                embedded: 0,
            },
            captions: CaptionsSummary {
                applied: 0,
                failed: 0,
                missing: 0,
            },
            backlog: BacklogSummary {
                rate_per_day: 0.0,
                eta_days: None,
            },
            recent_runs: Vec::new(),
        },
        series: UploadSeries {
            uploads_per_day,
            chart_step_minutes: step,
            chart_window_minutes: window,
        },
        db_path: db_path.display().to_string(),
        db_size_bytes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::paths::write_json_atomic;

    fn search_key(q: &str) -> PhotosSearchCacheKey {
        PhotosSearchCacheKey {
            album: None,
            uid: None,
            status: None,
            q: q.to_owned(),
            order: PhotoSortOrder::default(),
        }
    }

    fn key_list(count: usize) -> SearchKeyList {
        Arc::new(vec![("uid".to_owned(), "pid".to_owned()); count])
    }

    #[test]
    fn search_key_cache_enforces_total_key_budget_and_skips_oversized_sets() {
        assert_eq!(MAX_PHOTOS_SEARCH_CACHE_ENTRIES, 8);

        let mut cache = SearchKeyCache::new(MAX_PHOTOS_SEARCH_CACHE_ENTRIES, 10);
        cache.insert("v".to_owned(), search_key("a"), key_list(4));
        cache.insert("v".to_owned(), search_key("b"), key_list(4));
        cache.insert("v".to_owned(), search_key("a"), key_list(4));
        assert!(cache.get("v", &search_key("a")).is_some());
        assert!(cache.get("v", &search_key("b")).is_some());

        cache.insert("v".to_owned(), search_key("c"), key_list(4));
        assert!(cache.get("v", &search_key("a")).is_none());
        assert!(cache.get("v", &search_key("b")).is_none());
        assert!(cache.get("v", &search_key("c")).is_some());

        cache.insert("v".to_owned(), search_key("d"), key_list(11));
        assert!(cache.get("v", &search_key("d")).is_none());
        assert!(cache.get("v", &search_key("c")).is_some());

        cache.insert("v2".to_owned(), search_key("e"), key_list(1));
        assert!(cache.get("v", &search_key("c")).is_none());
        assert!(cache.get("v2", &search_key("e")).is_some());
    }

    fn fixture_payload(db_path: &Path, window_minutes: i64) -> OverviewPayload {
        OverviewPayload {
            summary: OverviewSummary {
                photos_total: 3,
                photos_by_status: BTreeMap::from([("uploaded".to_owned(), 3)]),
                posts_total: 1,
                posts_pending: 0,
                albums_total: 1,
                users_total: 1,
                uploaded_bytes: 10,
                favorites: 0,
                pending: PendingSummary {
                    stuck: 0,
                    worst_attempts: 0,
                },
                live: LiveSummary {
                    clips: 0,
                    embedded: 0,
                },
                captions: CaptionsSummary {
                    applied: 0,
                    failed: 0,
                    missing: 0,
                },
                backlog: BacklogSummary {
                    rate_per_day: 0.0,
                    eta_days: None,
                },
                recent_runs: Vec::new(),
            },
            series: UploadSeries {
                uploads_per_day: vec![UploadBucket {
                    day: "2026-12-23 10:00".to_owned(),
                    count: 2,
                    processed: 3,
                }],
                chart_step_minutes: 30,
                chart_window_minutes: window_minutes,
            },
            db_path: db_path.display().to_string(),
            db_size_bytes: Some(1024),
        }
    }

    #[test]
    fn overview_cache_round_trips_per_database_and_window() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("studio-dashboard-cache.json");
        let db = dir.path().join("library.sqlite3");
        let other = dir.path().join("other.sqlite3");
        assert!(cached_overview(&cache, &db, 4320).is_none());

        remember_overview(&cache, &fixture_payload(&db, 4320));
        let hit = cached_overview(&cache, &db, 4320).expect("same database and window");
        assert_eq!(hit.summary.photos_total, 3);
        assert!(cached_overview(&cache, &db, 1440).is_none());
        assert!(cached_overview(&cache, &other, 4320).is_none());

        std::fs::write(&cache, b"not json").unwrap();
        assert!(cached_overview(&cache, &db, 4320).is_none());
        remember_overview(&cache, &fixture_payload(&db, 1440));
        assert!(cached_overview(&cache, &db, 1440).is_some());
    }

    #[test]
    fn overview_cache_never_persists_recent_runs_or_reuses_the_old_format() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("studio-dashboard-cache.json");
        let db = dir.path().join("library.sqlite3");
        let mut payload = fixture_payload(&db, 4320);
        let canary = "synthetic private run error";
        payload
            .summary
            .recent_runs
            .push(w2g_db::queries::SyncRunRow {
                run_id: 1,
                started_at: "synthetic start".into(),
                completed_at: None,
                duration_sec: None,
                mode: None,
                status: None,
                photos_discovered: 0,
                photos_matched: 0,
                photos_uploaded: 0,
                photos_rejected: 0,
                photos_failed: 1,
                bytes_downloaded: 0,
                error_message: Some(canary.into()),
            });
        let old = OverviewCacheFile {
            version: 1,
            entries: BTreeMap::from([(4320, payload.clone())]),
        };
        write_json_atomic(&cache, &old).unwrap();
        assert!(cached_overview(&cache, &db, 4320).is_none());

        payload.series.chart_window_minutes = 1440;
        remember_overview(&cache, &payload);
        let disk = std::fs::read_to_string(&cache).unwrap();
        assert!(!disk.contains(canary));
        assert_eq!(
            payload.summary.recent_runs[0].error_message.as_deref(),
            Some(canary)
        );
        assert!(cached_overview(&cache, &db, 4320).is_none());
        let hit = cached_overview(&cache, &db, 1440).expect("new aggregate placeholder");
        let mut expected = serde_json::to_value(&payload).unwrap();
        expected["recent_runs"] = serde_json::json!([]);
        assert_eq!(serde_json::to_value(&*hit).unwrap(), expected);
    }

    #[test]
    fn late_overview_cache_write_does_not_recreate_a_removed_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("fixture-home");
        std::fs::create_dir_all(&home).unwrap();
        let cache = home.join("studio-dashboard-cache.json");
        let db = home.join("state.sqlite3");
        let payload = fixture_payload(&db, 4320);
        remember_overview(&cache, &payload);
        assert!(cached_overview(&cache, &db, 4320).is_some());

        std::fs::remove_dir_all(&home).unwrap();
        remember_overview(&cache, &payload);
        assert!(
            !home.exists(),
            "late cache write recreated the removed home"
        );
    }

    #[test]
    fn overview_cache_keeps_the_entry_budget_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("studio-dashboard-cache.json");
        let db = dir.path().join("library.sqlite3");
        for window_minutes in 1..=9 {
            remember_overview(&cache, &fixture_payload(&db, window_minutes));
        }
        assert!(cached_overview(&cache, &db, 9).is_some());
        assert!(cached_overview(&cache, &db, 1).is_none());
    }

    #[test]
    fn search_key_cache_keeps_at_most_max_entries() {
        let mut cache = SearchKeyCache::new(MAX_PHOTOS_SEARCH_CACHE_ENTRIES, 1000);
        for i in 0..MAX_PHOTOS_SEARCH_CACHE_ENTRIES {
            cache.insert("v".to_owned(), search_key(&format!("q{i}")), key_list(1));
        }
        assert_eq!(cache.inner.entries.len(), MAX_PHOTOS_SEARCH_CACHE_ENTRIES);
        cache.insert("v".to_owned(), search_key("overflow"), key_list(1));
        assert_eq!(cache.inner.entries.len(), 1);
        assert!(cache.get("v", &search_key("overflow")).is_some());
        assert!(cache.get("v", &search_key("q0")).is_none());
    }
}
