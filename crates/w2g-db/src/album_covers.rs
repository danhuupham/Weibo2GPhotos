//! Album cover picks keyed by Google Photos album target (primary album or year shard), over SQLite.

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use w2g_core::datetime::format_album_shard_title;
use w2g_core::models::PhotoStatus;

use crate::album_shards::{
    effective_photo_year, effective_year_from_fields, get_album_shards_by_num_tx,
};
use crate::error::DbError;
use crate::queries::PhotoDetail;
use crate::records::{AlbumCoverRecord, AlbumShardRecord, CoverSlotKey, CoverSlotSnapshot};
use crate::rows::{
    COVER_COLUMNS, cover_from_row, get_album_by_num, get_photo, insert_cover, query_one,
};
use crate::values::{now_utc_sql, truncate_error};

/// `start_year` key sentinel of a cover targeting the primary Google Photos album.
pub(crate) const PRIMARY_START_YEAR: i32 = i32::MIN;

/// Summary of one album cover remap after its shards or primary album id changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverRemapStats {
    /// Rows left at their original target key.
    pub kept: usize,
    /// Rows relocated to another target key.
    pub moved: usize,
    /// Rows removed because their photo is gone/not uploaded or lost a target collision.
    pub deleted: usize,
    /// Contested targets as `(winner, loser, target_title)` with identities `"<uid>:<pid>"`.
    pub collisions: Vec<(String, String, String)>,
}

/// Read one cover pick; a missing row reads as `None`.
pub(crate) fn get_cover_tx(
    conn: &Connection,
    album_num: u32,
    start_year: i32,
) -> Result<Option<AlbumCoverRecord>, DbError> {
    let sql = format!(
        "SELECT {COVER_COLUMNS} FROM album_covers WHERE album_num = ?1 AND start_year = ?2"
    );
    query_one(
        conn,
        &sql,
        params![i64::from(album_num), i64::from(start_year)],
        cover_from_row,
    )
}

/// List cover picks, optionally filtered to one album, ordered by target key.
pub(crate) fn list_covers_tx(
    conn: &Connection,
    album_num: Option<u32>,
) -> Result<Vec<AlbumCoverRecord>, DbError> {
    let (sql, values): (String, Vec<rusqlite::types::Value>) = match album_num {
        Some(num) => (
            format!(
                "SELECT {COVER_COLUMNS} FROM album_covers WHERE album_num = ?1 \
                 ORDER BY start_year ASC"
            ),
            vec![rusqlite::types::Value::Integer(i64::from(num))],
        ),
        None => (
            format!(
                "SELECT {COVER_COLUMNS} FROM album_covers ORDER BY album_num ASC, start_year ASC"
            ),
            Vec::new(),
        ),
    };
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(cover_from_row(row)?);
    }
    Ok(out)
}

/// Upsert one cover pick.
pub(crate) fn put_cover_tx(conn: &Connection, record: &AlbumCoverRecord) -> Result<(), DbError> {
    insert_cover(conn, record)
}

/// Remove one cover pick, returning whether a row existed.
pub(crate) fn remove_cover_tx(
    conn: &Connection,
    album_num: u32,
    start_year: i32,
) -> Result<bool, DbError> {
    let affected = conn.execute(
        "DELETE FROM album_covers WHERE album_num = ?1 AND start_year = ?2",
        params![i64::from(album_num), i64::from(start_year)],
    )?;
    Ok(affected > 0)
}

fn snapshot_matches(current: &AlbumCoverRecord, snapshot: &AlbumCoverRecord) -> bool {
    current.uid == snapshot.uid
        && current.pid == snapshot.pid
        && current.media_key == snapshot.media_key
        && current.picked_at == snapshot.picked_at
        && current.applied_album_id == snapshot.applied_album_id
}

/// Compare-and-set a cover pick as applied; fails when the snapshot no longer matches the row.
pub(crate) fn mark_applied_tx(
    conn: &Connection,
    snapshot: &AlbumCoverRecord,
    album_id: &str,
    cover_id: &str,
) -> Result<bool, DbError> {
    let Some(mut current) = get_cover_tx(conn, snapshot.album_num, snapshot.start_year)? else {
        return Ok(false);
    };
    if !snapshot_matches(&current, snapshot) {
        return Ok(false);
    }
    let now = now_utc_sql();
    current.applied_cover_id = Some(cover_id.to_owned());
    current.applied_album_id = Some(album_id.to_owned());
    current.applied_at = Some(now.clone());
    current.last_error = None;
    current.updated_at = now;
    put_cover_tx(conn, &current)?;
    Ok(true)
}

