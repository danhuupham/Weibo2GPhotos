//! Headless Google Photos album sort-order service (`set-sort-order`) via `GP_AUTH_DATA`.

use std::path::Path;

use w2g_core::config_profiles::parse_csv_values;
use w2g_core::datetime::format_album_shard_title;
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb};
use w2g_gphotos::collections::{AlbumSortOrder, set_album_sort_orders_with_stop};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::maint::error::MaintError;

/// Structured outcome returned by [`set_sort_order_with_stop`] and [`set_sort_order_with_client`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetSortOrderSummary {
    pub targets: Vec<(String, String)>,
    pub updated: Vec<String>,
    pub missing_album_ids: Vec<String>,
    pub failed: Vec<String>,
}

impl SetSortOrderSummary {
    /// Return `true` when any requested album failed or had no known Google Photos album id.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        !self.missing_album_ids.is_empty() || !self.failed.is_empty()
    }
}

/// Set Google Photos albums to `"Newest first"` order using `GP_AUTH_DATA`;
/// stops between albums when `stop_event` is set.
pub fn set_sort_order_with_stop(
    gp_auth_data: &str,
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SetSortOrderSummary, MaintError> {
    set_sort_order_with_client_and_stop(
        db_path,
        album_filters,
        dry_run,
        None,
        gp_auth_data,
        true,
        stop_event,
    )
}

#[derive(Debug, Clone)]
enum SortTargetMark {
    Primary { album_name: String },
    Shard { album_name: String, start_year: i32 },
}

struct CollectedSortTargets {
    targets: Vec<(String, String)>,
    marks: Vec<SortTargetMark>,
    missing_album_ids: Vec<String>,
}

fn collect_targets(
    db: &ReadOnlyDb,
    album_filters: &[String],
) -> Result<CollectedSortTargets, DbError> {
    if album_filters.is_empty() {
        let mut targets = Vec::new();
        let mut marks = Vec::new();
        for (name, id) in db.unsorted_albums()? {
            marks.push(SortTargetMark::Primary {
                album_name: name.clone(),
            });
            targets.push((name, id));
        }
        for (album_name, start_year, end_year, id) in db.unsorted_album_shards()? {
            let title = format_album_shard_title(&album_name, start_year, end_year);
            marks.push(SortTargetMark::Shard {
                album_name,
                start_year,
            });
            targets.push((title, id));
        }
        return Ok(CollectedSortTargets {
            targets,
            marks,
            missing_album_ids: Vec::new(),
        });
    }
    let names = parse_csv_values(album_filters);
    let mut targets = Vec::new();
    let mut marks = Vec::new();
    let mut missing_album_ids = Vec::new();
    for name in names {
        let mut found_any = if let Some(id) = db.get_album_id(&name)? {
            marks.push(SortTargetMark::Primary {
                album_name: name.clone(),
            });
            targets.push((name.clone(), id));
            true
        } else {
            false
        };
        for shard in db.get_album_shards(&name)? {
            if !shard.album_id.is_empty() {
                let title = format_album_shard_title(&name, shard.start_year, shard.end_year);
                marks.push(SortTargetMark::Shard {
                    album_name: name.clone(),
                    start_year: shard.start_year,
                });
                targets.push((title, shard.album_id));
                found_any = true;
            }
        }
        if !found_any {
            missing_album_ids.push(name);
        }
    }
    Ok(CollectedSortTargets {
        targets,
        marks,
        missing_album_ids,
    })
}

/// Set Google Photos albums to `"Newest first"` order using an optional injected [`GPhotosClient`].
pub fn set_sort_order_with_client(
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
) -> Result<SetSortOrderSummary, MaintError> {
    set_sort_order_with_client_and_stop(
        db_path,
        album_filters,
        dry_run,
        gp_client,
        gp_auth_data,
        sleep_enabled,
        None,
    )
}

fn set_sort_order_with_client_and_stop(
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SetSortOrderSummary, MaintError> {
    let db = DbAccess::open_existing(db_path, dry_run)?;
    let CollectedSortTargets {
        targets,
        marks,
        missing_album_ids,
    } = collect_targets(db.reader(), album_filters)?;

    if dry_run {
        return Ok(SetSortOrderSummary {
            targets,
            updated: Vec::new(),
            missing_album_ids,
            failed: Vec::new(),
        });
    }
    if targets.is_empty() {
        return Ok(SetSortOrderSummary {
            targets,
            updated: Vec::new(),
            missing_album_ids,
            failed: Vec::new(),
        });
    }
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(MaintError::StoppedBeforeApply("Sort order update"));
    }

    let owned_client;
    let client_ref = if let Some(c) = gp_client {
        c
    } else {
        owned_client = GPhotosClient::new(gp_auth_data, "", "", None)?;
        &owned_client
    };

    let Some(writer) = db.writer() else {
        return Err(MaintError::Other(
            "read-write database access is unavailable.".to_owned(),
        ));
    };
    let mut updated = Vec::new();
    let mut failed = Vec::new();
    for ((title, id), mark) in targets.iter().zip(marks) {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(if updated.is_empty() && failed.is_empty() {
                MaintError::StoppedBeforeApply("Sort order update")
            } else {
                MaintError::Interrupted("Sort order update cancelled.".to_owned())
                    .incomplete_apply("Sort order update", updated.len())
            });
        }
        let sorted = match set_album_sort_orders_with_stop(
            client_ref,
            std::slice::from_ref(id),
            AlbumSortOrder::NewestFirst,
            sleep_enabled,
            stop_event,
        ) {
            Ok(sorted) => sorted,
            Err(RpcError::Aborted(msg)) => {
                return Err(MaintError::Interrupted(msg)
                    .incomplete_apply("Sort order update", updated.len()));
            }
            Err(err) => {
                let err = MaintError::from(err);
                return Err(if updated.is_empty() && failed.is_empty() {
                    err
                } else {
                    err.incomplete_apply("Sort order update", updated.len())
                });
            }
        };
        let (album_name, start_year) = match mark {
            SortTargetMark::Primary { album_name } => (album_name, None),
            SortTargetMark::Shard {
                album_name,
                start_year,
            } => (album_name, Some(start_year)),
        };
        if sorted.contains(id)
            && writer
                .albums
                .mark_sort_applied(&album_name, start_year, id)
                .map_err(|err| {
                    MaintError::from(err).incomplete_apply("Sort order update", updated.len())
                })?
        {
            updated.push(title.clone());
        } else {
            failed.push(title.clone());
        }
    }

    Ok(SetSortOrderSummary {
        targets,
        updated,
        missing_album_ids,
        failed,
    })
}
