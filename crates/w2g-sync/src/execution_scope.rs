//! Project the resolved plan into the scheduler's existing settings and run-scoped binding guard.
use crate::SyncError;
use crate::album_bindings;
use crate::run_plan::{BindingStatus, PlanOperation, SyncRunPlan};
use w2g_core::config::Settings;
use w2g_core::logging::log_warn;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::rpc::client::{AlbumBindingGuard, GPhotosClient, PlannedAlbumBindings};
use w2g_gphotos::uploader::{StoredAlbumRouting, StoredShardTarget};

pub(crate) struct ExecutionScope<'a> {
    pub settings: Settings,
    pub binding_guard: Option<AlbumBindingGuard<'a>>,
    pub blocked: Vec<String>,
}

impl<'a> ExecutionScope<'a> {
    /// Admit the exact sources and hold their destination pins for the scheduler's lifetime.
    pub(crate) fn admit(
        settings: &Settings,
        plan: &SyncRunPlan,
        client: &'a GPhotosClient,
        stop: &StopEvent,
    ) -> Result<Self, SyncError> {
        let mut blocked = Vec::new();
        let mut effective = settings.clone();
        effective.safety.trash_displaced_duplicates = plan.permits(PlanOperation::TrashDisplaced);
        effective.albums.clear();
        effective.scoped = plan.scoped;
        let mut expected_ids = PlannedAlbumBindings::new();
        for album in &plan.albums {
            if !settings.dry_run && album.destination.status != BindingStatus::BoundNeedsLiveCheck {
                let why = if album.destination.status == BindingStatus::Ambiguous {
                    "An ambiguous Google Photos destination is bound"
                } else {
                    "No valid Google Photos destination is bound"
                };
                let message = format!(
                    "{why} to {:?}. Run album bind before syncing.",
                    album.local_name
                );
                log_warn(
                    "sync_run",
                    Some("album_binding_blocked"),
                    &[("album", album.local_name.as_str().into())],
                    &message,
                );
                blocked.push(message);
                continue;
            }
            effective
                .albums
                .push((album.local_name.clone(), album.uids.clone()));
            if let (Some(number), Some(id)) = (album.local_number, &album.destination.primary_id) {
                expected_ids.insert(
                    album.local_name.clone(),
                    StoredAlbumRouting {
                        number: Some(number),
                        primary: Some(id.clone()),
                        conflicting: false,
                        shards: album
                            .destination
                            .shards
                            .iter()
                            .map(|shard| StoredShardTarget {
                                start_year: shard.start_year,
                                end_year: shard.end_year,
                                album_id: shard.remote_id.clone(),
                            })
                            .collect(),
                    },
                );
            }
        }
        if stop.is_set() {
            return Err(SyncError::Interrupted(
                "Stopped during Google Photos destination checks.".into(),
            ));
        }
        if effective.albums.is_empty() {
            album_bindings::blocked_destination_result(&blocked)?;
        }
        let binding_guard = if settings.dry_run {
            None
        } else {
            Some(
                client
                    .begin_planned_album_bindings(expected_ids)
                    .map_err(SyncError::from_gphotos)?,
            )
        };
        Ok(Self {
            settings: effective,
            binding_guard,
            blocked,
        })
    }
}
