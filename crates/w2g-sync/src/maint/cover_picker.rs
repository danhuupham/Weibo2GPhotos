//! Synchronous DB-backed cover curation helpers for Desktop Studio and the CLI.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use w2g_core::datetime::format_album_shard_title;
use w2g_db::records::CoverSlotKey;
use w2g_db::{AlbumCoverRecord, DbAccess, DbError, ReadOnlyDb};

/// Primary Google Photos album target sentinel matching `w2g-db`'s `album_covers` key.
const PRIMARY_START_YEAR: i32 = i32::MIN;
/// Default shortlist size per Google Photos target for the CLI and blocking picker.
pub const COVER_CELL_LIMIT: usize = 36;

/// Errors returned by cover database access and cover picking.
#[derive(Debug, thiserror::Error)]
pub enum CoverError {
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("{0}")]
    Validation(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerCell {
    /// One-based rank, or zero when the saved photo is not among the returned candidates.
    pub cell: usize,
    pub uid: String,
    pub pid: String,
    pub ext: String,
    pub media_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerAlbum {
    pub album_num: u32,
    pub start_year: i32,
    pub end_year: i32,
    pub album_name: String,
    pub cells: Vec<PickerCell>,
    pub cover: Option<String>,
    #[serde(default)]
    pub cover_cell: Option<PickerCell>,
    pub picked: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerAlbumsPayload {
    pub total: usize,
    pub picked: usize,
    pub albums: Vec<PickerAlbum>,
}

/// The numeric database slot actually written by a local cover pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedCoverTarget {
    pub logical_album: String,
    pub title: String,
    pub album_num: u32,
    pub start_year: i32,
    /// The row written by this pick, not a later read of the cover slot.
    pub record: AlbumCoverRecord,
}

#[derive(Debug, Clone)]
pub struct PickerState {
    pub db_path: PathBuf,
}

impl PickerState {
    #[must_use]
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Read the cover roster from `state.sqlite3`; cells are filled only for `focus_album`.
    pub fn albums_blocking(
        &self,
        focus_album: Option<&str>,
    ) -> Result<PickerAlbumsPayload, CoverError> {
        if !self.db_path.is_file() {
            return Ok(PickerAlbumsPayload::default());
        }
        let db = ReadOnlyDb::open_for(&self.db_path, "cover-picker")?;
        albums_payload(&db, focus_album, COVER_CELL_LIMIT)
    }

    /// Pick `(uid, pid)` as the cover of its Google Photos album target.
    ///
    /// Returns the resolved Google Photos title and refreshed picks without reranking photos.
    /// A pick changes no candidate data. The sheet already has the focused album's cells.
    pub fn pick_cover_blocking(
        &self,
        uid: &str,
        pid: &str,
    ) -> Result<(String, PickerAlbumsPayload), CoverError> {
        self.pick_cover_target_blocking(uid, pid)
            .map(|(target, payload)| (target.title, payload))
    }

    /// Pick locally and return the exact persisted slot for a separate apply action.
    pub fn pick_cover_target_blocking(
        &self,
        uid: &str,
        pid: &str,
    ) -> Result<(PickedCoverTarget, PickerAlbumsPayload), CoverError> {
        self.pick_cover_inner(uid, pid, None)
    }

    /// Save a Studio pick only if it still belongs to the displayed target.
    pub fn pick_cover_target_if_current_blocking(
        &self,
        uid: &str,
        pid: &str,
        expected: CoverSlotKey,
    ) -> Result<(PickedCoverTarget, PickerAlbumsPayload), CoverError> {
        self.pick_cover_inner(uid, pid, Some(expected))
    }

    fn pick_cover_inner(
        &self,
        uid: &str,
        pid: &str,
        expected: Option<CoverSlotKey>,
    ) -> Result<(PickedCoverTarget, PickerAlbumsPayload), CoverError> {
        let db = DbAccess::open_existing(&self.db_path, false)?;
        let Some(writer) = db.writer() else {
            return Err(CoverError::Validation(
                "read-write database access is unavailable".to_owned(),
            ));
        };
        let record = match expected {
            Some(slot) => writer.albums.set_cover_pick_if_current(uid, pid, slot)?,
            None => writer.albums.set_cover_pick(uid, pid)?,
        };
        let Some(record) = record else {
            return Err(CoverError::Validation(format!(
                "photo {uid}:{pid} cannot be a cover: it must be uploaded, belong to an album, and have a media key"
            )));
        };
        let reader = db.reader();
        let album_name = writer
            .albums
            .album_name_for_num(record.album_num)?
            .ok_or_else(|| {
                CoverError::Validation(format!("album #{} is not known", record.album_num))
            })?;
        let title = target_title(reader, &album_name, record.start_year)?;
        let payload = albums_payload(reader, None, COVER_CELL_LIMIT)?;
        Ok((
            PickedCoverTarget {
                logical_album: album_name,
                title,
                album_num: record.album_num,
                start_year: record.start_year,
                record,
            },
            payload,
        ))
    }
}

fn target_title(db: &ReadOnlyDb, album_name: &str, start_year: i32) -> Result<String, DbError> {
    if start_year == PRIMARY_START_YEAR {
        return Ok(album_name.to_owned());
    }
    let shards = db.get_album_shards(album_name)?;
    Ok(shards
        .iter()
        .find(|shard| shard.start_year == start_year)
        .map_or_else(
            || album_name.to_owned(),
            |shard| format_album_shard_title(album_name, shard.start_year, shard.end_year),
        ))
}

/// Read the roster and ranked candidates per focused target, or all candidates for a zero limit.
pub fn albums_payload(
    db: &ReadOnlyDb,
    focus_album: Option<&str>,
    candidate_limit: usize,
) -> Result<PickerAlbumsPayload, CoverError> {
    let focus = focus_album.map(str::trim).filter(|name| !name.is_empty());
    let targets = db.query_cover_targets(focus, candidate_limit)?;
    let picked = targets.iter().filter(|t| t.media_key.is_some()).count();
    let total = targets.len();
    let albums = targets
        .into_iter()
        .map(|target| {
            let album_name = if target.start_year == PRIMARY_START_YEAR {
                target.album_name
            } else {
                format_album_shard_title(&target.album_name, target.start_year, target.end_year)
            };
            let cells: Vec<_> = target
                .candidates
                .into_iter()
                .enumerate()
                .map(|(idx, candidate)| PickerCell {
                    cell: idx + 1,
                    uid: candidate.uid,
                    pid: candidate.pid,
                    ext: candidate.ext,
                    media_key: Some(candidate.media_key),
                })
                .collect();
            let cover_cell = target.cover_photo.map(|saved| PickerCell {
                cell: cells
                    .iter()
                    .find(|cell| cell.uid == saved.uid && cell.pid == saved.pid)
                    .map_or(0, |cell| cell.cell),
                uid: saved.uid,
                pid: saved.pid,
                ext: saved.ext,
                media_key: Some(saved.media_key),
            });
            PickerAlbum {
                album_num: target.album_num,
                start_year: target.start_year,
                end_year: target.end_year,
                album_name,
                cells,
                picked: target.media_key.is_some(),
                cover: target.media_key,
                cover_cell,
            }
        })
        .collect();
    Ok(PickerAlbumsPayload {
        total,
        picked,
        albums,
    })
}