/// Compare-and-set a pick as failed; a row changed or remapped since the snapshot is left alone.
pub(crate) fn mark_failed_tx(
    conn: &Connection,
    snapshot: &AlbumCoverRecord,
    error: &str,
) -> Result<bool, DbError> {
    let Some(mut current) = get_cover_tx(conn, snapshot.album_num, snapshot.start_year)? else {
        return Ok(false);
    };
    if !snapshot_matches(&current, snapshot) {
        return Ok(false);
    }
    current.last_error = Some(truncate_error(error));
    current.updated_at = now_utc_sql();
    put_cover_tx(conn, &current)?;
    Ok(true)
}

fn clear_applied(record: &mut AlbumCoverRecord, clear_error: bool) -> bool {
    let changed = record.applied_cover_id.is_some()
        || record.applied_album_id.is_some()
        || record.applied_at.is_some()
        || (clear_error && record.last_error.is_some());
    record.applied_cover_id = None;
    record.applied_album_id = None;
    record.applied_at = None;
    if clear_error {
        record.last_error = None;
    }
    changed
}

/// Clear only the applied markers of the cover pick at one target, keeping the pick.
pub(crate) fn clear_applied_state_tx(
    conn: &Connection,
    album_num: u32,
    start_year: i32,
) -> Result<bool, DbError> {
    let Some(mut row) = get_cover_tx(conn, album_num, start_year)? else {
        return Ok(false);
    };
    if !clear_applied(&mut row, false) {
        return Ok(false);
    }
    row.updated_at = now_utc_sql();
    put_cover_tx(conn, &row)?;
    Ok(true)
}

/// Return whether `album_num` owns any cover pick.
pub(crate) fn has_album_covers_tx(conn: &Connection, album_num: u32) -> Result<bool, DbError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM album_covers WHERE album_num = ?1",
        params![i64::from(album_num)],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Delete every cover pick of `album_num`, returning the removed row count.
pub(crate) fn delete_album_covers_tx(conn: &Connection, album_num: u32) -> Result<usize, DbError> {
    let affected = conn.execute(
        "DELETE FROM album_covers WHERE album_num = ?1",
        params![i64::from(album_num)],
    )?;
    Ok(affected)
}

/// Delete cover picks whose photo row is missing or no longer `Uploaded`.
pub(crate) fn clear_stale_covers_tx(conn: &Connection) -> Result<usize, DbError> {
    let rows = list_covers_tx(conn, None)?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut stale = Vec::new();
    for row in &rows {
        let keep = match get_photo(conn, &row.uid, &row.pid)? {
            Some(photo) => photo.status == PhotoStatus::Uploaded,
            None => false,
        };
        if !keep {
            stale.push((row.album_num, row.start_year));
        }
    }
    for (album_num, start_year) in &stale {
        conn.execute(
            "DELETE FROM album_covers WHERE album_num = ?1 AND start_year = ?2",
            params![i64::from(*album_num), i64::from(*start_year)],
        )?;
    }
    Ok(stale.len())
}

/// One resolved cover target of an uploaded photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoverSlot {
    pub album_num: u32,
    pub start_year: i32,
    pub end_year: i32,
    pub album_id: String,
    pub album_name: String,
    pub media_key: String,
    pub dedup_key: Option<String>,
}

impl CoverSlot {
    pub(crate) fn key(&self) -> CoverSlotKey {
        CoverSlotKey {
            album_num: self.album_num,
            start_year: self.start_year,
        }
    }

    /// Google Photos title of the target (`<Name>` for the primary, `<Name> <Start>–<End>` for a shard).
    pub(crate) fn title(&self) -> String {
        if self.start_year == PRIMARY_START_YEAR {
            self.album_name.clone()
        } else {
            format_album_shard_title(&self.album_name, self.start_year, self.end_year)
        }
    }
}

struct CoverTarget {
    start_year: i32,
    end_year: i32,
    album_id: String,
}

fn shard_for_year(shards: &[AlbumShardRecord], year: i32) -> Option<&AlbumShardRecord> {
    shards
        .iter()
        .find(|shard| year >= shard.start_year && year <= shard.end_year)
}

fn target_for_year(shards: &[AlbumShardRecord], primary_album_id: &str, year: i32) -> CoverTarget {
    if let Some(shard) = shard_for_year(shards, year) {
        return CoverTarget {
            start_year: shard.start_year,
            end_year: shard.end_year,
            album_id: shard.album_id.clone(),
        };
    }
    CoverTarget {
        start_year: PRIMARY_START_YEAR,
        end_year: i32::MAX,
        album_id: primary_album_id.to_owned(),
    }
}

fn target_title(album_name: &str, target: &CoverTarget) -> String {
    if target.start_year == PRIMARY_START_YEAR {
        album_name.to_owned()
    } else {
        format_album_shard_title(album_name, target.start_year, target.end_year)
    }
}

