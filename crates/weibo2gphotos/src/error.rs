//! Top-level application error type wrapping [`w2g_sync::SyncError`] and host-crate errors.

/// Unified CLI and host application error type.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Sync(#[from] w2g_sync::SyncError),
    #[error("{0}")]
    Maint(#[from] w2g_sync::maint::MaintError),
    #[error("Configuration error: {0}")]
    Config(#[from] w2g_core::config_profiles::ConfigError),
    #[error("{0}")]
    Credentials(#[from] w2g_core::credentials::CredentialError),
    #[error("{0}")]
    InvalidInput(String),
    #[error("Database error: {0}")]
    PhotoNotFound(String),
    #[error("Lock error: {0}")]
    Lock(#[from] w2g_platform::lock::LockError),
    #[error("Desktop IPC error: {0}")]
    Ipc(#[from] w2g_desktop::ipc::IpcError),
    #[error("Cover error: {0}")]
    Cover(#[from] w2g_sync::maint::cover_picker::CoverError),
    #[error("Sino-Vietnamese lookup error: {0}")]
    SinoVietnamese(#[from] w2g_desktop::services::sino_vietnamese::SinoVietnameseError),
    #[error("Database error: {0}")]
    Db(#[from] w2g_db::error::DbError),
    #[error("Weibo API error: {0}")]
    Weibo(#[from] w2g_weibo::models::WeiboError),
    #[error("Google Photos error: {0}")]
    GPhotos(#[from] w2g_gphotos::error::RpcError),
    #[error("Media error: {0}")]
    Media(#[from] w2g_weibo::cdn::MediaFetchError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Image preview error: {0}")]
    PreviewCdn(#[from] w2g_core::net::sina_cdn::CdnError),
    #[error("TOON error: {0}")]
    Toon(#[from] toon_format::ToonError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl AppError {
    /// Stable codes for typed errors that agents can distinguish without parsing prose.
    /// Keep separate command-specific reports unchanged; a code never authorizes a retry.
    pub(crate) fn agent_code(&self) -> Option<&'static str> {
        use w2g_db::error::DbError;
        use w2g_sync::SyncError;
        use w2g_sync::maint::MaintError;

        match self {
            Self::Db(error)
            | Self::Sync(SyncError::Db(error))
            | Self::Maint(MaintError::Db(error)) => Some(match error {
                DbError::NotFound(_) => "database_not_found",
                DbError::RecordNotFound(_) => "record_not_found",
                DbError::InvalidInput(_) => "invalid_input",
                _ => "database_error",
            }),
            Self::PhotoNotFound(_) => Some("photo_not_found"),
            Self::InvalidInput(_) | Self::Sync(SyncError::InvalidInput(_)) => Some("invalid_input"),
            _ => None,
        }
    }
}
