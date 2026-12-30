//! Reusable synthetic Studio libraries. Never open a caller's existing database.
use std::path::Path;

use jiff::{Timestamp, tz::Offset};
use rusqlite::{Connection, params};
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::datetime::ArchiveTimestamp;

use crate::DbError;
use crate::album_covers::PRIMARY_START_YEAR;
use crate::albums::upsert_album_entry_tx;
use crate::schema::{self, META_NEXT_ALBUM_NUM, META_NEXT_RUN_ID};
use crate::tx_mutations::set_meta_i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    Empty,
    Normal,
    Large,
    Errors,
    Edge,
}

impl Scenario {
    #[must_use]
    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Empty => (0, 0),
            Self::Normal => (20, 25),
            Self::Large => (100, 20_000),
            Self::Errors => (8, 50),
            Self::Edge => (12, 75),
        }
    }
}

// Fictional stage names, not real accounts. Keep a mix of scripts for roster search.
const ARTISTS: [&str; 20] = [
    "Aster Vale",
    "Bảo Lam",
    "Cinder Ray",
    "Dạ Vũ",
    "Echo Sol",
    "Fable Wynn",
    "Gala Mộc",
    "Hạ Miên",
    "Iris Vale",
    "Khuê Ly",
    "Lumen Trà",
    "Mây Lam",
    "Nova Sương",
    "Orla Vân",
    "Phi Mộc",
    "Rin Sao",
    "Sora Lin",
    "Thảo Vân",
    "Vega An",
    "星羽",
];

/// Create a new library at an absolute path. A fixed anchor reproduces dates.
pub fn create(path: &Path, scenario: Scenario, anchor: Timestamp) -> Result<(), DbError> {
    create_library(path, scenario, anchor, false)
}

/// Create an incompatible pre-History library for rejection tests.
pub fn create_v20(path: &Path) -> Result<(), DbError> {
    create_library(path, Scenario::Normal, Timestamp::now(), true)
}

fn create_library(
    path: &Path,
    scenario: Scenario,
    anchor: Timestamp,
    v20: bool,
) -> Result<(), DbError> {
    // SQLite can reinterpret relative names such as file:library as database URIs.
    if !path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Demo libraries require an absolute file path",
        )
        .into());
    }
    std::fs::File::create_new(path)?;
    let mut conn = schema::open_writer(path)?;
    let tx = conn.transaction()?;
    schema::create_tables(&tx)?;
    set_meta_i64(&tx, META_NEXT_ALBUM_NUM, 1)?;
    let (albums, per_album) = scenario.dimensions();
    for (number, title) in (1..=albums).zip(ARTISTS.into_iter().cycle()) {
        seed_album(&tx, scenario, number, title, per_album, anchor)?;
    }
    let runs = if albums == 0 { 0 } else { 18 };
    for run in 1..=runs {
        seed_run(
            &tx,
            run,
            scenario,
            ArchiveTimestamp::from_timestamp(anchor).timestamp(),
        )?;
    }
    set_meta_i64(&tx, META_NEXT_RUN_ID, runs + 1)?;
    // Bulk-load before indexing so the large library never needs a Rust collection of all photos.
    schema::create_indexes(&tx)?;
    if v20 {
        tx.execute_batch("DROP TABLE job_runs; PRAGMA user_version = 20;")?;
    }
    tx.commit()?;
    Ok(())
}

