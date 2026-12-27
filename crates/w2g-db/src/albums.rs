//! Album registry, 1-UID-per-album CRUD, and album pHash queries over SQLite tables.

mod bindings;
mod crud;
mod phash;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::core::DbHandle;

pub(crate) use bindings::conflicting_album_binding_tx;
#[cfg(any(test, feature = "demo"))]
pub(crate) use crud::upsert_album_entry_tx;
pub(crate) use crud::{
    album_num_for_name_tx, album_uploaded_count_tx, ensure_runtime_album_for_uids_tx,
    list_configured_albums_tx, uid_to_album_map_tx,
};

#[derive(Debug, Default)]
struct YearCountCache {
    version: (u64, i64),
    by_album: HashMap<u32, HashMap<i32, usize>>,
}

/// Persistence for albums, configured UID assignments, sort/cover markers, and album pHash seeds.
#[derive(Debug, Clone)]
pub struct AlbumsStore {
    handle: Arc<DbHandle>,
    year_count_cache: Arc<Mutex<YearCountCache>>,
}

impl AlbumsStore {
    pub(crate) fn new(handle: Arc<DbHandle>) -> Self {
        Self {
            handle,
            year_count_cache: Arc::default(),
        }
    }
}
