//! Scoped domain error type for headless sync pipeline and maintenance operations.

use crate::maint::MaintError;
use w2g_core::config_profiles::ConfigError;
use w2g_db::error::DbError;
use w2g_gphotos::error::{GPhotosError, RpcError, normalize_auth_error};
use w2g_media::decode::ImageCodecError;
use w2g_media::face_filter::FaceFilterError;
use w2g_weibo::cdn::MediaFetchError;
use w2g_weibo::models::WeiboError;

/// Unified headless sync and maintenance error type preserving fatal auth and abort distinctions.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("Weibo login required: {0}")]
    LoginRequired(String),
    #[error("Google Photos authentication expired: {0}")]
    GoogleAuthExpired(String),
    #[error("Interrupted: {0}")]
    Interrupted(String),
    #[error("Configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("Weibo API error: {0}")]
    Weibo(#[source] WeiboError),
    #[error("Media error: {0}")]
    Media(#[from] MediaFetchError),
    #[error("Face filter error: {0}")]
    FaceFilter(#[from] FaceFilterError),
    #[error("Image codec error: {0}")]
    ImageCodec(#[from] ImageCodecError),
    #[error("Google Photos error: {0}")]
    GPhotos(#[source] GPhotosError),
    #[error("{0}")]
    Maint(#[source] MaintError),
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
    #[error("{0}")]
    Other(String),
}

impl SyncError {
    /// Convert a [`WeiboError`] while preserving login-required and shutdown abort semantics.
    #[must_use]
    pub fn from_weibo(err: WeiboError) -> Self {
        if err.is_aborted() {
            Self::Interrupted(err.to_string())
        } else if err.is_login_required() {
            Self::LoginRequired(err.to_string())
        } else {
            Self::Weibo(err)
        }
    }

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

    /// Return `true` when this error represents an expired Google Photos authentication session.
    #[must_use]
    pub fn is_google_auth_expired(&self) -> bool {
        matches!(self, Self::GoogleAuthExpired(_))
            || matches!(self, Self::GPhotos(err) if err.is_auth_failure())
            || matches!(self, Self::Maint(err) if err.is_google_auth_expired())
    }

    /// Return `true` when this error requires refreshing the Weibo login session.
    #[must_use]
    pub fn is_login_required(&self) -> bool {
        matches!(self, Self::LoginRequired(_))
            || matches!(self, Self::Weibo(err) if err.is_login_required())
    }
}

/// Return `Err(SyncError::GoogleAuthExpired(..))` on confirmed credential expiry, or `Ok(err)` otherwise.
pub(crate) fn split_non_auth_rpc(err: RpcError) -> Result<RpcError, SyncError> {
    let normalized = normalize_auth_error(err);
    if matches!(normalized, RpcError::GoogleAuthExpired { .. }) {
        Err(SyncError::GoogleAuthExpired(normalized.to_string()))
    } else {
        Ok(normalized)
    }
}

impl From<WeiboError> for SyncError {
    fn from(err: WeiboError) -> Self {
        Self::from_weibo(err)
    }
}

impl From<GPhotosError> for SyncError {
    fn from(err: GPhotosError) -> Self {
        Self::from_gphotos(err)
    }
}

impl From<RpcError> for SyncError {
    fn from(err: RpcError) -> Self {
        Self::from_gphotos(GPhotosError::from(err))
    }
}

impl From<MaintError> for SyncError {
    fn from(err: MaintError) -> Self {
        match err {
            MaintError::GoogleAuthExpired(msg) => Self::GoogleAuthExpired(msg),
            MaintError::Interrupted(msg) => Self::Interrupted(msg),
            other => Self::Maint(other),
        }
    }
}