fn seed_album(
    db: &Connection,
    scenario: Scenario,
    number: u32,
    title: &str,
    count: u32,
    anchor: Timestamp,
) -> Result<(), DbError> {
    let name = match (scenario, number) {
        (Scenario::Edge, 1) => "Ánh đèn · 星羽演唱会 · A very long concert portrait collection with Vietnamese diacritics and repeated punctuation — Hà Nội (encore 01)".to_owned(),
        (Scenario::Edge, 2) => "A".to_owned(),
        (Scenario::Large, _) => format!("{title} · {number:03}"),
        _ => title.to_owned(),
    };
    let uid = format!("700{number:04}");
    let mut entry = AlbumEntry::new(name, vec![uid.clone()]);
    if number.is_multiple_of(4) {
        entry.uids.push(format!("800{number:04}"));
    }
    if number.is_multiple_of(3) {
        entry.han = Some(format!("艺人{number}"));
        entry.overrides.solo_only = Some(true);
        entry.overrides.favorite_min_score = Some(86.);
    }
    upsert_album_entry_tx(db, None, &entry)?;
    let time = ArchiveTimestamp::from_timestamp(anchor).timestamp();
    db.execute(
        "UPDATE albums SET album_id = CASE WHEN ?1 % 7 = 0 THEN '' ELSE 'demo-album-' || ?1 END,
        sort_synced = ?1 % 2 = 0 AND ?1 % 7 <> 0, created_at=datetime(?2,'unixepoch','-4 years'),
        updated_at=datetime(?2,'unixepoch') WHERE album_num = ?1",
        params![number, time],
    )?;
    let shard_year = i32::from(Offset::UTC.to_datetime(anchor).year()) - 3;
    if number.is_multiple_of(4) {
        db.execute(
            "INSERT INTO album_shards(album_num,start_year,end_year,album_id,created_at,updated_at)
            VALUES (?1,?2,?2,'demo-year-' || ?1,datetime(?3,'unixepoch'),datetime(?3,'unixepoch'))",
            params![number, shard_year, time],
        )?;
    }
    let multiple = entry.uids.len() > 1;
    let completed = number % 3 == 1 && scenario != Scenario::Errors;
    for (rank, source) in entry.uids.iter().enumerate() {
        let qty = match (multiple, rank) {
            (false, _) => count,
            (true, 0) => count - 5,
            _ => 5,
        };
        db.execute(
            "UPDATE users SET screen_name=?2, full_sync_completed=?3, discovery_completed=?4,
            full_synced_at=CASE WHEN ?3 THEN datetime(?6,'unixepoch') END,
            discovery_cursor=CASE WHEN NOT ?4 THEN 'demo-page-' || ?5 END,
            batches_synced=CASE WHEN ?3 THEN 0 ELSE ?5 END,
            last_checked_ts=?6, created_at=datetime(?6,'unixepoch','-4 years'),
            updated_at=datetime(?6,'unixepoch') WHERE uid=?1",
            params![
                source,
                format!("{title} · {}", if rank == 0 { "Studio" } else { "Press" }),
                completed,
                !number.is_multiple_of(3),
                qty / 5,
                time
            ],
        )?;
        db.execute(
            include_str!("demo_photos.sql"),
            params![
                source,
                qty,
                time,
                number,
                scenario == Scenario::Errors,
                rank != 0,
                shard_year,
                completed
            ],
        )?;
        seed_posts(db, source, &entry.name)?;
    }
    if number % 3 == 1 && !number.is_multiple_of(7) {
        db.execute("INSERT INTO album_covers(album_num,start_year,uid,pid,media_key,dedup_key,picked_at,updated_at)
            SELECT ?1,?2,uid,pid,media_key,dedup_key,uploaded_at,uploaded_at FROM photos
            WHERE uid=?3 AND status='uploaded' ORDER BY pid LIMIT 1",
            params![number, PRIMARY_START_YEAR, uid])?;
    }
    Ok(())
}

fn seed_posts(db: &Connection, uid: &str, title: &str) -> Result<(), DbError> {
    db.execute(
        "INSERT INTO posts(uid,post_id,bid,posted_at,posted_ts,content,source,pic_count,
        live_count,status,discovered_at,updated_at)
        SELECT uid,post_id,post_id,max(taken_at),max(taken_ts),?2 || ' · ' ||
        CASE CAST(substr(post_id,-5) AS INTEGER) % 4
            WHEN 0 THEN 'Tour rehearsal' WHEN 1 THEN 'Premiere arrivals'
            WHEN 2 THEN 'Press portrait session' ELSE 'Encore on stage' END,
        'Offline press archive',count(*),count(live_video_url),
        CASE WHEN sum(status='pending') > 0 THEN 'pending'
             WHEN sum(status='failed') > 0 THEN 'failed' ELSE 'done' END,
        min(discovered_at),max(updated_at) FROM photos WHERE uid=?1 GROUP BY uid,post_id",
        params![uid, title],
    )?;
    Ok(())
}

