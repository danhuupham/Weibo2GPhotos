//! GPUI Studio monitoring workspaces: Dashboard, Album Status, Run History,
//! Failure Issues, and Activity job presentation helpers.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

pub mod activity;
pub mod album_status;
pub mod dashboard;
pub mod history;
pub mod issues;

pub use album_status::AlbumStatusPane;
pub use dashboard::DashboardPane;
pub use history::HistoryPane;
pub use issues::IssuesPane;
