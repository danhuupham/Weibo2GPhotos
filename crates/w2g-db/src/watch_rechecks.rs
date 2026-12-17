//! Bounded Live Watch detail tickets persisted in the existing SQLite meta store.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::DbError;
use crate::rows::query_one;

const META_KEY: &str = "watch_late_photo_rechecks_v1";
const MAX_PENDING: usize = 128;
const FIRST_DELAY: i64 = 30 * 60;
const RETRY_DELAY: i64 = 10 * 60;
const MAX_INITIAL_AGE: i64 = 2 * 60 * 60;
const EXPIRES_AFTER: i64 = 3 * 60 * 60;
const MAX_ATTEMPTS: u8 = 2;
const ADD_ONLY_PREFIX: &str = "watch_add_only:";

// Use the existing meta primary-key index. JSON identity keeps UID/PID delimiters unambiguous.
pub(crate) const IS_WATCH_ADD_ONLY: &str =
    "EXISTS(SELECT 1 FROM meta WHERE key = 'watch_add_only:' || json_array(p.uid, p.pid))";

const CURRENT_ROUTE_SQL: &str = "a.configured = 1 AND trim(a.album_id) <> ''
    AND EXISTS(SELECT 1 FROM json_each(a.uids) WHERE value = u.uid)
    AND NOT EXISTS(SELECT 1 FROM albums other WHERE other.album_id = a.album_id AND other.album_num <> a.album_num)
    AND NOT EXISTS(SELECT 1 FROM album_shards s WHERE s.album_id = a.album_id)";

fn selected_watch_shard_sql(year: &str, selected: &str) -> String {
    format!(
        "(SELECT s.{selected} FROM album_shards s
        WHERE s.album_num = a.album_num AND {year} BETWEEN s.start_year AND s.end_year
        ORDER BY s.start_year LIMIT 1)"
    )
}

/// Pending late rows stay tied to their original configured binding even across full syncs or restarts.
pub(crate) fn watch_route_eligible_sql() -> String {
    let year = "json_extract(origin.value, '$[2]')";
    let shard = selected_watch_shard_sql(year, "start_year");
    let id = selected_watch_shard_sql(year, "album_id");
    format!(
        "NOT EXISTS(SELECT 1 FROM meta origin
         WHERE origin.key = 'watch_add_only:' || json_array(p.uid, p.pid)
         AND NOT EXISTS(SELECT 1 FROM users u JOIN albums a USING(album_num)
              WHERE u.uid = p.uid AND a.album_num = json_extract(origin.value, '$[0]')
              AND a.album_id = json_extract(origin.value, '$[1]')
              AND {shard} IS json_extract(origin.value, '$[3]')
              AND COALESCE({id}, a.album_id) = json_extract(origin.value, '$[4]')
              AND (SELECT COUNT(*) FROM album_shards s WHERE s.album_num = a.album_num
                   AND {year} BETWEEN s.start_year AND s.end_year) <= 1
              AND ({shard} IS NULL OR (
                   NOT EXISTS(SELECT 1 FROM albums other WHERE other.album_id = json_extract(origin.value, '$[4]'))
                   AND NOT EXISTS(SELECT 1 FROM album_shards other WHERE other.album_id = json_extract(origin.value, '$[4]')
                       AND NOT (other.album_num = a.album_num AND other.start_year IS {shard}))))
              AND {CURRENT_ROUTE_SQL}))"
    )
}

