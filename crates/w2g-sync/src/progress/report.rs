//! Periodic 60s progress reporter backed by a strictly read-only `ReadOnlyDb` handle.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2g_core::datetime::local_now;
use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, LogLevel, log_debug, log_record};
use w2g_core::shutdown::StopEvent;
use w2g_db::{ProgressCounters, ReadOnlyDb};

use crate::progress::counters::{BatchProgress, RunActivity};
use crate::progress::snapshot::format_duration;

/// Default reporting interval in seconds (1 line per minute).
pub const REPORT_INTERVAL_SECONDS: f64 = 60.0;

#[derive(Debug)]
struct ReporterInner {
    db_path: PathBuf,
    db: Option<ReadOnlyDb>,
    since: String,
    started: Instant,
    baseline_posts: Option<i64>,
    last_idle_counters: Option<(i64, i64, i64)>,
}

/// Logs one structured progress line per interval using a read-only DB handle.
pub struct ProgressReporter {
    inner: Arc<Mutex<ReporterInner>>,
    batch: Option<BatchProgress>,
    activity: Option<RunActivity>,
    interval: Duration,
    stop: StopEvent,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for ProgressReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressReporter")
            .field("interval", &self.interval)
            .field("has_batch", &self.batch.is_some())
            .field("has_activity", &self.activity.is_some())
            .finish_non_exhaustive()
    }
}

impl ProgressReporter {
    /// Bind a reporter to `db_path` and optional batch/activity trackers.
    #[must_use]
    pub fn new(
        db_path: impl AsRef<Path>,
        batch: Option<BatchProgress>,
        activity: Option<RunActivity>,
        interval_secs: f64,
    ) -> Self {
        let secs = interval_secs.max(1.0);
        Self {
            inner: Arc::new(Mutex::new(ReporterInner {
                db_path: db_path.as_ref().to_path_buf(),
                db: None,
                since: local_now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
                started: Instant::now(),
                baseline_posts: None,
                last_idle_counters: None,
            })),
            batch,
            activity,
            interval: Duration::from_secs_f64(secs),
            stop: StopEvent::new(),
            thread: Mutex::new(None),
        }
    }

    /// Open the read-only connection and spawn the `w2g-reporter` daemon thread.
    pub fn start(&self) {
        let mut tguard = lock_mutex(&self.thread);
        if tguard.is_some() {
            return;
        }
        let mut inner = lock_mutex(&self.inner);
        inner.db = None;
        inner.since = local_now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string();
        inner.started = Instant::now();
        inner.last_idle_counters = None;
        inner.db = ReadOnlyDb::open(&inner.db_path).ok();
        let baseline = Self::read_counters_locked(&mut inner).map(|(_, _, posts)| posts);
        inner.baseline_posts = baseline;
        drop(inner);
        self.stop.clear();

        let inner_c = Arc::clone(&self.inner);
        let batch_c = self.batch.clone();
        let activity_c = self.activity.clone();
        let stop_c = self.stop.clone();
        let interval = self.interval;

        if let Ok(handle) = thread::Builder::new()
            .name("w2g-reporter".to_owned())
            .spawn(move || {
                while !stop_c.wait_timeout(interval) {
                    Self::report_with(&inner_c, batch_c.as_ref(), activity_c.as_ref(), true);
                }
            })
        {
            *tguard = Some(handle);
        }
    }

    /// Stop the reporting thread and drop the read-only database handle.
    pub fn stop(&self) {
        self.stop.set();
        if let Ok(mut guard) = self.thread.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.db = None;
        }
    }

    /// Emit a single progress report immediately.
    pub fn report(&self, skip_unchanged_idle: bool) {
        Self::report_with(
            &self.inner,
            self.batch.as_ref(),
            self.activity.as_ref(),
            skip_unchanged_idle,
        );
    }

    fn read_counters_locked(inner: &mut ReporterInner) -> Option<(i64, i64, i64)> {
        if inner.db.is_none() {
            inner.db = ReadOnlyDb::open(&inner.db_path).ok();
        }
        let db = inner.db.as_ref()?;
        match db.query_progress_counters(&inner.since) {
            Ok(ProgressCounters {
                uploaded_since,
                queued_photos,
                indexed_posts,
            }) => Some((uploaded_since, queued_photos, indexed_posts)),
            Err(err) => {
                log_debug(
                    "progress.report",
                    None,
                    &[],
                    &format!("Progress query failed: {err}"),
                );
                inner.db = None;
                None
            }
        }
    }

    fn report_with(
        inner_arc: &Mutex<ReporterInner>,
        batch: Option<&BatchProgress>,
        activity: Option<&RunActivity>,
        skip_unchanged_idle: bool,
    ) {
        let (uploaded, queued, posts, baseline_posts, elapsed, should_skip) = {
            let mut inner = lock_mutex(inner_arc);
            let Some((uploaded, queued, posts)) = Self::read_counters_locked(&mut inner) else {
                return;
            };
            let baseline = *inner.baseline_posts.get_or_insert(posts);
            let elapsed = inner.started.elapsed().as_secs_f64();
            let batch_snap = batch.and_then(BatchProgress::snapshot);
            let act_snap = activity.map(RunActivity::snapshot);
            let is_idle = batch_snap.is_none() && !act_snap.as_ref().is_some_and(|a| a.discovering);
            let indexed = posts - baseline;
            let idle_key = (uploaded, queued, indexed);
            let skip = if is_idle {
                let same = skip_unchanged_idle && inner.last_idle_counters == Some(idle_key);
                if !same {
                    inner.last_idle_counters = Some(idle_key);
                }
                same
            } else {
                inner.last_idle_counters = None;
                false
            };
            (uploaded, queued, posts, baseline, elapsed, skip)
        };

        if should_skip {
            return;
        }

        let indexed = posts - baseline_posts;
        let rate = if elapsed > 0.0 {
            uploaded as f64 / elapsed
        } else {
            0.0
        };
        let batch_snap = batch.and_then(BatchProgress::snapshot);
        let act_snap = activity.map(RunActivity::snapshot);

        let mut fields: Vec<(&str, LogFieldValue)> = vec![
            ("uploaded", LogFieldValue::Int(uploaded)),
            ("queued", LogFieldValue::Int(queued)),
        ];
        if indexed > 0 {
            fields.push(("posts", LogFieldValue::Int(indexed)));
        }
        let rate_str;
        if rate > 0.0 {
            rate_str = format!("{rate:.2}/s");
            fields.push(("rate", LogFieldValue::Str(rate_str)));
        }
        if let Some(ref b) = batch_snap {
            fields.push(("album", LogFieldValue::Str(b.album.clone())));
            fields.push(("batch", LogFieldValue::Int(b.number as i64)));
            fields.push(("batch_total", LogFieldValue::Int(b.total as i64)));
        }
        let disc_str;
        if let Some(ref a) = act_snap
            && a.discovering
        {
            disc_str = format!("{}/{}", a.done_uids, a.total_uids);
            fields.push(("discovery", LogFieldValue::Str(disc_str)));
        }
        fields.push(("elapsed", LogFieldValue::Str(format_duration(elapsed))));

        log_record(
            LogLevel::Info,
            "progress.report",
            Some("progress"),
            &fields,
            "Progress",
            true,
        );
    }
}

impl Drop for ProgressReporter {
    fn drop(&mut self) {
        self.stop();
    }
}
