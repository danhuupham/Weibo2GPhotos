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

/// Whether `uid` still belongs to any configured album (destination follows the
/// current binding at sync time, exactly like ordinary pending photos).
pub(crate) fn uid_has_configured_album(conn: &Connection, uid: &str) -> Result<bool, DbError> {
    let exists: Option<bool> = query_one(
        conn,
        "SELECT EXISTS(SELECT 1 FROM users u JOIN albums a USING(album_num) \
         WHERE u.uid = ?1 AND a.configured = 1)",
        [uid],
        |row| Ok(row.get(0)?),
    )?;
    Ok(exists.unwrap_or(false))
}

/// The value is intentionally irrelevant, including obsolete route data on older rows.
pub(crate) const FIRST_ATTEMPT_FILTER: &str = "AND (?3 IS NULL OR p.attempts BETWEEN ?3 AND ?4
    OR (?4 >= 0 AND p.attempts = 0 AND EXISTS(SELECT 1 FROM meta WHERE key IN
        ('watch_first_attempt:' || json_array(p.uid, p.pid), 'watch_add_only:' || json_array(p.uid, p.pid)))))";

pub(crate) fn forget_first_attempt(conn: &Connection, uid: &str, pid: &str) -> Result<(), DbError> {
    conn.prepare_cached(
        "DELETE FROM meta WHERE key IN ('watch_first_attempt:' || json_array(?1, ?2),
                                       'watch_add_only:' || json_array(?1, ?2))",
    )?
    .execute(params![uid, pid])?;
    Ok(())
}

pub(crate) fn purge_watch_state(conn: &Connection, uid: &str) -> Result<(), DbError> {
    let mut pending = Rechecks::load(conn)?;
    if pending.purge_uid(uid) {
        pending.save(conn)?;
    }
    conn.execute(
        "DELETE FROM meta WHERE (key GLOB 'watch_first_attempt:*' OR key GLOB 'watch_add_only:*')
         AND json_extract(substr(key, instr(key, ':') + 1), '$[0]') = ?1",
        params![uid],
    )?;
    Ok(())
}

/// Exact identity and generation of one outstanding Live Watch recheck.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchRecheck {
    pub uid: String,
    pub post_id: String,
    pub due_at: i64,
    pub expires_at: i64,
    attempts: u8,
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
        if !uid_has_configured_album(conn, uid)? {
            return Ok(false);
        }
        self.0.push(WatchRecheck {
            uid: uid.to_owned(),
            post_id: post_id.to_owned(),
            due_at: now.saturating_add(FIRST_DELAY),
            expires_at: now.saturating_add(EXPIRES_AFTER),
            attempts: 0,
        });
        Ok(true)
    }

    pub(crate) fn due(self, uids: &HashSet<String>, now: i64, limit: usize) -> Vec<WatchRecheck> {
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
        due.truncate(limit);
        due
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

#[cfg(test)]
mod tests {
    use super::{EXPIRES_AFTER, FIRST_DELAY, MAX_PENDING, Rechecks};
    use crate::SyncDatabase;
    use std::collections::HashSet;
    use tempfile::TempDir;
    use w2g_core::config_profiles::AlbumEntry;

    #[test]
    fn saturated_queue_reuses_only_expired_slots() {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("queue.sqlite3")).unwrap();
        db.albums
            .create_album_entry(&AlbumEntry::new("Watch", vec!["owner".into()]))
            .unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
        let now = 100_000;
        let mut queue = Rechecks::load(&conn).unwrap();
        let add = |queue: &mut Rechecks, post: &str, at: i64| {
            queue.schedule(&conn, "owner", post, Some(at as f64), at)
        };
        assert!(add(&mut queue, "first", now).unwrap());
        for id in 1..MAX_PENDING {
            assert!(add(&mut queue, &format!("later-{id}"), now + 1).unwrap());
        }

        let expires = now + EXPIRES_AFTER;
        assert!(!add(&mut queue, "early", expires - 1).unwrap());
        assert!(add(&mut queue, "replacement", expires).unwrap());
        queue.save(&conn).unwrap();
        let restored = Rechecks::load(&conn).unwrap().due(
            &HashSet::from(["owner".into()]),
            expires + FIRST_DELAY,
            MAX_PENDING,
        );
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].post_id, "replacement");
    }
}