/// Reopen only untouched, durable late uploads after a watcher restart; leave ordinary attempts=0 alone.
pub(crate) fn pending_add_only_uids(conn: &Connection) -> Result<HashSet<String>, DbError> {
    let eligible = watch_route_eligible_sql();
    let sql = format!(
        "SELECT DISTINCT p.uid FROM meta m CROSS JOIN photos p
         WHERE m.key GLOB 'watch_add_only:*'
         AND p.uid = json_extract(substr(m.key, length(?1) + 1), '$[0]')
         AND p.pid = json_extract(substr(m.key, length(?1) + 1), '$[1]')
         AND p.status = 'pending' AND p.attempts = 0 AND {eligible}"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map([ADD_ONLY_PREFIX], |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(crate) fn count_blocked_pending(conn: &Connection) -> Result<i64, DbError> {
    let eligible = watch_route_eligible_sql();
    let sql = format!(
        "SELECT COUNT(*) FROM meta m CROSS JOIN photos p
         WHERE m.key GLOB 'watch_add_only:*'
         AND p.uid = json_extract(substr(m.key, length(?1) + 1), '$[0]')
         AND p.pid = json_extract(substr(m.key, length(?1) + 1), '$[1]')
         AND p.status = 'pending' AND NOT {eligible}"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([ADD_ONLY_PREFIX], |row| row.get(0))?)
}

pub(crate) fn purge_watch_state(conn: &Connection, uid: &str) -> Result<(), DbError> {
    let mut pending = Rechecks::load(conn)?;
    if pending.purge_uid(uid) {
        pending.save(conn)?;
    }
    conn.execute(
        "DELETE FROM meta WHERE key GLOB 'watch_add_only:*'
         AND json_extract(substr(key, length(?1) + 1), '$[0]') = ?2",
        params![ADD_ONLY_PREFIX, uid],
    )?;
    Ok(())
}

/// A ticket is pinned to a configured logical album and its saved primary collection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WatchRoute {
    number: u32,
    collection_id: String,
}

fn configured_route(conn: &Connection, uid: &str) -> Result<Option<WatchRoute>, DbError> {
    let sql = format!(
        "SELECT a.album_num, a.album_id FROM users u JOIN albums a USING(album_num)
         WHERE u.uid = ?1 AND {CURRENT_ROUTE_SQL}"
    );
    query_one(conn, &sql, [uid], |row| {
        Ok(WatchRoute {
            number: row.get(0)?,
            collection_id: row.get(1)?,
        })
    })
}

/// Exact identity and generation of one outstanding Live Watch recheck.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRecheck {
    pub uid: String,
    pub post_id: String,
    pub due_at: i64,
    expires_at: i64,
    attempts: u8,
    route: WatchRoute,
}

impl WatchRecheck {
    pub(crate) fn route_is_current(&self, conn: &Connection) -> Result<bool, DbError> {
        Ok(configured_route(conn, &self.uid)?.as_ref() == Some(&self.route))
    }

    /// Tie a newly queued PID to precisely the collection slot the existing uploader would use.
    /// Return false if it cannot be proved to have a single already-bound target.
    pub(crate) fn mark_add_only(
        &self,
        conn: &Connection,
        pid: &str,
        year: Option<i32>,
    ) -> Result<bool, DbError> {
        let mut statement = conn.prepare_cached(
            "SELECT start_year, album_id FROM album_shards
             WHERE album_num = ?1 AND ?2 BETWEEN start_year AND end_year
             ORDER BY start_year LIMIT 2",
        )?;
        let shards = statement
            .query_map(params![self.route.number, year], |row| {
                Ok((row.get::<_, i32>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let (start, target) = match shards.as_slice() {
            [] => (None, self.route.collection_id.as_str()),
            [(year, id)] if !id.trim().is_empty() => (Some(*year), id.as_str()),
            _ => return Ok(false),
        };
        if let Some(start) = start {
            let conflicts: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM albums WHERE album_id = ?1
                    UNION ALL SELECT 1 FROM album_shards WHERE album_id = ?1
                    AND NOT (album_num = ?2 AND start_year = ?3))",
                params![target, self.route.number, start],
                |row| row.get(0),
            )?;
            if conflicts {
                return Ok(false);
            }
        }
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (
                'watch_add_only:' || json_array(?1, ?2), json_array(?3, ?4, ?5, ?6, ?7))",
            params![
                self.uid,
                pid,
                self.route.number,
                self.route.collection_id,
                year,
                start,
                target
            ],
        )?;
        Ok(true)
    }
}

pub(crate) struct Rechecks(Vec<WatchRecheck>);

impl Rechecks {
    pub(crate) fn load(conn: &Connection) -> Result<Self, DbError> {
        let value: Option<String> = query_one(
            conn,
            "SELECT value FROM meta WHERE key = ?1",
            [META_KEY],
            |row| Ok(row.get(0)?),
        )?;
        let tickets = value
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|err| DbError::Corrupt(format!("Invalid Live Watch recheck state: {err}")))?
            .unwrap_or_default();
        Ok(Self(tickets))
    }

