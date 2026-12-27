//! Integration test suite for `w2g-sync`.

mod album_screening;
mod batch_commit;
mod captions_and_progress;
mod cover_picker;
mod dedup_identity;
mod dedup_rollback;
mod destination_bindings;
mod first_sync_recovery;
mod maintenance;
mod metadata_policy;
mod pipeline_and_screen;
mod post_batch_worker;
#[cfg(test)]
mod recovery_stress;
mod repair_fencing;
mod scheduler_rotation;
mod streaming_ready_pool;
#[cfg(test)]
mod support;
mod sync_run_plan;
