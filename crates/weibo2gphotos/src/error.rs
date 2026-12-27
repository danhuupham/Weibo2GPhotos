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
    #[error("Lock error: {0}")]
    Lock(#[from] w2g_platform::lock::LockError),
    #[error("{0}")]
    StartupUpgrade(#[from] w2g_desktop::app_ops::StartupUpgradeError),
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
