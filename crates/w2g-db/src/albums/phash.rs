use std::collections::BTreeSet;

use rusqlite::params;

use super::{AlbumsStore, album_num_for_name_tx};
use crate::error::DbError;
use crate::records::UploadedPhotoMatch;
use crate::rows::{get_photo, get_post};
use crate::schema::text_to_phash;

impl AlbumsStore {
    /// Fetch all existing `(phash_u64, pid, uid)` entries for `album_name`.
    pub fn get_album_phashes(
        &self,
        album_name: &str,
    ) -> Result<Vec<(u64, String, Option<String>)>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(
                "SELECT p.phash, p.pid, p.uid FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ?1 AND p.status = 'uploaded' AND p.phash IS NOT NULL \
                 ORDER BY p.phash, p.uid, p.pid",
            )?;
            let mut rows = stmt.query(params![i64::from(album_num)])?;
            let mut results = Vec::new();
            while let Some(row) = rows.next()? {
                let phash_text: Option<String> = row.get(0)?;
                let phash = text_to_phash(phash_text)?.unwrap_or(0);
                results.push((
                    phash,
                    row.get::<_, String>(1)?,
                    Some(row.get::<_, String>(2)?),
                ));
            }
            Ok(results)
        })
    }

    /// Return uploaded rows in `album_name` matching any of `phashes`.
    pub fn find_uploaded_photos_by_phashes(
        &self,
        album_name: &str,
        phashes: &[u64],
    ) -> Result<Vec<UploadedPhotoMatch>, DbError> {
        let unique_hashes: BTreeSet<u64> = phashes.iter().copied().collect();
        if unique_hashes.is_empty() {
            return Ok(Vec::new());
        }
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let hexes: Vec<String> = unique_hashes.iter().map(|h| format!("{h:016x}")).collect();
            let placeholders = vec!["?"; hexes.len()].join(", ");
            let sql = format!(
                "SELECT DISTINCT p.uid, p.pid FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ? AND p.status = 'uploaded' AND p.phash IN ({placeholders}) \
                 ORDER BY p.uid, p.pid"
            );
            let mut values: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Integer(i64::from(album_num))];
            values.extend(
                hexes
                    .iter()
                    .map(|h| rusqlite::types::Value::Text(h.clone())),
            );
            let mut stmt = conn.prepare(&sql)?;
            let pairs: Vec<(String, String)> = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut out = Vec::with_capacity(pairs.len());
            for (uid, pid) in pairs {
                let Some(ph) = get_photo(conn, &uid, &pid)? else {
                    continue;
                };
                let post_ts = get_post(conn, &uid, &ph.post_id)?.and_then(|po| po.posted_ts);
                let resolved_posted_ts = post_ts.or_else(|| {
                    ph.taken_ts
                        .map(|ts| ts - (ph.total_pics - ph.pic_idx).max(0) as f64)
                });
                out.push(UploadedPhotoMatch {
                    uid,
                    pid,
                    dedup_key: ph.dedup_key,
                    media_key: ph.media_key.unwrap_or_default(),
                    width: ph.width,
                    height: ph.height,
                    final_bytes: ph.final_bytes,
                    live_embedded: ph.live_embedded,
                    live_bytes: ph.live_bytes,
                    posted_ts: resolved_posted_ts,
                    pic_idx: i32::try_from(ph.pic_idx).unwrap_or(i32::MAX),
                });
            }
            Ok(out)
        })
    }
}
