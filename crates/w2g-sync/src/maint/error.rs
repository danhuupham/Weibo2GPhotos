//! Scoped domain error type for headless maintenance, cover curation, and album-sharding operations.

use w2g_db::error::DbError;
use w2g_gphotos::error::{GPhotosError, RpcError, normalize_auth_error};
use w2g_media::decode::ImageCodecError;
use w2g_weibo::cdn::MediaFetchError;

/// Unified headless maintenance error type preserving fatal Google auth and abort distinctions.
#[derive(Debug, thiserror::Error)]
pub enum MaintError {
    #[error("Google Photos authentication expired: {0}")]
    GoogleAuthExpired(String),
    #[error("Interrupted: {0}")]
    Interrupted(String),
    /// An authorized scheduled cleanup was stopped before its first scan or mutation.
    #[error("Scheduled cleanup stopped before scanning; no changes were made.")]
    ScheduledCleanupStoppedBeforeScan,
    #[error("Restore stopped before applying; no photos were restored.")]
    RestoreStoppedBeforeApply,
    #[error("{0} stopped before applying; no changes were made.")]
    StoppedBeforeApply(&'static str),
    #[error("Restore stopped; {persisted} database row(s) already restored.")]
    RestoreApplyInterrupted { persisted: usize },
    #[error(
        "{action} did not finish ({applied} changes confirmed locally). {source} Review the current scope before retrying."
    )]
    ApplyIncomplete {
        action: &'static str,
        applied: usize,
        #[source]
        source: Box<Self>,
    },
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("Media error: {0}")]
    Media(#[from] MediaFetchError),
    #[error("Image codec error: {0}")]
    ImageCodec(#[from] ImageCodecError),
    #[error("Google Photos error: {0}")]
    GPhotos(#[source] GPhotosError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Clock error: {0}")]
    Clock(#[from] std::time::SystemTimeError),
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Validation(String),
    #[error(
        "{0} Earlier changes may have applied. Run a fresh read-only preview without --apply before retrying."
    )]
    ShardApply(#[source] Box<Self>),
    #[error("{0}")]
    Other(String),
}

impl MaintError {
    /// Convert a Google Photos error while normalizing expired Google authentication.
    #[must_use]
    pub fn from_gphotos(err: impl Into<GPhotosError>) -> Self {
        let err = err.into();
        if err.is_auth_failure() {
            Self::GoogleAuthExpired(err.to_string())
        } else {
            Self::GPhotos(err)
        }
    }

    /// Preserve the original cause and the number confirmed before an apply became incomplete.
    #[must_use]
    pub fn incomplete_apply(self, action: &'static str, applied: usize) -> Self {
        Self::ApplyIncomplete {
            action,
            applied,
            source: Box::new(self),
        }
    }

    /// Return `true` when this error represents an expired Google Photos authentication session.
    #[must_use]
    pub fn is_google_auth_expired(&self) -> bool {
        matches!(self, Self::GoogleAuthExpired(_))
            || matches!(self, Self::GPhotos(err) if err.is_auth_failure())
            || matches!(self, Self::ShardApply(err) | Self::ApplyIncomplete { source: err, .. }
                if err.is_google_auth_expired())
    }
}

/// Return `Err(MaintError::GoogleAuthExpired(..))` on confirmed credential expiry, or `Ok(err)` otherwise.
pub(crate) fn split_non_auth_rpc(err: RpcError) -> Result<RpcError, MaintError> {
    let normalized = normalize_auth_error(err);
    if matches!(normalized, RpcError::GoogleAuthExpired { .. }) {
        Err(MaintError::GoogleAuthExpired(normalized.to_string()))
    } else {
        Ok(normalized)
    }
}

impl From<GPhotosError> for MaintError {
    fn from(err: GPhotosError) -> Self {
        Self::from_gphotos(err)
    }
}

impl From<RpcError> for MaintError {
    fn from(err: RpcError) -> Self {
        Self::from_gphotos(GPhotosError::from(err))
    }
}
