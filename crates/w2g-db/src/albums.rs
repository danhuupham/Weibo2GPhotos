//! Album registry, 1-UID-per-album CRUD, and album pHash queries over SQLite tables.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, params};
use w2g_core::config_profiles::{AlbumEntry, normalize_uids, validate_album_entry};
use w2g_core::constants::DEFAULT_ASPECT_RATIOS;
use w2g_core::text::vietnamese_sort_key;

use crate::album_covers::{
    CoverRemapStats, PRIMARY_START_YEAR, clear_applied_state_tx, delete_album_covers_tx,
    get_cover_tx, has_album_covers_tx, list_covers_tx, mark_applied_tx, mark_failed_tx,
    pinned_cover_matches_tx, put_cover_tx, remove_cover_tx, resolve_photo_cover_slot_tx,
};
use crate::album_shards::{
    attachment_history_tx, backfill_uploaded_media_keys_tx, count_album_uploaded_years_tx,
    count_primary_uploaded_tx, get_album_shards_tx, has_album_shards_tx,
    list_album_uploaded_items_tx, mark_album_shard_sorted_tx, replace_album_shards_and_primary_tx,
    resolve_shard_cover_target_tx, unsorted_album_shards_tx, upsert_album_shard_tx,
};
use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::{
    AlbumCoverRecord, AlbumShardRecord, AlbumUploadedItem, CoverSlotKey, UploadedPhotoMatch,
};
use crate::rows::{
    ALBUM_COLUMNS, StoredAlbum, StoredUser, USER_COLUMNS, album_from_row, get_album_by_num,
    get_photo, get_post, get_user, insert_album, insert_user, query_one, user_from_row,
};
use crate::schema::text_to_phash;
use crate::tx_mutations::allocate_album_num;
use crate::values::now_utc_sql;

fn default_aspect_ratios() -> Vec<String> {
    DEFAULT_ASPECT_RATIOS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

pub(crate) fn album_num_for_name_tx(conn: &Connection, name: &str) -> Result<Option<u32>, DbError> {
    query_one(
        conn,
        "SELECT album_num FROM albums WHERE name = ?1",
        params![name],
        |row| Ok(row.get::<_, u32>(0)?),
    )
}

pub(crate) fn conflicting_album_binding_tx(
    conn: &Connection,
    album_id: &str,
    expected: Option<(&str, Option<i32>)>,
) -> Result<Option<String>, DbError> {
    let (album, shard_start) = expected.unzip();
    query_one(
        conn,
        "SELECT owner FROM (
            SELECT name AS owner, name, NULL AS start_year FROM albums WHERE album_id = ?1
            UNION ALL
            SELECT printf('%s (shard starting in %d)', COALESCE(a.name,
                printf('album #%d', s.album_num)), s.start_year) AS owner, a.name, s.start_year
            FROM album_shards s LEFT JOIN albums a USING (album_num) WHERE s.album_id = ?1
        ) WHERE ?1 <> '' AND NOT (name IS ?2 AND start_year IS ?3 AND ?2 IS NOT NULL)
        ORDER BY owner LIMIT 1",
        params![album_id, album, shard_start.flatten()],
        |row| Ok(row.get::<_, String>(0)?),
    )
}

pub(crate) fn list_configured_albums_tx(conn: &Connection) -> Result<Vec<AlbumEntry>, DbError> {
    let sql = format!("SELECT {ALBUM_COLUMNS} FROM albums WHERE configured = 1 ORDER BY album_num");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(album_from_row(row)?.to_album_entry());
    }
    out.sort_by_key(|album| vietnamese_sort_key(&album.name));
    Ok(out)
}

pub(crate) fn uid_to_album_map_tx(conn: &Connection) -> Result<BTreeMap<String, String>, DbError> {
    let mut stmt =
        conn.prepare("SELECT name, uids FROM albums WHERE configured = 1 ORDER BY album_num")?;
    let mut rows = stmt.query([])?;
    let mut map = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let uids_text: String = row.get(1)?;
        let uids: Vec<String> = serde_json::from_str(&uids_text)
            .map_err(|e| DbError::Corrupt(format!("bad albums.uids json: {e}")))?;
        for uid in uids {
            map.entry(uid).or_insert_with(|| name.clone());
        }
    }
    Ok(map)
}

pub(crate) fn album_uploaded_count_tx(conn: &Connection, name: &str) -> Result<i64, DbError> {
    let Some(album_num) = album_num_for_name_tx(conn, name)? else {
        return Ok(0);
    };
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos p JOIN users u ON u.uid = p.uid \
         WHERE u.album_num = ?1 AND p.status = 'uploaded'",
        params![i64::from(album_num)],
        |row| row.get(0),
    )?;
    Ok(count)
}

