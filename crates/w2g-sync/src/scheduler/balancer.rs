//! Dynamic AIMD + hysteresis concurrency balancer for decoupled download and upload pools.

use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use w2g_core::constants::{DEFAULT_AUTO_DOWNLOAD_CEILING, DEFAULT_AUTO_UPLOAD_CEILING};
use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_debug};
use w2g_gphotos::error::{RpcError, google_http_status};
use w2g_weibo::cdn::MediaFetchError;

/// Minimum interval between pool-fill rebalancing ticks.
pub const DEFAULT_REBALANCE_INTERVAL: Duration = Duration::from_secs(2);

/// Cooldown after an error-driven multiplicative decrease before ramping that side back up.
pub const DEFAULT_ERROR_COOLDOWN: Duration = Duration::from_secs(10);

const LOW_WATERMARK_PCT: usize = 25;
const HIGH_WATERMARK_PCT: usize = 70;
const CRITICAL_WATERMARK_PCT: usize = 90;
const MIN_FLOOR_THREADS: usize = 2;
const ERROR_BURST_THRESHOLD: u32 = 2;

type WakerFn = Box<dyn Fn() + Send + Sync>;

/// Point-in-time `ReadyPool` pressure snapshot consumed by [`AutoBalancer`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolSnapshot {
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub ready_items: usize,
    pub prefetch_active: bool,
    pub upload_active: usize,
}

/// Tuning knobs for [`AutoBalancer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalancerConfig {
    pub download_ceiling: usize,
    pub upload_ceiling: usize,
    pub rebalance_interval: Duration,
    pub error_cooldown: Duration,
}

impl BalancerConfig {
    /// Resolve ceilings from `[runtime]` settings (`0` = auto ceiling, `> 0` = explicit max ceiling).
    #[must_use]
    pub const fn from_runtime_settings(download_ceiling: usize, upload_ceiling: usize) -> Self {
        let download_ceiling = if download_ceiling == 0 {
            DEFAULT_AUTO_DOWNLOAD_CEILING
        } else {
            download_ceiling
        };
        let upload_ceiling = if upload_ceiling == 0 {
            DEFAULT_AUTO_UPLOAD_CEILING
        } else {
            upload_ceiling
        };
        Self {
            download_ceiling,
            upload_ceiling,
            rebalance_interval: DEFAULT_REBALANCE_INTERVAL,
            error_cooldown: DEFAULT_ERROR_COOLDOWN,
        }
    }
}

struct BalancerState {
    last_rebalance: Instant,
    download_cooldown_until: Option<Instant>,
    upload_cooldown_until: Option<Instant>,
    empty_pool_ticks: u32,
    download_wakers: Vec<WakerFn>,
    upload_wakers: Vec<WakerFn>,
}

/// Dynamically balances download and upload worker concurrency within configured ceilings.
///
/// Uses lock-free atomic reads on worker hot paths (`target_download`, `target_upload`,
/// `record_*_ok`, and sub-interval `maybe_rebalance`), only taking an internal mutex on
/// rebalancing ticks or error backoffs.
pub struct AutoBalancer {
    download_ceiling: usize,
    upload_ceiling: usize,
    min_download: usize,
    min_upload: usize,
    rebalance_interval: Duration,
    error_cooldown: Duration,
    started_at: Instant,
    target_download: AtomicUsize,
    target_upload: AtomicUsize,
    last_tick_ms: AtomicU64,
    download_err_streak: AtomicU32,
    upload_err_streak: AtomicU32,
    state: Mutex<BalancerState>,
}

impl fmt::Debug for AutoBalancer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoBalancer")
            .field("download_ceiling", &self.download_ceiling)
            .field("upload_ceiling", &self.upload_ceiling)
            .field("target_download", &self.target_download())
            .field("target_upload", &self.target_upload())
            .finish_non_exhaustive()
    }
}

