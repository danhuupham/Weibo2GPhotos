//! Local identity and binding snapshot for explicitly selected photo cleanup.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, Row};

use crate::DbError;
use crate::album_shards::{effective_year_from_fields, get_album_shards_by_num_tx};
use crate::records::AlbumShardRecord;

/// One tracked photo connected to the reviewed selection by a local library key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoCleanupRow {
    pub target: (String, String),
    pub status: String,
    pub dedup_key: Option<String>,
    pub media_key: Option<String>,
    pub album_num: Option<u32>,
    pub album_name: Option<String>,
    pub configured: bool,
    pub primary_id: Option<String>,
    pub covering_shards: Vec<(i32, i32, String)>,
    pub conflicting_bindings: Vec<String>,
}

impl PhotoCleanupRow {
    /// The row has a configured owner and a well-formed effective saved destination.
    #[must_use]
    pub fn has_saved_destination(&self) -> bool {
        self.configured
            && self.album_num.is_some()
            && self
                .album_name
                .as_deref()
                .is_some_and(|name| !name.is_empty())
            && self
                .primary_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
            && self
                .effective_binding()
                .is_some_and(|(_, _, id)| canonical_cleanup_key(Some(id)) == Some(id))
    }

    fn effective_binding(&self) -> Option<(u32, Option<i32>, &str)> {
        let number = self.album_num?;
        match self.covering_shards.as_slice() {
            [] => self.primary_id.as_deref().map(|id| (number, None, id)),
            [(start, _, id)] => Some((number, Some(*start), id)),
            _ => None,
        }
    }
}

/// Compare saved identities using Rust's Unicode whitespace rules. Callers
/// still need an original, unpadded key before sending a mutation.
#[must_use]
pub fn canonical_cleanup_key(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|key| !key.is_empty())
}

fn row_key<'row>(row: &'row Row<'_>, index: usize) -> Result<Option<&'row str>, DbError> {
    let raw = row.get_ref(index)?;
    let key = raw.as_str_or_null().map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(index, raw.data_type(), Box::new(err))
    })?;
    Ok(canonical_cleanup_key(key))
}

fn matching_targets(
    conn: &Connection,
    targets: &[(String, String)],
) -> Result<BTreeSet<(String, String)>, DbError> {
    let mut selected =
        conn.prepare_cached("SELECT dedup_key, media_key FROM photos WHERE uid = ?1 AND pid = ?2")?;
    let mut dedup = HashSet::new();
    let mut media = HashSet::new();
    for (uid, pid) in targets {
        let mut rows = selected.query([uid, pid])?;
        if let Some(row) = rows.next()? {
            dedup.extend(row_key(row, 0)?.map(str::to_owned));
            media.extend(row_key(row, 1)?.map(str::to_owned));
        }
    }

    let mut matched: BTreeSet<_> = targets.iter().cloned().collect();
    if dedup.is_empty() && media.is_empty() {
        return Ok(matched);
    }
    // SQLite trim() removes only ASCII spaces by default. Stream the two key
    // columns and borrow their text to match Rust trim() on both namespaces.
    // Materialize only matches; unrelated photo metadata never leaves SQLite.
    let mut stmt = conn.prepare_cached(
        "SELECT uid, pid, dedup_key, media_key FROM photos
         WHERE dedup_key <> '' OR media_key <> ''",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row_key(row, 2)?.is_some_and(|key| dedup.contains(key))
            || row_key(row, 3)?.is_some_and(|key| media.contains(key))
        {
            matched.insert((row.get(0)?, row.get(1)?));
        }
    }
    Ok(matched)
}

type SavedSlots = HashMap<String, Vec<(u32, Option<i32>, String)>>;

