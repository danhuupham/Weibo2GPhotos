use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_info};
use w2g_db::core::SyncDatabase;
use w2g_db::records::PostRecord;
use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::uploader::{StagedBatch, UploadItem};
use w2g_media::phash_index::Reservation;

use super::{BatchCommitter, InternalBatchInput};
use crate::commit::attach::{maybe_auto_split_album, upload_item_years};
use crate::commit::records::partition_results;
use crate::error::SyncError;
use crate::models::{CandidateResult, DisplacedPhoto, ScreenOutcome};

#[derive(Clone, Copy)]
pub(crate) struct BatchOwners<'a> {
    pub album: &'a str,
    pub selected_uids: Option<&'a [String]>,
}

impl BatchOwners<'_> {
    /// Prepared displacement decisions may not widen the run, even if a UID has
    /// since moved to a different album. Look up each affected owner only once.
    pub(crate) fn displaced_owners<'a>(
        self,
        db: &SyncDatabase,
        displaced: impl Iterator<Item = &'a DisplacedPhoto>,
    ) -> Result<Option<HashSet<&'a str>>, SyncError> {
        let Some(selected) = self.selected_uids else {
            return Ok(None);
        };
        let uids: HashSet<_> = displaced.map(|photo| photo.uid.as_str()).collect();
        let mut allowed = HashSet::new();
        for uid in uids {
            if selected.iter().any(|selected| selected == uid)
                && db.albums.album_name_for_uid(uid)?.as_deref() == Some(self.album)
            {
                allowed.insert(uid);
            }
        }
        Ok(Some(allowed))
    }

    /// A library key, including any media-key aliases, may have several local owners.
    pub(crate) fn retain_owned_keys<T>(
        self,
        db: &SyncDatabase,
        gp: &GPhotosClient,
        entries: &mut Vec<T>,
        key: impl Fn(&T) -> &str,
    ) -> Result<(), SyncError> {
        if self.selected_uids.is_none() && !gp.has_album_binding_run() {
            return Ok(());
        }
        let keys = entries.iter().map(&key).collect();
        let owned = if let Some(uids) = self.selected_uids {
            let owners = uids.iter().map(|uid| (uid.as_str(), self.album)).collect();
            db.photos.dedup_keys_owned_by_scope(&keys, &owners)?
        } else {
            db.photos.dedup_keys_owned_by_album(&keys, self.album)?
        };
        entries.retain(|entry| owned.contains(key(entry)));
        Ok(())
    }
}

/// Per-batch payload inputs passed to [`super::commit_batch`].
pub struct CommitBatchInput<'a> {
    pub uid: &'a str,
    pub album_name: &'a str,
    pub batch_num: usize,
    pub seen_posts: &'a [String],
    pub results: &'a [CandidateResult],
    pub post_records: &'a [PostRecord],
    pub threads: usize,
    pub force_upload: bool,
    pub staged: Option<&'a StagedBatch>,
    pub favorite_min_score: Option<f64>,
}

impl fmt::Debug for CommitBatchInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitBatchInput")
            .field("uid", &self.uid)
            .field("album_name", &self.album_name)
            .field("batch_num", &self.batch_num)
            .field("seen_posts_len", &self.seen_posts.len())
            .field("results_len", &self.results.len())
            .field("post_records_len", &self.post_records.len())
            .field("threads", &self.threads)
            .field("force_upload", &self.force_upload)
            .field("has_staged", &self.staged.is_some())
            .field("favorite_min_score", &self.favorite_min_score)
            .finish()
    }
}

/// Album-scoped multi-UID batch payload passed to [`super::commit_album_batch`].
pub struct CommitAlbumBatchInput<'a> {
    pub album_name: &'a str,
    pub batch_num: usize,
    pub seen_posts: &'a [(String, String)],
    pub results: &'a [CandidateResult],
    pub threads: usize,
    pub force_upload: bool,
    pub staged: Option<&'a StagedBatch>,
    pub favorite_min_score: Option<f64>,
}