fn clean_media_key(media_key: Option<&str>) -> Option<&str> {
    media_key.map(str::trim).filter(|key| !key.is_empty())
}

/// Resolve the slot from a detail loaded on the same read transaction.
pub(crate) fn cover_slot_from_detail_tx(
    conn: &Connection,
    detail: &PhotoDetail,
) -> Result<Option<CoverSlotSnapshot>, DbError> {
    let item = &detail.item;
    if item.status != PhotoStatus::Uploaded.as_str()
        || clean_media_key(detail.media_key.as_deref()).is_none()
    {
        return Ok(None);
    }
    let Some(name) = item.album_name.as_deref() else {
        return Ok(None);
    };
    let Some((album_num, album_id)) = query_one(
        conn,
        "SELECT album_num, album_id FROM albums WHERE name = ?1",
        params![name],
        |row| Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?)),
    )?
    else {
        return Ok(None);
    };
    let shards = get_album_shards_by_num_tx(conn, album_num)?;
    let year = effective_year_from_fields(
        item.taken_ts,
        item.taken_at.as_deref(),
        &detail.discovered_at,
    );
    let target = target_for_year(&shards, &album_id, year);
    Ok(Some(CoverSlotSnapshot {
        key: CoverSlotKey {
            album_num,
            start_year: target.start_year,
        },
        album_id: target.album_id,
    }))
}

fn build_slot(
    album_num: u32,
    album_name: &str,
    primary_album_id: &str,
    shards: &[AlbumShardRecord],
    year: i32,
    media_key: String,
    dedup_key: Option<String>,
) -> CoverSlot {
    let target = target_for_year(shards, primary_album_id, year);
    CoverSlot {
        album_num,
        start_year: target.start_year,
        end_year: target.end_year,
        album_id: target.album_id,
        album_name: album_name.to_owned(),
        media_key,
        dedup_key,
    }
}

/// Resolve one uploaded photo to its cover target slot.
pub(crate) fn resolve_photo_cover_slot_tx(
    conn: &Connection,
    uid: &str,
    pid: &str,
) -> Result<Option<CoverSlot>, DbError> {
    let Some(photo) = get_photo(conn, uid, pid)? else {
        return Ok(None);
    };
    if photo.status != PhotoStatus::Uploaded {
        return Ok(None);
    }
    let Some(media_key) = clean_media_key(photo.media_key.as_deref()).map(str::to_owned) else {
        return Ok(None);
    };
    let Some(user) = crate::rows::get_user(conn, uid)? else {
        return Ok(None);
    };
    let Some(album_num) = user.album_num else {
        return Ok(None);
    };
    let Some(album) = get_album_by_num(conn, album_num)? else {
        return Ok(None);
    };
    let shards = get_album_shards_by_num_tx(conn, album_num)?;
    Ok(Some(build_slot(
        album_num,
        &album.name,
        &album.album_id,
        &shards,
        effective_photo_year(&photo),
        media_key,
        photo.dedup_key,
    )))
}

/// Compare the saved pick and photo route against the Loupe's immutable apply request.
pub(crate) fn pinned_cover_matches_tx(
    conn: &Connection,
    pick: &AlbumCoverRecord,
    album_id: &str,
) -> Result<bool, DbError> {
    if album_id.trim().is_empty()
        || get_cover_tx(conn, pick.album_num, pick.start_year)?.as_ref() != Some(pick)
    {
        return Ok(false);
    }
    Ok(
        resolve_photo_cover_slot_tx(conn, &pick.uid, &pick.pid)?.is_some_and(|slot| {
            slot.album_num == pick.album_num
                && slot.start_year == pick.start_year
                && slot.album_id == album_id
                && slot.media_key == pick.media_key
                && slot.dedup_key == pick.dedup_key
        }),
    )
}

fn cover_identity(record: &AlbumCoverRecord) -> String {
    format!("{}:{}", record.uid, record.pid)
}

/// Descending pick order: `picked_at`, then `pid`, then `uid`.
fn beats(candidate: &AlbumCoverRecord, current: &AlbumCoverRecord) -> bool {
    candidate
        .picked_at
        .cmp(&current.picked_at)
        .then_with(|| candidate.pid.cmp(&current.pid))
        .then_with(|| candidate.uid.cmp(&current.uid))
        .is_gt()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowOutcome {
    Kept,
    Moved,
    Deleted,
}

struct CoverPlacement {
    origin: i32,
    record: AlbumCoverRecord,
}

/// Immutable inputs shared by every row of one remap.
struct RemapCtx<'a> {
    album_name: &'a str,
    new_shards: &'a [AlbumShardRecord],
    new_primary_album_id: &'a str,
    now: &'a str,
}

enum RowClass {
    Kept,
    Moved,
    Deleted,
}