fn initial_target(min_threads: usize, ceiling: usize) -> usize {
    ceiling
        .saturating_mul(3)
        .div_ceil(4)
        .clamp(min_threads, ceiling)
}

fn decreased_target(cur: usize, min_threads: usize) -> usize {
    if cur <= min_threads {
        return min_threads;
    }
    let scaled = cur.saturating_mul(2) / 3;
    scaled.min(cur - 1).max(min_threads)
}

impl AutoBalancer {
    /// Construct a balancer from `[runtime]` settings (`0` = auto ceiling, `> 0` = max ceiling).
    #[must_use]
    pub fn new(download_ceiling: usize, upload_ceiling: usize) -> Self {
        let cfg = BalancerConfig::from_runtime_settings(download_ceiling, upload_ceiling);
        Self::with_config(cfg, Instant::now())
    }

    /// Construct a balancer with explicit [`BalancerConfig`] and clock anchor (for deterministic tests).
    #[must_use]
    pub fn with_config(cfg: BalancerConfig, now: Instant) -> Self {
        let download_ceiling = cfg.download_ceiling.max(1);
        let upload_ceiling = cfg.upload_ceiling.max(1);
        let min_download = MIN_FLOOR_THREADS.min(download_ceiling).max(1);
        let min_upload = MIN_FLOOR_THREADS.min(upload_ceiling).max(1);
        let initial_download = initial_target(min_download, download_ceiling);
        let initial_upload = initial_target(min_upload, upload_ceiling);
        Self {
            download_ceiling,
            upload_ceiling,
            min_download,
            min_upload,
            rebalance_interval: cfg.rebalance_interval,
            error_cooldown: cfg.error_cooldown,
            started_at: now,
            target_download: AtomicUsize::new(initial_download),
            target_upload: AtomicUsize::new(initial_upload),
            last_tick_ms: AtomicU64::new(0),
            download_err_streak: AtomicU32::new(0),
            upload_err_streak: AtomicU32::new(0),
            state: Mutex::new(BalancerState {
                last_rebalance: now,
                download_cooldown_until: None,
                upload_cooldown_until: None,
                empty_pool_ticks: 0,
                download_wakers: Vec::new(),
                upload_wakers: Vec::new(),
            }),
        }
    }

    /// Configured download worker ceiling (maximum threads spawned on the download side).
    #[must_use]
    pub const fn download_ceiling(&self) -> usize {
        self.download_ceiling
    }

    /// Configured upload worker ceiling (maximum threads spawned on the upload side).
    #[must_use]
    pub const fn upload_ceiling(&self) -> usize {
        self.upload_ceiling
    }

    /// Current dynamic download concurrency target (`min_download..=download_ceiling`).
    #[must_use]
    pub fn target_download(&self) -> usize {
        self.target_download.load(Ordering::Acquire)
    }

    /// Current dynamic upload concurrency target (`min_upload..=upload_ceiling`).
    #[must_use]
    pub fn target_upload(&self) -> usize {
        self.target_upload.load(Ordering::Acquire)
    }

