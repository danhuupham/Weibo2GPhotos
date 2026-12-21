//! Year-range Google Photos overflow shard persistence and uploaded-item queries over SQLite.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use w2g_core::datetime::{display_year_from_unix_secs, format_album_shard_title};
use w2g_core::models::PhotoStatus;

use crate::album_covers::{
    CoverRemapStats, PRIMARY_START_YEAR, remap_album_covers_tx, resolve_photo_cover_slot_tx,
};
use crate::albums::album_num_for_name_tx;
use crate::error::DbError;
use crate::records::{AlbumShardRecord, AlbumUploadedItem};
use crate::rows::{StoredAlbum, StoredPhoto, get_album_by_num, get_photo, insert_album};
use crate::tx_mutations::allocate_album_num;
use crate::values::{iso_to_ts, now_utc_sql, resolve_ts};

fn reject_primary_sentinel(start_year: i32) -> Result<(), DbError> {
    if start_year == PRIMARY_START_YEAR {
        return Err(DbError::InvalidInput(
            "Shard start year must not be i32::MIN (reserved for the primary album).".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn has_album_shards_tx(conn: &Connection, album_num: u32) -> Result<bool, DbError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM album_shards WHERE album_num = ?1",
        params![i64::from(album_num)],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

pub(crate) fn validate_shard_ranges(shards: &[AlbumShardRecord]) -> Result<(), DbError> {
    let mut prev_end: Option<i32> = None;
    for shard in shards {
        reject_primary_sentinel(shard.start_year)?;
        if shard.start_year > shard.end_year {
            return Err(DbError::InvalidInput(format!(
                "Invalid shard year range {}-{}: start_year > end_year.",
                shard.start_year, shard.end_year
            )));
        }
        if let Some(pe) = prev_end
            && pe >= shard.start_year
        {
            return Err(DbError::InvalidInput(format!(
                "Overlapping or unsorted shard ranges: previous ended at {pe}, next starts at {}.",
                shard.start_year
            )));
        }
        if shard.album_id.trim().is_empty() {
            return Err(DbError::InvalidInput(format!(
                "Shard {}-{} must have a non-empty album_id.",
                shard.start_year, shard.end_year
            )));
        }
        prev_end = Some(shard.end_year);
    }
    Ok(())
}

pub(crate) fn get_album_shards_by_num_tx(
    conn: &Connection,
    album_num: u32,
) -> Result<Vec<AlbumShardRecord>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT start_year, end_year, album_id, sort_synced FROM album_shards \
         WHERE album_num = ?1 ORDER BY start_year ASC",
    )?;
    let out = stmt
        .query_map(params![i64::from(album_num)], |row| {
            Ok(AlbumShardRecord {
                start_year: row.get(0)?,
                end_year: row.get(1)?,
                album_id: row.get(2)?,
                sort_synced: row.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

pub(crate) fn get_album_shards_tx(
    conn: &Connection,
    album_name: &str,
) -> Result<Vec<AlbumShardRecord>, DbError> {
    let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
        return Ok(Vec::new());
    };
    get_album_shards_by_num_tx(conn, album_num)
}

/// Resolve one uploaded photo to the Google Photos album title that holds it (main album or
/// year shard) and its media key. Returns `None` when the photo is missing, not uploaded, has no
/// media key, or belongs to no album.
pub(crate) fn resolve_photo_cover_target_tx(
    conn: &Connection,
    uid: &str,
    pid: &str,
) -> Result<Option<(String, String)>, DbError> {
    Ok(resolve_photo_cover_slot_tx(conn, uid, pid)?.map(|slot| (slot.title(), slot.media_key)))
}

pub(crate) fn resolve_shard_cover_target_tx(
    conn: &Connection,
    title: &str,
) -> Result<Option<(String, String)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT a.name, s.album_id, s.start_year, s.end_year FROM album_shards s \
         JOIN albums a ON a.album_num = s.album_num \
         WHERE s.album_id <> '' AND a.name <> '' \
         ORDER BY s.album_num ASC, s.start_year ASC",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let album_id: String = row.get(1)?;
        let start_year: i32 = row.get(2)?;
        let end_year: i32 = row.get(3)?;
        if format_album_shard_title(&name, start_year, end_year) == title {
            return Ok(Some((name, album_id)));
        }
    }
    Ok(None)
}

pub(crate) fn unsorted_album_shards_tx(
    conn: &Connection,
) -> Result<Vec<(String, i32, i32, String)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT a.name, s.start_year, s.end_year, s.album_id FROM album_shards s \
         JOIN albums a ON a.album_num = s.album_num \
         WHERE s.sort_synced = 0 AND s.album_id <> '' AND a.name <> '' \
         ORDER BY s.album_num ASC, s.start_year ASC",
    )?;
    let out = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i32>(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

pub(crate) fn effective_year_from_fields(
    taken_ts: Option<f64>,
    taken_at: Option<&str>,
    discovered_at: &str,
) -> i32 {
    let effective_ts = resolve_ts(taken_ts, taken_at).or_else(|| iso_to_ts(Some(discovered_at)));
    effective_ts
        .filter(|ts| ts.is_finite() && (-62_167_219_200.0..=253_402_300_799.0).contains(ts))
        .and_then(|ts| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "value is checked finite and within RFC 3339 seconds bounds well inside i64"
            )]
            let secs = ts.floor() as i64;
            display_year_from_unix_secs(secs)
        })
        .filter(|year| (1000..=9999).contains(year))
        .unwrap_or(1970)
}

pub(crate) fn effective_photo_year(ph: &StoredPhoto) -> i32 {
    effective_year_from_fields(ph.taken_ts, ph.taken_at.as_deref(), &ph.discovered_at)
}

impl AlbumUploadedItem {
    /// Count photos outside all saved year ranges.
    #[must_use]
    pub fn primary_count(items: &[Self], shards: &[AlbumShardRecord]) -> usize {
        items
            .iter()
            .filter(|p| {
                !shards
                    .iter()
                    .any(|s| (s.start_year..=s.end_year).contains(&p.year))
            })
            .count()
    }

    /// Use the newest post for each library photo, borrowing missing keys from its other posts.
    pub fn distinct(mut items: Vec<Self>) -> Result<Vec<Self>, DbError> {
        Self::resolve_keys(&mut items)?;
        items.sort_by_key(|p| std::cmp::Reverse(p.year));
        let mut seen = HashSet::new();
        items.retain(|p| {
            p.identity()
                .is_none_or(|(kind, key)| seen.insert((kind, key.to_owned())))
        });
        Ok(items)
    }

    fn identity(&self) -> Option<(bool, &str)> {
        self.dedup_key
            .as_deref()
            .map(|key| (true, key))
            .or_else(|| self.media_key.as_deref().map(|key| (false, key)))
    }

    fn resolve_keys(items: &mut [Self]) -> Result<(), DbError> {
        let mut by_media = HashMap::new();
        let mut by_dedup = HashMap::new();
        for item in items.iter() {
            if let (Some(mk), Some(dk)) = (
                item.media_key.as_ref().filter(|k| !k.is_empty()),
                item.dedup_key.as_ref().filter(|k| !k.is_empty()),
            ) {
                if by_media
                    .insert(mk.clone(), dk.clone())
                    .is_some_and(|prev| prev != *dk)
                {
                    return Err(DbError::InvalidInput(
                        "Conflicting photo keys for one library item. Cannot determine its year."
                            .into(),
                    ));
                }
                by_dedup.entry(dk.clone()).or_insert_with(|| mk.clone());
            }
        }
        for p in items {
            if p.dedup_key.as_deref().is_none_or(str::is_empty) {
                p.dedup_key = p
                    .media_key
                    .as_ref()
                    .and_then(|mk| by_media.get(mk))
                    .cloned();
            }
            if p.media_key.as_deref().is_none_or(str::is_empty) {
                p.media_key = p
                    .dedup_key
                    .as_ref()
                    .and_then(|dk| by_dedup.get(dk))
                    .cloned();
            }
        }
        Ok(())
    }
}

pub(crate) fn count_album_uploaded_years_tx(
    conn: &Connection,
    album_num: u32,
) -> Result<HashMap<i32, usize>, DbError> {
    let mut counts = HashMap::new();
    for photo in AlbumUploadedItem::distinct(album_items_by_num(conn, album_num, false)?)? {
        *counts.entry(photo.year).or_insert(0) += 1;
    }
    Ok(counts)
}

pub(crate) fn count_primary_uploaded_tx(
    conn: &Connection,
    album_name: &str,
) -> Result<usize, DbError> {
    let shards = get_album_shards_tx(conn, album_name)?;
    let items = AlbumUploadedItem::distinct(list_album_uploaded_items_tx(conn, album_name)?)?;
    Ok(AlbumUploadedItem::primary_count(&items, &shards))
}

pub(crate) fn list_album_uploaded_items_tx(
    conn: &Connection,
    album_name: &str,
) -> Result<Vec<AlbumUploadedItem>, DbError> {
    let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
        return Ok(Vec::new());
    };
    album_items_by_num(conn, album_num, false)
}

