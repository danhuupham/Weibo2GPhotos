use super::DesktopRuntime;
use crate::types::{BackendError, CredentialsUpdateResp};
use std::path::Path;
use w2g_core::config::resolve_lock_path_with_root;
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, save_credential_if_unchanged,
    snapshot_credential_baseline,
};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbError, ReadOnlyDb};
use w2g_gphotos::auth::extract_gp_auth_email;
use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
use w2g_platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, acquire_run_lock_for_db, resolve_gphotos_maint_lock_path,
};

/// Secret-free summary of the shared OS keyring entry for `GP_AUTH_DATA`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleCredentialSnapshot {
    pub existing_email: Option<String>,
    pub has_existing_value: bool,
    pub prior_history: bool,
}

impl GoogleCredentialSnapshot {
    /// Build a secret-free decision snapshot from a [`CredentialBaseline`].
    #[must_use]
    pub fn from_baseline(baseline: &CredentialBaseline) -> Self {
        Self {
            existing_email: baseline.map_value(extract_gp_auth_email).flatten(),
            has_existing_value: baseline.has_value(),
            prior_history: baseline.revision() > 0,
        }
    }
}

/// Decision controlling whether a verified Google Photos credential may be written to the shared
/// OS keyring without conflicting with active jobs, local library state, or other homes sharing
/// the same OS credential namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoogleAccountDecision {
    /// First-time connection on an untouched OS keyring (`revision == 0`, unset) and clean library.
    ConnectFresh,
    /// Re-authenticating the proven same Google account.
    RefreshSameAccount,
    /// Refused because active jobs/locks are running, or switching to a different/unproven account
    /// cannot be proved safe while the OS credential namespace is shared across homes.
    Blocked(String),
}

#[must_use]
pub fn probe_google_auth_locks_busy(db_path: &Path, app_home: &Path) -> bool {
    ProcessLock::new(resolve_lock_path_with_root(db_path, app_home)).probe()
        || ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(app_home),
            GPHOTOS_MAINT_RESOURCE,
        )
        .probe()
        || crate::foreground::has_running_foreground_service(db_path)
}

fn map_google_auth_lock_err(err: &w2g_platform::lock::LockError) -> String {
    match err {
        w2g_platform::lock::LockError::Contended(_) => {
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned()
        }
        w2g_platform::lock::LockError::Io { .. } => {
            format!(
                "Cannot acquire workspace lock before updating Google Photos credentials: {err}"
            )
        }
    }
}

pub fn acquire_google_auth_write_locks(
    db_path: &Path,
    app_home: &Path,
) -> Result<(ProcessLock, ProcessLock), String> {
    let run_lock =
        acquire_run_lock_for_db(db_path, app_home).map_err(|err| map_google_auth_lock_err(&err))?;
    let mut maint_lock = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(app_home),
        GPHOTOS_MAINT_RESOURCE,
    );
    maint_lock
        .acquire()
        .map_err(|err| map_google_auth_lock_err(&err))?;
    if crate::foreground::has_running_foreground_service(db_path) {
        return Err(
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned(),
        );
    }
    Ok((run_lock, maint_lock))
}

fn inspect_local_google_photos_state(db_path: &Path) -> Result<bool, String> {
    if !db_path.is_file() {
        return Ok(false);
    }
    match ReadOnlyDb::open_for(db_path, "google-auth-check") {
        Ok(db) => db.has_google_photos_account_state().map_err(|err| {
            format!(
                "Cannot inspect local library state before updating Google Photos account: {err}"
            )
        }),
        Err(DbError::NotFound(_)) => Ok(false),
        Err(err) => Err(format!(
            "Cannot inspect local library state before updating Google Photos account: {err}"
        )),
    }
}

