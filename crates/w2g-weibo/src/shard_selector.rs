//! Smart Sina CDN shard health selector tracking EWMA latency and exponential failure penalties across `wx1..wx4`.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use w2g_core::lock_mutex;

const SHARD_COUNT: usize = 4;
const EWMA_ALPHA: f64 = 0.25;
const INITIAL_EWMA_MS: f64 = 300.0;
const HEALTHY_BAND_FACTOR: f64 = 2.0;
const PENALTY_BASE_SECS: u64 = 15;
const PENALTY_THROTTLE_BASE_SECS: u64 = 30;
const PENALTY_MAX_SECS: u64 = 60;

/// Classification of a Sina CDN shard failure used to choose cooldown severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShardFailureKind {
    /// Network/transport failure, 5xx, 403/408, or non-image body (`15s` base cooldown).
    Transport,
    /// Explicit edge throttling such as HTTP 418 or 429 (`30s` base cooldown).
    Throttle,
}

#[derive(Debug, Clone, Copy)]
struct ShardHealth {
    ewma_ms: f64,
    penalty_until: Option<Instant>,
    consecutive_failures: u32,
}

impl Default for ShardHealth {
    fn default() -> Self {
        Self {
            ewma_ms: INITIAL_EWMA_MS,
            penalty_until: None,
            consecutive_failures: 0,
        }
    }
}

#[derive(Debug)]
struct ShardSelectorState {
    shards: [ShardHealth; SHARD_COUNT],
    rr_cursor: usize,
}

impl Default for ShardSelectorState {
    fn default() -> Self {
        Self {
            shards: [ShardHealth::default(); SHARD_COUNT],
            rr_cursor: 0,
        }
    }
}

/// Thread-safe health tracker selecting ordered `wx1..wx4` shards by EWMA latency and cooldown state.
#[derive(Debug, Default)]
pub struct SinaShardSelector {
    state: Mutex<ShardSelectorState>,
}

impl SinaShardSelector {
    /// Construct a new selector with uniform baseline latency estimates across `wx1..wx4`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return all four `wx` shard numbers (`1..=4`) ordered from healthiest/fastest to penalized.
    #[must_use]
    pub fn pick_order(&self) -> [usize; SHARD_COUNT] {
        self.pick_order_at(Instant::now())
    }

    #[must_use]
    fn pick_order_at(&self, now: Instant) -> [usize; SHARD_COUNT] {
        let mut guard = lock_mutex(&self.state);
        let mut healthy = [(0usize, 0.0f64); SHARD_COUNT];
        let mut healthy_len = 0usize;
        let mut penalized = [(0usize, now); SHARD_COUNT];
        let mut penalized_len = 0usize;

        for (idx, shard) in guard.shards.iter().enumerate() {
            let shard_num = idx + 1;
            match shard.penalty_until {
                Some(until) if until > now => {
                    penalized[penalized_len] = (shard_num, until);
                    penalized_len += 1;
                }
                _ => {
                    healthy[healthy_len] = (shard_num, shard.ewma_ms);
                    healthy_len += 1;
                }
            }
        }

        let healthy_slice = &mut healthy[..healthy_len];
        let penalized_slice = &mut penalized[..penalized_len];
        healthy_slice.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        penalized_slice.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        let mut ordered = [0usize; SHARD_COUNT];
        let mut out_len = 0usize;
        let mut push = |shard_num: usize| {
            if let Some(slot) = ordered.get_mut(out_len) {
                *slot = shard_num;
                out_len += 1;
            }
        };

        if let Some(&(_, best_ewma)) = healthy_slice.first() {
            let band_limit = best_ewma * HEALTHY_BAND_FACTOR;
            let split = healthy_slice
                .iter()
                .position(|&(_, ewma)| ewma > band_limit)
                .unwrap_or(healthy_slice.len());
            let (top_band, rest) = healthy_slice.split_at(split);
            let start = guard.rr_cursor % top_band.len();
            guard.rr_cursor = guard.rr_cursor.wrapping_add(1);
            for &(shard_num, _) in &top_band[start..] {
                push(shard_num);
            }
            for &(shard_num, _) in &top_band[..start] {
                push(shard_num);
            }
            for &(shard_num, _) in rest {
                push(shard_num);
            }
        }
        for &(shard_num, _) in &*penalized_slice {
            push(shard_num);
        }

        ordered
    }