    pub(crate) fn save(&self, conn: &Connection) -> Result<(), DbError> {
        let value = serde_json::to_string(&self.0).map_err(|err| {
            DbError::Runtime(format!("Could not encode Live Watch rechecks: {err}"))
        })?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![META_KEY, value],
        )?;
        Ok(())
    }

    pub(crate) fn schedule(
        &mut self,
        conn: &Connection,
        uid: &str,
        post_id: &str,
        posted_ts: Option<f64>,
        now: i64,
    ) -> Result<bool, DbError> {
        let Some(posted_at) = posted_ts else {
            return Ok(false);
        };
        if !(now.saturating_sub(MAX_INITIAL_AGE) as f64..=now as f64).contains(&posted_at) {
            return Ok(false);
        }
        self.0.retain(|ticket| ticket.expires_at > now);
        if self.0.len() >= MAX_PENDING
            || self
                .0
                .iter()
                .any(|ticket| ticket.uid == uid && ticket.post_id == post_id)
        {
            return Ok(false);
        }
        let Some(route) = configured_route(conn, uid)? else {
            return Ok(false);
        };
        self.0.push(WatchRecheck {
            uid: uid.to_owned(),
            post_id: post_id.to_owned(),
            due_at: now.saturating_add(FIRST_DELAY),
            expires_at: now.saturating_add(EXPIRES_AFTER),
            attempts: 0,
            route,
        });
        Ok(true)
    }

    pub(crate) fn due(
        self,
        conn: &Connection,
        uids: &HashSet<String>,
        now: i64,
        limit: usize,
    ) -> Result<Vec<WatchRecheck>, DbError> {
        let mut due: Vec<_> = self
            .0
            .into_iter()
            .filter(|ticket| {
                ticket.due_at <= now
                    && ticket.expires_at > now
                    && ticket.attempts < MAX_ATTEMPTS
                    && uids.contains(&ticket.uid)
            })
            .collect();
        due.sort_by_key(|ticket| ticket.due_at);
        let mut scoped = Vec::new();
        for ticket in due {
            if scoped.len() == limit {
                break;
            }
            if ticket.route_is_current(conn)? {
                scoped.push(ticket);
            }
        }
        Ok(scoped)
    }

    /// Reserve before the request; stale or crashed requests cannot replay the same attempt.
    pub(crate) fn claim(&mut self, ticket: &WatchRecheck, now: i64) -> Option<WatchRecheck> {
        let entry = self.0.iter_mut().find(|entry| *entry == ticket)?;
        if !(entry.due_at..entry.expires_at).contains(&now) || entry.attempts >= MAX_ATTEMPTS {
            return None;
        }
        entry.attempts += 1;
        entry.due_at = now.saturating_add(RETRY_DELAY);
        Some(entry.clone())
    }

    pub(crate) fn purge_uid(&mut self, uid: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|ticket| ticket.uid != uid);
        self.0.len() != before
    }

    pub(crate) fn apply(
        &mut self,
        ticket: &WatchRecheck,
        now: i64,
        retry_delay: Option<i64>,
    ) -> bool {
        let Some(index) = self.0.iter().position(|entry| entry == ticket) else {
            return false;
        };
        if ticket.attempts == 0 || now >= ticket.expires_at {
            return false;
        }
        if let Some(delay) = retry_delay
            && ticket.attempts < MAX_ATTEMPTS
            && let next_at = now.saturating_add(delay.max(RETRY_DELAY))
            && next_at < ticket.expires_at
        {
            self.0[index].due_at = next_at;
        } else {
            self.0.remove(index);
        }
        true
    }
}
