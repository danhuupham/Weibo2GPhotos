use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::pacing::RETRY_MUTATION;
use w2g_core::shutdown::StopEvent;

use super::{AlbumStore, sleep_for_client};
use crate::collections::AlbumSortOrder;
use crate::error::{
    RpcError, google_http_status, is_auth_failure, is_fatal_google_error, normalize_auth_error,
};
use crate::pagination::retry_google_rpc_with;
use crate::rpc::client::{COLLECTION_PAUSE_LIMIT, Client};

const DEAD_ALBUM_STATUSES: [u16; 2] = [400, 403];

fn warn_split_album(album_name: &str, created_keys: &[String]) {
    let overflow: String = created_keys[1..]
        .iter()
        .enumerate()
        .map(|(i, key)| format!("'{album_name} {}' (id {key})", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    log_warn(
        "uploader",
        Some("album_split"),
        &[
            ("album", LogFieldValue::from(album_name)),
            ("parts", LogFieldValue::from(created_keys.len())),
        ],
        &format!(
            "Album '{album_name}' exceeded the Google Photos item limit and was split into {} albums; tracking only '{album_name} 1' (id {}). Untracked overflow album(s): {overflow}.",
            created_keys.len(),
            created_keys[0]
        ),
    );
}

pub(super) enum TargetSlot<'a> {
    Primary {
        album_name: &'a str,
        db: &'a dyn AlbumStore,
    },
    Shard {
        logical_album: &'a str,
        start_year: i32,
        end_year: i32,
        shard_title: String,
        db: &'a dyn AlbumStore,
    },
}

impl TargetSlot<'_> {
    pub(super) fn remote_title(&self) -> &str {
        match self {
            Self::Primary { album_name, .. } => album_name,
            Self::Shard { shard_title, .. } => shard_title.as_str(),
        }
    }

    fn store(&self) -> &dyn AlbumStore {
        match self {
            Self::Primary { db, .. } | Self::Shard { db, .. } => *db,
        }
    }

    fn save_album_id(&self, album_id: &str) -> Result<(), RpcError> {
        match self {
            Self::Primary { album_name, db } => db.set_album_id(album_name, album_id),
            Self::Shard {
                logical_album,
                start_year,
                end_year,
                db,
                ..
            } => db.set_album_shard_id(logical_album, *start_year, *end_year, album_id, false),
        }
    }

    fn mark_sorted(&self) -> Result<(), RpcError> {
        match self {
            Self::Primary { album_name, db } => db.mark_sorted(album_name),
            Self::Shard {
                logical_album,
                start_year,
                db,
                ..
            } => db.mark_shard_sorted(logical_album, *start_year),
        }
    }
}

fn attach_to_slot_retried(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    media_keys: &[String],
    album_id: &str,
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    let album_name = slot.remote_title();
    let label = format!("Attaching items to album '{album_name}'");

    retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            log_debug(
                "uploader",
                Some("album_attach"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("album_id", LogFieldValue::from(album_id)),
                    ("items", LogFieldValue::from(media_keys.len())),
                ],
                &format!(
                    "Adding {} items to existing album '{album_name}' ({album_id})...",
                    media_keys.len()
                ),
            );
            if let Err(error) = gp_client.add_to_existing_album(media_keys, album_id) {
                let err = normalize_auth_error(error);
                if is_auth_failure(&err) {
                    return Err(err);
                }
                let status = google_http_status(&err);
                // 404 can mean a pending photo is gone rather than the album. Only
                // permit photo-level recovery if the exact destination remains readable.
                if status == Some(404) {
                    match gp_client.verify_album_destination(album_id) {
                        Ok(()) => return Err(err),
                        Err(check) if is_auth_failure(&check) => return Err(check),
                        Err(_) => {}
                    }
                } else if !status.is_some_and(|status| DEAD_ALBUM_STATUSES.contains(&status)) {
                    return Err(err);
                }
                return Err(RpcError::AlbumBindingBlocked(format!(
                    "Google Photos refused the saved destination for {album_name:?} ({album_id}). Its binding was not changed. Check access or use album bind to choose a replacement."
                )));
            }
            Ok(())
        },
        |err| is_fatal_google_error(err) || google_http_status(err) == Some(404),
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
}

