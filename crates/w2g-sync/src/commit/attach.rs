//! Album attach recovery, preattach eligibility, and automatic year-shard splitting.

use crate::maint::album_split::{check_repair_bindings, count_years, shard_layout_needs_rebalance};
use std::collections::{HashMap, HashSet};
use w2g_core::datetime::display_year_from_unix_secs;
use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::uploader::{
    AlbumStore, StoredRepost, StoredShardTarget, UploadItem, UploadResult,
};

use crate::commit::batch::BatchCommitter;
use crate::error::SyncError;
use crate::models::{CandidateResult, ScreenOutcome};

/// Album bindings and checkpointed upload history backed by [`SyncDatabase`].
#[derive(Clone, Copy)]
pub(crate) struct DbAlbumStore<'a>(pub &'a SyncDatabase, pub Option<&'a [String]>);

impl AlbumStore for DbAlbumStore<'_> {
    fn routing_snapshot(
        &self,
        name: &str,
    ) -> Result<w2g_gphotos::uploader::StoredAlbumRouting, RpcError> {
        crate::album_bindings::routing_snapshot(self.0, name)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn get_album_id(&self, album_name: &str) -> Result<Option<String>, RpcError> {
        self.0
            .albums
            .get_album_id(album_name)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn set_album_id(&self, album_name: &str, album_id: &str) -> Result<(), RpcError> {
        self.0
            .albums
            .set_album_id(album_name, album_id)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn mark_sorted(&self, album_name: &str) -> Result<(), RpcError> {
        self.0
            .albums
            .mark_sorted(album_name)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn get_album_shards(&self, album_name: &str) -> Result<Vec<StoredShardTarget>, RpcError> {
        self.0
            .albums
            .get_album_shards(album_name)
            .map(|shards| {
                shards
                    .into_iter()
                    .map(|s| StoredShardTarget {
                        start_year: s.start_year,
                        end_year: s.end_year,
                        album_id: s.album_id,
                    })
                    .collect()
            })
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn reposts(
        &self,
        album_name: &str,
        media_keys: &[String],
        dedup_keys: &[&str],
    ) -> Result<HashMap<String, StoredRepost>, RpcError> {
        let items = self
            .0
            .albums
            .attachment_history(album_name, media_keys, dedup_keys)
            .map_err(|err| RpcError::Other(err.to_string()))?;
        let mut posts = HashMap::<String, StoredRepost>::new();
        let mut unresolved = HashSet::new();
        for item in items {
            if let Some(dk) = item.dedup_key {
                let post = posts.entry(dk).or_default();
                post.media_keys.extend(item.media_key);
                post.years.push(item.year);
            } else if let Some(mk) = item.media_key
                && !unresolved.insert(mk)
            {
                return Err(RpcError::Other(
                    "Cannot verify a repost without a dedup key.".into(),
                ));
            }
        }
        posts.retain(|_, post| post.years.len() > 1);
        if !posts.is_empty() {
            check_repair_bindings(&self.0.read_view(), album_name)
                .map_err(|err| RpcError::AlbumBindingBlocked(err.to_string()))?;
        }
        Ok(posts)
    }

    fn authorized_repost_removals(
        &self,
        album_name: &str,
        keys: &HashSet<&str>,
    ) -> Result<HashSet<String>, RpcError> {
        let Some(selected) = self.1 else {
            // Explicit standalone commit/maintenance helpers have no run plan.
            return Ok(keys.iter().map(|key| (*key).to_owned()).collect());
        };
        let owners = selected
            .iter()
            .map(|uid| (uid.as_str(), album_name))
            .collect();
        let allowed = self
            .0
            .photos
            .dedup_keys_owned_by_scope(keys, &owners)
            .map_err(|err| RpcError::Other(err.to_string()))?;
        if allowed.len() < keys.len() {
            log_info(
                "commit.batch",
                Some("repost_removal_deferred"),
                &[("album", LogFieldValue::from(album_name))],
                "Leaving previous year-album memberships intact for items with owners outside the selected sources.",
            );
        }
        Ok(allowed)
    }

    fn set_album_shard_id(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        album_id: &str,
        sort_synced: bool,
    ) -> Result<(), RpcError> {
        self.0
            .albums
            .upsert_album_shard(album_name, start_year, end_year, album_id, sort_synced)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn mark_shard_sorted(&self, album_name: &str, start_year: i32) -> Result<(), RpcError> {
        self.0
            .albums
            .mark_album_shard_sorted(album_name, start_year)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn physical_state(&self, album_id: &str) -> Result<(Option<i64>, bool), RpcError> {
        self.0
            .repair_jobs
            .physical_state(album_id)
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn bump_physical(&self, album_id: &str, delta: i64, mark_dirty: bool) -> Result<(), RpcError> {
        self.0
            .repair_jobs
            .bump_physical_count(album_id, delta, mark_dirty)
            .map(|_| ())
            .map_err(|err| RpcError::Other(err.to_string()))
    }

    fn set_physical(&self, album_id: &str, count: i64, dirty: bool) -> Result<(), RpcError> {
        self.0
            .repair_jobs
            .set_physical_count(album_id, count, dirty)
            .map_err(|err| RpcError::Other(err.to_string()))
    }
}

pub(crate) fn upload_item_years(items: &[UploadItem]) -> Vec<i32> {
    items
        .iter()
        .filter_map(|item| item.timestamp.and_then(display_year_from_unix_secs))
        .collect()
}

/// Sorted, comma-joined media keys of a committed library result, for structured logs.
pub(crate) fn committed_media_keys(committed: &UploadResult) -> String {
    let mut keys: Vec<&str> = committed.media_keys.values().map(String::as_str).collect();
    keys.sort_unstable();
    keys.join(",")
}

fn log_attach_pending_warning(committed: usize, media_keys: String, album_name: &str, error: &str) {
    if committed == 0 {
        return;
    }
    log_warn(
        "commit.batch",
        Some("album_attach_pending"),
        &[
            ("album", LogFieldValue::Str(album_name.to_owned())),
            ("committed", LogFieldValue::Int(committed as i64)),
            ("media_keys", LogFieldValue::Str(media_keys)),
            ("error", LogFieldValue::Str(error.to_owned())),
        ],
        &format!(
            "{committed} photo(s) committed to the library for '{album_name}'; keys persisted for the next run."
        ),
    );
}

pub(crate) fn log_attach_pending(committed: &UploadResult, album_name: &str, error: &str) {
    log_attach_pending_warning(
        committed.count,
        committed_media_keys(committed),
        album_name,
        error,
    );
}

/// Warning for one album of a (possibly group-wide) library result: keys are
/// collected and sorted here, on the warning path only.
pub(crate) fn log_album_attach_pending(
    results: &[CandidateResult],
    library_res: &UploadResult,
    album_name: &str,
    error: &str,
) {
    let mut keys: Vec<&str> = results
        .iter()
        .filter(|r| r.status == ScreenOutcome::Matched && r.data.is_some())
        .filter_map(|r| {
            library_res
                .media_keys
                .get(r.filename.as_deref()?)
                .map(String::as_str)
        })
        .collect();
    keys.sort_unstable();
    log_attach_pending_warning(keys.len(), keys.join(","), album_name, error);
}

pub(crate) fn can_preattach_album(
    db: &SyncDatabase,
    album_name: &str,
    upload_items: &[UploadItem],
    split_threshold: usize,
) -> bool {
    if upload_items.is_empty() {
        return false;
    }
    let Ok(Some(album_id)) = db.albums.get_album_id(album_name) else {
        return false;
    };
    if album_id.trim().is_empty() {
        return false;
    }
    let Ok(shards) = db.albums.get_album_shards(album_name) else {
        return false;
    };
    if !shards.is_empty() {
        if shards.iter().any(|s| s.album_id.trim().is_empty()) {
            return false;
        }
        let ranges: Vec<(i32, i32)> = shards.iter().map(|s| (s.start_year, s.end_year)).collect();
        let mut by_year = count_years(&upload_item_years(upload_items));
        // Shard capacity is shared with already-uploaded items, not just this batch.
        let Ok(existing_years) = db.albums.count_album_uploaded_years(album_name) else {
            return false;
        };
        for (year, count) in existing_years {
            *by_year.entry(year).or_insert(0) += count;
        }
        if shard_layout_needs_rebalance(&ranges, &by_year, split_threshold) {
            return false;
        }
    }
    matches!(
        db.albums.primary_at_threshold(album_name, split_threshold),
        Ok(false)
    )
}

/// Detect split triggers and enqueue a durable repair job. Execution runs in the
/// repair executor (Desktop worker / CLI), never inline on the commit thread, so a
/// multi-minute shard rebuild can no longer stall the whole pipeline.
pub(crate) fn maybe_auto_split_album(
    committer: &BatchCommitter<'_>,
    album_name: &str,
    upload_years: &[i32],
) -> Result<(), SyncError> {
    if committer.stop_event.is_some_and(StopEvent::is_set) {
        return Ok(());
    }
    let split_threshold = committer.split_threshold;
    let mut reason: Option<&str> = None;
    if !upload_years.is_empty() {
        let shards = committer.db.albums.get_album_shards(album_name)?;
        if !shards.is_empty() {
            let ranges: Vec<(i32, i32)> =
                shards.iter().map(|s| (s.start_year, s.end_year)).collect();
            let mut by_year = count_years(upload_years);
            let existing_years = committer.db.albums.count_album_uploaded_years(album_name)?;
            for (year, count) in existing_years {
                *by_year.entry(year).or_insert(0) += count;
            }
            if shard_layout_needs_rebalance(&ranges, &by_year, split_threshold) {
                reason = Some("layout_drift");
            }
        }
    }
    if reason.is_none()
        && committer
            .db
            .albums
            .primary_at_threshold(album_name, split_threshold)?
    {
        reason = Some("primary_full");
    }
    if let Some(reason) = reason {
        // Coalesce: while a repair for this album is pending or running, another
        // enqueue only bumps the generation (fencing churn + guaranteed re-pass).
        // The next drift-detecting batch after completion re-enqueues as needed.
        if let Some(job) = committer
            .db
            .repair_jobs
            .get_by_album_name(album_name)?
            .filter(|job| job.state == "pending" || job.state == "running")
        {
            log_info(
                "commit.batch",
                Some("album_repair_enqueue_skipped"),
                &[
                    ("album", LogFieldValue::Str(album_name.to_owned())),
                    ("reason", LogFieldValue::Str(reason.to_owned())),
                    ("state", LogFieldValue::Str(job.state.clone())),
                    ("generation", LogFieldValue::Int(job.generation)),
                ],
                &format!(
                    "Skipped shard repair enqueue for '{album_name}' ({reason}); a job is already {} at generation {}.",
                    job.state, job.generation
                ),
            );
            return Ok(());
        }
        match committer.db.repair_jobs.enqueue(album_name, reason) {
            Ok(job) => log_info(
                "commit.batch",
                Some("album_repair_enqueued"),
                &[
                    ("album", LogFieldValue::Str(album_name.to_owned())),
                    ("reason", LogFieldValue::Str(reason.to_owned())),
                    ("generation", LogFieldValue::Int(job.generation)),
                ],
                &format!(
                    "Enqueued shard repair for '{album_name}' ({reason}, generation {}).",
                    job.generation
                ),
            ),
            Err(err) => log_warn(
                "commit.batch",
                Some("album_repair_enqueue_failed"),
                &[
                    ("album", LogFieldValue::Str(album_name.to_owned())),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!("Enqueueing shard repair for '{album_name}' failed: {err}; continuing."),
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use w2g_db::core::SyncDatabase;
    use w2g_gphotos::uploader::UploadItem;

    use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;

    use super::can_preattach_album;

    fn item_at(ts: i64) -> UploadItem {
        UploadItem::new("a.jpg", b"x".to_vec(), Some(ts), None, None)
    }

    #[test]
    fn can_preattach_album_rejects_missing_ids_blank_shards_and_rebalance() {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
        db.albums
            .ensure_runtime_album_for_uids("Alb", &["u1".to_owned()])
            .unwrap();
        let item_2021 = [item_at(1_609_459_200)]; // 2021-01-01 UTC

        assert!(!can_preattach_album(&db, "Alb", &[], ALBUM_SPLIT_THRESHOLD));
        assert!(!can_preattach_album(
            &db,
            "Alb",
            &item_2021,
            ALBUM_SPLIT_THRESHOLD
        ));

        db.albums.set_album_id("Alb", "   ").unwrap();
        assert!(!can_preattach_album(
            &db,
            "Alb",
            &item_2021,
            ALBUM_SPLIT_THRESHOLD
        ));

        db.albums.set_album_id("Alb", "primary_id").unwrap();
        assert!(can_preattach_album(
            &db,
            "Alb",
            &item_2021,
            ALBUM_SPLIT_THRESHOLD
        ));

        assert!(
            db.albums
                .upsert_album_shard("Alb", 2020, 2022, "   ", false)
                .is_err()
        );

        db.albums
            .upsert_album_shard("Alb", 2020, 2022, "shard_id", false)
            .unwrap();
        assert!(can_preattach_album(
            &db,
            "Alb",
            &item_2021,
            ALBUM_SPLIT_THRESHOLD
        ));

        let item_2019 = [item_at(1_546_300_800)]; // 2019-01-01 UTC (outside 2020..=2022 shard)
        assert!(!can_preattach_album(
            &db,
            "Alb",
            &item_2019,
            ALBUM_SPLIT_THRESHOLD
        ));
    }
}