fn seed_run(db: &Connection, run: i64, scenario: Scenario, time: i64) -> Result<(), DbError> {
    let (status, error) = match (scenario, run) {
        (Scenario::Errors, 18) => (
            "failed",
            Some("HTTP 503 · sample service temporarily unavailable"),
        ),
        (Scenario::Errors, 17) | (_, 14) => {
            ("interrupted", Some("Stopped while preparing a batch"))
        }
        (_, 11) => (
            "failed",
            Some("Connection timed out while fetching a sample post"),
        ),
        _ => ("completed", None),
    };
    let duration = 20 + run * 3;
    let end = time - (18 - run) * 14_400;
    db.execute("INSERT INTO sync_runs(run_id,started_at,completed_at,duration_sec,mode,status,
        batches_synced,wall_pages,photos_discovered,photos_matched,photos_uploaded,photos_rejected,
        photos_failed,bytes_downloaded,error_message)
        VALUES (?1,datetime(?2-?3,'unixepoch'),datetime(?2,'unixepoch'),?3,?4,?5,2,3,?6+5,?6,?6-?7,5,?7,?6*780000,?8)",
        params![run,end,duration,if run%3==0 {"watch"} else {"sync"},status,run+6,i64::from(error.is_some()),error])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReadOnlyDb;

    #[test]
    fn press_and_studio_sources_share_the_artist_album_but_keep_their_own_posts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.sqlite3");
        create(&path, Scenario::Normal, Timestamp::UNIX_EPOCH).unwrap();
        let db =
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut query = db
            .prepare(
                "SELECT a.name,u.screen_name,p.content,p.pic_count
             FROM posts p JOIN users u ON u.uid=p.uid JOIN albums a USING(album_num)
             WHERE a.album_num=4 AND p.post_id LIKE '%-00000' ORDER BY u.uid_rank",
            )
            .unwrap();
        let rows: Vec<(String, String, String, u32)> = query
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    "Dạ Vũ".into(),
                    "Dạ Vũ · Studio".into(),
                    "Dạ Vũ · Tour rehearsal".into(),
                    5
                ),
                (
                    "Dạ Vũ".into(),
                    "Dạ Vũ · Press".into(),
                    "Dạ Vũ · Tour rehearsal".into(),
                    5
                ),
            ]
        );
    }

    #[test]
    fn rejects_sqlite_uri_names_before_creating_any_file() {
        let error = create(
            Path::new("file::memory:"),
            Scenario::Empty,
            Timestamp::now(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("absolute file path"));
    }

    #[test]
    fn scenarios_exercise_real_dashboard_queries_and_reject_existing_files() {
        let anchor = "2026-06-01T12:00:00Z".parse::<Timestamp>().unwrap();
        assert_eq!(Scenario::Large.dimensions(), (100, 20_000));
        for scenario in [
            Scenario::Empty,
            Scenario::Normal,
            Scenario::Errors,
            Scenario::Edge,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fixture.sqlite3");
            create(&path, scenario, anchor).unwrap();
            assert!(create(&path, Scenario::Empty, anchor).is_err());
            let reader = ReadOnlyDb::open(&path).unwrap();
            assert!(reader.check_integrity().unwrap());
            let totals = reader.query_overview_summary().unwrap();
            let (albums, size) = scenario.dimensions();
            assert_eq!(totals.albums_total, i64::from(albums));
            assert_eq!(totals.photos_total, i64::from(albums * size));
            assert_eq!(totals.posts_total * 5, totals.photos_total);
            if scenario == Scenario::Empty {
                assert!(totals.recent_runs.is_empty());
                continue;
            }
            assert_eq!(totals.photos_by_status.len(), 9);
            assert!(totals.users_total > totals.albums_total);
            let users = reader.query_users().unwrap();
            assert!(
                users
                    .iter()
                    .any(|u| u.discovery_completed == 0 && u.discovery_cursor.is_some())
            );
            assert!(
                users
                    .iter()
                    .any(|u| u.discovery_completed == 1 && u.photos_pending > 0)
            );
            if scenario != Scenario::Errors {
                assert!(users.iter().any(|u| u.full_sync_completed == 1
                    && u.photos_pending == 0
                    && u.batches_synced == 0
                    && u.full_synced_at.is_some()));
            }
            assert!(totals.live.embedded > 0 && totals.favorites > 0 && totals.captions.failed > 0);
            assert_eq!(totals.recent_runs[0].run_id, 18);
            let failures = reader.query_failures().unwrap();
            assert!(failures.retrying_total > 0 && failures.dead_total > 0);
            if scenario == Scenario::Errors {
                assert_eq!(totals.recent_runs[0].status.as_deref(), Some("failed"));
                assert!(failures.classes.len() >= 5);
            }
        }
    }
}
