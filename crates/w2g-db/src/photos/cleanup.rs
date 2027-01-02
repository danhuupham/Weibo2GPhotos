use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use w2g_core::cleanup_notes::{is_archive_note, is_structured_cleanup_note};
use w2g_core::models::PhotoStatus;

use super::{DISPLACED_TRASH_PENDING_PREFIX, PhotosStore};
use crate::error::DbError;
use crate::rows::{StoredPhoto, get_photo};
use crate::tx_mutations::{
    clear_stale_album_covers, move_photo_status, put_photo, refresh_post_statuses, unique_ids,
};
use crate::values::{now_utc_sql, truncate_error};

// One media identity and one dedup key must identify each other before an
// alias can authorize trash or acquire a missing receipt. Ambiguous aliases
// can still protect a candidate from an exclusion-only keyword.
const UNAMBIGUOUS_MEDIA_FOR_KEY: &str = "SELECT seed.media_key FROM photos AS seed
WHERE seed.dedup_key = ?1 AND seed.media_key <> ''
AND NOT EXISTS (SELECT 1 FROM photos AS other
WHERE other.media_key = seed.media_key
AND other.dedup_key <> '' AND other.dedup_key <> ?1)
AND NOT EXISTS (SELECT 1 FROM photos AS other
WHERE other.dedup_key = ?1
AND other.media_key <> '' AND other.media_key <> seed.media_key)";

fn stored_cleanup_note(note: &str) -> String {
    if is_structured_cleanup_note(note) {
        note.to_owned()
    } else {
        truncate_error(note)
    }
}

impl PhotosStore {
    /// Record that a better copy displaced this uploaded photo.
    pub fn mark_replaced(&self, uid: &str, pid: &str, note: &str) -> Result<bool, DbError> {
        Ok(self.mark_replaced_batch(&[(uid, pid)], note)? > 0)
    }

    /// Record multiple displaced uploaded photos in a single write transaction.
    pub fn mark_replaced_batch(
        &self,
        items: &[(&str, &str)],
        note: &str,
    ) -> Result<usize, DbError> {
        if items.is_empty() {
            return Ok(0);
        }
        let truncated = truncate_error(note);
        self.handle.with_write(|conn| {
            let mut moved_count = 0_usize;
            for &(uid, pid) in items {
                if move_photo_status(
                    conn,
                    uid,
                    pid,
                    PhotoStatus::Uploaded,
                    PhotoStatus::Duplicate,
                    Some(&truncated),
                )? {
                    moved_count += 1;
                }
            }
            if moved_count > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(moved_count)
        })
    }

    /// Move uploaded rows (and any sibling `attach-pending` rows) trashed in Google Photos to `trashed`.
    pub fn mark_trashed_by_dedup_keys(
        &self,
        notes: &HashMap<String, String>,
    ) -> Result<usize, DbError> {
        self.record_confirmed_trash(notes, false)
    }

    /// Search can match only a remote key. Also reconcile uploads and committed attaches whose
    /// one-to-one local media/dedup mapping proves they are that same item.
    pub fn mark_search_matches_trashed(
        &self,
        notes: &HashMap<String, String>,
    ) -> Result<usize, DbError> {
        self.record_confirmed_trash(notes, true)
    }