pub(crate) fn album_items_by_num(
    conn: &Connection,
    album_num: u32,
    include_checkpoints: bool,
) -> Result<Vec<AlbumUploadedItem>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT p.uid, p.pid, p.taken_at, p.taken_ts, p.discovered_at, p.media_key, p.dedup_key, p.status = 'uploaded' AS settled \
         FROM photos p JOIN users u ON u.uid = p.uid \
         WHERE u.album_num = ?1 AND p.status IN ('uploaded', 'pending') \
         AND (p.status = 'uploaded' OR p.media_key <> '') \
         ORDER BY settled DESC, p.taken_ts DESC, p.uid ASC, p.pid ASC",
    )?;
    let mut rows = stmt.query([album_num])?;
    let mut items = Vec::new();
    let mut uploaded = 0;
    while let Some(row) = rows.next()? {
        uploaded += usize::from(row.get::<_, bool>(7)?);
        items.push(album_item(row)?);
    }
    if include_checkpoints || uploaded == items.len() {
        return Ok(items);
    }
    // Pending reposts can change the year of an uploaded photo, never the number of photos.
    AlbumUploadedItem::resolve_keys(&mut items)?;
    let (settled, pending) = items.split_at_mut(uploaded);
    let mut years = HashMap::new();
    for item in pending {
        if let Some(key) = item.identity() {
            let year = years.entry(key).or_insert(item.year);
            *year = (*year).max(item.year);
        }
    }
    for item in settled {
        if let Some(year) = item.identity().and_then(|key| years.get(&key)) {
            item.year = item.year.max(*year);
        }
    }
    items.truncate(uploaded);
    Ok(items)
}