fn ensure_no_configured_uid_conflict(
    conn: &Connection,
    target_album_num: Option<u32>,
    uids: &[String],
) -> Result<(), DbError> {
    for uid in uids {
        if let Some(user) = get_user(conn, uid)?
            && let Some(owner_num) = user.album_num
            && Some(owner_num) != target_album_num
            && let Some(owner_alb) = get_album_by_num(conn, owner_num)?
            && owner_alb.configured
            && owner_alb.uids.iter().any(|u| u == uid)
        {
            return Err(DbError::InvalidInput(format!(
                "Weibo UID '{uid}' already belongs to configured album '{}'.",
                owner_alb.name
            )));
        }
    }
    Ok(())
}

fn user_is_empty_placeholder(
    conn: &Connection,
    uid: &str,
    user: &StoredUser,
) -> Result<bool, DbError> {
    let clean_fields = user.screen_name.is_none()
        && !user.full_sync_completed
        && !user.discovery_completed
        && user.discovery_cursor.is_none()
        && user.batches_synced == 0
        && user.last_checked_ts.is_none()
        && user.empty_streak == 0
        && user.full_synced_at.is_none();
    if !clean_fields {
        return Ok(false);
    }
    let has_post: i64 = conn.query_row(
        "SELECT COUNT(*) FROM posts WHERE uid = ?1",
        params![uid],
        |row| row.get(0),
    )?;
    if has_post > 0 {
        return Ok(false);
    }
    let has_photo: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE uid = ?1",
        params![uid],
        |row| row.get(0),
    )?;
    Ok(has_photo == 0)
}

fn clear_dropped_uid_ranks(
    conn: &Connection,
    album_num: u32,
    prev_uids: &[String],
    next_uids: &[String],
    now: &str,
) -> Result<(), DbError> {
    let next_uid_set: HashSet<&str> = next_uids.iter().map(String::as_str).collect();
    for removed_uid in prev_uids {
        if next_uid_set.contains(removed_uid.as_str()) {
            continue;
        }
        if let Some(mut u) = get_user(conn, removed_uid)?
            && u.album_num == Some(album_num)
        {
            if user_is_empty_placeholder(conn, removed_uid, &u)? {
                conn.execute("DELETE FROM users WHERE uid = ?1", params![removed_uid])?;
                continue;
            }
            u.uid_rank = u16::MAX;
            u.updated_at.clone_from(&now.to_owned());
            insert_user(conn, removed_uid, &u)?;
        }
    }
    Ok(())
}

fn assign_configured_uids(
    conn: &Connection,
    album_num: u32,
    uids: &[String],
    now: &str,
) -> Result<(), DbError> {
    for (idx, uid) in uids.iter().enumerate() {
        let rank = u16::try_from(idx).unwrap_or(u16::MAX - 1);
        let mut user = get_user(conn, uid)?.unwrap_or_else(|| StoredUser::new_with_now(now));
        user.album_num = Some(album_num);
        user.uid_rank = rank;
        user.updated_at.clone_from(&now.to_owned());
        insert_user(conn, uid, &user)?;
    }
    Ok(())
}

pub(crate) fn upsert_album_entry_tx(
    conn: &Connection,
    rename_from: Option<&str>,
    entry: &AlbumEntry,
) -> Result<AlbumEntry, DbError> {
    let default_ratios = default_aspect_ratios();
    let (normalized, _) = validate_album_entry(entry, &default_ratios)
        .map_err(|e| DbError::InvalidInput(e.to_string()))?;
    let prev_name = rename_from.map(str::trim).filter(|s| !s.is_empty());
    let is_rename = prev_name.is_some_and(|old| old != normalized.name);

    let existing_num = if let Some(old_name) = prev_name.filter(|_| is_rename) {
        let Some(old_num) = album_num_for_name_tx(conn, old_name)? else {
            return Err(DbError::InvalidInput(format!(
                "Album '{old_name}' not found."
            )));
        };
        if let Some(conflict) = album_num_for_name_tx(conn, &normalized.name)?
            && conflict != old_num
        {
            return Err(DbError::InvalidInput(format!(
                "Cannot rename '{old_name}' to '{}': an album named '{}' already exists.",
                normalized.name, normalized.name
            )));
        }
        Some(old_num)
    } else {
        album_num_for_name_tx(conn, &normalized.name)?
    };

    ensure_no_configured_uid_conflict(conn, existing_num, &normalized.uids)?;

    let album_num = match existing_num {
        Some(num) => num,
        None => allocate_album_num(conn)?,
    };

    let now = now_utc_sql();
    let prev_stored = match existing_num {
        Some(num) => get_album_by_num(conn, num)?,
        None => None,
    };

    if let Some(ref old_alb) = prev_stored {
        clear_dropped_uid_ranks(conn, album_num, &old_alb.uids, &normalized.uids, &now)?;
    }

    let next_stored = match prev_stored {
        Some(mut prev) => {
            prev.name.clone_from(&normalized.name);
            prev.han.clone_from(&normalized.han);
            prev.uids.clone_from(&normalized.uids);
            prev.overrides.clone_from(&normalized.overrides);
            prev.configured = true;
            prev.updated_at.clone_from(&now);
            prev
        }
        None => StoredAlbum {
            name: normalized.name.clone(),
            han: normalized.han.clone(),
            uids: normalized.uids.clone(),
            overrides: normalized.overrides.clone(),
            configured: true,
            album_id: String::new(),
            cover_pid: None,
            cover_score: 0.0,
            cover_synced: false,
            sort_synced: false,
            created_at: now.clone(),
            updated_at: now.clone(),
        },
    };
    insert_album(conn, album_num, &next_stored)?;
    assign_configured_uids(conn, album_num, &normalized.uids, &now)?;
    Ok(normalized)
}