fn create_or_adopt_album(
    gp_client: &Client,
    album_name: &str,
    media_keys: &[String],
    stop_event: Option<&StopEvent>,
) -> Result<(String, bool), RpcError> {
    let attempt = AtomicUsize::new(0);
    let label = format!("Creating album '{album_name}'");
    let unconfirmed_flag = AtomicBool::new(false);

    retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            unconfirmed_flag.store(false, Ordering::SeqCst);
            let cur = attempt.fetch_add(1, Ordering::SeqCst);
            let proactive_refresh = cur > 0;
            if let Some(adopted) = gp_client.find_album_id(album_name, proactive_refresh)? {
                log_info(
                    "uploader",
                    Some("album_adopted"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(adopted.as_str())),
                    ],
                    &format!(
                        "Adopting existing album '{album_name}' ({adopted}) instead of creating a duplicate."
                    ),
                );
                return Ok((adopted, true));
            }

            log_info(
                "uploader",
                Some("album_creating"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("items", LogFieldValue::from(media_keys.len())),
                ],
                &format!(
                    "Creating new album '{album_name}' with {} items...",
                    media_keys.len()
                ),
            );
            let created_keys = match gp_client.add_to_album(media_keys, album_name) {
                Ok(keys) => keys,
                Err(err) => {
                    let err = normalize_auth_error(err);
                    if is_fatal_google_error(&err) {
                        return Err(err);
                    }
                    if let Some(adopted) = gp_client.find_album_id(album_name, true)? {
                        log_warn(
                            "uploader",
                            Some("album_adopted_after_error"),
                            &[
                                ("album", LogFieldValue::from(album_name)),
                                ("album_id", LogFieldValue::from(adopted.as_str())),
                            ],
                            &format!(
                                "Album '{album_name}' was not confirmed created ({err}); adopting the existing album {adopted} instead of creating a duplicate."
                            ),
                        );
                        return Ok((adopted, true));
                    }
                    return Err(err);
                }
            };
            if created_keys.is_empty() {
                unconfirmed_flag.store(true, Ordering::SeqCst);
                return Err(RpcError::Other(format!(
                    "Google Photos returned no album id for the new album '{album_name}'"
                )));
            }
            if created_keys.len() > 1 {
                warn_split_album(album_name, &created_keys);
            }
            gp_client.remember_remote_album(album_name, &created_keys[0]);
            Ok((created_keys[0].clone(), false))
        },
        |err| is_fatal_google_error(err) || unconfirmed_flag.load(Ordering::SeqCst),
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
}

fn apply_newest_first_sort_order_slot(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    album_id: &str,
    stop_event: Option<&StopEvent>,
) {
    let album_name = slot.remote_title();
    let label = format!("Setting sort order of album '{album_name}' ({album_id})");
    let res = retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            gp_client.reorder_collection_by_timestamp(
                album_id,
                AlbumSortOrder::NewestFirst.is_descending(),
            )
        },
        is_fatal_google_error,
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    );
    match res {
        Ok(_) => {
            if let Err(err) = slot.mark_sorted() {
                log_warn(
                    "uploader",
                    Some("sort_order_mark_failed"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(album_id)),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Set sort order for album '{album_name}' ({album_id}) but failed to record sort_synced: {err}"
                    ),
                );
            } else {
                log_info(
                    "uploader",
                    Some("album_sort_order_set"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(album_id)),
                        (
                            "sort_order",
                            LogFieldValue::from(AlbumSortOrder::NewestFirst.as_str()),
                        ),
                    ],
                    &format!(
                        "Set album '{album_name}' ({album_id}) sort order to {}.",
                        AlbumSortOrder::NewestFirst
                    ),
                );
            }
        }
        Err(err) => {
            log_warn(
                "uploader",
                Some("sort_order_failed"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("album_id", LogFieldValue::from(album_id)),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!("Failed to set sort order for album '{album_name}' ({album_id}): {err}"),
            );
        }
    }
}