impl fmt::Debug for CommitAlbumBatchInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitAlbumBatchInput")
            .field("album_name", &self.album_name)
            .field("batch_num", &self.batch_num)
            .field("seen_posts_len", &self.seen_posts.len())
            .field("results_len", &self.results.len())
            .field("threads", &self.threads)
            .field("force_upload", &self.force_upload)
            .field("has_staged", &self.staged.is_some())
            .field("favorite_min_score", &self.favorite_min_score)
            .finish()
    }
}

/// Build Google Photos [`UploadItem`]s for matched candidates with in-memory bytes.
#[must_use]
pub fn collect_upload_items(results: &[CandidateResult]) -> Vec<UploadItem> {
    results.iter().filter_map(upload_item).collect()
}

pub(crate) fn upload_item(r: &CandidateResult) -> Option<UploadItem> {
    if r.status != ScreenOutcome::Matched {
        return None;
    }
    Some(UploadItem {
        filename: r.filename.clone()?,
        data: Arc::clone(r.data.as_ref()?),
        timestamp: r
            .cand
            .created_at
            .map(w2g_core::datetime::ArchiveTimestamp::timestamp),
        hash_value: r.sha1.clone(),
        caption: r.cand.caption.clone(),
    })
}

pub(super) fn candidate_dedup_key(r: &CandidateResult) -> Option<(String, Option<Vec<u8>>)> {
    if let Some(sha1) = r.sha1.as_deref()
        && !sha1.is_empty()
    {
        return Some((sha1_bytes_to_dedup_key(sha1), None));
    }
    let data = r.data.as_deref()?;
    let (digest, _) = calculate_sha1_hash(data);
    let dk = sha1_bytes_to_dedup_key(&digest);
    Some((dk, Some(digest)))
}

pub(super) fn release_reservation_for_pid(reservations: &mut [Reservation], pid: &str) {
    for res in reservations.iter_mut() {
        if res.pid() == pid {
            res.release();
        }
    }
}

/// Move already-trashed items to `non_upload`; the caller controls reservation release.
fn move_trashed_matched_to_non_upload(
    db: &SyncDatabase,
    album_name: &str,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
) -> Result<(Vec<String>, Vec<String>), SyncError> {
    if matched.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let computed: Vec<Option<(String, Option<Vec<u8>>)>> =
        matched.iter().map(candidate_dedup_key).collect();
    let keys: Vec<&str> = computed
        .iter()
        .filter_map(|opt| opt.as_ref().map(|(dk, _)| dk.as_str()))
        .collect();
    let trashed_notes = db.photos.trashed_notes_for_dedup_keys(&keys)?;
    if trashed_notes.is_empty() {
        let remaining_keys = computed
            .into_iter()
            .filter_map(|opt| opt.map(|(dk, _)| dk))
            .collect();
        return Ok((Vec::new(), remaining_keys));
    }

    let mut kept = Vec::with_capacity(matched.len());
    let mut trashed_pids = Vec::new();
    let mut remaining_keys = Vec::new();
    for (mut cand, key_opt) in matched.drain(..).zip(computed) {
        let trashed_note = match key_opt.as_ref() {
            Some((dk, _)) => trashed_notes.get(dk),
            None => None,
        };
        if let Some(trash_note) = trashed_note {
            let fresh_digest = match key_opt {
                Some((_, fresh_digest)) => fresh_digest,
                None => None,
            };
            trashed_pids.push(cand.cand.pid.clone());
            cand.status = ScreenOutcome::Trashed;
            cand.error.clone_from(trash_note);
            if cand.sha1.is_none() {
                cand.sha1 = fresh_digest;
            }
            cand.data = None;
            cand.displaced.clear();
            non_upload.push(cand);
        } else {
            if let Some((dk, _)) = key_opt {
                remaining_keys.push(dk);
            }
            kept.push(cand);
        }
    }
    *matched = kept;
    if !trashed_pids.is_empty() {
        log_info(
            "commit.batch",
            Some("batch_skipped_already_trashed"),
            &[
                ("album", LogFieldValue::Str(album_name.to_owned())),
                ("trashed", LogFieldValue::Int(trashed_pids.len() as i64)),
            ],
            &format!(
                "Settled {} photo(s) in '{album_name}' as trashed before attach because their SHA-1 dedup key is already trashed in state.sqlite3.",
                trashed_pids.len()
            ),
        );
    }
    Ok((trashed_pids, remaining_keys))
}