pub(crate) fn ensure_runtime_album_for_uids_tx(
    conn: &Connection,
    album_name: &str,
    uids: &[String],
) -> Result<u32, DbError> {
    let target_name = album_name.trim();
    if target_name.is_empty() {
        return Err(DbError::InvalidInput(
            "Album name must be a non-empty string.".to_owned(),
        ));
    }
    let normalized_uids = normalize_uids(uids).map_err(|e| DbError::InvalidInput(e.to_string()))?;

    let existing_num = album_num_for_name_tx(conn, target_name)?;
    ensure_no_configured_uid_conflict(conn, existing_num, &normalized_uids)?;

    let now = now_utc_sql();
    let album_num = if let Some(num) = existing_num {
        num
    } else {
        let num = allocate_album_num(conn)?;
        let alb = StoredAlbum::new_unconfigured(target_name, "", &now);
        insert_album(conn, num, &alb)?;
        num
    };

    for uid in normalized_uids {
        let (mut user, prev_album_num) = match get_user(conn, &uid)? {
            Some(u) => {
                let prev_num = u.album_num;
                (u, prev_num)
            }
            None => (StoredUser::new_with_now(&now), None),
        };
        if prev_album_num != Some(album_num) {
            user.album_num = Some(album_num);
            user.uid_rank = u16::MAX;
            user.updated_at.clone_from(&now);
            insert_user(conn, &uid, &user)?;
        }
    }
    Ok(album_num)
}