    /// Register a callback invoked whenever [`Self::target_download`] increases.
    pub fn register_download_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        lock_mutex(&self.state)
            .download_wakers
            .push(Box::new(waker));
    }

    /// Register a callback invoked whenever [`Self::target_upload`] increases.
    pub fn register_upload_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        lock_mutex(&self.state).upload_wakers.push(Box::new(waker));
    }

    /// Record a successful download fetch (lock-free happy path).
    pub fn record_download_ok(&self) {
        if self.download_err_streak.load(Ordering::Relaxed) != 0 {
            self.download_err_streak.store(0, Ordering::Relaxed);
        }
    }

    /// Record a successful Stage 1 upload (lock-free happy path).
    pub fn record_upload_ok(&self) {
        if self.upload_err_streak.load(Ordering::Relaxed) != 0 {
            self.upload_err_streak.store(0, Ordering::Relaxed);
        }
    }

    /// Record a download error; severe (429/5xx/timeout) or burst errors trigger immediate backoff.
    pub fn record_download_error(&self, severe: bool) {
        self.record_download_error_at(Instant::now(), severe);
    }

    /// Deterministic clock variant of [`Self::record_download_error`].
    pub fn record_download_error_at(&self, now: Instant, severe: bool) {
        let streak = self.download_err_streak.fetch_add(1, Ordering::AcqRel) + 1;
        if !severe && streak < ERROR_BURST_THRESHOLD {
            return;
        }
        self.download_err_streak.store(0, Ordering::Release);
        let mut guard = lock_mutex(&self.state);
        guard.download_cooldown_until = Some(now + self.error_cooldown);
        let cur = self.target_download.load(Ordering::Acquire);
        let next = decreased_target(cur, self.min_download);
        if next != cur {
            self.target_download.store(next, Ordering::Release);
            drop(guard);
            log_debug(
                "scheduler.balancer",
                Some("download_backoff"),
                &[
                    ("from", LogFieldValue::from(cur)),
                    ("to", LogFieldValue::from(next)),
                    ("severe", LogFieldValue::Bool(severe)),
                ],
                &format!("Auto-balancer reduced download concurrency {cur} -> {next} after error."),
            );
        }
    }

    /// Record an upload error; severe (429/409/5xx/transport) or burst errors trigger backoff.
    pub fn record_upload_error(&self, severe: bool) {
        self.record_upload_error_at(Instant::now(), severe);
    }

    /// Deterministic clock variant of [`Self::record_upload_error`].
    pub fn record_upload_error_at(&self, now: Instant, severe: bool) {
        let streak = self.upload_err_streak.fetch_add(1, Ordering::AcqRel) + 1;
        if !severe && streak < ERROR_BURST_THRESHOLD {
            return;
        }
        self.upload_err_streak.store(0, Ordering::Release);
        let mut guard = lock_mutex(&self.state);
        guard.upload_cooldown_until = Some(now + self.error_cooldown);
        let cur = self.target_upload.load(Ordering::Acquire);
        let next = decreased_target(cur, self.min_upload);
        if next != cur {
            self.target_upload.store(next, Ordering::Release);
            drop(guard);
            log_debug(
                "scheduler.balancer",
                Some("upload_backoff"),
                &[
                    ("from", LogFieldValue::from(cur)),
                    ("to", LogFieldValue::from(next)),
                    ("severe", LogFieldValue::Bool(severe)),
                ],
                &format!("Auto-balancer reduced upload concurrency {cur} -> {next} after error."),
            );
        }
    }

    /// Trigger a rebalancing step when `rebalance_interval` has elapsed since the previous tick.
    pub fn maybe_rebalance(&self, snapshot: PoolSnapshot) -> bool {
        let now = Instant::now();
        let elapsed_ms = now
            .saturating_duration_since(self.started_at)
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        let interval_ms: u64 = self
            .rebalance_interval
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        let last = self.last_tick_ms.load(Ordering::Relaxed);
        if elapsed_ms.saturating_sub(last) < interval_ms {
            return false;
        }
        self.rebalance_at(now, snapshot)
    }

    /// Evaluate and apply one deterministic rebalancing tick at timestamp `now`.
    ///
    /// Returns `true` when either concurrency target changed.
    pub fn rebalance_at(&self, now: Instant, snap: PoolSnapshot) -> bool {
        let (
            wake_download,
            wake_upload,
            changed,
            prev_download,
            new_download,
            prev_upload,
            new_upload,
            fill_pct,
        ) = {
            let mut guard = lock_mutex(&self.state);
            if now.saturating_duration_since(guard.last_rebalance) < self.rebalance_interval {
                return false;
            }
            guard.last_rebalance = now;
            let elapsed_ms = now
                .saturating_duration_since(self.started_at)
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX);
            self.last_tick_ms.store(elapsed_ms, Ordering::Relaxed);

            let download_cooling = guard.download_cooldown_until.is_some_and(|u| now < u);
            let upload_cooling = guard.upload_cooldown_until.is_some_and(|u| now < u);
            if snap.ready_items == 0 && snap.prefetch_active {
                guard.empty_pool_ticks = guard.empty_pool_ticks.saturating_add(1);
            } else {
                guard.empty_pool_ticks = 0;
            }

            let cur_download = self.target_download.load(Ordering::Acquire);
            let cur_upload = self.target_upload.load(Ordering::Acquire);
            let fill_pct = if snap.max_bytes == 0 {
                0
            } else {
                snap.used_bytes
                    .saturating_mul(100)
                    .checked_div(snap.max_bytes)
                    .unwrap_or(100)
                    .min(100)
            };

            let (next_download, next_upload) = self.compute_next_targets(
                snap,
                fill_pct,
                cur_download,
                cur_upload,
                download_cooling,
                upload_cooling,
                guard.empty_pool_ticks,
            );
            let changed = next_download != cur_download || next_upload != cur_upload;
            if next_download != cur_download {
                self.target_download.store(next_download, Ordering::Release);
            }
            if next_upload != cur_upload {
                self.target_upload.store(next_upload, Ordering::Release);
            }
            (
                next_download > cur_download,
                next_upload > cur_upload,
                changed,
                cur_download,
                next_download,
                cur_upload,
                next_upload,
                fill_pct,
            )
        };

        if changed {
            log_debug(
                "scheduler.balancer",
                Some("rebalanced"),
                &[
                    ("fill_pct", LogFieldValue::from(fill_pct)),
                    ("ready_items", LogFieldValue::from(snap.ready_items)),
                    ("dl_from", LogFieldValue::from(prev_download)),
                    ("dl_to", LogFieldValue::from(new_download)),
                    ("ul_from", LogFieldValue::from(prev_upload)),
                    ("ul_to", LogFieldValue::from(new_upload)),
                ],
                &format!(
                    "Auto-balancer adjusted concurrency (pool {fill_pct}%, {} ready): download {prev_download}->{new_download}/{}, upload {prev_upload}->{new_upload}/{}.",
                    snap.ready_items, self.download_ceiling, self.upload_ceiling
                ),
            );
        }
        if wake_download {
            self.notify_download_wakers();
        }
        if wake_upload {
            self.notify_upload_wakers();
        }
        changed
    }

    fn compute_next_targets(
        &self,
        snap: PoolSnapshot,
        fill_pct: usize,
        cur_download: usize,
        cur_upload: usize,
        download_cooling: bool,
        upload_cooling: bool,
        empty_pool_ticks: u32,
    ) -> (usize, usize) {
        let mut next_download = cur_download;
        let mut next_upload = cur_upload;

        if !snap.prefetch_active {
            // Drain phase: accelerate uploads up to ceiling to flush remaining RAM items quickly.
            if snap.ready_items > 0 && !upload_cooling {
                next_upload = cur_upload.saturating_add(2).min(self.upload_ceiling);
            }
            return (next_download, next_upload);
        }

        if fill_pct >= HIGH_WATERMARK_PCT {
            let step = if fill_pct >= CRITICAL_WATERMARK_PCT {
                2
            } else {
                1
            };
            if !upload_cooling {
                next_upload = cur_upload.saturating_add(step).min(self.upload_ceiling);
            }
            next_download = cur_download.saturating_sub(step).max(self.min_download);
        } else if fill_pct < LOW_WATERMARK_PCT {
            let step_download = if snap.ready_items == 0 { 2 } else { 1 };
            if !download_cooling {
                next_download = cur_download
                    .saturating_add(step_download)
                    .min(self.download_ceiling);
            }
            let trim_floor = self.min_upload.max(self.upload_ceiling / 2);
            if empty_pool_ticks >= 2 && snap.upload_active < cur_upload && cur_upload > trim_floor {
                next_upload = cur_upload.saturating_sub(1).max(trim_floor);
            }
        } else {
            // Balanced band (25%..70%): probe upward smoothly on healthy sides toward ceilings.
            if !download_cooling && self.download_err_streak.load(Ordering::Relaxed) == 0 {
                next_download = cur_download.saturating_add(1).min(self.download_ceiling);
            }
            if !upload_cooling
                && self.upload_err_streak.load(Ordering::Relaxed) == 0
                && snap.ready_items > 0
            {
                next_upload = cur_upload.saturating_add(1).min(self.upload_ceiling);
            }
        }

        (
            next_download.clamp(self.min_download, self.download_ceiling),
            next_upload.clamp(self.min_upload, self.upload_ceiling),
        )
    }

    fn notify_download_wakers(&self) {
        let guard = lock_mutex(&self.state);
        for waker in &guard.download_wakers {
            waker();
        }
    }

    fn notify_upload_wakers(&self) {
        let guard = lock_mutex(&self.state);
        for waker in &guard.upload_wakers {
            waker();
        }
    }
}