pub(crate) fn attachment_history_tx(
    conn: &Connection,
    album_name: &str,
    media: &[String],
    dedups: &[&str],
) -> Result<Vec<AlbumUploadedItem>, DbError> {
    let Some(num) = album_num_for_name_tx(conn, album_name)? else {
        return Ok(Vec::new());
    };
    // Include media-only rows linked by a known alias, but never borrow another album's keys.
    let mut stmt = conn.prepare_cached(
        "WITH hashes AS (
            SELECT value FROM json_each(?3)
            UNION
            SELECT p.dedup_key FROM photos p CROSS JOIN users u USING (uid)
            WHERE p.media_key IN (SELECT value FROM json_each(?2)) AND u.album_num = ?1
              AND p.status IN ('uploaded', 'pending') AND p.dedup_key <> ''
        ), matching AS (
            SELECT p.uid, p.pid, p.media_key FROM photos p CROSS JOIN users u USING (uid)
            WHERE p.dedup_key IN hashes AND u.album_num = ?1
              AND (p.status = 'uploaded' OR (p.status = 'pending' AND p.media_key <> ''))
        ), hits AS (
            SELECT uid, pid FROM photos WHERE media_key IN (
                SELECT value FROM json_each(?2) UNION SELECT media_key FROM matching WHERE media_key <> ''
            )
            UNION
            SELECT uid, pid FROM matching
        )
        SELECT p.uid, p.pid, p.taken_at, p.taken_ts, p.discovered_at, p.media_key, p.dedup_key
        FROM hits h CROSS JOIN photos p USING (uid, pid) CROSS JOIN users u USING (uid)
        WHERE u.album_num = ?1 AND (p.status = 'uploaded'
            OR (p.status = 'pending' AND p.media_key <> ''))",
    )?;
    let mut items = stmt
        .query_map(
            params![
                num,
                serde_json::to_string(media).map_err(|e| DbError::Runtime(e.to_string()))?,
                serde_json::to_string(dedups).map_err(|e| DbError::Runtime(e.to_string()))?,
            ],
            album_item,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    AlbumUploadedItem::resolve_keys(&mut items)?;
    Ok(items)
}

fn album_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<AlbumUploadedItem> {
    let taken_ts: Option<f64> = row.get(3)?;
    let taken_at: Option<String> = row.get(2)?;
    let discovered_at: String = row.get(4)?;
    Ok(AlbumUploadedItem {
        uid: row.get(0)?,
        pid: row.get(1)?,
        year: effective_year_from_fields(taken_ts, taken_at.as_deref(), &discovered_at),
        taken_ts,
        media_key: row.get(5)?,
        dedup_key: row.get(6)?,
    })
}

