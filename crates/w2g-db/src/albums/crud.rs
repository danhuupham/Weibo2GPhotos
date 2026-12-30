use std::collections::{BTreeMap, HashSet};

use rusqlite::{Connection, params};
use w2g_core::config_profiles::{AlbumEntry, normalize_uids, validate_album_entry};
use w2g_core::constants::DEFAULT_ASPECT_RATIOS;
use w2g_core::text::vietnamese_sort_key;

use super::AlbumsStore;
use crate::album_covers::{delete_album_covers_tx, has_album_covers_tx};
use crate::album_shards::has_album_shards_tx;
use crate::error::DbError;
use crate::rows::{
    ALBUM_COLUMNS, StoredAlbum, StoredUser, USER_COLUMNS, album_from_row, get_album_by_num,
    get_user, insert_album, insert_user, query_one, user_from_row,
};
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

/// Agent-driven creation must not adopt even an unconfigured (historical) owner.
fn ensure_new_profile_tx(conn: &Connection, name: &str, uids: &[String]) -> Result<(), DbError> {
    if album_num_for_name_tx(conn, name)?.is_some() {
        return Err(DbError::InvalidInput(
            "That album name is already in use.".into(),
        ));
    }
    for uid in uids {
        if get_user(conn, uid)?.is_some_and(|user| user.album_num.is_some()) {
            return Err(DbError::InvalidInput(
                "A requested UID already has a local album owner.".into(),
            ));
        }
    }
    Ok(())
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

impl AlbumsStore {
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

    /// Return only whether this new profile could claim its exact name and UIDs.
    pub(crate) fn check_new_profile(&self, name: &str, uids: &[String]) -> Result<(), DbError> {
        self.handle
            .with_read(|conn| ensure_new_profile_tx(conn, name, uids))
    }

    /// Create a new configured profile only when it would not reassign any existing UID.
    /// Validation/normalization and the final ownership check are inside the transaction.
    pub fn create_album_with_unowned_uids(
        &self,
        entry: &AlbumEntry,
    ) -> Result<AlbumEntry, DbError> {
        self.handle.with_write(|conn| {
            let (normalized, _) = validate_album_entry(entry, &default_aspect_ratios())
                .map_err(|e| DbError::InvalidInput(e.to_string()))?;
            ensure_new_profile_tx(conn, &normalized.name, &normalized.uids)?;
            upsert_album_entry_tx(conn, None, &normalized)
        })
    }

    /// Create, update, or O(1)-rename a configured album entry atomically.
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
}
