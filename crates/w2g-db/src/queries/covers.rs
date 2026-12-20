//! Cover picker roster and ranked shortlists for one logical album.

use std::cmp::Ordering;
use std::collections::HashMap;

use rusqlite::{Connection, params};
use w2g_core::text::vietnamese_sort_key;

use crate::album_covers::PRIMARY_START_YEAR;
use crate::album_shards::effective_year_from_fields;
use crate::error::DbError;
use crate::records::CoverCandidate;
use crate::values::iso_to_ts;

/// Identity of the saved cover photo for one target, even when it falls outside the ranked shortlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCoverPhoto {
    pub uid: String,
    pub pid: String,
    pub ext: String,
    pub media_key: String,
}

/// One configured album target. The name is the logical album name, even for a shard.
#[derive(Debug, PartialEq)]
pub struct CoverTargetRow {
    pub album_num: u32,
    pub album_name: String,
    pub start_year: i32,
    pub end_year: i32,
    pub media_key: Option<String>,
    pub cover_photo: Option<SavedCoverPhoto>,
    pub candidates: Vec<CoverCandidate>,
}

pub(crate) fn query_cover_targets(
    conn: &Connection,
    focus: Option<&str>,
    limit: usize,
) -> Result<Vec<CoverTargetRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "WITH targets(album_num, name, start_year, end_year) AS (
            SELECT album_num, name, ?1, ?2 FROM albums WHERE configured = 1
            UNION ALL
            SELECT a.album_num, a.name, s.start_year, s.end_year
            FROM album_shards s JOIN albums a USING (album_num) WHERE a.configured = 1
         )
         SELECT t.album_num, t.name, t.start_year, t.end_year, c.media_key,
                c.uid, c.pid, p.ext
         FROM targets t
         LEFT JOIN album_covers c USING (album_num, start_year)
         LEFT JOIN photos p ON p.uid = c.uid AND p.pid = c.pid",
    )?;
    let mut targets = stmt
        .query_map(params![PRIMARY_START_YEAR, i32::MAX], |row| {
            let media_key: Option<String> = row.get(4)?;
            let uid: Option<String> = row.get(5)?;
            let pid: Option<String> = row.get(6)?;
            let ext: Option<String> = row.get(7)?;
            let cover_photo = match (uid, pid, media_key.as_ref()) {
                (Some(uid), Some(pid), Some(key)) if !uid.is_empty() && !pid.is_empty() => {
                    Some(SavedCoverPhoto {
                        uid,
                        pid,
                        ext: ext.unwrap_or_else(|| ".jpg".to_owned()),
                        media_key: key.clone(),
                    })
                }
                _ => None,
            };
            Ok(CoverTargetRow {
                album_num: row.get(0)?,
                album_name: row.get(1)?,
                start_year: row.get(2)?,
                end_year: row.get(3)?,
                media_key,
                cover_photo,
                candidates: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    targets.sort_by_cached_key(|t| {
        (
            vietnamese_sort_key(&t.album_name),
            t.album_num,
            t.start_year,
        )
    });
    if let Some(name) = focus
        && let Some(first) = targets.iter().position(|t| t.album_name == name)
    {
        let num = targets[first].album_num;
        let group = &mut targets[first..];
        let years: Vec<_> = group
            .iter()
            .skip(1)
            .take_while(|t| t.album_num == num)
            .map(|t| (t.start_year, t.end_year))
            .collect();
        let mut lists = ranked_candidates(conn, num, &years, Some(limit), None)?;
        for target in group.iter_mut().take_while(|t| t.album_num == num) {
            target.candidates = lists.remove(&target.start_year).unwrap_or_default();
        }
    }
    Ok(targets)
}

fn rank(a: &CoverCandidate, b: &CoverCandidate) -> Ordering {
    b.photo_score
        .total_cmp(&a.photo_score)
        .then_with(|| {
            b.taken_ts
                .unwrap_or_default()
                .total_cmp(&a.taken_ts.unwrap_or_default())
        })
        .then_with(|| a.pid.cmp(&b.pid))
}

/// Read uploaded, keyed photos once for the album, regardless of its shard count.
/// Keep bounded lists sorted as we go so a large split album needs no full sort.
pub(crate) fn ranked_candidates(
    conn: &Connection,
    album_num: u32,
    shards: &[(i32, i32)],
    limit: Option<usize>,
    since: Option<f64>,
) -> Result<HashMap<i32, Vec<CoverCandidate>>, DbError> {
    let cap = limit.filter(|&n| n > 0).unwrap_or(usize::MAX);
    // Drive the join from the album's UIDs, never from the global uploaded index.
    let mut stmt = conn.prepare_cached(
        "SELECT p.uid, p.pid, p.ext, p.media_key, p.filename, p.photo_score,
                p.taken_at, p.taken_ts, p.discovered_at
         FROM users u CROSS JOIN photos p ON p.uid = u.uid
         WHERE u.album_num = ?1 AND p.status = 'uploaded' AND p.media_key <> ''",
    )?;
    let mut rows = stmt.query(params![album_num])?;
    let mut lists: HashMap<i32, Vec<CoverCandidate>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let taken_ts: Option<f64> = row.get(7)?;
        let discovered_at: String = if taken_ts.is_none() && (since.is_some() || !shards.is_empty())
        {
            row.get(8)?
        } else {
            String::new()
        };
        if let Some(min_ts) = since
            && taken_ts
                .or_else(|| iso_to_ts(Some(&discovered_at)))
                .unwrap_or(f64::NEG_INFINITY)
                < min_ts
        {
            continue;
        }
        let key = if shards.is_empty() {
            PRIMARY_START_YEAR
        } else {
            let fallback: Option<String> = if taken_ts.is_none() {
                row.get(6)?
            } else {
                None
            };
            let year = effective_year_from_fields(taken_ts, fallback.as_deref(), &discovered_at);
            shards
                .iter()
                .find(|&&(start, end)| (start..=end).contains(&year))
                .map_or(PRIMARY_START_YEAR, |&(start, _)| start)
        };
        let list = lists.entry(key).or_default();
        let photo_score: f64 = row.get(5)?;
        if list.len() == cap
            && list
                .last()
                .is_some_and(|last| last.photo_score > photo_score)
        {
            continue;
        }
        let candidate = CoverCandidate {
            uid: row.get(0)?,
            pid: row.get(1)?,
            ext: row.get(2)?,
            media_key: row.get(3)?,
            filename: row.get(4)?,
            photo_score,
            taken_at: row.get(6)?,
            taken_ts,
        };
        if cap == usize::MAX {
            list.push(candidate);
        } else {
            let pos = list.partition_point(|item| !rank(item, &candidate).is_gt());
            if pos < cap {
                if list.len() == cap {
                    list.pop();
                }
                list.insert(pos, candidate);
            }
        }
    }
    if cap == usize::MAX {
        for list in lists.values_mut() {
            list.sort_by(rank);
        }
    }
    Ok(lists)
}
