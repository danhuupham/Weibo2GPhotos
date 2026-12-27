use std::collections::HashMap;

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::AlbumUploadedItem;
use w2g_gphotos::collections::{AlbumPage, read_album_page_for_repair};
use w2g_gphotos::error::google_http_status;
use w2g_gphotos::rpc::client::GPhotosClient;

use super::exec::{SplitExecCtx, check_stop};
use super::{AlbumShardView, AlbumSplitPlan};
use crate::maint::error::{MaintError, split_non_auth_rpc};

pub(super) struct RemoteCollectionProbe {
    pub(super) superseded_existing_ids: Vec<String>,
    pub(super) first_pages: HashMap<String, AlbumPage>,
}

pub(super) fn collection_members(
    gp_client: &GPhotosClient,
    album_id: &str,
    first_page: Option<AlbumPage>,
    stop_event: Option<&StopEvent>,
) -> Result<HashMap<String, String>, MaintError> {
    w2g_gphotos::collections::collection_members(gp_client, album_id, first_page, stop_event)
        .map_err(|err| match err {
            w2g_gphotos::error::RpcError::Aborted(message) => MaintError::Interrupted(message),
            other => MaintError::from(other),
        })
}

pub(super) fn probe_existing_collections(
    gp_client: &GPhotosClient,
    plan: &AlbumSplitPlan,
    stop_event: Option<&StopEvent>,
) -> Result<RemoteCollectionProbe, MaintError> {
    let mut ids_to_probe = Vec::new();
    if let Some(ref pid) = plan.previous_primary_album_id
        && !pid.trim().is_empty()
    {
        ids_to_probe.push(pid.clone());
    }
    for shard in &plan.previous_shards {
        if !shard.album_id.trim().is_empty() && !ids_to_probe.contains(&shard.album_id) {
            ids_to_probe.push(shard.album_id.clone());
        }
    }

    let mut out = RemoteCollectionProbe {
        superseded_existing_ids: Vec::new(),
        first_pages: HashMap::new(),
    };
    for col_id in ids_to_probe {
        check_stop(stop_event)?;
        match read_album_page_for_repair(gp_client, &col_id, "") {
            Ok(page) => {
                out.first_pages.insert(col_id.clone(), page);
                out.superseded_existing_ids.push(col_id);
            }
            Err(err) => {
                let err = split_non_auth_rpc(err)?;
                if plan.previous_primary_album_id.as_ref() != Some(&col_id)
                    && matches!(google_http_status(&err), Some(400 | 403 | 404))
                {
                    continue;
                }
                return Err(MaintError::from_gphotos(err));
            }
        }
    }
    Ok(out)
}

pub(super) fn lookup_media_key_by_dedup(
    gp_client: &GPhotosClient,
    dedup_key: &str,
    cache: &mut HashMap<String, Option<String>>,
    stop_event: Option<&StopEvent>,
) -> Result<Option<String>, MaintError> {
    let trimmed = dedup_key.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(cached) = cache.get(trimmed) {
        return Ok(cached.clone());
    }
    check_stop(stop_event)?;
    let resolved = match gp_client.find_remote_media_by_dedup_key(trimmed) {
        Ok(found) => found,
        Err(err) => {
            let err = split_non_auth_rpc(err)?;
            log_warn(
                "maintenance.album_split",
                Some("media_key_backfill_lookup_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                &format!("Failed to resolve media_key from dedup_key: {err}"),
            );
            return Ok(None);
        }
    };
    cache.insert(trimmed.to_owned(), resolved.clone());
    Ok(resolved)
}

/// Require matching membership and a clean tracked count. In rebalance mode only
/// exact planned-range matches qualify; in plain mode previous shards sit outside
/// the plan by construction and are kept subject to the same proof.
pub(super) fn verified_kept_shards(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    probe: &mut RemoteCollectionProbe,
    all_items: &[AlbumUploadedItem],
) -> Result<Vec<AlbumShardView>, MaintError> {
    if ctx.force_rebuild {
        return Ok(Vec::new());
    }
    let mut verified = Vec::new();
    for prev in &plan.previous_shards {
        let Some(page) = probe.first_pages.remove(&prev.album_id) else {
            continue;
        };
        let planned_match = plan
            .new_shards
            .iter()
            .any(|p| p.start_year == prev.start_year && p.end_year == prev.end_year);
        if plan.rebalance && !planned_match {
            continue;
        }
        let mut expected = all_items
            .iter()
            .filter(|item| item.year >= prev.start_year && item.year <= prev.end_year);
        let snapshot_count = expected.clone().count();
        let (tracked, dirty) = ctx.db.repair_jobs.physical_state(&prev.album_id)?;
        if dirty || tracked != Some(i64::try_from(snapshot_count).unwrap_or(i64::MAX)) {
            continue;
        }
        let mut keys =
            collection_members(ctx.gp_client, &prev.album_id, Some(page), ctx.stop_event)?;
        if keys.len() == snapshot_count
            && expected.all(|item| {
                item.dedup_key
                    .as_ref()
                    .and_then(|dk| keys.remove(dk))
                    .is_some()
            })
        {
            verified.push(prev.clone());
        }
    }
    Ok(verified)
}
