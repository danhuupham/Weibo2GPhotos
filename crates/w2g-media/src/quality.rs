//! Quality-first duplicate arbitration for colliding photos inside an album.

use std::cmp::Ordering;

/// Margin within which resolution or byte size is treated as practically tied (5%).
pub const QUALITY_MARGIN_PCT: u64 = 5;
const MARGIN_NUM: u128 = 100 + QUALITY_MARGIN_PCT as u128;
const MARGIN_DEN: u128 = 100;

/// Quality and provenance attributes used to pick the best duplicate copy.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoQuality {
    pub uid: String,
    pub pid: String,
    pub live_embedded: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub final_bytes: Option<u64>,
    pub live_bytes: Option<u64>,
    pub uid_rank: usize,
    pub posted_ts: Option<f64>,
    pub pic_idx: usize,
}

impl Default for PhotoQuality {
    fn default() -> Self {
        Self {
            uid: String::new(),
            pid: String::new(),
            live_embedded: false,
            width: None,
            height: None,
            final_bytes: None,
            live_bytes: None,
            uid_rank: 0,
            posted_ts: None,
            pic_idx: 1,
        }
    }
}

impl PhotoQuality {
    /// Return total pixel count when positive dimensions are known, else `0`.
    #[must_use]
    pub fn pixels(&self) -> u64 {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => u64::from(w) * u64::from(h),
            _ => 0,
        }
    }
}

/// Invert the intra-post timestamp offset so tie-breaking favors earlier posts.
#[must_use]
pub fn effective_post_ts(taken_ts: Option<f64>, pic_idx: usize, total_pics: usize) -> Option<f64> {
    let ts = taken_ts?;
    Some(ts - total_pics.saturating_sub(pic_idx) as f64)
}

fn comparable_bytes(items: &[&PhotoQuality]) -> Vec<u64> {
    let all_live_known = items
        .iter()
        .all(|item| item.live_embedded && item.live_bytes.is_some());
    if all_live_known {
        items
            .iter()
            .map(|item| {
                item.final_bytes
                    .unwrap_or(0)
                    .saturating_sub(item.live_bytes.unwrap_or(0))
            })
            .collect()
    } else {
        items
            .iter()
            .map(|item| item.final_bytes.unwrap_or(0))
            .collect()
    }
}

fn cmp_tie_break(a: &PhotoQuality, a_bytes: u64, b: &PhotoQuality, b_bytes: u64) -> Ordering {
    a.uid_rank
        .cmp(&b.uid_rank)
        .then_with(|| {
            let a_none = u8::from(a.posted_ts.is_none());
            let b_none = u8::from(b.posted_ts.is_none());
            a_none.cmp(&b_none)
        })
        .then_with(|| {
            let ats = a.posted_ts.unwrap_or(0.0);
            let bts = b.posted_ts.unwrap_or(0.0);
            ats.total_cmp(&bts)
        })
        .then_with(|| a.pic_idx.cmp(&b.pic_idx))
        .then_with(|| b_bytes.cmp(&a_bytes))
        .then_with(|| b.pixels().cmp(&a.pixels()))
        .then_with(|| a.pid.cmp(&b.pid))
        .then_with(|| a.uid.cmp(&b.uid))
}

/// Select the single best copy among colliding photos by quality first, UID rank second.
#[must_use]
pub fn select_best_copy<'a>(entries: &[&'a PhotoQuality]) -> Option<&'a PhotoQuality> {
    if entries.is_empty() {
        return None;
    }

    let mut pairs: Vec<&PhotoQuality> = entries.to_vec();

    if pairs.iter().any(|q| q.live_embedded) {
        pairs.retain(|q| q.live_embedded);
    }

    if pairs.iter().all(|q| q.pixels() > 0) {
        let max_px = u128::from(pairs.iter().map(|q| q.pixels()).max().unwrap_or(0));
        pairs.retain(|q| u128::from(q.pixels()) * MARGIN_NUM >= max_px * MARGIN_DEN);
    }

    let sizes = comparable_bytes(&pairs);
    let mut triples: Vec<(&PhotoQuality, u64)> = pairs.into_iter().zip(sizes).collect();

    if triples.iter().all(|(_, sz)| *sz > 0) {
        let max_bytes = u128::from(triples.iter().map(|(_, sz)| *sz).max().unwrap_or(0));
        triples.retain(|(_, sz)| u128::from(*sz) * MARGIN_NUM >= max_bytes * MARGIN_DEN);
    }

    triples
        .into_iter()
        .min_by(|(qa, sa), (qb, sb)| cmp_tie_break(qa, *sa, qb, *sb))
        .map(|(best, _)| best)
}