/// Pause guard + overcount-biased physical bump before an add RPC to `album_id`:
/// the tracked count is incremented (and marked dirty) before the RPC so a crash
/// can never under-count, and attach pauses the collection at the pause limit
/// instead of pushing past Google's hard per-album ceiling.
/// Returns the exact tracked count before the bump when it was clean (`Some`),
/// so a successful attach can clear the dirty flag with the exact new count.
fn guard_and_bump_collection(
    slot: &TargetSlot<'_>,
    album_id: &str,
    incoming: usize,
) -> Result<Option<i64>, RpcError> {
    let db = slot.store();
    let (count, dirty) = db.physical_state(album_id)?;
    if count.is_some_and(|tracked| tracked >= COLLECTION_PAUSE_LIMIT) {
        let album_name = slot.remote_title();
        log_warn(
            "uploader",
            Some("collection_paused"),
            &[
                ("album", LogFieldValue::from(album_name)),
                ("album_id", LogFieldValue::from(album_id)),
                (
                    "physical_count",
                    LogFieldValue::from(count.unwrap_or_default()),
                ),
            ],
            &format!(
                "Album '{album_name}' collection {album_id} is paused at its physical limit; items stay pending until shard repair frees space."
            ),
        );
        return Err(RpcError::Other(format!(
            "collection {album_id} paused at physical limit {COLLECTION_PAUSE_LIMIT}"
        )));
    }
    db.bump_physical(album_id, i64::try_from(incoming).unwrap_or(i64::MAX), true)?;
    Ok(match (count, dirty) {
        (Some(tracked), false) => Some(tracked),
        _ => None,
    })
}

fn confirm_physical_count(slot: &TargetSlot<'_>, album_id: &str, before: i64, added: usize) {
    let total = before.saturating_add(i64::try_from(added).unwrap_or(i64::MAX));
    if let Err(err) = slot.store().set_physical(album_id, total, false) {
        log_warn(
            "uploader.attach",
            Some("physical_count_confirm_failed"),
            &[
                ("album_id", LogFieldValue::Str(album_id.to_owned())),
                ("error", LogFieldValue::Str(err.to_string())),
            ],
            &format!("Failed to confirm physical count for album {album_id}: {err}"),
        );
    }
}

pub(super) fn attach_to_slot(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    stored_album_id: Option<&str>,
    media_keys: &[String],
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    let (local_album, shard_start) = match slot {
        TargetSlot::Primary { album_name, .. } => (*album_name, None),
        TargetSlot::Shard {
            logical_album,
            start_year,
            ..
        } => (*logical_album, Some(*start_year)),
    };
    gp_client.check_album_binding(local_album, shard_start, stored_album_id)?;
    if let Some(stored_id) = stored_album_id.filter(|s| !s.is_empty()) {
        let exact_before = guard_and_bump_collection(slot, stored_id, media_keys.len())?;
        attach_to_slot_retried(gp_client, slot, media_keys, stored_id, stop_event)?;
        if let Some(before) = exact_before {
            // The bump was the only uncertainty: confirm the exact count clean.
            confirm_physical_count(slot, stored_id, before, media_keys.len());
        }
        return Ok(());
    }

    let remote_name = slot.remote_title();
    let (album_id, append_needed) =
        create_or_adopt_album(gp_client, remote_name, media_keys, stop_event)?;
    if append_needed {
        let exact_before = guard_and_bump_collection(slot, &album_id, media_keys.len())?;
        attach_to_slot_retried(gp_client, slot, media_keys, &album_id, stop_event)?;
        if let Some(before) = exact_before {
            confirm_physical_count(slot, &album_id, before, media_keys.len());
        }
    } else {
        // Fresh album already holds exactly these keys (or a dirty-marked superset
        // when Google split internally); record the count for the pause guard.
        let known = i64::try_from(media_keys.len()).unwrap_or(i64::MAX);
        slot.store()
            .set_physical(&album_id, known, known > 20_000)?;
    }
    slot.save_album_id(&album_id)?;
    if !append_needed {
        apply_newest_first_sort_order_slot(gp_client, slot, &album_id, stop_event);
    }
    Ok(())
}
