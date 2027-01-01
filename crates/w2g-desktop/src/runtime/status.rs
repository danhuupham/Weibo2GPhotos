use super::DesktopRuntime;
use super::schedule::{build_schedule_dto, with_cleanup_scope};
use crate::config_service::RuntimeMode;
use crate::jobs::TrayStatusSnapshot;
use crate::types::{AppStateDto, LiveWatchState, LiveWatchStatusDto};
use std::sync::atomic::Ordering;
use w2g_core::datetime::local_now;
use w2g_db::db_version_token;
use w2g_platform::lock::ProcessLock;

impl DesktopRuntime {
    /// Snapshot current state for tray icon & menu updates.
    #[must_use]
    pub fn tray_snapshot(&self) -> TrayStatusSnapshot {
        let watch_status = self.effective_watch_status();
        self.inner.jobs.tray_snapshot(&watch_status)
    }

    fn effective_watch_status(&self) -> LiveWatchStatusDto {
        #[cfg(feature = "demo")]
        if let RuntimeMode::Demo(scenario) = self.inner.config.mode {
            return crate::demo::watch_status(scenario);
        }
        let mut status = self.inner.watcher.snapshot();
        if status.state == LiveWatchState::Syncing && !self.inner.jobs.is_sync_active() {
            status.state = LiveWatchState::Watching;
        }
        status
    }

    /// Read watcher status without building a full dashboard snapshot.
    #[must_use]
    pub fn live_watch_status(&self) -> LiveWatchStatusDto {
        self.effective_watch_status()
    }

    /// Cheap refresh signal for GUI hosts; also advances on in-flight job progress.
    #[must_use]
    pub fn state_revision(&self) -> u64 {
        self.inner.state_rev.load(Ordering::Relaxed)
    }

    /// Snapshot live [`AppStateDto`] synchronously without spawning a Tokio blocking task.
    #[must_use]
    pub fn app_state_sync(&self) -> AppStateDto {
        self.settings_snapshot_sync().0
    }

    /// Keep the full configuration local to the settings editor, outside the IPC payload.
    pub fn settings_snapshot_sync(
        &self,
    ) -> (AppStateDto, w2g_core::config_profiles::ConfigDocument) {
        let rev = self.inner.state_rev.load(Ordering::Relaxed);
        let (doc, config_error) = self.inner.config.load_cached();
        let lock_path = self.inner.config.lock_path_default();
        let auth = match self.inner.config.mode {
            RuntimeMode::Live => self.inner.auth.check_cached(),
            #[cfg(feature = "demo")]
            RuntimeMode::Demo(scenario) => crate::demo::auth_status(scenario),
        };
        let local = local_now();
        let now = local.datetime();
        let (sync_anchor, trash_anchor) = self.inner.scheduler.sync_and_anchors(&doc.desktop, now);
        let job_snap = self.inner.jobs.snapshot_for_app_state();
        let db_exists = self.inner.db_path.is_file();

        let schedule = build_schedule_dto(
            &doc.desktop,
            job_snap.run_at_login,
            sync_anchor,
            trash_anchor,
            now,
            local.timestamp(),
        );
        let schedule = with_cleanup_scope(
            schedule,
            config_error.is_none().then_some(&doc.search_trash),
            db_exists,
        );

        let external_lock_holder = if job_snap.holds_process_lock {
            None
        } else {
            let lock = ProcessLock::new(&lock_path);
            if lock.probe() {
                let holder = lock.read_holder();
                if holder.is_empty() {
                    Some("external process".to_owned())
                } else {
                    Some(holder)
                }
            } else {
                None
            }
        };

        let db_version = if db_exists {
            db_version_token(&self.inner.db_path)
        } else {
            "missing".to_owned()
        };

        let live_watch = self.effective_watch_status();
        let app = AppStateDto {
            active_job: job_snap.active_job,
            maintenance_job: job_snap.maintenance_job,
            active_jobs: job_snap.active_jobs,
            last_outcome: job_snap.last_outcome,
            external_lock_holder,
            db_exists,
            db_path: self.inner.db_path.display().to_string(),
            config_path: self.inner.config_path.display().to_string(),
            config_error,
            auth,
            schedule,
            live_watch,
            album_count: self.inner.config.album_count_for_version(&db_version),
            rev,
            db_version,
        };
        (app, doc)
    }
}
