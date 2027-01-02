use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use w2g_core::cleanup_notes::is_archive_note;

use super::{ArchiveKeyMatches, CleanupKeyMatches, LibraryItemUse, PhotosStore};
use crate::album_covers::PRIMARY_START_YEAR;
use crate::album_shards::get_album_shards_by_num_tx;
use crate::albums::album_num_for_name_tx;
use crate::error::DbError;
use crate::queries;
use crate::records::{CoverCandidate, UploadedMediaRow};
use crate::tx_mutations::unique_ids;

impl PhotosStore {
    /// Return sorted unique UIDs that own `pid`.
    pub fn find_uids_by_pid(&self, pid: &str) -> Result<Vec<String>, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_photo_uids_by_pid(conn, pid))
    }

    /// Return sorted unique `(uid, pid)` pairs belonging to `post_id` (optionally scoped to `uid`).
    pub fn find_keys_by_post_id(
        &self,
        uid: Option<&str>,
        post_id: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_photo_keys_by_post_id(conn, uid, post_id))
    }

    /// Return the Google Photos dedup keys of active uploaded photos in the named albums.
    pub fn dedup_keys_for_albums(
        &self,
        album_names: &[impl AsRef<str>],
    ) -> Result<HashSet<String>, DbError> {
        let names = unique_ids(album_names);
        if names.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut album_nums: Vec<i64> = Vec::new();
            for name in &names {
                if let Some(num) = album_num_for_name_tx(conn, name)? {
                    album_nums.push(i64::from(num));
                }
            }
            if album_nums.is_empty() {
                return Ok(HashSet::new());
            }
            let placeholders = vec!["?"; album_nums.len()].join(", ");
            let sql = format!(
                "SELECT DISTINCT p.dedup_key FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num IN ({placeholders}) AND p.status = 'uploaded' \
                 AND p.dedup_key IS NOT NULL"
            );
            let values: Vec<rusqlite::types::Value> = album_nums
                .iter()
                .map(|n| rusqlite::types::Value::Integer(*n))
                .collect();
            let mut stmt = conn.prepare(&sql)?;
            let out = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<HashSet<_>, _>>()?;
            Ok(out)
        })
    }

    /// Displaced Trash is library-wide, including media aliases without a dedup key.
    /// Uploaded references settle the retirement receipt without Trash; pending
    /// references defer it until reconciliation or attachment resolves. A hash-only
    /// checkpoint may already have committed remotely, even if its reply was lost.
    pub fn library_item_use(&self, dedup_key: &str) -> Result<LibraryItemUse, DbError> {
        self.handle.with_read(|conn| {
            let (uploaded, pending) = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE dedup_key = ?1 AND status = 'uploaded') \
                 OR EXISTS(SELECT 1 FROM photos owner JOIN photos active \
                 ON active.media_key = owner.media_key AND active.status = 'uploaded' \
                 WHERE owner.dedup_key = ?1 AND owner.media_key <> ''), \
                 EXISTS(SELECT 1 FROM photos WHERE dedup_key = ?1 AND status = 'pending') \
                 OR EXISTS(SELECT 1 FROM photos owner JOIN photos active \
                 ON active.media_key = owner.media_key AND active.status = 'pending' \
                 WHERE owner.dedup_key = ?1 AND owner.media_key <> '')",
                params![dedup_key],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
            )?;
            Ok(match (uploaded, pending) {
                (true, _) => LibraryItemUse::Uploaded,
                (false, true) => LibraryItemUse::Pending,
                (false, false) => LibraryItemUse::Unreferenced,
            })
        })
    }

    /// Return true when any currently uploaded photo still references `dedup_key`.
    pub fn has_uploaded_dedup_key(&self, dedup_key: &str) -> Result<bool, DbError> {
        if dedup_key.is_empty() {
            return Ok(false);
        }
        self.handle.with_read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE dedup_key = ?1 AND status = 'uploaded'",
                params![dedup_key],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Return existing `last_error` notes keyed by `dedup_key` for active `uploaded` rows.
    pub fn uploaded_notes_for_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<HashMap<String, Option<String>>, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle
            .with_read(|conn| uploaded_notes_for_keys(conn, &keys))
    }

    /// Archive needs only totals for skipped keys; Search also attributes them to sources.
    pub fn archive_key_matches(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<ArchiveKeyMatches, DbError> {
        let matches = self.cleanup_key_matches(dedup_keys)?;
        Ok(ArchiveKeyMatches {
            uploaded_notes: matches.uploaded_notes,
            skipped_untracked: matches.untracked,
            skipped_not_uploaded: matches.other_status.len(),
            skipped_local_trashed: matches.local_trashed.len(),
        })
    }

    /// Diagnose missed keys in the same snapshot without expanding the uploaded-only plan.
    pub fn cleanup_key_matches(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<CleanupKeyMatches, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(CleanupKeyMatches::default());
        }
        self.handle.with_read(|conn| {
            let mut result = CleanupKeyMatches {
                uploaded_notes: uploaded_notes_for_keys(conn, &keys)?,
                ..CleanupKeyMatches::default()
            };
            let mut stmt = conn.prepare(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE dedup_key = ?1 AND status = 'trashed'), \
                        EXISTS(SELECT 1 FROM photos WHERE dedup_key = ?1)",
            )?;
            for key in keys {
                if result.uploaded_notes.contains_key(&key) {
                    continue;
                }
                let (trashed, known): (bool, bool) =
                    stmt.query_row(params![key], |row| Ok((row.get(0)?, row.get(1)?)))?;
                if trashed {
                    result.local_trashed.insert(key);
                } else if known {
                    result.other_status.insert(key);
                } else {
                    result.untracked += 1;
                }
            }
            Ok(result)
        })
    }

    /// Return existing `last_error` notes keyed by `dedup_key` for items whose library copy is
    /// currently `trashed` (no active `uploaded` row references the same `dedup_key`).
    pub fn trashed_notes_for_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<HashMap<String, Option<String>>, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle.with_read(|conn| {
            let mut found: HashMap<String, Option<String>> = HashMap::new();
            for dk in &keys {
                let has_uploaded: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM photos WHERE dedup_key = ?1 AND status = 'uploaded'",
                    params![dk],
                    |row| row.get(0),
                )?;
                if has_uploaded > 0 {
                    continue;
                }
                let mut stmt = conn.prepare(
                    "SELECT last_error FROM photos WHERE dedup_key = ?1 AND status = 'trashed' \
                     ORDER BY uid ASC, pid ASC",
                )?;
                let mut rows = stmt.query(params![dk])?;
                let mut best_note: Option<String> = None;
                let mut any = false;
                while let Some(row) = rows.next()? {
                    any = true;
                    let note: Option<String> = row.get(0)?;
                    if best_note.as_deref().is_none_or(str::is_empty)
                        && note.as_deref().is_some_and(|n| !n.is_empty())
                    {
                        best_note = note;
                    }
                }
                if any {
                    found.insert(dk.clone(), best_note);
                }
            }
            Ok(found)
        })
    }

    /// Return uploaded rows of one album carrying `media_key`.
    pub fn find_uploaded_by_media_key(
        &self,
        album_name: &str,
        media_key: &str,
    ) -> Result<Vec<UploadedMediaRow>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(
                "SELECT p.uid, p.pid, p.filename, p.taken_at, p.photo_score, p.dedup_key \
                 FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ?1 AND p.status = 'uploaded' AND p.media_key = ?2 \
                 ORDER BY p.pid ASC",
            )?;
            let out = stmt
                .query_map(params![i64::from(album_num), media_key], |row| {
                    Ok(UploadedMediaRow {
                        uid: row.get(0)?,
                        pid: row.get(1)?,
                        filename: row.get(2)?,
                        taken_at: row.get(3)?,
                        photo_score: row.get(4)?,
                        dedup_key: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return album names holding at least one uploaded photo, sorted by name.
    pub fn list_albums_with_uploaded_photos(&self) -> Result<Vec<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.name FROM albums a WHERE a.name <> '' AND EXISTS (\
                     SELECT 1 FROM photos p JOIN users u ON u.uid = p.uid \
                     WHERE u.album_num = a.album_num AND p.status = 'uploaded') \
                 ORDER BY a.name ASC",
            )?;
            let out = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return cover candidate photos of `album_name` ordered best-first.
    ///
    /// Photos archived into year shards are left out. Their covers belong to the shard albums.
    pub fn get_cover_candidates(
        &self,
        album_name: &str,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.cover_candidates_query(album_name, None, limit, since)
    }

    /// Return cover candidates of `album_name` taken in one year-shard range.
    pub fn get_cover_candidates_in_years(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.cover_candidates_query(album_name, Some((start_year, end_year)), limit, since)
    }

    fn cover_candidates_query(
        &self,
        album_name: &str,
        only_years: Option<(i32, i32)>,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let (years, key) = if let Some(range) = only_years {
                (vec![range], range.0)
            } else {
                let years = get_album_shards_by_num_tx(conn, album_num)?
                    .into_iter()
                    .map(|s| (s.start_year, s.end_year))
                    .collect();
                (years, PRIMARY_START_YEAR)
            };
            let mut lists =
                queries::covers::ranked_candidates(conn, album_num, &years, limit, since)?;
            Ok(lists.remove(&key).unwrap_or_default())
        })
    }
}

fn uploaded_notes_for_keys(
    conn: &Connection,
    keys: &[String],
) -> Result<HashMap<String, Option<String>>, DbError> {
    let mut found: HashMap<String, Option<String>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT last_error FROM photos WHERE dedup_key = ?1 AND status = 'uploaded' \
         ORDER BY uid ASC, pid ASC",
    )?;
    for dk in keys {
        let mut rows = stmt.query(params![dk])?;
        while let Some(row) = rows.next()? {
            let note: Option<String> = row.get(0)?;
            let entry = found.entry(dk.clone()).or_insert_with(|| note.clone());
            let prefer_new = note.as_deref().is_some_and(is_archive_note)
                && !entry.as_deref().is_some_and(is_archive_note);
            if prefer_new {
                *entry = note;
            }
        }
    }
    Ok(found)
}