#[cfg(test)]
fn is_better_copy(candidate: &PhotoQuality, existing: &PhotoQuality) -> bool {
    if (candidate.uid.as_str(), candidate.pid.as_str())
        == (existing.uid.as_str(), existing.pid.as_str())
    {
        return false;
    }
    let items = [candidate, existing];
    select_best_copy(&items).is_some_and(|winner| std::ptr::eq(winner, candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_selection_returns_none() {
        let empty: Vec<&PhotoQuality> = Vec::new();
        assert!(select_best_copy(&empty).is_none());
    }

    #[test]
    fn test_live_photo_beats_higher_res_still() {
        let still = PhotoQuality {
            uid: "uid_studio".into(),
            pid: "pid_studio".into(),
            live_embedded: false,
            width: Some(4000),
            height: Some(6000),
            final_bytes: Some(8_000_000),
            uid_rank: 0,
            posted_ts: Some(1000.0),
            ..Default::default()
        };
        let live = PhotoQuality {
            uid: "uid_fan".into(),
            pid: "pid_fan".into(),
            live_embedded: true,
            width: Some(1080),
            height: Some(1440),
            final_bytes: Some(2_500_000),
            live_bytes: Some(2_100_000),
            uid_rank: 2,
            posted_ts: Some(2000.0),
            ..Default::default()
        };
        let items = [&still, &live];
        assert_eq!(select_best_copy(&items).unwrap().pid, "pid_fan");
        assert!(is_better_copy(&live, &still));
        assert!(!is_better_copy(&still, &live));
    }

    #[test]
    fn test_margins_and_tie_breakers() {
        let tied_px = PhotoQuality {
            uid: "u2".into(),
            pid: "p_tied".into(),
            width: Some(1050),
            height: Some(1000),
            final_bytes: Some(500_000),
            uid_rank: 1,
            posted_ts: Some(2000.0),
            ..Default::default()
        };
        let base = PhotoQuality {
            uid: "u1".into(),
            pid: "p_base".into(),
            width: Some(1000),
            height: Some(1000),
            final_bytes: Some(500_000),
            uid_rank: 0,
            posted_ts: Some(2000.0),
            ..Default::default()
        };
        assert_eq!(select_best_copy(&[&tied_px, &base]).unwrap().pid, "p_base");

        let strictly_higher = PhotoQuality {
            uid: "u2".into(),
            pid: "p_strict".into(),
            width: Some(1051),
            height: Some(1000),
            final_bytes: Some(400_000),
            uid_rank: 1,
            posted_ts: Some(3000.0),
            ..Default::default()
        };
        assert_eq!(
            select_best_copy(&[&strictly_higher, &base]).unwrap().pid,
            "p_strict"
        );

        assert_eq!(effective_post_ts(Some(108.0), 1, 9), Some(100.0));
        assert_eq!(effective_post_ts(None, 1, 9), None);
    }

    #[test]
    fn missing_quality_measurements_do_not_eliminate_the_preferred_source() {
        let preferred = PhotoQuality {
            pid: "preferred".into(),
            width: Some(100),
            height: Some(100),
            final_bytes: Some(500),
            ..Default::default()
        };
        let other = PhotoQuality {
            uid_rank: 1,
            pid: "other".into(),
            ..preferred.clone()
        };
        for unmeasured in [
            PhotoQuality {
                width: None,
                ..preferred.clone()
            },
            PhotoQuality {
                final_bytes: None,
                ..preferred
            },
        ] {
            assert_eq!(select_best_copy(&[&other, &unmeasured]), Some(&unmeasured));
        }
    }

    #[test]
    fn live_candidates_compare_total_size_when_one_motion_size_is_unknown() {
        let larger = PhotoQuality {
            pid: "larger".into(),
            live_embedded: true,
            final_bytes: Some(1_200),
            live_bytes: Some(1_100),
            ..Default::default()
        };
        let other = PhotoQuality {
            pid: "other".into(),
            live_embedded: true,
            final_bytes: Some(900),
            live_bytes: None,
            ..Default::default()
        };
        assert_eq!(select_best_copy(&[&other, &larger]), Some(&larger));
    }

    #[test]
    fn test_order_independence_across_permutations() {
        let a = PhotoQuality {
            uid: "u1".into(),
            pid: "p1".into(),
            width: Some(1020),
            height: Some(1000),
            final_bytes: Some(550_000),
            uid_rank: 1,
            ..Default::default()
        };
        let b = PhotoQuality {
            uid: "u2".into(),
            pid: "p2".into(),
            width: Some(1040),
            height: Some(1000),
            final_bytes: Some(500_000),
            uid_rank: 0,
            ..Default::default()
        };
        let c = PhotoQuality {
            uid: "u3".into(),
            pid: "p3".into(),
            width: Some(950),
            height: Some(1000),
            final_bytes: Some(900_000),
            uid_rank: 0,
            ..Default::default()
        };
        for perm in [
            [&a, &b, &c],
            [&a, &c, &b],
            [&b, &a, &c],
            [&b, &c, &a],
            [&c, &a, &b],
            [&c, &b, &a],
        ] {
            let winner = select_best_copy(&perm).unwrap();
            assert_eq!(winner.pid, "p1");
        }
    }
}
