//! Headless maintenance services: cover curation, album covers, sort order, search-and-trash,
//! single-photo actions, and year-sharded album splits.

pub mod album_split;
mod cleanup_provenance;
pub mod cover_picker;
pub mod error;
pub mod photo_actions;
pub mod prune_shells;
pub mod search_trash;
mod search_trash_restore;
pub mod set_covers;
pub mod set_sort_order;

pub use error::MaintError;
