//! Caption and favorite metadata work for one committed batch.

use std::collections::{HashMap, HashSet};
use std::fmt;

use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::models::{CaptionPhotoRow, FavoritePhotoRow, MissingDedupPhotoRow};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::MetadataStore as GpMetadataStore;
use w2g_gphotos::metadata::tasks::{
    MetadataEntry, MetadataTask, apply_metadata_tasks, count_metadata_outcomes,
    flush_empty_captions,
};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::commit::caption_format::{make_caption_entry, prepare_captions};
use crate::error::SyncError;
use crate::models::{AlbumFilters, CandidateResult};

/// Zero-copy [`GpMetadataStore`] delegation backed by [`SyncDatabase`].
#[derive(Clone, Copy)]
pub struct DbMetadataStore<'a>(pub &'a SyncDatabase);

impl fmt::Debug for DbMetadataStore<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DbMetadataStore")
            .field(&self.0.db_path)
            .finish()
    }
}

impl GpMetadataStore for DbMetadataStore<'_> {
    fn mark_captions_applied(&self, items: &[(String, String)]) -> Result<(), RpcError> {
        self.0
            .metadata
            .mark_captions_applied(items)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn mark_captions_failed(&self, items: &[(String, String)]) -> Result<(), RpcError> {
        self.0
            .metadata
            .mark_captions_failed(items)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn get_photos_needing_caption(&self, limit: usize) -> Result<Vec<CaptionPhotoRow>, RpcError> {
        self.0
            .metadata
            .get_photos_needing_caption(limit)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn get_photos_missing_dedup_key(
        &self,
        limit: usize,
    ) -> Result<Vec<MissingDedupPhotoRow>, RpcError> {
        self.0
            .metadata
            .get_photos_missing_dedup_key(limit)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn set_photos_dedup_keys(&self, items: &[(String, String, String)]) -> Result<(), RpcError> {
        self.0
            .metadata
            .set_photos_dedup_keys(items)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn set_photo_favorite(&self, uid: &str, pid: &str, is_favorite: bool) -> Result<(), RpcError> {
        self.0
            .metadata
            .set_photo_favorite(uid, pid, is_favorite)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn set_photos_favorite(
        &self,
        items: &[(String, String)],
        is_favorite: bool,
    ) -> Result<(), RpcError> {
        self.0
            .metadata
            .set_photos_favorite(items, is_favorite)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn get_favorite_candidates(
        &self,
        min_score: f64,
        limit: Option<usize>,
        album_min_scores: Option<&HashMap<String, f64>>,
    ) -> Result<Vec<FavoritePhotoRow>, RpcError> {
        self.0
            .metadata
            .get_favorite_candidates(min_score, limit, album_min_scores)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn filter_favoritable_photos(
        &self,
        items: &[(String, String)],
    ) -> Result<HashSet<(String, String)>, RpcError> {
        self.0
            .metadata
            .filter_favoritable_photos(items)
            .map_err(|err| RpcError::Other(err.to_string()))
    }
}

/// Post metadata fields keyed by `post_id`.
#[derive(Debug, Clone, Default)]
pub struct PostMeta {
    pub content: Option<String>,
    pub posted_at: Option<String>,
    pub source: Option<String>,
    pub bid: Option<String>,
}

/// Input bundle for [`apply_batch_metadata`].
#[derive(Clone, Copy)]
pub struct BatchMetadataInput<'a> {
    pub uid: &'a str,
    pub photos: &'a [MetadataEntry],
    pub post_meta: &'a HashMap<String, PostMeta>,
    pub favorite_min_score: Option<f64>,
    pub stop_event: Option<&'a StopEvent>,
    pub workers: usize,
}

impl fmt::Debug for BatchMetadataInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchMetadataInput")
            .field("uid", &self.uid)
            .field("photos_len", &self.photos.len())
            .field("post_meta_len", &self.post_meta.len())
            .field("favorite_min_score", &self.favorite_min_score)
            .field("has_stop_event", &self.stop_event.is_some())
            .field("workers", &self.workers)
            .finish()
    }
}

/// Build the caption and favorite tasks of one uploaded batch.
#[must_use]
pub fn batch_metadata_tasks(
    uid: &str,
    photos: &[MetadataEntry],
    post_meta: &HashMap<String, PostMeta>,
    favorite_min_score: Option<f64>,
) -> Vec<MetadataTask> {
    let mut caption_entries = Vec::new();
    let mut favorite_photos_list = Vec::new();

    for photo in photos {
        if photo.dedup_key.is_empty() {
            continue;
        }
        if !photo.caption_applied {
            let meta = if photo.post_id.is_empty() {
                None
            } else {
                post_meta.get(&photo.post_id)
            };
            caption_entries.push(make_caption_entry(
                uid,
                &photo.pid,
                &photo.dedup_key,
                meta.and_then(|m| m.content.as_deref()),
                meta.and_then(|m| m.posted_at.as_deref()),
                meta.and_then(|m| m.source.as_deref()),
                meta.and_then(|m| m.bid.as_deref()),
            ));
        }
        if let Some(min_score) = favorite_min_score
            && photo.photo_score >= min_score
        {
            favorite_photos_list.push(photo.clone());
        }
    }

    let prepared_captions = prepare_captions(&caption_entries);
    let mut tasks = Vec::new();
    if !prepared_captions.is_empty() {
        tasks.push(MetadataTask::Caption(prepared_captions));
    }
    if !favorite_photos_list.is_empty() {
        tasks.push(MetadataTask::Favorite(favorite_photos_list));
    }
    tasks
}

/// Apply the caption and favorite flags of the photos of one uploaded batch.
pub fn apply_batch_metadata(
    gp_client: &GPhotosClient,
    db: &dyn GpMetadataStore,
    input: BatchMetadataInput<'_>,
) -> Result<(usize, usize), RpcError> {
    let tasks = batch_metadata_tasks(
        input.uid,
        input.photos,
        input.post_meta,
        input.favorite_min_score,
    );
    if tasks.is_empty() {
        return Ok((0, 0));
    }
    let outcomes = apply_metadata_tasks(
        gp_client,
        db,
        input.uid,
        tasks,
        input.stop_event,
        input.workers,
    )?;
    let (captions, favorites) = count_metadata_outcomes(&outcomes);
    if captions > 0 || favorites > 0 {
        log_info(
            "commit.metadata",
            Some("batch_metadata_applied"),
            &[
                ("uid", LogFieldValue::from(input.uid)),
                ("captions", LogFieldValue::from(captions)),
                ("favorites", LogFieldValue::from(favorites)),
            ],
            &format!("Applied {captions} caption(s) and {favorites} favorite(s)."),
        );
    }
    Ok((captions, favorites))
}

/// Warn when uploaded photos of a batch reached the album without their Google Photos caption.
pub fn report_missing_captions(
    db: &SyncDatabase,
    uid: &str,
    album_name: &str,
    batch: usize,
    pids: &[String],
) {
    if pids.is_empty() {
        return;
    }
    let missing = match db.metadata.count_pending_captions(uid, pids) {
        Ok(n) => n,
        Err(err) => {
            log_debug(
                "commit.metadata",
                None,
                &[],
                &format!("Could not count the pending captions of UID {uid}: {err}"),
            );
            return;
        }
    };
    if missing > 0 {
        log_warn(
            "commit.metadata",
            Some("missing_captions"),
            &[("missing", LogFieldValue::Int(missing))],
            &format!(
                "Batch {batch} (UID {uid}): {missing} photo(s) in album '{album_name}' still miss their Google Photos caption; the next run applies it."
            ),
        );
    }
}

/// Build caption/favorite entries for uploaded candidates with a known dedup key.
#[must_use]
pub fn metadata_entries(
    matched_results: &[CandidateResult],
    uploaded_filenames: &HashSet<String>,
    dedup_keys_by_filename: &HashMap<String, String>,
    applied_caption_pids: &HashSet<String>,
) -> Vec<MetadataEntry> {
    let mut photos = Vec::new();
    for result in matched_results {
        if result.cand.watch_add_only {
            continue;
        }
        let Some(ref fname) = result.filename else {
            continue;
        };
        if !uploaded_filenames.contains(fname) {
            continue;
        }
        let Some(dedup_key) = dedup_keys_by_filename.get(fname) else {
            continue;
        };
        if dedup_key.is_empty() {
            continue;
        }
        photos.push(MetadataEntry {
            pid: result.cand.pid.clone(),
            post_id: result.cand.post_id.clone(),
            dedup_key: dedup_key.clone(),
            photo_score: result.photo_score,
            caption_applied: applied_caption_pids.contains(&result.cand.pid),
        });
    }
    photos
}

fn post_metadata(
    db: &SyncDatabase,
    uid: &str,
    photos: &[MetadataEntry],
) -> Result<HashMap<String, PostMeta>, SyncError> {
    let mut seen = HashSet::new();
    let mut post_ids = Vec::new();
    for p in photos {
        if !p.caption_applied && !p.post_id.is_empty() && seen.insert(p.post_id.clone()) {
            post_ids.push(p.post_id.clone());
        }
    }
    post_ids.sort();
    if post_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = db.metadata.get_post_metadata(uid, &post_ids)?;
    Ok(rows
        .into_iter()
        .map(|(post_id, row)| {
            (
                post_id,
                PostMeta {
                    content: row.content,
                    posted_at: row.posted_at,
                    source: row.source,
                    bid: row.bid,
                },
            )
        })
        .collect())
}

/// Resolve the album's favorite score threshold, or `None` when favoriting is disabled.
#[must_use]
pub fn favorite_min_score(filters: Option<&AlbumFilters>) -> Option<f64> {
    let f = filters?;
    f.favorites.best_photos.then_some(f.favorites.min_score)
}

/// Build the caption/favorite tasks of one uploaded batch, flushing empty captions upfront.
pub fn metadata_tasks(
    db: &SyncDatabase,
    uid: &str,
    photos: &[MetadataEntry],
    favorite_min_score: Option<f64>,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<MetadataTask>, SyncError> {
    if photos.is_empty() {
        return Ok(Vec::new());
    }
    let post_meta = post_metadata(db, uid, photos)?;
    let tasks = batch_metadata_tasks(uid, photos, &post_meta, favorite_min_score);
    let store = DbMetadataStore(db);
    flush_empty_captions(&store, tasks, stop_event).map_err(SyncError::from_gphotos)
}

/// Apply the Google Photos caption and favorite flag of one uploaded batch inline.
pub fn apply_metadata_entries(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    uid: &str,
    photos: &[MetadataEntry],
    favorite_min_score: Option<f64>,
    workers: usize,
    stop_event: Option<&StopEvent>,
) -> (usize, usize) {
    if photos.is_empty() {
        return (0, 0);
    }
    let post_meta = match post_metadata(db, uid, photos) {
        Ok(m) => m,
        Err(err) => {
            log_warn(
                "commit.metadata",
                None,
                &[],
                &format!("Could not load post metadata for UID {uid}: {err}"),
            );
            return (0, 0);
        }
    };
    let store = DbMetadataStore(db);
    match apply_batch_metadata(
        gp_client,
        &store,
        BatchMetadataInput {
            uid,
            photos,
            post_meta: &post_meta,
            favorite_min_score,
            stop_event,
            workers: workers.max(1),
        },
    ) {
        Ok(counts) => counts,
        Err(err) => {
            log_warn(
                "commit.metadata",
                None,
                &[],
                &format!("Could not apply the Google Photos metadata of UID {uid}: {err}"),
            );
            (0, 0)
        }
    }
}
