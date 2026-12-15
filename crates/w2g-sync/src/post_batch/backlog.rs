//! Startup displaced-trash, caption, and favorite backlog snapshot drained during idle periods.

use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_core::models::FavoritePhotoRow;
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::{RpcError, as_auth_expired_error, is_auth_failure};
use w2g_gphotos::metadata::captions::CAPTION_WORKERS;
use w2g_gphotos::metadata::favorites::apply_favorite_rows;
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::commit::caption_format::{CaptionEntry, apply_captions_for_photos};
use crate::commit::metadata::DbMetadataStore;
use crate::dedup::retire::{TrashTarget, trash_displaced_targets};
use crate::error::SyncError;

/// Number of startup caption backlog items processed per idle slice between live batches.
pub const STARTUP_CAPTION_SLICE: usize = 50;

/// Pre-captured startup displaced-trash, caption, and favorite backlog snapshots drained when idle.
#[derive(Debug, Clone, Default)]
pub struct StartupMetadataBacklog {
    pub displaced_trash: Vec<TrashTarget>,
    pub captions: Vec<CaptionEntry>,
    pub favorites: Vec<FavoritePhotoRow>,
}

impl StartupMetadataBacklog {
    /// Return `true` when there are no pending displaced trashes, captions, or favorites.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.displaced_trash.is_empty() && self.captions.is_empty() && self.favorites.is_empty()
    }
}

pub(crate) struct StartupDrainState {
    displaced_trash: Vec<TrashTarget>,
    captions: Vec<CaptionEntry>,
    caption_offset: usize,
    captions_applied: usize,
    favorites: Vec<FavoritePhotoRow>,
}

impl StartupDrainState {
    pub(crate) fn new(backlog: Option<StartupMetadataBacklog>) -> Self {
        let Some(b) = backlog else {
            return Self {
                displaced_trash: Vec::new(),
                captions: Vec::new(),
                caption_offset: 0,
                captions_applied: 0,
                favorites: Vec::new(),
            };
        };
        if !b.displaced_trash.is_empty() {
            log_info(
                "post_batch.backlog",
                Some("startup_displaced_trash_drain"),
                &[("queued", LogFieldValue::Int(b.displaced_trash.len() as i64))],
                &format!(
                    "Retrying {} pending displaced Google Photos trash item(s) in the background.",
                    b.displaced_trash.len()
                ),
            );
        }
        if !b.captions.is_empty() {
            log_info(
                "post_batch.backlog",
                Some("startup_captions_drain"),
                &[("queued", LogFieldValue::Int(b.captions.len() as i64))],
                &format!(
                    "Draining {} missing Google Photos caption(s) in the background.",
                    b.captions.len()
                ),
            );
        }
        Self {
            displaced_trash: b.displaced_trash,
            captions: b.captions,
            caption_offset: 0,
            captions_applied: 0,
            favorites: b.favorites,
        }
    }

    pub(crate) const fn has_pending(&self) -> bool {
        !self.displaced_trash.is_empty()
            || self.caption_offset < self.captions.len()
            || !self.favorites.is_empty()
    }

    fn clear(&mut self) {
        self.displaced_trash.clear();
        self.captions.clear();
        self.caption_offset = 0;
        self.favorites.clear();
    }

    /// Execute one bounded backlog slice, returning `true` if a fatal auth error was hit.
    pub(crate) fn step(
        &mut self,
        gp_client: &GPhotosClient,
        db: &SyncDatabase,
        stop_event: Option<&StopEvent>,
        on_auth_error: impl FnOnce(RpcError),
    ) -> bool {
        if !self.displaced_trash.is_empty() {
            let targets = std::mem::take(&mut self.displaced_trash);
            let total = targets.len();
            match trash_displaced_targets(
                gp_client,
                db,
                &targets,
                "startup displaced retry",
                "Displaced photo retry",
                stop_event,
            ) {
                Ok(trashed) => {
                    if trashed > 0 {
                        log_info(
                            "post_batch.backlog",
                            Some("startup_displaced_trash_done"),
                            &[
                                ("trashed", LogFieldValue::Int(trashed as i64)),
                                ("total", LogFieldValue::Int(total as i64)),
                            ],
                            &format!(
                                "Trashed {trashed} of {total} pending displaced Google Photos item(s)."
                            ),
                        );
                    }
                    return false;
                }
                Err(SyncError::GoogleAuthExpired(msg)) => {
                    on_auth_error(RpcError::GoogleAuthExpired {
                        message: msg,
                        status_code: Some(401),
                    });
                    self.clear();
                    return true;
                }
                Err(err) => {
                    log_warn(
                        "post_batch.backlog",
                        None,
                        &[],
                        &format!("Background startup displaced-trash retry failed: {err}"),
                    );
                    return false;
                }
            }
        }

        let meta_store = DbMetadataStore(db);
        if self.caption_offset < self.captions.len() {
            let end = (self.caption_offset + STARTUP_CAPTION_SLICE).min(self.captions.len());
            let slice = &self.captions[self.caption_offset..end];
            self.caption_offset = end;
            if !slice.is_empty() {
                match apply_captions_for_photos(
                    gp_client,
                    &meta_store,
                    slice,
                    stop_event,
                    CAPTION_WORKERS,
                ) {
                    Ok(n) => self.captions_applied += n,
                    Err(err) if is_auth_failure(&err) => {
                        on_auth_error(as_auth_expired_error(err));
                        self.clear();
                        return true;
                    }
                    Err(err) => {
                        log_warn(
                            "post_batch.backlog",
                            None,
                            &[],
                            &format!("Background startup caption repair failed: {err}"),
                        );
                        self.captions.clear();
                        self.caption_offset = 0;
                        return false;
                    }
                }
            }
            if self.caption_offset >= self.captions.len() {
                log_info(
                    "post_batch.backlog",
                    Some("startup_captions_done"),
                    &[
                        ("applied", LogFieldValue::Int(self.captions_applied as i64)),
                        ("total", LogFieldValue::Int(self.captions.len() as i64)),
                    ],
                    &format!(
                        "Applied {} of {} missing Google Photos caption(s).",
                        self.captions_applied,
                        self.captions.len()
                    ),
                );
                self.captions.clear();
                self.caption_offset = 0;
            }
            return false;
        }

        if !self.favorites.is_empty() {
            let favs = std::mem::take(&mut self.favorites);
            if let Err(err) = apply_favorite_rows(gp_client, &meta_store, &favs, stop_event) {
                if is_auth_failure(&err) {
                    on_auth_error(as_auth_expired_error(err));
                    self.clear();
                    return true;
                }
                log_warn(
                    "post_batch.backlog",
                    None,
                    &[],
                    &format!("Background startup favorite repair failed: {err}"),
                );
            }
        }
        false
    }
}