#[must_use]
pub fn evaluate_google_account_decision(
    snapshot: &GoogleCredentialSnapshot,
    verified_email: &str,
    db_path: &Path,
    has_active_work: bool,
) -> GoogleAccountDecision {
    if has_active_work {
        return GoogleAccountDecision::Blocked(
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned(),
        );
    }
    if let Some(prev) = snapshot.existing_email.as_deref() {
        if prev.eq_ignore_ascii_case(verified_email) {
            return GoogleAccountDecision::RefreshSameAccount;
        }
        return GoogleAccountDecision::Blocked(format!(
            "Cannot switch Google Photos account from {prev} to {verified_email}: the OS keyring stores one shared GP_AUTH_DATA entry for all libraries under this OS user, so replacing it from any home could corrupt another library or active job using {prev}. Reconnect {prev}, or use a separate OS user account (or mounted credential file on Linux) to isolate a different Google account."
        ));
    }
    if snapshot.has_existing_value {
        return GoogleAccountDecision::Blocked(format!(
            "Cannot prove that {verified_email} matches the existing saved GP_AUTH_DATA entry in the shared OS keyring (account email could not be parsed). Inspect or restore GP_AUTH_DATA manually instead of overwriting it."
        ));
    }
    if snapshot.prior_history {
        return GoogleAccountDecision::Blocked(format!(
            "Cannot prove that {verified_email} matches the previously cleared Google Photos account in the shared OS keyring (another library under this OS user may still hold bindings for the previous account). Restore the original GP_AUTH_DATA manually, or use a separate OS user account to isolate a different Google account."
        ));
    }
    match inspect_local_google_photos_state(db_path) {
        Err(err) => GoogleAccountDecision::Blocked(err),
        Ok(true) => GoogleAccountDecision::Blocked(format!(
            "Cannot prove that {verified_email} matches the account previously used with this library (saved Google Photos bindings, unfinished repair jobs, queued photos, or upload history are present). Restore the original GP_AUTH_DATA manually, or use a separate OS user account to isolate a different Google account."
        )),
        Ok(false) => GoogleAccountDecision::ConnectFresh,
    }
}

impl DesktopRuntime {
    /// Snapshot the current Google Photos keyring entry before starting an Option 1 Embedded Setup
    /// connection.
    pub fn snapshot_google_photos_baseline(&self) -> Result<CredentialBaseline, BackendError> {
        self.inner.config.require_live()?;
        let store = self.inner.credentials.as_ref();
        snapshot_credential_baseline(store, CredentialKey::GpAuthData)
            .map_err(|e| BackendError::internal(e.to_string()))
    }

    /// Evaluate whether `verified_email` may be saved given active jobs, external locks, shared OS
    /// keyring history, and local Google Photos library state.
    #[must_use]
    pub fn evaluate_google_photos_connection(
        &self,
        baseline: &CredentialBaseline,
        verified_email: &str,
    ) -> GoogleAccountDecision {
        let has_active_work = !self
            .inner
            .jobs
            .snapshot_for_app_state()
            .active_jobs
            .is_empty()
            || probe_google_auth_locks_busy(&self.inner.db_path, &self.inner.app_home);
        let snapshot = GoogleCredentialSnapshot::from_baseline(baseline);
        evaluate_google_account_decision(
            &snapshot,
            verified_email,
            &self.inner.db_path,
            has_active_work,
        )
    }

    /// Persist a verified Google Photos Embedded Setup credential to the OS keyring only if
    /// active jobs/locks are idle, shared-keyring and library-state guards allow the save,
    /// `baseline` still matches under the shared write lock, and `stop_event` has not fired.
    pub fn save_google_photos_connection_sync(
        &self,
        verified: &VerifiedGooglePhotosAuth,
        baseline: &CredentialBaseline,
        stop_event: Option<&StopEvent>,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(BackendError::unavailable(
                "Google Photos connection canceled.",
            ));
        }
        if !self
            .inner
            .jobs
            .snapshot_for_app_state()
            .active_jobs
            .is_empty()
        {
            return Err(BackendError::conflict(
                "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials.",
            ));
        }
        let _write_locks =
            acquire_google_auth_write_locks(&self.inner.db_path, &self.inner.app_home)
                .map_err(BackendError::conflict)?;
        let snapshot = GoogleCredentialSnapshot::from_baseline(baseline);
        if let GoogleAccountDecision::Blocked(reason) = evaluate_google_account_decision(
            &snapshot,
            verified.email(),
            &self.inner.db_path,
            false,
        ) {
            return Err(BackendError::conflict(reason));
        }
        let store = self.inner.credentials.as_ref();
        match save_credential_if_unchanged(
            store,
            CredentialKey::GpAuthData,
            baseline,
            verified.serialized(),
            stop_event,
        )
        .map_err(|e| BackendError::internal(e.to_string()))?
        {
            ConditionalSaveOutcome::Saved => {}
            ConditionalSaveOutcome::Stale => {
                self.inner.auth.invalidate();
                (self.inner.notify_ui)();
                return Err(BackendError::conflict(
                    "Google Photos credentials changed while connection was in progress. The pending connection was discarded.",
                ));
            }
            ConditionalSaveOutcome::Canceled => {
                return Err(BackendError::unavailable(
                    "Google Photos connection canceled.",
                ));
            }
        }
        CredentialKey::GpAuthData
            .login_id(verified.serialized())
            .set_rejected(false);
        self.inner.auth.invalidate();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        Ok(CredentialsUpdateResp {
            auth,
            summary: format!("Connected Google Photos ({})", verified.email()),
            updated_gp_auth: true,
            updated_weibo_cookie: false,
        })
    }
}
