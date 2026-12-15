//! Caption and favorite task execution for a committed batch.

use serde::{Deserialize, Serialize};
use w2g_core::shutdown::StopEvent;

use crate::error::RpcError;
use crate::metadata::MetadataStore;
use crate::metadata::captions::{CAPTION_WORKERS, PreparedCaption, apply_prepared_captions};
use crate::metadata::favorites::favorite_photos;
use crate::metadata::parallel::{MAX_METADATA_WORKERS, run_parallel};
use crate::rpc::client::Client;

/// One uploaded photo of a committed batch prepared for caption/favorite application.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetadataEntry {
    pub pid: String,
    pub post_id: String,
    pub dedup_key: String,
    pub photo_score: f64,
    pub caption_applied: bool,
}

/// One metadata task (bundled pre-formatted captions or bundled favorites).
#[derive(Debug, Clone)]
pub enum MetadataTask {
    Caption(Vec<PreparedCaption>),
    Favorite(Vec<MetadataEntry>),
}

/// Outcome of a single [`MetadataTask`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MetadataTaskOutcome {
    #[default]
    None,
    Caption(usize),
    Favorite(usize),
}

/// Mark empty-caption entries applied in one transaction and return remaining RPC tasks.
pub fn flush_empty_captions(
    db: &dyn MetadataStore,
    tasks: Vec<MetadataTask>,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<MetadataTask>, RpcError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(tasks);
    }
    let mut empty_items: Vec<(String, String)> = Vec::new();
    let mut remaining: Vec<MetadataTask> = Vec::new();

    for task in tasks {
        match task {
            MetadataTask::Caption(entries) => {
                let mut kept = Vec::new();
                for entry in entries {
                    if entry.caption.is_empty() {
                        empty_items.push((entry.uid, entry.pid));
                    } else {
                        kept.push(entry);
                    }
                }
                if !kept.is_empty() {
                    remaining.push(MetadataTask::Caption(kept));
                }
            }
            fav @ MetadataTask::Favorite(_) => remaining.push(fav),
        }
    }

    if !empty_items.is_empty() {
        db.mark_captions_applied(&empty_items)?;
    }
    Ok(remaining)
}

/// Apply one bundled caption or favorite task.
///
/// Expects empty captions to have already been flushed via [`flush_empty_captions`].
pub fn apply_metadata_task(
    gp_client: &Client,
    db: &dyn MetadataStore,
    uid: &str,
    task: &MetadataTask,
    stop_event: Option<&StopEvent>,
) -> Result<MetadataTaskOutcome, RpcError> {
    match task {
        MetadataTask::Caption(entries) => {
            if stop_event.is_some_and(StopEvent::is_set) {
                return Ok(MetadataTaskOutcome::None);
            }
            let filtered: Vec<PreparedCaption>;
            let non_empty = if entries.iter().all(|c| !c.caption.is_empty()) {
                entries.as_slice()
            } else {
                filtered = entries
                    .iter()
                    .filter(|c| !c.caption.is_empty())
                    .cloned()
                    .collect();
                filtered.as_slice()
            };
            if non_empty.is_empty() {
                return Ok(MetadataTaskOutcome::None);
            }
            let applied = apply_prepared_captions(
                gp_client,
                db,
                non_empty,
                MAX_METADATA_WORKERS.min(CAPTION_WORKERS),
                stop_event,
                0,
                None,
            )?;
            Ok(if applied > 0 {
                MetadataTaskOutcome::Caption(applied)
            } else {
                MetadataTaskOutcome::None
            })
        }
        MetadataTask::Favorite(photos) => {
            let items: Vec<(String, String, String)> = photos
                .iter()
                .map(|p| (uid.to_owned(), p.pid.clone(), p.dedup_key.clone()))
                .collect();
            let count = favorite_photos(gp_client, db, &items, stop_event)?;
            Ok(if count > 0 {
                MetadataTaskOutcome::Favorite(count)
            } else {
                MetadataTaskOutcome::None
            })
        }
    }
}

/// Count applied captions and favorites from metadata task outcomes.
#[must_use]
pub fn count_metadata_outcomes(outcomes: &[MetadataTaskOutcome]) -> (usize, usize) {
    let mut captions = 0usize;
    let mut favorites = 0usize;
    for outcome in outcomes {
        match outcome {
            MetadataTaskOutcome::Caption(n) => captions += *n,
            MetadataTaskOutcome::Favorite(n) => favorites += *n,
            MetadataTaskOutcome::None => {}
        }
    }
    (captions, favorites)
}

/// Run the caption/favorite tasks of a batch in one pool pass.
pub fn apply_metadata_tasks(
    gp_client: &Client,
    db: &dyn MetadataStore,
    uid: &str,
    tasks: Vec<MetadataTask>,
    stop_event: Option<&StopEvent>,
    workers: usize,
) -> Result<Vec<MetadataTaskOutcome>, RpcError> {
    let remaining = flush_empty_captions(db, tasks, stop_event)?;
    if remaining.is_empty() {
        return Ok(Vec::new());
    }
    run_parallel(&remaining, workers, |task| {
        apply_metadata_task(gp_client, db, uid, task, stop_event)
    })
}
