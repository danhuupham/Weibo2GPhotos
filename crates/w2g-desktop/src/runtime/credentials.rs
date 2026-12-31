use super::DesktopRuntime;
use crate::types::{BackendError, CredentialsUpdateReq, CredentialsUpdateResp};
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, delete_credential_from,
    save_credential_if_unchanged, save_credential_to, snapshot_credential_baseline,
};
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::auth::normalize_gp_auth_data;
use w2g_weibo::qr_login::QrLoginResult;
use w2g_weibo::session::{normalize_weibo_cookie, personal_cookies, personal_login_id};

impl DesktopRuntime {
    /// Validate, normalize, and persist or clear OS keyring credentials synchronously.
    pub fn update_credentials_sync(
        &self,
        req: &CredentialsUpdateReq,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        let _work = self.inner.jobs.begin_inline_work()?;
        let gp_plan = match req.gp_auth_data.as_deref() {
            Some(raw) => Some(normalize_gp_auth_data(raw).map_err(BackendError::bad_request)?),
            None => None,
        };
        let weibo_plan = match req.weibo_cookie.as_deref() {
            Some(raw) => Some(
                normalize_weibo_cookie(raw)
                    .map_err(|e| BackendError::bad_request(e.to_string()))?,
            ),
            None => None,
        };

        let store = self.inner.credentials.as_ref();
        let mut parts: Vec<String> = Vec::new();
        if let Some(gp_opt) = gp_plan {
            if let Some(norm) = gp_opt {
                save_credential_to(store, CredentialKey::GpAuthData, &norm.serialized)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                let target = norm.email.as_deref().map_or_else(
                    || "Google Photos".to_owned(),
                    |e| format!("Google Photos ({e})"),
                );
                if norm.dropped_count > 0 {
                    parts.push(format!(
                        "Saved {target} (stripped {} extra field(s))",
                        norm.dropped_count
                    ));
                } else {
                    parts.push(format!("Saved {target}"));
                }
            } else {
                delete_credential_from(store, CredentialKey::GpAuthData)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                parts.push("Cleared Google Photos credentials from the keyring".to_owned());
            }
        }

        let mut cleared_weibo = false;
        if let Some(weibo_opt) = weibo_plan {
            if let Some(norm) = weibo_opt {
                save_credential_to(store, CredentialKey::WeiboCookie, &norm.serialized)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                let kept = norm.kept_names.join(", ");
                if norm.dropped_count > 0 {
                    parts.push(format!(
                        "Saved Weibo cookie ({kept}; stripped {} non-essential cookie(s))",
                        norm.dropped_count
                    ));
                } else {
                    parts.push(format!("Saved Weibo cookie ({kept})"));
                }
            } else {
                delete_credential_from(store, CredentialKey::WeiboCookie)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                cleared_weibo = true;
            }
        }

        self.inner.auth.invalidate();
        self.inner.watcher.notify_credentials_changed();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        if cleared_weibo {
            parts.push("Cleared Weibo cookie from the keyring".to_owned());
        }
        let summary = if parts.is_empty() {
            "No credential changes".to_owned()
        } else {
            parts.join(" · ")
        };
        Ok(CredentialsUpdateResp {
            auth,
            summary,
            updated_gp_auth: req.gp_auth_data.is_some(),
            updated_weibo_cookie: req.weibo_cookie.is_some(),
        })
    }

    /// Snapshot the current Weibo keyring entry under the shared write lock before starting QR sign-in.
    pub fn snapshot_weibo_credential_baseline(&self) -> Result<CredentialBaseline, BackendError> {
        self.inner.config.require_live()?;
        snapshot_credential_baseline(self.inner.credentials.as_ref(), CredentialKey::WeiboCookie)
            .map_err(|e| BackendError::internal(e.to_string()))
    }

    /// Persist a verified Weibo QR sign-in session to the OS keyring only if the entry still
    /// matches `baseline` under the shared write lock and `stop_event` has not been set.
    pub fn save_weibo_qr_session_sync(
        &self,
        result: &QrLoginResult,
        baseline: &CredentialBaseline,
        stop_event: Option<&StopEvent>,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        let _work = self.inner.jobs.begin_inline_work()?;
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(BackendError::unavailable("Weibo QR sign-in canceled."));
        }
        let store = self.inner.credentials.as_ref();
        let cookies = personal_cookies(&w2g_core::credentials::ResolvedCredential {
            source: w2g_core::credentials::CredentialSource::Keyring,
            value: Some(result.serialized().to_owned()),
        })
        .map_err(|e| BackendError::bad_request(e.to_string()))?;
        match save_credential_if_unchanged(
            store,
            CredentialKey::WeiboCookie,
            baseline,
            result.serialized(),
            stop_event,
        )
        .map_err(|e| BackendError::internal(e.to_string()))?
        {
            ConditionalSaveOutcome::Saved => {}
            ConditionalSaveOutcome::Stale => {
                self.inner.auth.invalidate();
                (self.inner.notify_ui)();
                return Err(BackendError::conflict(
                    "Weibo credentials changed while QR sign-in was in progress. The pending QR sign-in was discarded.",
                ));
            }
            ConditionalSaveOutcome::Canceled => {
                return Err(BackendError::unavailable("Weibo QR sign-in canceled."));
            }
        }
        if let Some(login) = personal_login_id(&cookies) {
            login.set_rejected(false);
        }
        self.inner.auth.invalidate();
        self.inner.watcher.notify_credentials_changed();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        let kept = result.kept_names().join(", ");
        Ok(CredentialsUpdateResp {
            auth,
            summary: format!("Signed in to Weibo via QR ({kept})"),
            updated_gp_auth: false,
            updated_weibo_cookie: true,
        })
    }
}