fn classify_cover_row(
    conn: &Connection,
    ctx: &RemapCtx<'_>,
    row: AlbumCoverRecord,
    survivors: &mut BTreeMap<i32, CoverPlacement>,
    movers: &mut Vec<(i32, i32, AlbumCoverRecord, String)>,
) -> Result<RowClass, DbError> {
    let photo = get_photo(conn, &row.uid, &row.pid)?;
    let Some(photo) = photo.filter(|photo| photo.status == PhotoStatus::Uploaded) else {
        return Ok(RowClass::Deleted);
    };
    let target = target_for_year(
        ctx.new_shards,
        ctx.new_primary_album_id,
        effective_photo_year(&photo),
    );
    let title = target_title(ctx.album_name, &target);
    if target.start_year == row.start_year {
        let same_id = !target.album_id.trim().is_empty()
            && row.applied_album_id.as_deref() == Some(target.album_id.as_str());
        let origin = row.start_year;
        let mut record = row;
        if !same_id {
            clear_applied(&mut record, true);
            record.updated_at.clone_from(&ctx.now.to_owned());
        }
        survivors.insert(origin, CoverPlacement { origin, record });
        return Ok(RowClass::Kept);
    }
    let origin = row.start_year;
    let mut record = row;
    clear_applied(&mut record, true);
    record.start_year = target.start_year;
    record.updated_at.clone_from(&ctx.now.to_owned());
    movers.push((origin, target.start_year, record, title));
    Ok(RowClass::Moved)
}

/// Remap every cover pick of `album_num` onto the given shards and primary album id.
///
/// Stale picks are deleted, picks whose year moved to another target are relocated, and two
/// picks landing on one target keep the winner by `picked_at`/`pid`/`uid` descending order.
pub(crate) fn remap_album_covers_tx(
    conn: &Connection,
    album_num: u32,
    new_shards: &[AlbumShardRecord],
    new_primary_album_id: &str,
) -> Result<CoverRemapStats, DbError> {
    let Some(album) = get_album_by_num(conn, album_num)? else {
        return Ok(CoverRemapStats::default());
    };
    let album_name = album.name;
    let rows = list_covers_tx(conn, Some(album_num))?;
    if rows.is_empty() {
        return Ok(CoverRemapStats::default());
    }
    let now = now_utc_sql();
    let mut outcomes: BTreeMap<i32, RowOutcome> = rows
        .iter()
        .map(|row| (row.start_year, RowOutcome::Kept))
        .collect();
    let mut survivors: BTreeMap<i32, CoverPlacement> = BTreeMap::new();
    let mut movers: Vec<(i32, i32, AlbumCoverRecord, String)> = Vec::new();
    let ctx = RemapCtx {
        album_name: &album_name,
        new_shards,
        new_primary_album_id,
        now: &now,
    };

    for row in rows {
        let origin = row.start_year;
        match classify_cover_row(conn, &ctx, row, &mut survivors, &mut movers)? {
            RowClass::Kept | RowClass::Moved => {}
            RowClass::Deleted => {
                outcomes.insert(origin, RowOutcome::Deleted);
            }
        }
    }

    let mut collisions = Vec::new();
    for (origin, target_key, candidate, title) in movers {
        if let Some(existing) = survivors.get(&target_key) {
            if beats(&candidate, &existing.record) {
                collisions.push((
                    cover_identity(&candidate),
                    cover_identity(&existing.record),
                    title,
                ));
                let displaced = existing.origin;
                outcomes.insert(displaced, RowOutcome::Deleted);
                outcomes.insert(origin, RowOutcome::Moved);
                survivors.insert(
                    target_key,
                    CoverPlacement {
                        origin,
                        record: candidate,
                    },
                );
            } else {
                collisions.push((
                    cover_identity(&existing.record),
                    cover_identity(&candidate),
                    title,
                ));
                outcomes.insert(origin, RowOutcome::Deleted);
            }
        } else {
            outcomes.insert(origin, RowOutcome::Moved);
            survivors.insert(
                target_key,
                CoverPlacement {
                    origin,
                    record: candidate,
                },
            );
        }
    }

    let stats = CoverRemapStats {
        kept: outcomes
            .values()
            .filter(|outcome| **outcome == RowOutcome::Kept)
            .count(),
        moved: outcomes
            .values()
            .filter(|outcome| **outcome == RowOutcome::Moved)
            .count(),
        deleted: outcomes
            .values()
            .filter(|outcome| **outcome == RowOutcome::Deleted)
            .count(),
        collisions,
    };

    conn.execute(
        "DELETE FROM album_covers WHERE album_num = ?1",
        params![i64::from(album_num)],
    )?;
    for placement in survivors.values() {
        insert_cover(conn, &placement.record)?;
    }
    Ok(stats)
}