    /// Record a successful fetch on `shard_idx` (`1..=4`), clearing penalties and updating EWMA latency.
    pub fn record_success(&self, shard_idx: usize, elapsed: Duration) {
        let Some(slot_idx) = shard_idx.checked_sub(1).filter(|&i| i < SHARD_COUNT) else {
            return;
        };
        let elapsed_ms = (elapsed.as_secs_f64() * 1000.0).max(1.0);
        let mut guard = lock_mutex(&self.state);
        let slot = &mut guard.shards[slot_idx];
        slot.ewma_ms = EWMA_ALPHA.mul_add(elapsed_ms, (1.0 - EWMA_ALPHA) * slot.ewma_ms);
        slot.consecutive_failures = 0;
        slot.penalty_until = None;
    }

    /// Record a failed fetch on `shard_idx` (`1..=4`), applying exponential backoff penalty.
    pub fn record_failure(&self, shard_idx: usize, kind: ShardFailureKind) {
        self.record_failure_at(shard_idx, kind, Instant::now());
    }

    fn record_failure_at(&self, shard_idx: usize, kind: ShardFailureKind, now: Instant) {
        let Some(slot_idx) = shard_idx.checked_sub(1).filter(|&i| i < SHARD_COUNT) else {
            return;
        };
        let mut guard = lock_mutex(&self.state);
        let slot = &mut guard.shards[slot_idx];
        slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
        let base = match kind {
            ShardFailureKind::Throttle => PENALTY_THROTTLE_BASE_SECS,
            ShardFailureKind::Transport => PENALTY_BASE_SECS,
        };
        let shift = slot.consecutive_failures.saturating_sub(1).min(4);
        let penalty_secs = base.saturating_mul(1u64 << shift).min(PENALTY_MAX_SECS);
        slot.penalty_until = Some(now + Duration::from_secs(penalty_secs));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn healthy_shards_round_robin_and_preserve_all_four_permutations() {
        let sel = SinaShardSelector::new();
        let now = Instant::now();
        let mut first_picks = Vec::new();
        for _ in 0..4 {
            let order = sel.pick_order_at(now);
            let unique: HashSet<usize> = order.into_iter().collect();
            assert_eq!(unique.len(), 4);
            assert!(unique.iter().all(|s| (1..=4).contains(s)));
            first_picks.push(order[0]);
        }
        assert_eq!(first_picks, vec![1, 2, 3, 4]);
    }

    #[test]
    fn slow_shard_is_demoted_behind_faster_healthy_peers() {
        let sel = SinaShardSelector::new();
        let now = Instant::now();
        for _ in 0..8 {
            sel.record_success(1, Duration::from_millis(80));
            sel.record_success(2, Duration::from_millis(2_000));
            sel.record_success(3, Duration::from_millis(85));
            sel.record_success(4, Duration::from_millis(90));
        }
        for _ in 0..4 {
            let order = sel.pick_order_at(now);
            assert_ne!(order[0], 2);
            assert_eq!(order[3], 2);
        }
    }

    #[test]
    fn moderate_variance_shards_within_band_stay_in_round_robin() {
        let sel = SinaShardSelector::new();
        let now = Instant::now();
        for _ in 0..16 {
            sel.record_success(1, Duration::from_millis(100));
            sel.record_success(2, Duration::from_millis(180));
            sel.record_success(3, Duration::from_millis(120));
            sel.record_success(4, Duration::from_millis(350));
        }
        let mut first_picks = HashSet::new();
        for _ in 0..3 {
            let order = sel.pick_order_at(now);
            first_picks.insert(order[0]);
            assert_eq!(order[3], 4);
        }
        assert_eq!(first_picks, HashSet::from([1, 2, 3]));
    }

    #[test]
    fn failed_shard_is_penalized_until_expiry_and_recovers_on_success() {
        let sel = SinaShardSelector::new();
        let t0 = Instant::now();

        sel.record_failure_at(1, ShardFailureKind::Transport, t0);
        let during_penalty = sel.pick_order_at(t0 + Duration::from_secs(5));
        assert_eq!(during_penalty[3], 1);

        // Escalates to 30s on second failure, 60s cap on third/throttle.
        sel.record_failure_at(1, ShardFailureKind::Transport, t0 + Duration::from_secs(10));
        let during_second = sel.pick_order_at(t0 + Duration::from_secs(35));
        assert_eq!(during_second[3], 1);

        // After penalty expires, shard 1 rejoins healthy pool; success clears failures.
        sel.record_success(1, Duration::from_millis(50));
        let recovered = sel.pick_order_at(t0 + Duration::from_secs(41));
        assert!(recovered[..3].contains(&1));

        // Throttle penalty starts at 30s base.
        sel.record_failure_at(3, ShardFailureKind::Throttle, t0);
        let during_throttle = sel.pick_order_at(t0 + Duration::from_secs(20));
        assert_eq!(during_throttle[3], 3);
    }
}