fn ensure_album_num_for_shard_write(
    conn: &Connection,
    album_name: &str,
    now: &str,
) -> Result<u32, DbError> {
    if let Some(num) = album_num_for_name_tx(conn, album_name)? {
        return Ok(num);
    }
    let num = allocate_album_num(conn)?;
    let alb = StoredAlbum::new_unconfigured(album_name, "", now);
    insert_album(conn, num, &alb)?;
    Ok(num)
}

struct ExistingShard {
    start_year: i32,
    end_year: i32,
    album_id: String,
    created_at: String,
}

fn fetch_shards_full(conn: &Connection, album_num: u32) -> Result<Vec<ExistingShard>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT album_num, start_year, end_year, album_id, sort_synced, created_at, updated_at \
         FROM album_shards WHERE album_num = ?1 ORDER BY start_year ASC",
    )?;
    let mut rows = stmt.query(params![i64::from(album_num)])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let start_year: i32 = row.get(1)?;
        let shard = crate::rows::shard_from_row(row)?;
        out.push(ExistingShard {
            start_year,
            end_year: shard.end_year,
            album_id: shard.album_id,
            created_at: shard.created_at,
        });
    }
    Ok(out)
}

fn write_shard(
    conn: &Connection,
    album_num: u32,
    start_year: i32,
    end_year: i32,
    album_id: &str,
    sort_synced: bool,
    created_at: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO album_shards (album_num, start_year, end_year, album_id, sort_synced, \
         created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(album_num, start_year) DO UPDATE SET end_year = excluded.end_year, \
         album_id = excluded.album_id, sort_synced = excluded.sort_synced, \
         created_at = excluded.created_at, updated_at = excluded.updated_at",
        params![
            i64::from(album_num),
            i64::from(start_year),
            i64::from(end_year),
            album_id,
            i64::from(sort_synced),
            created_at,
            updated_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_album_shard_tx(
    conn: &Connection,
    album_name: &str,
    start_year: i32,
    end_year: i32,
    album_id: &str,
    sort_synced: bool,
) -> Result<(), DbError> {
    reject_primary_sentinel(start_year)?;
    if start_year > end_year {
        return Err(DbError::InvalidInput(format!(
            "Invalid shard year range {start_year}-{end_year}: start_year > end_year."
        )));
    }
    if album_id.trim().is_empty() {
        return Err(DbError::InvalidInput(format!(
            "Shard {start_year}-{end_year} must have a non-empty album_id."
        )));
    }
    let now = now_utc_sql();
    let album_num = ensure_album_num_for_shard_write(conn, album_name, &now)?;

    let existing = fetch_shards_full(conn, album_num)?;
    let mut existing_created_at: Option<String> = None;
    let mut existing_meta: Option<(i32, String)> = None;
    for shard in &existing {
        if shard.start_year == start_year {
            existing_created_at = Some(shard.created_at.clone());
            existing_meta = Some((shard.end_year, shard.album_id.clone()));
            continue;
        }
        if start_year <= shard.end_year && shard.start_year <= end_year {
            return Err(DbError::InvalidInput(format!(
                "Shard {start_year}-{end_year} overlaps existing shard {}-{} of '{album_name}'.",
                shard.start_year, shard.end_year
            )));
        }
    }

    let created_at = existing_created_at.unwrap_or_else(|| now.clone());
    write_shard(
        conn,
        album_num,
        start_year,
        end_year,
        album_id,
        sort_synced,
        &created_at,
        &now,
    )?;

    // A changed range or remote id invalidates applied cover state for this target; a shrunk
    // range also moves photos that no longer fit to their new primary/shard target.
    if let Some((prev_end, prev_id)) = existing_meta
        && (prev_end != end_year || prev_id != album_id)
    {
        let shards = get_album_shards_by_num_tx(conn, album_num)?;
        let primary_album_id =
            get_album_by_num(conn, album_num)?.map_or_else(String::new, |a| a.album_id);
        let _ = remap_album_covers_tx(conn, album_num, &shards, &primary_album_id)?;
    }
    Ok(())
}

fn rewrite_shards_tx(
    conn: &Connection,
    album_num: u32,
    shards: &[AlbumShardRecord],
    now: &str,
) -> Result<(), DbError> {
    let mut prev_created: HashMap<i32, String> = fetch_shards_full(conn, album_num)?
        .into_iter()
        .map(|s| (s.start_year, s.created_at))
        .collect();
    conn.execute(
        "DELETE FROM album_shards WHERE album_num = ?1",
        params![i64::from(album_num)],
    )?;
    for shard in shards {
        let created_at = prev_created
            .remove(&shard.start_year)
            .unwrap_or_else(|| now.to_owned());
        write_shard(
            conn,
            album_num,
            shard.start_year,
            shard.end_year,
            &shard.album_id,
            shard.sort_synced,
            &created_at,
            now,
        )?;
    }
    Ok(())
}

pub(crate) fn replace_album_shards_and_primary_tx(
    conn: &Connection,
    album_name: &str,
    primary_album_id: &str,
    primary_sort_synced: bool,
    shards: &[AlbumShardRecord],
) -> Result<CoverRemapStats, DbError> {
    validate_shard_ranges(shards)?;
    let now = now_utc_sql();
    let album_num = ensure_album_num_for_shard_write(conn, album_name, &now)?;

    rewrite_shards_tx(conn, album_num, shards, &now)?;

    let mut next_alb = match get_album_by_num(conn, album_num)? {
        Some(prev) => prev,
        None => StoredAlbum::new_unconfigured(album_name, primary_album_id, &now),
    };
    primary_album_id.clone_into(&mut next_alb.album_id);
    next_alb.sort_synced = primary_sort_synced;
    next_alb.updated_at.clone_from(&now);
    insert_album(conn, album_num, &next_alb)?;
    remap_album_covers_tx(conn, album_num, shards, primary_album_id)
}

/// Replace shards while keeping the existing primary album id and sort marker
/// (in-place primary reconcile: the DB swap must not churn the primary identity).
pub(crate) fn replace_album_shards_keep_primary_tx(
    conn: &Connection,
    album_name: &str,
    shards: &[AlbumShardRecord],
) -> Result<CoverRemapStats, DbError> {
    validate_shard_ranges(shards)?;
    let now = now_utc_sql();
    let album_num = ensure_album_num_for_shard_write(conn, album_name, &now)?;
    let primary_album_id =
        get_album_by_num(conn, album_num)?.map_or_else(String::new, |a| a.album_id);
    rewrite_shards_tx(conn, album_num, shards, &now)?;
    remap_album_covers_tx(conn, album_num, shards, &primary_album_id)
}

pub(crate) fn mark_album_shard_sorted_tx(
    conn: &Connection,
    album_name: &str,
    start_year: i32,
) -> Result<(), DbError> {
    let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
        return Ok(());
    };
    conn.execute(
        "UPDATE album_shards SET sort_synced = 1, updated_at = ?1 \
         WHERE album_num = ?2 AND start_year = ?3",
        params![now_utc_sql(), i64::from(album_num), i64::from(start_year)],
    )?;
    Ok(())
}

pub(crate) fn backfill_uploaded_media_keys_tx(
    conn: &Connection,
    updates: &[(String, String, String)],
) -> Result<usize, DbError> {
    if updates.is_empty() {
        return Ok(0);
    }
    let now = now_utc_sql();
    let mut backfilled_count = 0usize;
    for (uid, pid, media_key) in updates {
        if media_key.trim().is_empty() {
            continue;
        }
        let Some(mut ph) = get_photo(conn, uid, pid)? else {
            continue;
        };
        if ph.status != PhotoStatus::Uploaded
            || ph.media_key.as_deref().is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        ph.media_key = Some(media_key.clone());
        ph.updated_at.clone_from(&now);
        crate::tx_mutations::put_photo(conn, uid, pid, &ph)?;
        backfilled_count += 1;
    }
    Ok(backfilled_count)
}

#[cfg(test)]
mod tests {
    use super::effective_year_from_fields;

    #[test]
    fn effective_year_rejects_out_of_range_and_non_finite_timestamps() {
        assert_eq!(effective_year_from_fields(Some(1e15), None, ""), 1970);
        assert_eq!(effective_year_from_fields(Some(-1e15), None, ""), 1970);
        assert_eq!(
            effective_year_from_fields(Some(253_402_300_799.0), None, ""),
            1970
        );
        assert_eq!(
            effective_year_from_fields(Some(-62_167_219_200.0), None, ""),
            1970
        );
        assert_eq!(effective_year_from_fields(Some(f64::NAN), None, ""), 1970);
        assert_eq!(
            effective_year_from_fields(Some(1_700_000_000.0), None, ""),
            2023
        );
    }
}