/// Whether a Google Photos RPC error signals server/network pressure for [`AutoBalancer`].
///
/// Permanent per-photo client errors (`HTTP 400`, `401`, `403`, `404`) do not indicate upload
/// saturation and must not throttle concurrency.
#[must_use]
pub fn is_upload_pressure_error(err: &RpcError) -> bool {
    if let Some(status) = google_http_status(err)
        && matches!(status, 400 | 401 | 403 | 404)
    {
        return false;
    }
    true
}

/// Classify whether a Google Photos RPC error indicates throttling/overload requiring immediate backoff.
#[must_use]
pub fn is_severe_upload_error(err: &RpcError) -> bool {
    if let Some(status) = google_http_status(err)
        && matches!(status, 409 | 429 | 500 | 502 | 503 | 504)
    {
        return true;
    }
    matches!(err, RpcError::Transport { .. })
}

/// Whether a Sina CDN fetch error signals network/edge pressure for [`AutoBalancer`].
///
/// Permanent per-photo failures (`400`/`403`/`404`/`410`, oversized, disallowed host, invalid
/// image, or local abort) do not throttle download concurrency.
#[must_use]
pub const fn is_download_pressure_error(err: &MediaFetchError) -> bool {
    matches!(
        err,
        MediaFetchError::Network {
            status_code: Some(code),
            ..
        } if !matches!(code, 400 | 403 | 404 | 410)
    ) || matches!(
        err,
        MediaFetchError::Network {
            status_code: None,
            ..
        }
    )
}

