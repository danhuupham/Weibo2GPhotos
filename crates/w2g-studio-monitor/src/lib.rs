//! GPUI Studio monitoring workspaces: Dashboard, Album Status, Run History,
//! Failure Issues, and Activity job presentation helpers.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

pub mod activity;
pub mod album_status;
pub mod dashboard;
mod entrance;
pub mod history;
pub mod issues;
#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

pub use album_status::AlbumStatusPane;
pub use dashboard::DashboardPane;
pub use history::HistoryPane;
pub use issues::IssuesPane;
