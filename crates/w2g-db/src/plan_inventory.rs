//! Read the album registry, slot ownership and optional pending counts at a single SQLite revision.

use std::collections::BTreeMap;

use rusqlite::Connection;
use w2g_core::config_profiles::AlbumEntry;

use crate::DbError;
use crate::albums::list_configured_albums_tx;

/// Local registry and observed pending rows. This never predicts future discovery.
#[derive(Debug, Default)]
pub struct PlanInventory {
    pub configured: Vec<AlbumEntry>,
    pub albums: BTreeMap<String, PlanAlbumRecord>,
    pub pending_by_uid: BTreeMap<String, u64>,
}

/// The closed year range and exact saved Google Photos ID for one routing slot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PlanShard {
    pub start_year: i32,
    pub end_year: i32,
    pub remote_id: String,
}
#[derive(Debug, PartialEq, Eq)]
pub struct PlanAlbumRecord {
    pub number: u32,
    pub primary: Option<String>,
    pub shards: Vec<PlanShard>,
    pub conflicting: bool,
}

impl PlanAlbumRecord {
    /// Duplicate remote identities or overlapping local routes cannot authorize one target.
    /// Both snapshot readers order stored ranges by their first year.
    #[must_use]
    pub fn ambiguous(&self) -> bool {
        self.conflicting
            || self.shards.iter().any(|s| s.start_year > s.end_year)
            || self
                .shards
                .windows(2)
                .any(|pair| pair[0].end_year >= pair[1].start_year)
    }
}

fn count_at(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let count = row.get::<_, i64>(index)?;
    u64::try_from(count).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            Box::new(err),
        )
    })
}

pub(crate) fn read(
    conn: &Connection,
    count_pending: bool,
    watch: Option<&crate::PendingAttemptsByUid>,
) -> Result<PlanInventory, DbError> {
    let configured = list_configured_albums_tx(conn)?;
    let mut albums = BTreeMap::new();
    let mut owners = BTreeMap::<String, usize>::new();
    let mut stmt = conn.prepare("SELECT name, album_num, NULLIF(album_id, '') FROM albums")?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (name, number, primary) = row?;
        if let Some(id) = &primary {
            *owners.entry(id.clone()).or_default() += 1;
        }
        albums.insert(
            name,
            PlanAlbumRecord {
                number,
                primary,
                shards: Vec::new(),
                conflicting: false,
            },
        );
    }
    let mut stmt = conn.prepare(
        "SELECT a.name, s.start_year, s.end_year, s.album_id FROM album_shards s
         LEFT JOIN albums a USING (album_num) ORDER BY s.album_num, s.start_year",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, i32>(1)?,
            r.get::<_, i32>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (name, start_year, end_year, id) = row?;
        *owners.entry(id.clone()).or_default() += 1;
        if let Some(album) = name.and_then(|name| albums.get_mut(&name)) {
            album.shards.push(PlanShard {
                start_year,
                end_year,
                remote_id: id,
            });
        }
    }
    for album in albums.values_mut() {
        album.conflicting = album
            .primary
            .iter()
            .chain(album.shards.iter().map(|s| &s.remote_id))
            .any(|id| owners.get(id).is_some_and(|count| *count > 1));
    }
    let mut pending_by_uid = BTreeMap::new();
    if count_pending && let Some(windows) = watch {
        let sql = format!(
            "SELECT COUNT(*) FROM photos p WHERE p.uid=?1 AND p.post_id=?2 AND p.status='pending' {}",
            crate::watch_rechecks::FIRST_ATTEMPT_FILTER
        );
        let mut count = conn.prepare(&sql)?;
        let mut pending_posts = conn.prepare("SELECT DISTINCT p.post_id FROM photos p INNER JOIN posts po ON po.uid=p.uid AND po.post_id=p.post_id WHERE p.uid=?1 AND p.status='pending'")?;
        for (uid, window) in windows {
            let mut total = 0_u64;
            for row in pending_posts.query_map([uid], |r| r.get::<_, String>(0))? {
                let post = row?;
                let attempts = window.for_post(&post);
                total += count.query_row(
                    rusqlite::params![uid, post, attempts.start(), attempts.end()],
                    |r| count_at(r, 0),
                )?;
            }
            pending_by_uid.insert(uid.clone(), total);
        }
    } else if count_pending {
        let mut stmt =
            conn.prepare("SELECT uid, COUNT(*) FROM photos WHERE status='pending' GROUP BY uid")?;
        pending_by_uid = stmt
            .query_map([], |r| Ok((r.get(0)?, count_at(r, 1)?)))?
            .collect::<Result<_, _>>()?;
    }
    Ok(PlanInventory {
        configured,
        albums,
        pending_by_uid,
    })
}