fn saved_slots(conn: &Connection, wanted: &HashSet<&str>) -> Result<SavedSlots, DbError> {
    if wanted.is_empty() {
        return Ok(SavedSlots::new());
    }
    // Include retired albums and other years too: they still own these saved
    // IDs. Only the selected photo's exact effective slot is excluded below.
    let mut stmt = conn.prepare_cached(
        "SELECT album_num, NULL, name, album_id FROM albums WHERE album_id <> ''
         UNION ALL
         SELECT a.album_num, s.start_year, a.name, s.album_id
         FROM album_shards s JOIN albums a USING (album_num) WHERE s.album_id <> ''",
    )?;
    let mut rows = stmt.query([])?;
    let mut slots = SavedSlots::new();
    while let Some(row) = rows.next()? {
        let Some(id) = row_key(row, 3)?.filter(|id| wanted.contains(id)) else {
            continue;
        };
        let number: u32 = row.get(0)?;
        let year: Option<i32> = row.get(1)?;
        let name: String = row.get(2)?;
        let label = match year {
            Some(start) => format!("{name} (shard starting in {start})"),
            None => name,
        };
        slots
            .entry(id.to_owned())
            .or_default()
            .push((number, year, label));
    }
    Ok(slots)
}

fn conflicting_bindings(row: &PhotoCleanupRow, slots: &SavedSlots) -> Vec<String> {
    let Some((number, year, id)) = row.effective_binding() else {
        return Vec::new();
    };
    canonical_cleanup_key(Some(id))
        .and_then(|id| slots.get(id))
        .into_iter()
        .flatten()
        .filter(|(other, start, _)| (*other, *start) != (number, year))
        .map(|(_, _, label)| label.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn query_rows(
    conn: &Connection,
    targets: &[(String, String)],
) -> Result<Vec<PhotoCleanupRow>, DbError> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let matched = matching_targets(conn, targets)?;
    let wanted =
        serde_json::to_string(&matched).map_err(|err| DbError::Runtime(err.to_string()))?;
    let mut stmt = conn.prepare_cached(
        "SELECT p.uid, p.pid, p.status, p.dedup_key, p.media_key,
                a.album_num, a.name, a.album_id, p.taken_ts, p.taken_at, p.discovered_at,
                COALESCE(a.configured, 0)
         FROM json_each(?1) m JOIN photos p
         ON p.uid = json_extract(m.value, '$[0]') AND p.pid = json_extract(m.value, '$[1]')
         LEFT JOIN users u ON p.uid = u.uid
         LEFT JOIN albums a ON a.album_num = u.album_num
         ORDER BY p.uid, p.pid",
    )?;
    let mut rows = stmt.query([wanted])?;
    let mut aliases = Vec::new();
    let mut shards = HashMap::<u32, Vec<AlbumShardRecord>>::new();
    while let Some(row) = rows.next()? {
        let number = row.get::<_, Option<u32>>(5)?;
        let covering_shards = if let Some(number) = number {
            let taken_at: Option<String> = row.get(9)?;
            let discovered_at: String = row.get(10)?;
            let year = effective_year_from_fields(row.get(8)?, taken_at.as_deref(), &discovered_at);
            if let std::collections::hash_map::Entry::Vacant(entry) = shards.entry(number) {
                entry.insert(get_album_shards_by_num_tx(conn, number)?);
            }
            shards[&number]
                .iter()
                .filter(|shard| (shard.start_year..=shard.end_year).contains(&year))
                .map(|shard| (shard.start_year, shard.end_year, shard.album_id.clone()))
                .collect()
        } else {
            Vec::new()
        };
        aliases.push(PhotoCleanupRow {
            target: (row.get(0)?, row.get(1)?),
            status: row.get(2)?,
            dedup_key: row.get(3)?,
            media_key: row.get(4)?,
            album_num: number,
            album_name: row.get(6)?,
            configured: row.get(11)?,
            primary_id: row.get(7)?,
            covering_shards,
            conflicting_bindings: Vec::new(),
        });
    }
    let wanted_slots = aliases
        .iter()
        .filter_map(PhotoCleanupRow::effective_binding)
        .filter_map(|(_, _, id)| canonical_cleanup_key(Some(id)))
        .collect();
    let slots = saved_slots(conn, &wanted_slots)?;
    for owner in &mut aliases {
        owner.conflicting_bindings = conflicting_bindings(owner, &slots);
    }
    Ok(aliases)
}
