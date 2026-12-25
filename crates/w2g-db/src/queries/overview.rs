//! Overview KPIs, 7-day backlog forecast, and indexed upload time-series queries.

use std::collections::BTreeMap;

use jiff::{
    SignedDuration, Timestamp, ZonedDateTime,
    civil::DateTime,
    tz::{Offset, TimeZone},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use w2g_core::constants::PHOTO_PENDING;
use w2g_core::datetime::{ArchiveTimestamp, local_now};
use w2g_core::models::PostStatus;

use crate::core::scalar;
use crate::error::DbError;
use crate::rows::{RUN_COLUMNS, run_from_row};

pub const DEFAULT_CHART_DAYS: i64 = 14;
pub const MAX_CHART_DAYS: i64 = 90;
pub const MAX_CHART_HOURS: i64 = 48;
/// Most recent runs carried in the overview payload (Sync History pane scrolls).
pub const RECENT_RUNS_LIMIT: usize = 50;

const UPLOAD_SLOTS: i64 = 24;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PendingSummary {
    pub stuck: i64,
    pub worst_attempts: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LiveSummary {
    pub clips: i64,
    pub embedded: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CaptionsSummary {
    pub applied: i64,
    pub failed: i64,
    pub missing: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BacklogSummary {
    pub rate_per_day: f64,
    pub eta_days: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SyncRunRow {
    pub run_id: i64,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub duration_sec: Option<f64>,
    pub mode: Option<String>,
    pub status: Option<String>,
    pub photos_discovered: i64,
    pub photos_matched: i64,
    pub photos_uploaded: i64,
    pub photos_rejected: i64,
    pub photos_failed: i64,
    pub bytes_downloaded: i64,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OverviewSummary {
    pub photos_total: i64,
    pub photos_by_status: BTreeMap<String, i64>,
    pub posts_total: i64,
    pub posts_pending: i64,
    pub albums_total: i64,
    pub users_total: i64,
    pub uploaded_bytes: i64,
    pub favorites: i64,
    pub pending: PendingSummary,
    pub live: LiveSummary,
    pub captions: CaptionsSummary,
    pub backlog: BacklogSummary,
    pub recent_runs: Vec<SyncRunRow>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UploadBucket {
    pub day: String,
    pub count: i64,
    pub processed: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UploadSeries {
    pub uploads_per_day: Vec<UploadBucket>,
    pub chart_step_minutes: i64,
    pub chart_window_minutes: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OverviewPayload {
    #[serde(flatten)]
    pub summary: OverviewSummary,
    #[serde(flatten)]
    pub series: UploadSeries,
    pub db_path: String,
    pub db_size_bytes: Option<u64>,
}

/// Trailing window of the uploads chart in minutes, clamped to API caps.
#[must_use]
pub fn upload_window_minutes(days: i64, hours: Option<i64>) -> i64 {
    match hours {
        Some(h) => h.clamp(1, MAX_CHART_HOURS) * 60,
        None => days.clamp(1, MAX_CHART_DAYS) * 24 * 60,
    }
}

/// Bucket step in minutes for a window: one 24th of it, quantized to 5 minutes.
#[must_use]
pub fn upload_step_minutes(window_minutes: i64) -> i64 {
    ((window_minutes / UPLOAD_SLOTS) / 5).max(1) * 5
}

/// Build the contiguous bucket keys oldest-first on the local wall clock.
#[must_use]
pub fn uploads_axis(days: i64, hours: Option<i64>) -> (Vec<String>, &'static str, i64) {
    uploads_axis_at(days, hours, local_now().datetime())
}

#[must_use]
pub fn uploads_axis_at(
    days: i64,
    hours: Option<i64>,
    now_local: DateTime,
) -> (Vec<String>, &'static str, i64) {
    let window = upload_window_minutes(days, hours);
    let step = upload_step_minutes(window);
    let fmt = "%Y-%m-%d %H:%M";
    let seconds = step * 60;
    let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
    let pseudo = now_local.duration_since(epoch).as_secs();
    let floored = pseudo - pseudo.rem_euclid(seconds);
    let start = epoch + SignedDuration::from_secs(floored);
    let count = (window / step).max(1);
    let mut keys = Vec::with_capacity(usize::try_from(count).unwrap_or(usize::MAX));
    for offset in (0..count).rev() {
        let dt = start - SignedDuration::from_mins(step * offset);
        keys.push(dt.strftime(fmt).to_string());
    }
    (keys, fmt, step)
}

fn query_recent_sync_runs(conn: &Connection) -> Result<Vec<SyncRunRow>, DbError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM sync_runs ORDER BY run_id DESC LIMIT {RECENT_RUNS_LIMIT}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::with_capacity(RECENT_RUNS_LIMIT);
    while let Some(row) = rows.next()? {
        let run_id: i64 = row.get(0)?;
        let r = run_from_row(row)?;
        out.push(SyncRunRow {
            run_id,
            started_at: r.started_at,
            completed_at: r.completed_at,
            duration_sec: r.duration_sec,
            mode: r.mode,
            status: r.status.map(|s| s.as_str().to_owned()),
            photos_discovered: r.photos_discovered,
            photos_matched: r.photos_matched,
            photos_uploaded: r.photos_uploaded,
            photos_rejected: r.photos_rejected,
            photos_failed: r.photos_failed,
            bytes_downloaded: r.bytes_downloaded,
            error_message: r.error_message,
        });
    }
    Ok(out)
}

/// Aggregate run-wide counters, 7-day backlog forecast, and the most recent runs.
pub(crate) fn query_overview_summary(conn: &Connection) -> Result<OverviewSummary, DbError> {
    let mut by_status = BTreeMap::new();
    let mut photos_total = 0_i64;
    {
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM photos GROUP BY status")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            if count > 0 {
                by_status.insert(status, count);
            }
            photos_total += count;
        }
    }
    let pending_total = *by_status.get(PHOTO_PENDING).unwrap_or(&0);
    // The redundant OR term restates the partial-index predicate so SQLite
    // can prove the INDEXED BY implication (it cannot prove it from the
    // plain pending+attempts conjunction alone).
    let pending_stuck = scalar(
        conn,
        "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_failures \
         WHERE status = 'pending' AND attempts > 0 \
         AND ((status = 'pending' AND attempts > 0) OR status = 'failed')",
    )?;
    let pending_worst = if pending_stuck > 0 {
        scalar(
            conn,
            "SELECT COALESCE(MAX(attempts), 0) FROM photos INDEXED BY idx_photos_failures \
             WHERE status = 'pending' AND attempts > 0 \
             AND ((status = 'pending' AND attempts > 0) OR status = 'failed')",
        )?
    } else {
        0
    };

    let seven_days_ago_ms =
        ArchiveTimestamp::from_timestamp(Timestamp::now() - SignedDuration::from_hours(7 * 24))
            .timestamp_millis();
    let processed_last_week: i64 = conn.query_row(
        "SELECT COUNT(*) FROM photos WHERE processed_ms >= ?1",
        params![seven_days_ago_ms],
        |row| row.get(0),
    )?;
    let rate_per_day = processed_last_week as f64 / 7.0;
    let eta_days = (rate_per_day > 0.0).then_some(pending_total as f64 / rate_per_day);

    let mut posts_total = 0_i64;
    let mut posts_pending = 0_i64;
    {
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM posts GROUP BY status")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            posts_total += count;
            if status.parse::<PostStatus>() == Ok(PostStatus::Pending) {
                posts_pending = count;
            }
        }
    }

    let albums_total = scalar(conn, "SELECT COUNT(*) FROM albums WHERE configured = 1")?;
    let users_total = scalar(conn, "SELECT COUNT(*) FROM users")?;
    let recent_runs = query_recent_sync_runs(conn)?;

    Ok(OverviewSummary {
        photos_total,
        photos_by_status: by_status,
        posts_total,
        posts_pending,
        albums_total,
        users_total,
        uploaded_bytes: scalar(
            conn,
            "SELECT COALESCE(SUM(final_bytes), 0) FROM photos \
             INDEXED BY idx_photos_uploaded_cover WHERE status = 'uploaded'",
        )?,
        favorites: scalar(
            conn,
            "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
             WHERE status = 'uploaded' AND is_favorite = 1",
        )?,
        pending: PendingSummary {
            stuck: pending_stuck,
            worst_attempts: pending_worst,
        },
        live: LiveSummary {
            clips: scalar(
                conn,
                "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_live_url \
                 WHERE live_video_url IS NOT NULL",
            )?,
            embedded: scalar(
                conn,
                "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                 WHERE status = 'uploaded' AND live_embedded = 1",
            )?,
        },
        captions: CaptionsSummary {
            applied: scalar(
                conn,
                "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                 WHERE status = 'uploaded' AND caption_status = 'applied'",
            )?,
            failed: scalar(
                conn,
                "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                 WHERE status = 'uploaded' AND caption_status = 'failed'",
            )?,
            missing: scalar(
                conn,
                "SELECT COUNT(*) FROM photos INDEXED BY idx_photos_uploaded_cover \
                 WHERE status = 'uploaded' AND caption_status = ''",
            )?,
        },
        backlog: BacklogSummary {
            rate_per_day,
            eta_days,
        },
        recent_runs,
    })
}

#[derive(Clone)]
struct SeriesBucketer {
    first_bucket_sec: i64,
    step_seconds: i64,
    count: usize,
    fixed_offset_secs: Option<i64>,
    min_epoch_ms: i64,
    zone: TimeZone,
}

impl SeriesBucketer {
    fn from_window(
        days: i64,
        hours: Option<i64>,
        now_local: &ZonedDateTime,
    ) -> (Self, Vec<String>, i64, i64) {
        let now_utc = now_local.timestamp();
        let now_naive = now_local.datetime();
        let zone = now_local.time_zone().clone();
        let (keys, _fmt, step) = uploads_axis_at(days, hours, now_naive);
        let window = upload_window_minutes(days, hours);
        let step_seconds = step * 60;
        let count = keys.len().max(1);
        let count_i64 = i64::try_from(count).unwrap_or(i64::MAX);
        let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
        let pseudo_now = now_naive.duration_since(epoch).as_secs();
        let floored = pseudo_now - pseudo_now.rem_euclid(step_seconds);
        let first_bucket_sec = floored - ((count_i64 - 1) * step_seconds);

        let offset_at = |utc_dt: Timestamp| -> i64 { i64::from(zone.to_offset(utc_dt).seconds()) };
        let off_now = offset_at(now_utc);
        let off_mid = offset_at(now_utc - SignedDuration::from_mins(window / 2));
        let off_old = offset_at(now_utc - SignedDuration::from_mins(window + 48 * 60));
        let fixed_offset_secs = (off_now == off_mid && off_now == off_old).then_some(off_now);
        let min_epoch_ms = if let Some(off) = fixed_offset_secs {
            first_bucket_sec.saturating_sub(off).saturating_mul(1000)
        } else {
            ArchiveTimestamp::from_timestamp(now_utc - SignedDuration::from_mins(window + 48 * 60))
                .timestamp_millis()
        };

        let bucketer = Self {
            first_bucket_sec,
            step_seconds,
            count,
            fixed_offset_secs,
            min_epoch_ms,
            zone,
        };
        (bucketer, keys, step, window)
    }

    const fn min_epoch_ms(&self) -> i64 {
        self.min_epoch_ms
    }

    fn bucket_index(&self, epoch_ms: i64) -> Option<usize> {
        let local_sec = if let Some(off) = self.fixed_offset_secs {
            epoch_ms.div_euclid(1000).checked_add(off)?
        } else {
            let dt_utc = Timestamp::from_millisecond(epoch_ms).ok()?;
            let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
            self.zone
                .to_datetime(dt_utc)
                .duration_since(epoch)
                .as_secs()
        };
        if local_sec < self.first_bucket_sec {
            return None;
        }
        let idx = usize::try_from((local_sec - self.first_bucket_sec) / self.step_seconds).ok()?;
        (idx < self.count).then_some(idx)
    }
}

fn bucket_counts(
    conn: &Connection,
    column: &str,
    min_epoch_ms: i64,
    bucketer: &SeriesBucketer,
    keys_len: usize,
) -> Result<Vec<i64>, DbError> {
    let sql = format!("SELECT {column} FROM photos WHERE {column} >= ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![min_epoch_ms])?;
    let mut counts = vec![0_i64; keys_len];
    while let Some(row) = rows.next()? {
        let ms: i64 = row.get(0)?;
        if let Some(idx) = bucketer.bucket_index(ms) {
            counts[idx] += 1;
        }
    }
    Ok(counts)
}

/// Bucket uploaded and processed counts across `[window_start..now]`.
pub(crate) fn query_upload_series(
    conn: &Connection,
    days: i64,
    hours: Option<i64>,
) -> Result<UploadSeries, DbError> {
    let (bucketer, keys, step, window) = SeriesBucketer::from_window(days, hours, &local_now());
    let min_epoch_ms = bucketer.min_epoch_ms();
    let uploaded_counts = bucket_counts(conn, "uploaded_ms", min_epoch_ms, &bucketer, keys.len())?;
    let processed_counts =
        bucket_counts(conn, "processed_ms", min_epoch_ms, &bucketer, keys.len())?;

    let uploads_per_day = keys
        .into_iter()
        .zip(uploaded_counts)
        .zip(processed_counts)
        .map(|((day, count), processed)| UploadBucket {
            day,
            count,
            processed,
        })
        .collect();

    Ok(UploadSeries {
        uploads_per_day,
        chart_step_minutes: step,
        chart_window_minutes: window,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::datetime::local_time_zone;

    fn legacy_bucket_label(
        epoch_ms: i64,
        first_key: &str,
        key_fmt: &str,
        step: i64,
    ) -> Option<String> {
        let dt_utc = Timestamp::from_millisecond(epoch_ms).ok()?;
        let local_naive = local_time_zone().to_datetime(dt_utc);
        let local_full = local_naive.strftime("%Y-%m-%d %H:%M:%S").to_string();
        if local_full.as_str() < first_key {
            return None;
        }
        let step_seconds = step * 60;
        let epoch = Offset::UTC.to_datetime(Timestamp::UNIX_EPOCH);
        let pseudo = local_naive.duration_since(epoch).as_secs();
        let bucket = pseudo.div_euclid(step_seconds);
        let floored = Offset::UTC.to_datetime(Timestamp::from_second(bucket * step_seconds).ok()?);
        Some(floored.strftime(key_fmt).to_string())
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn series_bucketer_preserves_dst_wall_clock_slots() {
        const CHILD: &str = "W2G_TEST_SERIES_TZ_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "queries::overview::tests::series_bucketer_preserves_dst_wall_clock_slots",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", "America/New_York")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }

        let utc = |text: &str| text.parse::<Timestamp>().unwrap();
        let fold_a = utc("2024-11-03T01:30:00-04:00");
        let fold_b = utc("2024-11-03T01:30:00-05:00");
        assert_eq!(TimeZone::system().to_offset(fold_a).seconds(), -4 * 3600);
        assert_eq!(TimeZone::system().to_offset(fold_b).seconds(), -5 * 3600);
        let now = utc("2024-11-03T03:30:00-05:00").to_zoned_datetime(TimeZone::system());
        let (bucketer, keys, _, _) = SeriesBucketer::from_window(1, Some(12), &now);
        assert_eq!(bucketer.fixed_offset_secs, None);
        let a = bucketer.bucket_index(fold_a.as_millisecond()).unwrap();
        let b = bucketer.bucket_index(fold_b.as_millisecond()).unwrap();
        assert_eq!(a, b);
        assert_eq!(keys[a], "2024-11-03 01:30");

        let before = utc("2024-03-10T01:59:59-05:00");
        let after = utc("2024-03-10T03:00:00-04:00");
        let now = utc("2024-03-10T04:00:00-04:00").to_zoned_datetime(TimeZone::system());
        let (bucketer, keys, _, _) = SeriesBucketer::from_window(1, Some(12), &now);
        assert_eq!(bucketer.fixed_offset_secs, None);
        let a = bucketer.bucket_index(before.as_millisecond()).unwrap();
        let b = bucketer.bucket_index(after.as_millisecond()).unwrap();
        assert_eq!(keys[a], "2024-03-10 01:30");
        assert_eq!(keys[b], "2024-03-10 03:00");
        assert_eq!(&keys[a + 1..b], ["2024-03-10 02:00", "2024-03-10 02:30"]);
    }

    #[test]
    fn series_bucketer_matches_axis_labels_across_edges() {
        let now_local = local_now();
        let now_ms = now_local.timestamp().as_millisecond();

        for (days, hours) in [(1_i64, Some(12_i64)), (14, None), (90, None)] {
            let (bucketer, keys, step, window) =
                SeriesBucketer::from_window(days, hours, &now_local);
            let fallback = SeriesBucketer {
                fixed_offset_secs: None,
                ..bucketer.clone()
            };
            let first_key = keys.first().map_or("", String::as_str);
            let step_ms = step * 60 * 1000;
            let window_ms = window * 60 * 1000;

            let probes = [
                now_ms - window_ms - step_ms * 2,
                now_ms - window_ms - 1000,
                now_ms - window_ms,
                now_ms - window_ms / 2,
                now_ms - step_ms,
                now_ms - 1000,
                now_ms,
                now_ms + step_ms * 2,
            ];

            for ms in probes {
                let fast_label = bucketer.bucket_index(ms).map(|i| keys[i].as_str());
                let fallback_label = fallback.bucket_index(ms).map(|i| keys[i].as_str());
                let legacy_label = legacy_bucket_label(ms, first_key, "%Y-%m-%d %H:%M", step);
                let legacy_in_axis = legacy_label
                    .as_deref()
                    .filter(|lbl| keys.iter().any(|k| k == lbl));
                assert_eq!(
                    fast_label, legacy_in_axis,
                    "mismatch for days={days} hours={hours:?} ms={ms}"
                );
                assert_eq!(
                    fallback_label, legacy_in_axis,
                    "fallback mismatch for days={days} hours={hours:?} ms={ms}"
                );
            }

            if bucketer.fixed_offset_secs.is_some() {
                let min_ms = bucketer.min_epoch_ms();
                assert_eq!(bucketer.bucket_index(min_ms - 1), None);
                assert_eq!(bucketer.bucket_index(min_ms), Some(0));
                assert_eq!(fallback.bucket_index(min_ms - 1), None);
                assert_eq!(fallback.bucket_index(min_ms), Some(0));
            }
        }
    }
}
