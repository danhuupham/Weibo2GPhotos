use super::outcome::{DesktopJobError, JobCompletion};
use super::slots::{ReservedJobSlot, SpawnJobMeta};
use super::*;
use crate::config_service::AlbumSave;
use crate::types::{AlbumUpsertReq, BackendErrorKind, SyncStartReq};
use crate::types::{JobKind, JobOutcomeCounts, JobOutcomeKind, JobPhase, JobText};
use std::path::Path;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::datetime::parse_offset_datetime;
use w2g_core::models::PostStatus;
use w2g_db::SyncDatabase;
use w2g_platform::lock::acquire_config_lock;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
use w2g_sync::SyncError;
use w2g_sync::discovery::watch::{HydratedWatchPost, WatchBatch};
use w2g_sync::discovery::{pending_from_post, post_record_from_post};
use w2g_sync::maint::MaintError;
use w2g_sync::progress::counters::{BatchProgress, RunActivity};
use w2g_weibo::models::Post;

mod cleanup;
mod concurrency;
mod lifecycle;
mod watch;

pub(super) fn sample_watch_post(uid: &str, post_id: &str, pid: &str) -> HydratedWatchPost {
    let post = Post {
        id: post_id.to_owned(),
        user_id: uid.to_owned(),
        created_at: Some(parse_offset_datetime("2026-12-02T18:30:00+08:00").unwrap()),
        is_original: true,
        pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{pid}.jpg")],
        ..Post::default()
    };
    HydratedWatchPost {
        uid: uid.to_owned(),
        post_id: post_id.to_owned(),
        record: post_record_from_post(&post, PostStatus::Pending),
        photos: pending_from_post(&post),
    }
}

pub(super) fn make_test_runner(dir: &Path) -> Arc<JobRunner> {
    make_test_runner_with_notify(dir, Arc::new(|| {}))
}

pub(super) fn make_test_runner_with_notify(
    dir: &Path,
    notify: Arc<dyn Fn() + Send + Sync>,
) -> Arc<JobRunner> {
    let cfg_path = dir.join("config.toml");
    let db_path = dir.join("state.sqlite3");
    let config = Arc::new(ConfigService::new(
        dir.to_path_buf(),
        cfg_path,
        db_path.clone(),
    ));
    let auth = Arc::new(AuthProbe::new(dir.to_path_buf()));
    JobRunner::new(
        dir.to_path_buf(),
        db_path,
        config,
        auth,
        notify,
        Arc::new(|| {}),
    )
}

pub(super) fn start_held_fixture(
    runner: &Arc<JobRunner>,
    slot: ReservedJobSlot,
    job_kind: JobKind,
    report_phase: JobPhase,
    complete: impl FnOnce() -> Result<JobCompletion, DesktopJobError> + Send + 'static,
) -> Sender<()> {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    runner
        .spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-test-activity",
                err_kind: "fixture",
                job_id: slot.id,
                job_kind,
                started_at: slot.started_at,
                spawn_guard: slot.spawn_guard,
            },
            None,
            move |_| {
                let phase = {
                    let mut progress = w2g_core::lock_mutex(&slot.progress);
                    std::mem::replace(&mut progress.phase, report_phase)
                };
                entered_tx
                    .send(phase)
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                finish_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                complete()
            },
        )
        .unwrap();
    assert_eq!(
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
        JobPhase::Starting
    );
    finish_tx
}