    fn record_confirmed_trash(
        &self,
        notes: &HashMap<String, String>,
        reconcile_missing_keys: bool,
    ) -> Result<usize, DbError> {
        let keys: Vec<String> = unique_ids(
            &notes
                .keys()
                .filter(|k| !k.is_empty())
                .cloned()
                .collect::<Vec<_>>(),
        );
        if keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            if reconcile_missing_keys {
                let mut bind = conn.prepare_cached(&format!(
                    "UPDATE photos INDEXED BY idx_photos_media SET dedup_key = ?1
                     WHERE media_key IN (
                         {UNAMBIGUOUS_MEDIA_FOR_KEY}
                     ) AND status IN ('uploaded', 'pending') AND (dedup_key IS NULL OR dedup_key = '')",
                ))?;
                for key in &keys {
                    bind.execute([key])?;
                }
            }
            let now = now_utc_sql();
            let uploaded_updated = Self::mutate_by_dedup_keys_tx(
                conn,
                &keys,
                PhotoStatus::Uploaded,
                &now,
                |dk, ph| {
                    let Some(raw_note) = notes.get(dk) else {
                        return false;
                    };
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(stored_cleanup_note(raw_note));
                    true
                },
            )?;
            let mut affected_posts_by_uid: HashMap<String, Vec<String>> = HashMap::new();
            let pending_updated = Self::mutate_pending_attach_trashed_tx(
                conn,
                &keys,
                notes,
                &now,
                &mut affected_posts_by_uid,
            )?;
            for (uid, post_ids) in &affected_posts_by_uid {
                refresh_post_statuses(conn, uid, post_ids)?;
            }
            let total = uploaded_updated + pending_updated;
            if total > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(total)
        })
    }

    fn mutate_pending_attach_trashed_tx(
        conn: &Connection,
        keys: &[String],
        notes: &HashMap<String, String>,
        now: &str,
        affected_posts_by_uid: &mut HashMap<String, Vec<String>>,
    ) -> Result<usize, DbError> {
        let mut updated = 0_usize;
        for dk in keys {
            let Some(raw_note) = notes.get(dk) else {
                continue;
            };
            let targets = dedup_targets(conn, dk, PhotoStatus::Pending)?;
            for (uid, pid) in targets {
                // Only siblings holding a committed media key settle as trashed;
                // intent-only (dedup-only) pending rows stay queued.
                if let Some(mut ph) = get_photo(conn, &uid, &pid)?
                    && ph.status == PhotoStatus::Pending
                    && ph.media_key.as_deref().is_some_and(|k| !k.is_empty())
                {
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(stored_cleanup_note(raw_note));
                    ph.updated_at.clone_from(&now.to_owned());
                    let post_id = ph.post_id.clone();
                    put_photo(conn, &uid, &pid, &ph)?;
                    affected_posts_by_uid.entry(uid).or_default().push(post_id);
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }

    /// Record `archive:<source>` notes on uploaded rows moved to Google Photos Archive.
    pub fn mark_archived_notes_by_dedup_keys(
        &self,
        notes_by_dedup_key: &HashMap<String, String>,
    ) -> Result<usize, DbError> {
        let keys: Vec<String> = notes_by_dedup_key
            .keys()
            .filter(|k| !k.is_empty())
            .cloned()
            .collect();
        self.mutate_by_dedup_keys(&keys, PhotoStatus::Uploaded, false, |dk, ph| {
            let Some(raw_note) = notes_by_dedup_key.get(dk) else {
                return false;
            };
            ph.last_error = Some(stored_cleanup_note(raw_note));
            true
        })
    }

    /// Read distinct non-empty library keys and their notes for trashed rows.
    pub fn trashed_key_notes(&self) -> Result<Vec<(String, String)>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT dedup_key, last_error FROM photos WHERE status = 'trashed' \
                 AND dedup_key IS NOT NULL AND dedup_key <> '' AND last_error IS NOT NULL",
            )?;
            let notes = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(notes)
        })
    }

    /// Return distinct non-empty dedup keys of trashed rows matching `note` exactly.
    pub fn trashed_dedup_keys_with_note(&self, note: &str) -> Result<Vec<String>, DbError> {
        let expected = stored_cleanup_note(note);
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT dedup_key FROM photos WHERE status = 'trashed' \
                 AND last_error = ?1 AND dedup_key IS NOT NULL AND dedup_key <> '' \
                 ORDER BY dedup_key ASC",
            )?;
            let out = stmt
                .query_map(params![expected], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Move restored rows back from `trashed` to `uploaded` when `last_error` matches `expected_note`.
    pub fn restore_trashed_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
        expected_note: &str,
    ) -> Result<usize, DbError> {
        let expected = stored_cleanup_note(expected_note);
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Trashed, false, |_, ph| {
            if ph.last_error.as_deref() == Some(expected.as_str()) {
                ph.status = PhotoStatus::Uploaded;
                ph.last_error = None;
                true
            } else {
                false
            }
        })
    }

    /// Clear `archive:*` notes on active `uploaded` rows matching `dedup_keys`.
    pub fn clear_archived_notes_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<usize, DbError> {
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Uploaded, false, |_, ph| {
            if ph.last_error.as_deref().is_some_and(is_archive_note) {
                ph.last_error = None;
                true
            } else {
                false
            }
        })
    }

    /// Move any `trashed` rows matching `dedup_keys` back to `uploaded` and clear `last_error`.
    pub fn restore_trashed_by_dedup_keys_any_note(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<usize, DbError> {
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Trashed, false, |_, ph| {
            ph.status = PhotoStatus::Uploaded;
            ph.last_error = None;
            true
        })
    }

    /// Return `(uid, pid, dedup_key)` pairs for displaced `duplicate` rows still awaiting remote trash.
    pub fn pending_displaced_trash_targets(
        &self,
    ) -> Result<Vec<(String, String, String)>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uid, pid, dedup_key FROM photos WHERE status = 'duplicate' \
                 AND substr(last_error, 1, 14) = 'trash-pending:' \
                 AND dedup_key IS NOT NULL AND dedup_key <> '' \
                 ORDER BY taken_ts DESC, uid ASC, pid ASC",
            )?;
            let out = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Check that an exact durable displacement receipt still authorizes retry.
    /// This point lookup avoids scanning the backlog for a targeted Watch drain.
    pub fn has_pending_displaced_trash(
        &self,
        uid: &str,
        pid: &str,
        dedup_key: &str,
    ) -> Result<bool, DbError> {
        self.handle.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE uid = ?1 AND pid = ?2 \
                 AND dedup_key = ?3 AND status = 'duplicate' \
                 AND substr(last_error, 1, 14) = 'trash-pending:')",
                params![uid, pid, dedup_key],
                |row| row.get(0),
            )?)
        })
    }

    /// Return keys whose tracked photo rows all belong to an eligible UID and logical album.
    /// A Google Photos dedup key names a library item, not an album-specific copy.
    pub fn dedup_keys_owned_by_scope(
        &self,
        keys: &HashSet<&str>,
        selected_albums_by_uid: &HashMap<&str, &str>,
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |uid, album| {
            selected_albums_by_uid
                .get(uid)
                .is_some_and(|name| Some(*name) == album)
        })
    }

    /// Return keys with all tracked owners in one of the included albums and none excluded.
    pub fn dedup_keys_owned_by_albums(
        &self,
        keys: &HashSet<&str>,
        included: Option<&[String]>,
        excluded: &[String],
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |_, album| {
            album.is_some_and(|name| {
                included.is_none_or(|names| names.iter().any(|n| n == name))
                    && !excluded.iter().any(|n| n == name)
            })
        })
    }

    /// Select remote Search & Trash matches using this keyword's known direct or alias owners.
    /// Inclusion needs one matching album. Exclusion protects any known match, not unknown keys.
    pub fn search_trash_keys_for_keyword(
        &self,
        keys: &HashSet<&str>,
        only: Option<&[String]>,
        except: &[String],
    ) -> Result<HashSet<String>, DbError> {
        let albums: HashSet<&str> = only.unwrap_or(except).iter().map(String::as_str).collect();
        self.handle.with_read(|conn| {
            let media_keys = if only.is_some() {
                UNAMBIGUOUS_MEDIA_FOR_KEY
            } else {
                "SELECT media_key FROM photos WHERE dedup_key = ?1 AND media_key <> ''"
            };
            let mut stmt = conn.prepare(&format!(
                "SELECT DISTINCT a.name FROM albums a JOIN users u ON u.album_num = a.album_num
                 WHERE u.uid IN (
                    SELECT uid FROM photos WHERE dedup_key = ?1
                    UNION ALL SELECT uid FROM photos WHERE media_key IN ({media_keys})
                 )",
            ))?;
            let mut allowed = HashSet::new();
            for &key in keys {
                let mut owners = stmt.query(params![key])?;
                let mut matched = false;
                while let Some(row) = owners.next()? {
                    if albums.contains(row.get::<_, String>(0)?.as_str()) {
                        matched = true;
                        break;
                    }
                }
                if matched == only.is_some() {
                    allowed.insert(key.to_owned());
                }
            }
            Ok(allowed)
        })
    }

    /// Restrict live library writes to items whose tracked owners all belong to this album.
    pub fn dedup_keys_owned_by_album(
        &self,
        keys: &HashSet<&str>,
        album: &str,
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |_, name| name == Some(album))
    }

    /// Return every album that tracks one of `keys` or a media-key alias of it.
    pub fn dedup_key_owner_albums(&self, keys: &HashSet<&str>) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut albums = HashSet::new();
            let mut media_keys = HashSet::new();
            let mut stmt = conn.prepare(
                "SELECT a.name, p.media_key FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.dedup_key = ?1",
            )?;
            for key in keys {
                let mut rows = stmt.query(params![key])?;
                while let Some(row) = rows.next()? {
                    if let Some(name) = row.get::<_, Option<String>>(0)? {
                        albums.insert(name);
                    }
                    if let Some(media_key) = row.get::<_, Option<String>>(1)?
                        && !media_key.is_empty()
                    {
                        media_keys.insert(media_key);
                    }
                }
            }
            if media_keys.is_empty() {
                return Ok(albums);
            }
            let mut stmt = conn.prepare(
                "SELECT DISTINCT a.name FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.media_key = ?1",
            )?;
            for media_key in media_keys {
                let mut rows = stmt.query(params![media_key])?;
                while let Some(row) = rows.next()? {
                    if let Some(name) = row.get::<_, Option<String>>(0)? {
                        albums.insert(name);
                    }
                }
            }
            Ok(albums)
        })
    }

    fn filter_dedup_keys_by_owner(
        &self,
        keys: &HashSet<&str>,
        is_selected: impl Fn(&str, Option<&str>) -> bool,
    ) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT p.uid, a.name, p.media_key FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.dedup_key = ?1",
            )?;
            let mut owned = HashSet::new();
            let mut keys_by_media: HashMap<String, Vec<&str>> = HashMap::new();
            'keys: for &key in keys {
                let mut rows = stmt.query(params![key])?;
                let mut found = false;
                let mut media_keys = Vec::new();
                while let Some(row) = rows.next()? {
                    let uid: String = row.get(0)?;
                    let album: Option<String> = row.get(1)?;
                    if !is_selected(&uid, album.as_deref()) {
                        continue 'keys;
                    }
                    if let Some(media_key) = row.get::<_, Option<String>>(2)?
                        && !media_key.is_empty()
                    {
                        media_keys.push(media_key);
                    }
                    found = true;
                }
                if found {
                    owned.insert(key.to_owned());
                    for media_key in media_keys {
                        keys_by_media.entry(media_key).or_default().push(key);
                    }
                }
            }
            if keys_by_media.is_empty() {
                return Ok(owned);
            }
            // Indexed lookups also catch aliases with no dedup key, without scanning
            // the entire photo library for every live metadata batch.
            let mut stmt = conn.prepare(
                "SELECT DISTINCT p.uid, a.name FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.media_key = ?1",
            )?;
            for (media_key, keys) in keys_by_media {
                let mut rows = stmt.query(params![media_key])?;
                while let Some(row) = rows.next()? {
                    let uid: String = row.get(0)?;
                    let album: Option<String> = row.get(1)?;
                    if !is_selected(&uid, album.as_deref()) {
                        for key in &keys {
                            owned.remove(*key);
                        }
                        break;
                    }
                }
            }
            Ok(owned)
        })
    }

    /// Settle displaced `duplicate` rows and mark any concurrently-uploaded matching rows `trashed`.
    pub fn finalize_displaced_trash(
        &self,
        trashed_notes: &HashMap<String, String>,
        settled_duplicate_keys: &[String],
    ) -> Result<usize, DbError> {
        let settled_keys = unique_ids(settled_duplicate_keys);
        let trashed_keys: Vec<String> = trashed_notes
            .keys()
            .filter(|k| !k.is_empty())
            .cloned()
            .collect();
        if settled_keys.is_empty() && trashed_keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let dup_updated = Self::mutate_by_dedup_keys_tx(
                conn,
                &settled_keys,
                PhotoStatus::Duplicate,
                &now,
                |_, ph| {
                    let Some(rest) = ph
                        .last_error
                        .as_deref()
                        .and_then(|s| s.strip_prefix(DISPLACED_TRASH_PENDING_PREFIX))
                    else {
                        return false;
                    };
                    ph.last_error = (!rest.is_empty()).then(|| rest.to_owned());
                    true
                },
            )?;
            let trashed_uploaded = Self::mutate_by_dedup_keys_tx(
                conn,
                &trashed_keys,
                PhotoStatus::Uploaded,
                &now,
                |dk, ph| {
                    let Some(raw_note) = trashed_notes.get(dk) else {
                        return false;
                    };
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(truncate_error(raw_note));
                    true
                },
            )?;
            if trashed_uploaded > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(dup_updated + trashed_uploaded)
        })
    }

    fn mutate_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
        expected_status: PhotoStatus,
        clear_stale_covers: bool,
        mut apply: impl FnMut(&str, &mut StoredPhoto) -> bool,
    ) -> Result<usize, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let updated =
                Self::mutate_by_dedup_keys_tx(conn, &keys, expected_status, &now, &mut apply)?;
            if clear_stale_covers && updated > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(updated)
        })
    }

    fn mutate_by_dedup_keys_tx(
        conn: &Connection,
        keys: &[String],
        expected_status: PhotoStatus,
        now: &str,
        mut apply: impl FnMut(&str, &mut StoredPhoto) -> bool,
    ) -> Result<usize, DbError> {
        let mut updated = 0_usize;
        for dk in keys {
            let targets = dedup_targets(conn, dk, expected_status)?;
            for (uid, pid) in targets {
                if let Some(mut ph) = get_photo(conn, &uid, &pid)?
                    && ph.status == expected_status
                    && apply(dk, &mut ph)
                {
                    ph.updated_at.clone_from(&now.to_owned());
                    put_photo(conn, &uid, &pid, &ph)?;
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }
}

fn dedup_targets(
    conn: &Connection,
    dedup_key: &str,
    status: PhotoStatus,
) -> Result<Vec<(String, String)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT uid, pid FROM photos WHERE dedup_key = ?1 AND status = ?2 ORDER BY uid ASC, pid ASC",
    )?;
    let out = stmt
        .query_map(params![dedup_key, status.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

pub(super) fn is_displaced_duplicate(photo: &StoredPhoto) -> bool {
    photo.uploaded_at.is_some()
        || photo.media_key.is_some()
        || photo.dedup_key.is_some()
        || photo
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with(DISPLACED_TRASH_PENDING_PREFIX))
}
