use std::collections::HashMap;

use rusqlite::{Connection, params};

use super::{AlbumsStore, album_num_for_name_tx};
use crate::album_covers::{
    CoverRemapStats, PRIMARY_START_YEAR, clear_applied_state_tx, get_cover_tx, list_covers_tx,
    mark_applied_tx, mark_failed_tx, pinned_cover_matches_tx, put_cover_tx, remove_cover_tx,
    resolve_photo_cover_slot_tx,
};
use crate::album_shards::{
    attachment_history_tx, backfill_uploaded_media_keys_tx, count_album_uploaded_years_tx,
    count_primary_uploaded_tx, get_album_shards_tx, list_album_uploaded_items_tx,
    mark_album_shard_sorted_tx, replace_album_shards_and_primary_tx, resolve_shard_cover_target_tx,
    unsorted_album_shards_tx, upsert_album_shard_tx,
};
use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::{AlbumCoverRecord, AlbumShardRecord, AlbumUploadedItem, CoverSlotKey};
use crate::rows::{StoredAlbum, get_album_by_num, insert_album, query_one};
use crate::tx_mutations::allocate_album_num;
use crate::values::now_utc_sql;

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

impl AlbumsStore {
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
        self.bind_empty_primary_if_sources(num, name, id, None)
    }

    /// Bind only if identity, ownership and (when supplied) the reviewed source list still match.
    pub fn bind_empty_primary_if_sources(
        &self,
        num: u32,
        name: &str,
        id: &str,
        reviewed_uids: Option<&[String]>,
    ) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let mut album = get_album_by_num(conn, num)?
                .filter(|a| {
                    a.configured
                        && a.name == name
                        && a.album_id.is_empty()
                        && reviewed_uids.is_none_or(|expected| expected == a.uids)
                })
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