fn collect_deletable_placeholder_uids(
    conn: &Connection,
    album_num: u32,
    alb: &StoredAlbum,
) -> Result<Option<Vec<String>>, DbError> {
    if !alb.album_id.is_empty()
        || has_album_covers_tx(conn, album_num)?
        || has_album_shards_tx(conn, album_num)?
    {
        return Ok(None);
    }
    let has_photo: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos p JOIN users u ON u.uid = p.uid WHERE u.album_num = ?1",
        params![i64::from(album_num)],
        |row| row.get(0),
    )?;
    if has_photo > 0 {
        return Ok(None);
    }
    let has_pending: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos p JOIN users u ON u.uid = p.uid \
         WHERE u.album_num = ?1 AND p.status = 'pending'",
        params![i64::from(album_num)],
        |row| row.get(0),
    )?;
    if has_pending > 0 {
        return Ok(None);
    }
    let sql =
        format!("SELECT {USER_COLUMNS} FROM users WHERE album_num = ?1 ORDER BY uid_rank, uid");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![i64::from(album_num)])?;
    let mut placeholders = Vec::new();
    while let Some(row) = rows.next()? {
        let uid: String = row.get(0)?;
        let u = user_from_row(row)?;
        if !user_is_empty_placeholder(conn, &uid, &u)? {
            return Ok(None);
        }
        placeholders.push(uid);
    }
    Ok(Some(placeholders))
}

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

    /// List all configured albums sorted by name with Vietnamese collation.
    pub fn list_configured_albums(&self) -> Result<Vec<AlbumEntry>, DbError> {
        self.handle.with_read(list_configured_albums_tx)
    }

    /// Return deterministic `uid -> album_name` mapping across all configured albums.
    pub fn uid_to_album_map(&self) -> Result<BTreeMap<String, String>, DbError> {
        self.handle.with_read(uid_to_album_map_tx)
    }

    /// Return the album that owns `uid`, including an unconfigured runtime album.
    pub fn album_name_for_uid(&self, uid: &str) -> Result<Option<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.name FROM users u JOIN albums a ON a.album_num = u.album_num \
                 WHERE u.uid = ?1",
            )?;
            let mut rows = stmt.query(params![uid])?;
            let name = rows.next()?.map(|row| row.get(0)).transpose()?;
            Ok(name)
        })
    }

    /// Resolve the current album name for an `album_num` (repair jobs store the
    /// name at enqueue time; renames since then must not strand the job).
    pub fn album_name_for_num(&self, album_num: u32) -> Result<Option<String>, DbError> {
        self.handle.with_read(|conn| {
            query_one(
                conn,
                "SELECT name FROM albums WHERE album_num = ?1",
                params![i64::from(album_num)],
                |row| Ok(row.get(0)?),
            )
        })
    }

    /// Resolve `album_num` for an album name.
    pub fn album_num_for_name(&self, name: &str) -> Result<Option<u32>, DbError> {
        self.handle
            .with_read(|conn| album_num_for_name_tx(conn, name))
    }

    /// Count uploaded photos across all UIDs assigned to `name`.
    pub fn album_uploaded_count(&self, name: &str) -> Result<i64, DbError> {
        self.handle
            .with_read(|conn| album_uploaded_count_tx(conn, name))
    }

    /// Create a configured profile without adopting or overwriting an existing album.
    pub fn create_album_entry(&self, entry: &AlbumEntry) -> Result<AlbumEntry, DbError> {
        self.handle.with_write(|conn| {
            let title = entry.name.trim();
            if album_num_for_name_tx(conn, title)?.is_some() {
                return Err(DbError::InvalidInput(format!(
                    "Album '{title}' already exists. Choose a different title, or select the existing profile in the roster if it is listed."
                )));
            }
            upsert_album_entry_tx(conn, None, entry)
        })
    }

    /// Create, update, or O(1)-rename a configured album entry atomically.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "preserves owned AlbumEntry public signature"
    )]
    pub fn upsert_album_entry(
        &self,
        rename_from: Option<&str>,
        entry: AlbumEntry,
    ) -> Result<AlbumEntry, DbError> {
        self.handle
            .with_write(|conn| upsert_album_entry_tx(conn, rename_from, &entry))
    }

    /// Create, update, or rename an album entry while preserving its existing overrides and optional `han`.
    pub fn upsert_album_preserving_metadata(
        &self,
        rename_from: Option<&str>,
        name: &str,
        han: Option<&str>,
        uids: Vec<String>,
    ) -> Result<AlbumEntry, DbError> {
        self.handle.with_write(|conn| {
            let prev_name = rename_from.map(str::trim).filter(|s| !s.is_empty());
            let lookup_name = prev_name.unwrap_or_else(|| name.trim());
            let existing = match album_num_for_name_tx(conn, lookup_name)? {
                Some(num) => get_album_by_num(conn, num)?,
                None => None,
            };

            let resolved_han = match han {
                Some(h) => Some(h.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                None => existing.as_ref().and_then(|e| e.han.clone()),
            };
            let entry = AlbumEntry {
                name: name.to_owned(),
                han: resolved_han,
                uids,
                overrides: existing.map_or_default(|e| e.overrides),
            };
            upsert_album_entry_tx(conn, prev_name, &entry)
        })
    }

    /// Remove a configured album by name.
    ///
    /// Deletes the album row if zero users/photos reference `album_num`; otherwise marks
    /// `configured = false`, clears `uids`, and sets former UIDs' `uid_rank = u16::MAX` (keeping `album_num`).
    pub fn remove_configured_album(&self, name: &str) -> Result<bool, DbError> {
        let target = name.trim();
        if target.is_empty() {
            return Ok(false);
        }
        self.handle.with_write(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, target)? else {
                return Ok(false);
            };
            let Some(mut alb) = get_album_by_num(conn, album_num)? else {
                return Ok(false);
            };
            if !alb.configured {
                return Ok(false);
            }

            if let Some(placeholder_uids) =
                collect_deletable_placeholder_uids(conn, album_num, &alb)?
            {
                for uid in placeholder_uids {
                    conn.execute("DELETE FROM users WHERE uid = ?1", params![uid])?;
                }
                let _ = delete_album_covers_tx(conn, album_num)?;
                conn.execute(
                    "DELETE FROM albums WHERE album_num = ?1",
                    params![i64::from(album_num)],
                )?;
                return Ok(true);
            }

            let now = now_utc_sql();
            for uid in &alb.uids {
                if let Some(mut u) = get_user(conn, uid)?
                    && u.album_num == Some(album_num)
                {
                    u.uid_rank = u16::MAX;
                    u.updated_at.clone_from(&now);
                    insert_user(conn, uid, &u)?;
                }
            }
            alb.configured = false;
            alb.uids.clear();
            alb.updated_at = now;
            insert_album(conn, album_num, &alb)?;
            Ok(true)
        })
    }

    /// Ensure an unconfigured or existing runtime album exists and bind `uids` to it.
    ///
    /// Rejects with [`DbError::InvalidInput`] if any UID already belongs to a different configured album.
    pub fn ensure_runtime_album_for_uids(
        &self,
        album_name: &str,
        uids: &[String],
    ) -> Result<u32, DbError> {
        self.handle
            .with_write(|conn| ensure_runtime_album_for_uids_tx(conn, album_name, uids))
    }

    /// Find an exact remote ID in any stored slot other than `expected`.
    /// An absent expected slot checks for any binding, including unconfigured rows.
    pub fn conflicting_album_binding(
        &self,
        album_id: &str,
        expected: Option<(&str, Option<i32>)>,
    ) -> Result<Option<String>, DbError> {
        self.handle
            .with_read(|conn| conflicting_album_binding_tx(conn, album_id, expected))
    }

    /// Read one local album's identity, saved primary/shard IDs and ownership in one SQLite snapshot.
    pub fn run_binding(
        &self,
        name: &str,
    ) -> Result<Option<crate::plan_inventory::PlanAlbumRecord>, DbError> {
        self.handle.with_read(|conn| {
            let Some(number) = album_num_for_name_tx(conn, name)? else {
                return Ok(None);
            };
            let primary = get_album_by_num(conn, number)?
                .map(|album| album.album_id)
                .filter(|id| !id.is_empty());
            let shards: Vec<_> = get_album_shards_tx(conn, name)?
                .into_iter()
                .map(|s| crate::plan_inventory::PlanShard {
                    start_year: s.start_year,
                    end_year: s.end_year,
                    remote_id: s.album_id,
                })
                .collect();
            let mut conflicting = false;
            for (year, id) in primary
                .iter()
                .map(|id| (None, id))
                .chain(shards.iter().map(|s| (Some(s.start_year), &s.remote_id)))
            {
                if conflicting_album_binding_tx(conn, id, Some((name, year)))?.is_some() {
                    conflicting = true;
                    break;
                }
            }
            Ok(Some(crate::plan_inventory::PlanAlbumRecord {
                number,
                primary,
                shards,
                conflicting,
            }))
        })
    }

    /// Return the stored Google Photos album ID, or `None` when unknown/empty.
    pub fn get_album_id(&self, album_name: &str) -> Result<Option<String>, DbError> {
        self.handle.with_read(|conn| {
            let Some(num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(None);
            };
            let Some(alb) = get_album_by_num(conn, num)? else {
                return Ok(None);
            };
            Ok(if alb.album_id.is_empty() {
                None
            } else {
                Some(alb.album_id)
            })
        })
    }

    /// Bind only the reviewed, still-unbound configured profile. Recheck ownership at commit.
    pub fn bind_empty_primary(&self, num: u32, name: &str, id: &str) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let mut album = get_album_by_num(conn, num)?
                .filter(|a| a.configured && a.name == name && a.album_id.is_empty())
                .ok_or_else(|| {
                    DbError::InvalidInput(
                        "Profile or destination changed. Refresh and review again.".into(),
                    )
                })?;
            if id.trim().is_empty() || conflicting_album_binding_tx(conn, id, None)?.is_some() {
                return Err(DbError::InvalidInput(
                    "Choose a distinct, unused Google Photos album ID.".into(),
                ));
            }
            id.clone_into(&mut album.album_id);
            album.sort_synced = false;
            album.updated_at = now_utc_sql();
            insert_album(conn, num, &album)?;
            clear_applied_state_tx(conn, num, PRIMARY_START_YEAR)?;
            Ok(())
        })
    }

    /// Store the Google Photos album ID and mark the album as needing its sort order.
    ///
    /// A changed id also clears the applied cover markers of the primary pick (the pick stays).
    pub fn set_album_id(&self, album_name: &str, album_id: &str) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let existing_num = album_num_for_name_tx(conn, album_name)?;
            let (album_num, next, album_id_changed) = if let Some(num) = existing_num {
                let (next, changed) = match get_album_by_num(conn, num)? {
                    Some(mut prev) => {
                        let changed = prev.album_id != album_id;
                        album_id.clone_into(&mut prev.album_id);
                        prev.sort_synced = false;
                        prev.updated_at.clone_from(&now);
                        (prev, changed)
                    }
                    None => (
                        StoredAlbum::new_unconfigured(album_name, album_id, &now),
                        false,
                    ),
                };
                (num, next, changed)
            } else {
                let num = allocate_album_num(conn)?;
                (
                    num,
                    StoredAlbum::new_unconfigured(album_name, album_id, &now),
                    false,
                )
            };
            insert_album(conn, album_num, &next)?;
            if album_id_changed {
                let _ = clear_applied_state_tx(conn, album_num, PRIMARY_START_YEAR)?;
            }
            Ok(())
        })
    }

    /// Pick `(uid, pid)` as the cover of its Google Photos album target.
    ///
    /// Removes any pick of the same photo at another target of the album, then upserts the pick
    /// with cleared applied state. Returns `None` when the photo cannot be a cover (missing, not
    /// uploaded, no media key, or no owning album).
    pub fn set_cover_pick(
        &self,
        uid: &str,
        pid: &str,
    ) -> Result<Option<AlbumCoverRecord>, DbError> {
        self.set_cover_pick_inner(uid, pid, None)
    }

    /// Pick only if the photo still resolves to the Studio slot the user saw.
    pub fn set_cover_pick_if_current(
        &self,
        uid: &str,
        pid: &str,
        expected: CoverSlotKey,
    ) -> Result<Option<AlbumCoverRecord>, DbError> {
        self.set_cover_pick_inner(uid, pid, Some(expected))
    }

    fn set_cover_pick_inner(
        &self,
        uid: &str,
        pid: &str,
        expected: Option<CoverSlotKey>,
    ) -> Result<Option<AlbumCoverRecord>, DbError> {
        self.handle.with_write(|conn| {
            let slot = resolve_photo_cover_slot_tx(conn, uid, pid)?;
            if let Some(expected) = expected
                && slot.as_ref().is_none_or(|slot| slot.key() != expected)
            {
                return Err(DbError::InvalidInput(
                    "The photo's cover destination changed. Refresh or reopen the photo and choose again."
                        .to_owned(),
                ));
            }
            let Some(slot) = slot else { return Ok(None) };
            let existing = list_covers_tx(conn, Some(slot.album_num))?;
            for row in existing {
                if row.uid == uid && row.pid == pid && row.start_year != slot.start_year {
                    let _ = remove_cover_tx(conn, slot.album_num, row.start_year)?;
                }
            }
            let now = now_utc_sql();
            let record = AlbumCoverRecord {
                album_num: slot.album_num,
                start_year: slot.start_year,
                uid: uid.to_owned(),
                pid: pid.to_owned(),
                media_key: slot.media_key,
                dedup_key: slot.dedup_key,
                picked_at: now.clone(),
                updated_at: now,
                applied_cover_id: None,
                applied_album_id: None,
                applied_at: None,
                last_error: None,
            };
            put_cover_tx(conn, &record)?;
            Ok(Some(record))
        })
    }

    /// Return one cover pick by target key.
    pub fn get_cover(
        &self,
        album_num: u32,
        start_year: i32,
    ) -> Result<Option<AlbumCoverRecord>, DbError> {
        self.handle
            .with_read(|conn| get_cover_tx(conn, album_num, start_year))
    }

    /// List cover picks, optionally filtered to one album.
    pub fn list_covers(&self, album_num: Option<u32>) -> Result<Vec<AlbumCoverRecord>, DbError> {
        self.handle
            .with_read(|conn| list_covers_tx(conn, album_num))
    }

    /// Remove one cover pick, returning whether a row existed.
    pub fn remove_cover(&self, album_num: u32, start_year: i32) -> Result<bool, DbError> {
        self.handle
            .with_write(|conn| remove_cover_tx(conn, album_num, start_year))
    }

    /// Finish a pinned Loupe apply only while the pick and its physical binding still match.
    pub fn finish_pinned_cover(
        &self,
        pick: &AlbumCoverRecord,
        album_id: &str,
        result: Result<&str, &str>,
    ) -> Result<bool, DbError> {
        self.handle.with_write(|conn| {
            if !pinned_cover_matches_tx(conn, pick, album_id)? {
                return Ok(false);
            }
            match result {
                Ok(cover_id) => mark_applied_tx(conn, pick, album_id, cover_id),
                Err(message) => mark_failed_tx(conn, pick, message),
            }
        })
    }

    /// Compare-and-set a pick as applied; fails when the snapshot no longer matches the row.
    pub fn mark_cover_applied(
        &self,
        snapshot: &AlbumCoverRecord,
        album_id: &str,
        cover_id: &str,
    ) -> Result<bool, DbError> {
        self.handle
            .with_write(|conn| mark_applied_tx(conn, snapshot, album_id, cover_id))
    }

    /// Compare-and-set a pick as failed; a row changed or remapped since the snapshot is left alone.
    pub fn mark_cover_failed(
        &self,
        snapshot: &AlbumCoverRecord,
        error: &str,
    ) -> Result<bool, DbError> {
        self.handle
            .with_write(|conn| mark_failed_tx(conn, snapshot, error))
    }

    /// Return `(album_name, album_id)` pairs that still need their sort order applied.
    pub fn unsorted_albums(&self) -> Result<Vec<(String, String)>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT name, album_id FROM albums WHERE sort_synced = 0 AND album_id <> '' \
                 ORDER BY album_num",
            )?;
            let out = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Credit a successful reorder only if the selected slot still points at the RPC target.
    pub fn mark_sort_applied(
        &self,
        album_name: &str,
        start_year: Option<i32>,
        album_id: &str,
    ) -> Result<bool, DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let changed = match start_year {
                None => conn.execute(
                    "UPDATE albums SET sort_synced = 1, updated_at = ?1
                     WHERE name = ?2 AND album_id = ?3",
                    params![now, album_name, album_id],
                )?,
                Some(start) => conn.execute(
                    "UPDATE album_shards SET sort_synced = 1, updated_at = ?1
                     WHERE album_num = (SELECT album_num FROM albums WHERE name = ?2)
                       AND start_year = ?3 AND album_id = ?4",
                    params![now, album_name, start, album_id],
                )?,
            };
            Ok(changed == 1)
        })
    }

    /// Record that the album's sort order was applied.
    pub fn mark_sorted(&self, album_name: &str) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let Some(num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(());
            };
            let Some(mut alb) = get_album_by_num(conn, num)? else {
                return Ok(());
            };
            alb.sort_synced = true;
            alb.updated_at = now_utc_sql();
            insert_album(conn, num, &alb)
        })
    }

    /// Fetch all existing `(phash_u64, pid, uid)` entries for `album_name`.
    pub fn get_album_phashes(
        &self,
        album_name: &str,
    ) -> Result<Vec<(u64, String, Option<String>)>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(
                "SELECT p.phash, p.pid, p.uid FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ?1 AND p.status = 'uploaded' AND p.phash IS NOT NULL \
                 ORDER BY p.phash, p.uid, p.pid",
            )?;
            let mut rows = stmt.query(params![i64::from(album_num)])?;
            let mut results = Vec::new();
            while let Some(row) = rows.next()? {
                let phash_text: Option<String> = row.get(0)?;
                let phash = text_to_phash(phash_text)?.unwrap_or(0);
                results.push((
                    phash,
                    row.get::<_, String>(1)?,
                    Some(row.get::<_, String>(2)?),
                ));
            }
            Ok(results)
        })
    }

    /// Return uploaded rows in `album_name` matching any of `phashes`.
    pub fn find_uploaded_photos_by_phashes(
        &self,
        album_name: &str,
        phashes: &[u64],
    ) -> Result<Vec<UploadedPhotoMatch>, DbError> {
        let unique_hashes: BTreeSet<u64> = phashes.iter().copied().collect();
        if unique_hashes.is_empty() {
            return Ok(Vec::new());
        }
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let hexes: Vec<String> = unique_hashes.iter().map(|h| format!("{h:016x}")).collect();
            let placeholders = vec!["?"; hexes.len()].join(", ");
            let sql = format!(
                "SELECT DISTINCT p.uid, p.pid FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ? AND p.status = 'uploaded' AND p.phash IN ({placeholders}) \
                 ORDER BY p.uid, p.pid"
            );
            let mut values: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Integer(i64::from(album_num))];
            values.extend(
                hexes
                    .iter()
                    .map(|h| rusqlite::types::Value::Text(h.clone())),
            );
            let mut stmt = conn.prepare(&sql)?;
            let pairs: Vec<(String, String)> = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut out = Vec::with_capacity(pairs.len());
            for (uid, pid) in pairs {
                let Some(ph) = get_photo(conn, &uid, &pid)? else {
                    continue;
                };
                let post_ts = get_post(conn, &uid, &ph.post_id)?.and_then(|po| po.posted_ts);
                let resolved_posted_ts = post_ts.or_else(|| {
                    ph.taken_ts
                        .map(|ts| ts - (ph.total_pics - ph.pic_idx).max(0) as f64)
                });
                out.push(UploadedPhotoMatch {
                    uid,
                    pid,
                    dedup_key: ph.dedup_key,
                    media_key: ph.media_key.unwrap_or_default(),
                    width: ph.width,
                    height: ph.height,
                    final_bytes: ph.final_bytes,
                    live_embedded: ph.live_embedded,
                    live_bytes: ph.live_bytes,
                    posted_ts: resolved_posted_ts,
                    pic_idx: i32::try_from(ph.pic_idx).unwrap_or(i32::MAX),
                });
            }
            Ok(out)
        })
    }

    /// Return year-range overflow shards of `album_name`, ordered by `start_year` ascending.
    pub fn get_album_shards(&self, album_name: &str) -> Result<Vec<AlbumShardRecord>, DbError> {
        self.handle
            .with_read(|conn| get_album_shards_tx(conn, album_name))
    }

    /// Resolve a year-shard title to its logical album name and Google Photos album ID.
    pub fn resolve_shard_cover_target(
        &self,
        title: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        self.handle
            .with_read(|conn| resolve_shard_cover_target_tx(conn, title))
    }

    /// Return `(album_name, start_year, end_year, album_id)` tuples for unsorted overflow shards.
    pub fn unsorted_album_shards(&self) -> Result<Vec<(String, i32, i32, String)>, DbError> {
        self.handle.with_read(unsorted_album_shards_tx)
    }

    /// Count uploaded photos belonging to the primary (unsharded) portion of `album_name`.
    pub fn count_primary_uploaded(&self, album_name: &str) -> Result<usize, DbError> {
        self.handle
            .with_read(|conn| count_primary_uploaded_tx(conn, album_name))
    }

    /// Skip the per-photo lookup when even the number of posts is below the threshold.
    pub fn primary_at_threshold(
        &self,
        album_name: &str,
        threshold: usize,
    ) -> Result<bool, DbError> {
        if usize::try_from(self.album_uploaded_count(album_name)?).unwrap_or(0) < threshold {
            return Ok(false);
        }
        let shards = self.get_album_shards(album_name)?;
        let years = self.count_album_uploaded_years(album_name)?;
        let count: usize = years
            .into_iter()
            .filter(|(year, _)| {
                !shards
                    .iter()
                    .any(|s| (s.start_year..=s.end_year).contains(year))
            })
            .map(|(_, n)| n)
            .sum();
        Ok(count >= threshold)
    }

    /// Count distinct uploaded photos of `album_name` by effective display year.
    pub fn count_album_uploaded_years(
        &self,
        album_name: &str,
    ) -> Result<HashMap<i32, usize>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(HashMap::new());
            };
            // SQLite change counters are only comparable on the same connection.
            if matches!(&*self.handle, DbHandle::ReadOnly { .. }) {
                return count_album_uploaded_years_tx(conn, album_num);
            }
            // Backfills and reposts can change identity or year without changing row counts.
            let external: i64 = conn.query_row("PRAGMA data_version", [], |row| row.get(0))?;
            let version = (conn.total_changes(), external);
            let mut cache = w2g_core::lock_mutex(&self.year_count_cache);
            if cache.version != version {
                cache.by_album.clear();
                cache.version = version;
            }
            if let Some(years) = cache.by_album.get(&album_num) {
                return Ok(years.clone());
            }
            let years = count_album_uploaded_years_tx(conn, album_num)?;
            cache.by_album.insert(album_num, years.clone());
            Ok(years)
        })
    }

    /// Return uploaded photo metadata of `album_name` ordered newest-first with display years.
    pub fn list_album_uploaded_items(
        &self,
        album_name: &str,
    ) -> Result<Vec<AlbumUploadedItem>, DbError> {
        self.handle
            .with_read(|conn| list_album_uploaded_items_tx(conn, album_name))
    }

    /// Snapshot both settled photos and confirmed library uploads during a shard swap.
    pub fn list_album_committed_items(
        &self,
        album_name: &str,
    ) -> Result<Vec<AlbumUploadedItem>, DbError> {
        self.handle.with_read(|conn| {
            let Some(num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            crate::album_shards::album_items_by_num(conn, num, true)
        })
    }

    /// Include confirmed attach checkpoints, even before a parallel batch settles as uploaded.
    pub fn attachment_history(
        &self,
        album_name: &str,
        media: &[String],
        dedups: &[&str],
    ) -> Result<Vec<AlbumUploadedItem>, DbError> {
        self.handle
            .with_read(|conn| attachment_history_tx(conn, album_name, media, dedups))
    }

    /// Insert or update one overflow shard record for `album_name`, rejecting overlapping year ranges.
    pub fn upsert_album_shard(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        album_id: &str,
        sort_synced: bool,
    ) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            upsert_album_shard_tx(
                conn,
                album_name,
                start_year,
                end_year,
                album_id,
                sort_synced,
            )
        })
    }

    /// Atomically replace all overflow shards of `album_name` and update the primary `album_id`.
    ///
    /// Returns the cover remap summary for the album's picks.
    pub fn replace_album_shards_and_primary(
        &self,
        album_name: &str,
        primary_album_id: &str,
        primary_sort_synced: bool,
        shards: &[AlbumShardRecord],
    ) -> Result<CoverRemapStats, DbError> {
        self.handle.with_write(|conn| {
            replace_album_shards_and_primary_tx(
                conn,
                album_name,
                primary_album_id,
                primary_sort_synced,
                shards,
            )
        })
    }

    /// Mark an overflow shard (`album_name`, `start_year`) as sort-order synced.
    pub fn mark_album_shard_sorted(
        &self,
        album_name: &str,
        start_year: i32,
    ) -> Result<(), DbError> {
        self.handle
            .with_write(|conn| mark_album_shard_sorted_tx(conn, album_name, start_year))
    }

    /// Backfill missing `media_key` values on uploaded `(uid, pid)` rows in `photos`.
    pub fn backfill_uploaded_media_keys(
        &self,
        updates: &[(String, String, String)],
    ) -> Result<usize, DbError> {
        self.handle
            .with_write(|conn| backfill_uploaded_media_keys_tx(conn, updates))
    }
}