pub(in crate::commit) fn filter_already_trashed_matched(
    db: &SyncDatabase,
    album_name: &str,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
) -> Result<(), SyncError> {
    let (trashed_pids, _) =
        move_trashed_matched_to_non_upload(db, album_name, matched, non_upload)?;
    for pid in &trashed_pids {
        release_reservation_for_pid(reservations, pid);
    }
    Ok(())
}

/// Rows settled during a checkpoint are already terminal and must not be counted as failures.
pub(in crate::commit) fn exclude_checkpointed_trash(
    matched: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    names: &HashMap<String, Option<String>>,
) {
    if names.is_empty() {
        return;
    }
    matched.retain(|r| {
        let trashed = r
            .filename
            .as_ref()
            .is_some_and(|name| names.contains_key(name));
        if trashed {
            release_reservation_for_pid(reservations, &r.cand.pid);
        }
        !trashed
    });
}

pub(super) fn internal_album_input<'a>(
    input: &'a CommitAlbumBatchInput<'a>,
) -> InternalBatchInput<'a> {
    InternalBatchInput {
        fallback_uid: "",
        album_name: input.album_name,
        batch_num: input.batch_num,
        seen_posts: input.seen_posts,
        results: input.results,
        post_records_by_uid: &[],
        threads: input.threads,
        force_upload: input.force_upload,
        staged: input.staged,
        favorite_min_score: input.favorite_min_score,
    }
}

/// Full-upload batch prepared for the split commit path: partition/filter
/// already ran (in seq order, off the settler); only the RPC phase remains
/// for a Phase A worker, then `finish_prepared_album_batch` on the settler.
pub struct PreparedFullUpload {
    pub(crate) matched: Vec<CandidateResult>,
    pub(crate) non_upload: Vec<CandidateResult>,
    pub(crate) upload_items: Vec<UploadItem>,
    pub(crate) trashed_pids: Vec<String>,
    pub(crate) upload_dedup_keys: Vec<String>,
    pub(crate) prep_ms: i64,
}

impl fmt::Debug for PreparedFullUpload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedFullUpload")
            .field("matched_len", &self.matched.len())
            .field("non_upload_len", &self.non_upload.len())
            .field("upload_items_len", &self.upload_items.len())
            .field("trashed_len", &self.trashed_pids.len())
            .field("upload_dedup_keys_len", &self.upload_dedup_keys.len())
            .field("prep_ms", &self.prep_ms)
            .finish()
    }
}

/// Partition + already-trashed filter for the split path. Reservation
/// releases for trashed pids are DEFERRED to `finish_prepared_album_batch`
/// so waiters wake at settle time, exactly as the inline path released them.
/// The filter reads DB state seconds earlier than settle would have; the
/// same check already runs at screening, so this only widens a pre-existing
/// stale-read window by the in-flight window's latency.
pub(crate) fn prepare_single_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
) -> Result<PreparedFullUpload, SyncError> {
    let started = Instant::now();
    let internal = internal_album_input(input);
    let (mut matched, mut non_upload) = partition_results(internal.results);
    let (trashed_pids, upload_dedup_keys) = move_trashed_matched_to_non_upload(
        committer.db,
        internal.album_name,
        &mut matched,
        &mut non_upload,
    )?;
    let upload_items = collect_upload_items(&matched);
    // Legacy pre-upload split check (years-aware drift detection); the
    // enqueue is coalesced and repair runs async, so collector-time
    // placement does not change its contract. Finish tail keeps its call.
    if !upload_items.is_empty() {
        maybe_auto_split_album(
            committer,
            internal.album_name,
            &upload_item_years(&upload_items),
        )?;
    }
    Ok(PreparedFullUpload {
        matched,
        non_upload,
        upload_items,
        trashed_pids,
        upload_dedup_keys,
        prep_ms: started.elapsed().as_millis() as i64,
    })
}