/// Classify whether a Sina CDN media download error indicates rate-limiting or server/network pressure.
#[must_use]
pub const fn is_severe_download_error(err: &MediaFetchError) -> bool {
    matches!(
        err,
        MediaFetchError::Network {
            status_code: Some(429 | 500 | 502 | 503 | 504) | None,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn resolves_auto_and_explicit_ceilings() {
        let auto = AutoBalancer::new(0, 0);
        assert_eq!(auto.download_ceiling(), DEFAULT_AUTO_DOWNLOAD_CEILING);
        assert_eq!(auto.upload_ceiling(), DEFAULT_AUTO_UPLOAD_CEILING);
        assert!(auto.target_download() <= DEFAULT_AUTO_DOWNLOAD_CEILING);
        assert!(auto.target_upload() <= DEFAULT_AUTO_UPLOAD_CEILING);

        let explicit = AutoBalancer::new(10, 6);
        assert_eq!(explicit.download_ceiling(), 10);
        assert_eq!(explicit.upload_ceiling(), 6);
        assert!(explicit.target_download() <= 10);
        assert!(explicit.target_upload() <= 6);

        let single = AutoBalancer::new(1, 1);
        assert_eq!(single.download_ceiling(), 1);
        assert_eq!(single.upload_ceiling(), 1);
        assert_eq!(single.target_download(), 1);
        assert_eq!(single.target_upload(), 1);
    }

    #[test]
    fn high_pool_ramps_upload_and_throttles_download_within_ceiling() {
        let t0 = Instant::now();
        let bal = AutoBalancer::with_config(
            BalancerConfig {
                download_ceiling: 12,
                upload_ceiling: 12,
                rebalance_interval: Duration::from_secs(2),
                error_cooldown: Duration::from_secs(10),
            },
            t0,
        );
        let ul_wakes = Arc::new(AtomicUsize::new(0));
        let ul_wakes_c = Arc::clone(&ul_wakes);
        bal.register_upload_waker(move || {
            ul_wakes_c.fetch_add(1, Ordering::SeqCst);
        });

        let start_download = bal.target_download();
        let start_upload = bal.target_upload();
        // Sub-interval tick is ignored.
        assert!(!bal.rebalance_at(
            t0 + Duration::from_secs(1),
            PoolSnapshot {
                used_bytes: 950,
                max_bytes: 1000,
                ready_items: 40,
                prefetch_active: true,
                upload_active: start_upload,
            },
        ));

        // At >=90% fill, upload climbs by 2 (capped at 12) and download drops by 2.
        assert!(bal.rebalance_at(
            t0 + Duration::from_secs(2),
            PoolSnapshot {
                used_bytes: 950,
                max_bytes: 1000,
                ready_items: 40,
                prefetch_active: true,
                upload_active: start_upload,
            },
        ));
        assert_eq!(bal.target_upload(), (start_upload + 2).min(12));
        assert_eq!(bal.target_download(), start_download - 2);
        assert_eq!(ul_wakes.load(Ordering::SeqCst), 1);

        // Repeated high-pressure ticks never exceed upload_ceiling or drop below min_download (2).
        for step in 2..12 {
            let _ = bal.rebalance_at(
                t0 + Duration::from_secs(step * 2),
                PoolSnapshot {
                    used_bytes: 950,
                    max_bytes: 1000,
                    ready_items: 50,
                    prefetch_active: true,
                    upload_active: bal.target_upload(),
                },
            );
        }
        assert_eq!(bal.target_upload(), 12);
        assert_eq!(bal.target_download(), 2);
    }

    #[test]
    fn low_pool_ramps_download_and_gently_trims_idle_upload() {
        let t0 = Instant::now();
        let bal = AutoBalancer::with_config(
            BalancerConfig {
                download_ceiling: 12,
                upload_ceiling: 12,
                rebalance_interval: Duration::from_secs(2),
                error_cooldown: Duration::from_secs(10),
            },
            t0,
        );
        let dl_wakes = Arc::new(AtomicUsize::new(0));
        let dl_wakes_c = Arc::clone(&dl_wakes);
        bal.register_download_waker(move || {
            dl_wakes_c.fetch_add(1, Ordering::SeqCst);
        });

        let init_ul = bal.target_upload();
        // First empty tick: download ramps by 2, upload holds (hysteresis).
        assert!(bal.rebalance_at(
            t0 + Duration::from_secs(2),
            PoolSnapshot {
                used_bytes: 0,
                max_bytes: 1000,
                ready_items: 0,
                prefetch_active: true,
                upload_active: 0,
            },
        ));
        assert_eq!(bal.target_upload(), init_ul);
        assert!(dl_wakes.load(Ordering::SeqCst) >= 1);

        // Second consecutive empty tick: download hits ceiling (12), idle upload trims by 1.
        assert!(bal.rebalance_at(
            t0 + Duration::from_secs(4),
            PoolSnapshot {
                used_bytes: 0,
                max_bytes: 1000,
                ready_items: 0,
                prefetch_active: true,
                upload_active: 0,
            },
        ));
        assert_eq!(bal.target_download(), 12);
        assert_eq!(bal.target_upload(), init_ul - 1);
    }

    #[test]
    fn error_backoff_reduces_immediately_and_respects_cooldown() {
        let t0 = Instant::now();
        let bal = AutoBalancer::with_config(
            BalancerConfig {
                download_ceiling: 12,
                upload_ceiling: 12,
                rebalance_interval: Duration::from_secs(2),
                error_cooldown: Duration::from_secs(10),
            },
            t0,
        );
        let before = bal.target_upload();
        bal.record_upload_error_at(t0 + Duration::from_secs(1), true);
        let reduced = bal.target_upload();
        assert!(reduced < before, "expected {reduced} < {before}");

        // During 10s cooldown, even high pool pressure must NOT raise upload concurrency.
        let _ = bal.rebalance_at(
            t0 + Duration::from_secs(5),
            PoolSnapshot {
                used_bytes: 950,
                max_bytes: 1000,
                ready_items: 40,
                prefetch_active: true,
                upload_active: reduced,
            },
        );
        assert_eq!(bal.target_upload(), reduced);

        // After cooldown expires (t0 + 12s), upload can climb back up.
        assert!(bal.rebalance_at(
            t0 + Duration::from_secs(12),
            PoolSnapshot {
                used_bytes: 950,
                max_bytes: 1000,
                ready_items: 40,
                prefetch_active: true,
                upload_active: reduced,
            },
        ));
        assert!(bal.target_upload() > reduced);
    }

    #[test]
    fn drain_phase_accelerates_uploads_to_ceiling() {
        let t0 = Instant::now();
        let bal = AutoBalancer::with_config(
            BalancerConfig {
                download_ceiling: 12,
                upload_ceiling: 12,
                rebalance_interval: Duration::from_secs(2),
                error_cooldown: Duration::from_secs(10),
            },
            t0,
        );
        let init_ul = bal.target_upload();
        assert!(bal.rebalance_at(
            t0 + Duration::from_secs(2),
            PoolSnapshot {
                used_bytes: 100,
                max_bytes: 1000,
                ready_items: 20,
                prefetch_active: false,
                upload_active: init_ul,
            },
        ));
        assert_eq!(bal.target_upload(), (init_ul + 2).min(12));
    }

    #[test]
    fn permanent_per_photo_errors_do_not_throttle_balancer() {
        let dl_404 = MediaFetchError::Network {
            message: "Not Found".to_owned(),
            status_code: Some(404),
            retry_after_secs: None,
            source: None,
        };
        let dl_410 = MediaFetchError::Network {
            message: "Gone".to_owned(),
            status_code: Some(410),
            retry_after_secs: None,
            source: None,
        };
        let dl_429 = MediaFetchError::Network {
            message: "Too Many Requests".to_owned(),
            status_code: Some(429),
            retry_after_secs: None,
            source: None,
        };
        assert!(!is_download_pressure_error(&dl_404));
        assert!(!is_download_pressure_error(&dl_410));
        assert!(!is_download_pressure_error(&MediaFetchError::Aborted));
        assert!(is_download_pressure_error(&dl_429));
        assert!(is_severe_download_error(&dl_429));

        let ul_400 = RpcError::HttpStatus {
            status: 400,
            url: "https://photos.googleapis.com/upload".to_owned(),
            body: "bad image".to_owned(),
            retry_after: None,
        };
        let ul_404 = RpcError::HttpStatus {
            status: 404,
            url: "https://photosdata-pa.googleapis.com/attach".to_owned(),
            body: "not found".to_owned(),
            retry_after: None,
        };
        let ul_409 = RpcError::HttpStatus {
            status: 409,
            url: "https://photosdata-pa.googleapis.com/commit".to_owned(),
            body: "conflict".to_owned(),
            retry_after: None,
        };
        assert!(!is_upload_pressure_error(&ul_400));
        assert!(!is_upload_pressure_error(&ul_404));
        assert!(is_upload_pressure_error(&ul_409));
        assert!(is_severe_upload_error(&ul_409));
    }
}
