//! Run-scoped displacement receipts, drained only after all upload-capable workers join.

use std::collections::{BTreeMap, HashMap, HashSet};

use w2g_core::logging::{log_info, log_warn};

use crate::album_bindings::ensure_album_verified;
use crate::dedup::retire::{TrashTarget, trash_displaced_targets};
use crate::error::SyncError;
use crate::scheduler::state::SyncRunContext;

#[derive(Debug, Default)]
pub(crate) struct DeferredRetirements {
    startup: Vec<TrashTarget>,
    live: BTreeMap<String, Vec<TrashTarget>>,
}

impl DeferredRetirements {
    pub(crate) fn new(startup: Vec<TrashTarget>) -> Self {
        Self {
            startup,
            live: BTreeMap::new(),
        }
    }

    pub(crate) fn extend(&mut self, album: &str, targets: Vec<TrashTarget>) {
        self.live
            .entry(album.to_owned())
            .or_default()
            .extend(targets);
    }

    /// Keep the original startup snapshot and album-local live intents separate.
    /// A targeted Watch drain has no startup snapshot.
    pub(crate) fn drain(
        self,
        ctx: &SyncRunContext,
        selected: &[(String, Vec<String>)],
    ) -> Result<(), SyncError> {
        let selected_by_uid: HashMap<_, _> = selected
            .iter()
            .flat_map(|(album, uids)| uids.iter().map(|uid| (uid.as_str(), album.as_str())))
            .collect();
        drain_owned(
            ctx,
            self.startup,
            &selected_by_uid,
            "startup displaced retry",
            "Displaced photo retry",
        )?;
        for (album, targets) in self.live {
            if ctx.abort.should_abort() {
                break;
            }
            let album_owners = selected_by_uid
                .iter()
                .filter(|(_, name)| **name == album)
                .map(|(uid, name)| (*uid, *name))
                .collect();
            drain_owned(
                ctx,
                targets,
                &album_owners,
                &format!("displaced in {album}"),
                &format!("Displaced in {album}"),
            )?;
        }
        Ok(())
    }
}

fn drain_owned(
    ctx: &SyncRunContext,
    mut targets: Vec<TrashTarget>,
    selected: &HashMap<&str, &str>,
    context: &str,
    note: &str,
) -> Result<(), SyncError> {
    if targets.is_empty() || ctx.abort.should_abort() {
        return Ok(());
    }

    targets.retain(|target| selected.contains_key(target.uid.as_str()));
    let keys: HashSet<_> = targets
        .iter()
        .map(|target| target.dedup_key.as_str())
        .collect();
    let owned = ctx.db.photos.dedup_keys_owned_by_scope(&keys, selected)?;
    targets.retain(|target| owned.contains(&target.dedup_key));
    let keys: HashSet<_> = targets
        .iter()
        .map(|target| target.dedup_key.as_str())
        .collect();
    let albums = ctx.db.photos.dedup_key_owner_albums(&keys)?;
    let mut verified = HashSet::new();
    for album in albums {
        match ensure_album_verified(&ctx.db, &ctx.gp_client, &album, ctx.abort.stop_event()) {
            Ok(()) => {
                verified.insert(album);
            }
            Err(err) if err.is_google_auth_expired() => return Err(err),
            Err(SyncError::Interrupted(_)) => return Ok(()),
            Err(err) => ctx.record_blocked_destination(err.to_string()),
        }
    }
    if ctx.abort.should_abort() {
        return Ok(());
    }
    // A destination read may have blocked. Recheck exact current ownership
    // and receipt identity before the final library-reference check and RPC.
    let verified_owners = selected
        .iter()
        .filter(|(_, album)| verified.contains(**album))
        .map(|(uid, album)| (*uid, *album))
        .collect();
    let owned = ctx
        .db
        .photos
        .dedup_keys_owned_by_scope(&keys, &verified_owners)?;
    let mut eligible = Vec::new();
    for target in targets {
        if owned.contains(&target.dedup_key)
            && ctx.db.photos.has_pending_displaced_trash(
                &target.uid,
                &target.pid,
                &target.dedup_key,
            )?
        {
            eligible.push(target);
        }
    }
    let total = eligible.len();
    match trash_displaced_targets(
        &ctx.gp_client,
        &ctx.db,
        &eligible,
        context,
        note,
        Some(ctx.abort.stop_event()),
    ) {
        Ok(count) => {
            if count > 0 {
                log_info(
                    "dedup.retire",
                    None,
                    &[],
                    &format!("Trashed {count} of {total} eligible displaced item(s) ({context})."),
                );
            }
        }
        Err(err) if err.is_google_auth_expired() => return Err(err),
        Err(err) => log_warn(
            "dedup.retire",
            None,
            &[],
            &format!("Deferred displaced Trash ({context}): {err}"),
        ),
    }
    Ok(())
}
