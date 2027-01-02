//! Job admission around an explicit, confirmed Studio update handoff.

use super::DesktopRuntime;
use crate::types::BackendError;
use std::path::Path;
use w2g_platform::lock::{LockError, ProcessLock, acquire_run_and_maint_locks};

/// Dropping a reservation reopens admission; committing one requests orderly shutdown.
/// The native helper must hold the workspace locks before committing.
#[must_use]
pub struct UpdateRestartReservation {
    runtime: DesktopRuntime,
    committed: bool,
}

impl UpdateRestartReservation {
    /// Latch job admission closed until the old Studio exits.
    pub fn request_quit(mut self) {
        self.committed = true;
        self.runtime.request_quit();
    }
}

impl Drop for UpdateRestartReservation {
    fn drop(&mut self) {
        if !self.committed {
            self.runtime.inner.jobs.cancel_update_restart();
        }
    }
}

impl DesktopRuntime {
    /// Use the caller's resolved workspace, not the executable's directory.
    #[cfg(windows)]
    pub(crate) fn update_home(&self) -> &Path {
        &self.inner.app_home
    }

    /// Refuse active jobs, including read-only jobs, without ever stopping one.
    pub fn reserve_update_restart(&self) -> Result<UpdateRestartReservation, BackendError> {
        self.inner.config.require_live()?;
        if self.agent_notes_pending() {
            return Err(BackendError::conflict(
                "Save or discard your Agent instructions before restarting Studio.",
            ));
        }
        self.inner.jobs.reserve_update_restart()?;
        Ok(UpdateRestartReservation {
            runtime: self.clone(),
            committed: false,
        })
    }
}

/// Owned by the helper, not the parent, so a process exit never opens a lock gap.
/// Declaration order drops maintenance before run, reversing acquisition.
#[must_use]
pub struct UpdateWorkspaceLocks {
    _maint: ProcessLock,
    _run: ProcessLock,
}

/// Acquire before the helper signals readiness; keep through replacement and startup.
/// Studio's instance lock remains with the old/new Studio processes, never the helper.
pub fn acquire_update_workspace_locks(
    db_path: &Path,
    app_home: &Path,
) -> Result<UpdateWorkspaceLocks, LockError> {
    let (run, maint) = acquire_run_and_maint_locks(db_path, app_home)?;
    if crate::foreground::has_running_foreground_service(db_path) {
        return Err(LockError::Contended(
            "Stop the foreground scheduler or Live Feed Watch before updating.".to_owned(),
        ));
    }
    Ok(UpdateWorkspaceLocks {
        _maint: maint,
        _run: run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreground::{ForegroundMode, lock_foreground_app};
    use crate::runtime::tests::test_runtime_with_store;
    use crate::types::{BackendErrorKind, CredentialsUpdateReq, GeneralUpdateReq, JobStartReq};
    use std::sync::Arc;
    use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};
    use w2g_platform::lock::{
        GPHOTOS_MAINT_RESOURCE, acquire_run_lock_for_db, resolve_gphotos_maint_lock_path,
    };

    #[test]
    fn abandoned_handoff_reopens_admission_but_requested_restart_does_not() {
        let home = tempfile::tempdir().unwrap();
        let credentials = Arc::new(MemoryCredentialStore::default());
        credentials
            .set(CredentialKey::WeiboCookie, "synthetic sentinel")
            .unwrap();
        let runtime = test_runtime_with_store(home.path(), &credentials);
        let first = runtime.reserve_update_restart().unwrap();
        assert!(runtime.reserve_update_restart().is_err());
        assert_eq!(
            runtime
                .start_job_sync(JobStartReq::CheckDb)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert_eq!(
            runtime
                .update_credentials_sync(&CredentialsUpdateReq {
                    weibo_cookie: Some(String::new()),
                    ..Default::default()
                })
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert_eq!(
            credentials
                .get(CredentialKey::WeiboCookie)
                .unwrap()
                .as_deref(),
            Some("synthetic sentinel")
        );
        assert_eq!(
            runtime
                .update_general_sync(GeneralUpdateReq {
                    close_to_tray: Some(true),
                    ..Default::default()
                })
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert!(!home.path().join("config.toml").exists());
        drop(first);
        assert!(!runtime.quit_requested());
        let retry = runtime.reserve_update_restart().unwrap();
        retry.request_quit();
        assert!(runtime.quit_requested());
        assert!(runtime.reserve_update_restart().is_err());
        assert_eq!(
            runtime
                .start_job_sync(JobStartReq::CheckDb)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert!(!runtime.db_path().exists());
    }

    #[test]
    fn helper_reservation_excludes_both_resources_and_unwinds_any_partial_failure() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-home");
        let db = root.path().join("other-workspace").join("unopened.sqlite3");
        let make_maint = || {
            ProcessLock::for_resource(
                resolve_gphotos_maint_lock_path(&home),
                GPHOTOS_MAINT_RESOURCE,
            )
        };
        let run = acquire_run_lock_for_db(&db, &home).unwrap();
        assert!(acquire_update_workspace_locks(&db, &home).is_err());
        assert!(!make_maint().probe());
        drop(run);
        let mut maint = make_maint();
        maint.acquire().unwrap();
        assert!(acquire_update_workspace_locks(&db, &home).is_err());
        assert!(acquire_run_lock_for_db(&db, &home).is_ok());
        drop(maint);
        let service = lock_foreground_app(&db, ForegroundMode::Watch).unwrap();
        assert!(acquire_update_workspace_locks(&db, &home).is_err());
        assert!(acquire_run_lock_for_db(&db, &home).is_ok());
        assert!(!make_maint().probe());
        drop(service);
        let reservation = acquire_update_workspace_locks(&db, &home).unwrap();
        assert!(acquire_run_lock_for_db(&db, &home).is_err());
        assert!(make_maint().acquire().is_err());
        drop(reservation);
        assert!(acquire_run_lock_for_db(&db, &home).is_ok());
        assert!(!make_maint().probe());
        assert!(!db.exists());
    }
}
