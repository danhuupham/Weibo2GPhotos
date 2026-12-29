//! Read-only album diagnostics. No GPUI, credentials, or remote requests.

use std::collections::HashMap;
use std::sync::Arc;
use w2g_studio_core::locale::tr;

use w2g_db::{ReadOnlyDb, queries::UserRow};

use w2g_desktop::runtime::DesktopRuntime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Discovery {
    NotStarted,
    Partial,
    Backfill,
    CatchingUp,
    Complete,
}

impl Discovery {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NotStarted => tr("Not started"),
            Self::Partial => tr("Partial"),
            Self::Backfill => tr("Reading older posts"),
            Self::CatchingUp => tr("Catching up"),
            Self::Complete => tr("Complete"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct AlbumStatus {
    pub(crate) name: String,
    pub(crate) han: Option<String>,
    pub(crate) accounts: Vec<String>,
    pub(crate) uploaded: i64,
    pub(crate) pending: i64,
    pub(crate) posts: i64,
    pub(crate) discovery: Discovery,
    pub(crate) cursor: String,
    pub(crate) last_full_sync: Option<String>,
    pub(crate) covers: (usize, usize),
    pub(crate) overrides: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) rows: Arc<[AlbumStatus]>,
    pub(crate) config_warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedDestination {
    Unbound,
    YearsOnly { shard_count: usize },
    Conflicting,
    Saved { shard_count: usize },
}

pub(crate) trait StatusReader: Send + Sync + 'static {
    fn status(&self) -> Result<Snapshot, String>;
    fn destination(&self, album: &str) -> Result<SavedDestination, String>;
}

impl StatusReader for DesktopRuntime {
    fn status(&self) -> Result<Snapshot, String> {
        let config = self.get_config_sync();
        let mut snapshot = Snapshot {
            config_warning: config.error,
            ..Snapshot::default()
        };
        if config.albums.is_empty() {
            return Ok(snapshot);
        }

        let readable =
            ReadOnlyDb::open_for(self.db_path(), "album-status").map_err(|err| err.to_string())?;
        let uploaded: HashMap<_, _> = readable
            .query_albums()
            .map_err(|err| err.to_string())?
            .into_iter()
            .map(|row| (row.album_name, row.uploaded))
            .collect();
        let users = readable.query_users().map_err(|err| err.to_string())?;
        let by_uid: HashMap<_, _> = users.iter().map(|row| (row.uid.as_str(), row)).collect();
        let mut covers = HashMap::<String, (usize, usize)>::new();
        for target in readable
            .query_cover_targets(None, 0)
            .map_err(|err| err.to_string())?
        {
            let counts = covers.entry(target.album_name).or_default();
            counts.0 += usize::from(target.media_key.is_some());
            counts.1 += 1;
        }

        snapshot.rows = config
            .albums
            .into_iter()
            .map(|album| {
                let found = album
                    .uids
                    .iter()
                    .filter_map(|uid| by_uid.get(uid.as_str()).copied());
                let (pending, posts, discovery, cursor, last_full_sync) =
                    summarize(found, album.uids.len());
                AlbumStatus {
                    uploaded: uploaded.get(&album.name).copied().unwrap_or_default(),
                    covers: covers.get(&album.name).copied().unwrap_or_default(),
                    name: album.name,
                    han: album.han,
                    accounts: album.uids,
                    pending,
                    posts,
                    discovery,
                    cursor,
                    last_full_sync,
                    overrides: album.overrides.has_overrides(),
                }
            })
            .collect();
        Ok(snapshot)
    }

    fn destination(&self, album: &str) -> Result<SavedDestination, String> {
        let db =
            ReadOnlyDb::open_for(self.db_path(), "album-status").map_err(|err| err.to_string())?;
        let Some(binding) = db.run_binding(album).map_err(|err| err.to_string())? else {
            return Ok(SavedDestination::Unbound);
        };
        if binding.ambiguous() {
            return Ok(SavedDestination::Conflicting);
        }
        let shard_count = binding.shards.len();
        Ok(match (binding.primary.is_some(), shard_count) {
            (true, _) => SavedDestination::Saved { shard_count },
            (false, 0) => SavedDestination::Unbound,
            (false, _) => SavedDestination::YearsOnly { shard_count },
        })
    }
}

fn summarize<'a>(
    rows: impl Iterator<Item = &'a UserRow>,
    configured_count: usize,
) -> (i64, i64, Discovery, String, Option<String>) {
    let mut pending = 0;
    let mut posts = 0;
    let mut discovered = true;
    let mut full_sync = true;
    let mut cursors = Vec::new();
    let mut last = None;
    let mut found = 0;
    for row in rows {
        found += 1;
        pending += row.photos_pending;
        posts += row.posts_total;
        full_sync &= row.full_sync_completed != 0;
        discovered &= row.discovery_completed != 0;
        if let Some(value) = row
            .discovery_cursor
            .as_deref()
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            cursors.push(format!("{}:{value}", row.uid));
        }
        if let Some(value) = row
            .full_synced_at
            .as_deref()
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            last = last.max(Some(value));
        }
    }

    let state = if found == 0 {
        Discovery::NotStarted
    } else if found < configured_count {
        Discovery::Partial
    } else if full_sync && pending == 0 {
        Discovery::Complete
    } else if discovered {
        Discovery::CatchingUp
    } else {
        Discovery::Backfill
    };

    (
        pending,
        posts,
        state,
        cursors.join(", "),
        last.map(str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_db::SyncDatabase;

    use super::*;

    #[test]
    fn status_reads_a_configured_vietnamese_album_without_connecting() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("state.sqlite3");
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_owned(),
            tmp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        assert!(runtime.status().unwrap().rows.is_empty());
        assert!(!db_path.exists());

        let db = SyncDatabase::open(&db_path).unwrap();
        let name = "Ảnh Đà Lạt, 2026";
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(name, vec!["1000000001".to_owned()]))
            .unwrap();
        let snap = runtime.status().unwrap();
        assert_eq!(snap.rows.len(), 1);
        assert_eq!(snap.rows[0].name, name);
        assert_eq!(snap.rows[0].uploaded, 0);
        assert_eq!(snap.rows[0].covers, (0, 1));
        assert_eq!(
            runtime.destination(name).unwrap(),
            SavedDestination::Unbound
        );
        db.albums
            .upsert_album_shard(name, 2020, 2021, "saved-year-fixture", false)
            .unwrap();
        assert_eq!(
            runtime.destination(name).unwrap(),
            SavedDestination::YearsOnly { shard_count: 1 },
            "a saved year destination must not disappear when the main slot is empty"
        );
        db.albums
            .set_album_id(name, "saved-offline-fixture")
            .unwrap();
        assert_eq!(
            runtime.destination(name).unwrap(),
            SavedDestination::Saved { shard_count: 1 }
        );
        db.albums
            .set_album_id("Another profile", "saved-year-fixture")
            .unwrap();
        assert_eq!(
            runtime.destination(name).unwrap(),
            SavedDestination::Conflicting,
            "a year destination shared with another primary is unsafe to use"
        );
    }
}
