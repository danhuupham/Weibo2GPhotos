//! Read-only Google Photos observations of the active profile/cover destination.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{AlbumsPane, Stage};
use gpui::{AppContext as _, Context};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _};
use w2g_core::credentials::credential_generation;
use w2g_desktop::runtime::DestinationProbeResult as ResultKind;
use w2g_studio_core::icons;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::HoverIconExt as _;

const FRESH_FOR: Duration = Duration::from_secs(300);
const MAX_CACHED: usize = 32;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key {
    name: String,
    number: u32,
    slot: Option<i32>,
    id: String,
    receipt: Option<String>,
    credentials: u64,
}

struct Observation {
    result: ResultKind,
    at: Instant,
    local_time: String,
}

#[derive(Default)]
pub(super) struct Probe {
    active: Option<Key>,
    observations: HashMap<Key, Observation>,
    cooldown: Option<(Instant, Duration)>,
}

impl Probe {
    fn cooling_down(&self, now: Instant) -> bool {
        // Credential generations also change on unrelated Weibo updates. A Google
        // transport throttle applies to the pane, independently of cached observations.
        self.cooldown
            .is_some_and(|(at, delay)| now.saturating_duration_since(at) < delay)
    }

    fn start(&mut self, key: &Key, now: Instant) -> bool {
        if self.active.is_some() || self.cooling_down(now) {
            return false;
        }
        if self
            .observations
            .get(key)
            .is_some_and(|r| now.saturating_duration_since(r.at) < FRESH_FOR)
        {
            return false;
        }
        self.active = Some(key.clone());
        true
    }

    fn finish(&mut self, key: Key, result: ResultKind, now: Instant) {
        self.active = None;
        if let ResultKind::RateLimited(delay) = result {
            self.cooldown = Some((now, delay));
        }
        if self.observations.len() >= MAX_CACHED
            && !self.observations.contains_key(&key)
            && let Some(oldest) = self
                .observations
                .iter()
                .min_by_key(|(_, result)| result.at)
                .map(|(key, _)| key.clone())
        {
            self.observations.remove(&oldest);
        }
        self.observations.insert(
            key,
            Observation {
                result,
                at: now,
                local_time: w2g_core::datetime::local_now()
                    .strftime("%Y-%m-%d %H:%M")
                    .to_string(),
            },
        );
    }
}

impl AlbumsPane {
    fn probe_key(&self) -> Option<Key> {
        if !self.workspace_active
            || self.creating
            || self.runtime.is_demo()
            || self.covers.focus_error.is_some()
            || self.selected != self.covers.focus_name
        {
            return None;
        }
        let focus = &self.covers.focused;
        let slot = (self.stage == Stage::Covers)
            .then_some(self.covers.target)
            .flatten()
            .filter(|year| *year != i32::MIN);
        let id = match slot {
            None => focus.primary_id.as_ref()?,
            Some(year) => focus.shard_ids.get(&year)?,
        };
        Some(Key {
            name: self.selected.clone()?,
            number: focus.album_num?,
            slot,
            id: id.clone(),
            credentials: credential_generation(),
            receipt: focus
                .applied_covers
                .get(&slot.unwrap_or(i32::MIN))
                .filter(|(album_id, _)| album_id == id)
                .map(|(_, cover)| cover.clone()),
        })
    }

    pub(crate) fn check_visible_destination(&mut self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.probe_key() else { return };
        if self.covers.loading || !self.covers.probe.start(&key, Instant::now()) {
            return;
        }
        let request = key.clone();
        let runtime = self.runtime.clone();
        let probe = cx.background_spawn(async move {
            runtime.probe_saved_destination(
                &request.name,
                request.number,
                request.slot,
                &request.id,
                request.receipt.as_deref(),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = probe.await;
            let _ = this.update(cx, |pane, cx| {
                let different = pane.probe_key().as_ref() != Some(&key);
                pane.covers.probe.finish(key, result, Instant::now());
                if let ResultKind::RateLimited(delay) = result {
                    Self::wake_after_backoff(cx, delay);
                }
                // A fast selection change does not queue one network request per visited row.
                if matches!(result, ResultKind::Changed) && !different && pane.workspace_active {
                    // Read the changed local identity before trying the new target. An
                    // unchanged conflict is cached and therefore does not loop.
                    pane.load_covers(cx);
                } else if different {
                    pane.check_visible_destination(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn probe_status(&self) -> Option<&'static str> {
        let key = self.probe_key()?;
        let probe = &self.covers.probe;
        Some(tr(if probe.active.as_ref() == Some(&key) {
            "Checking Google Photos…"
        } else if probe.cooling_down(Instant::now()) {
            "Google Photos checks paused · try later"
        } else if let Some(observation) = probe.observations.get(&key) {
            match observation.result {
                ResultKind::Readable => "Destination was readable",
                ResultKind::CoverMatches => "Cover matched the last apply",
                ResultKind::CoverDiffers => "Cover differed from the last apply",
                ResultKind::AuthRequired => "Check Google Photos sign-in",
                ResultKind::RateLimited(_) | ResultKind::Unavailable => {
                    "Google Photos check unavailable"
                }
                ResultKind::Changed => "Destination changed · check again",
            }
        } else {
            "Waiting to check Google Photos…"
        }))
    }

    fn wake_after_backoff(cx: &mut Context<'_, Self>, delay: Duration) {
        // A cooldown expiring should re-enable manual checking without another user action.
        // No timer ever calls the provider. An unrepresentably long deadline stays blocked.
        if Instant::now().checked_add(delay).is_none() {
            return;
        }
        let timer = cx.background_executor().timer(delay);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn recheck_destination(&mut self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.probe_key() else { return };
        if self.covers.loading
            || self.covers.probe.active.is_some()
            || self.covers.probe.cooling_down(Instant::now())
        {
            return;
        }
        self.covers.probe.observations.remove(&key);
        self.load_covers(cx);
        cx.notify();
    }

    pub(super) fn probe_button(&self, cx: &mut Context<'_, Self>) -> Option<gpui::AnyElement> {
        let key = self.probe_key()?;
        let probe = &self.covers.probe;
        let hint = probe.observations.get(&key).map_or_else(
            || tr("Check Google Photos again").to_owned(),
            |result| {
                message(
                    "Check Google Photos again · last checked {}",
                    &[&result.local_time],
                )
            },
        );
        Some(
            Button::new("recheck-google-destination")
                .ghost()
                .small()
                .accessibility_label(tr("Check Google Photos again"))
                .icon_tooltip(hint)
                .disabled(
                    self.covers.loading
                        || probe.active.is_some()
                        || probe.cooling_down(Instant::now()),
                )
                .on_click(cx.listener(|pane, _, _, cx| pane.recheck_destination(cx)))
                .hover_icon(icons::REFRESH),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str) -> Key {
        Key {
            name: "Synthetic".into(),
            number: 2,
            slot: None,
            id: id.into(),
            receipt: None,
            credentials: 1,
        }
    }

    #[test]
    fn only_one_request_may_run_and_identical_observations_are_reused() {
        let mut state = Probe::default();
        let now = Instant::now();
        let a = key("a");
        let b = key("b");
        assert!(state.start(&a, now));
        assert!(!state.start(&b, now));
        assert!(!state.start(&a, now));
        state.finish(a.clone(), ResultKind::Readable, now);
        assert!(!state.start(&a, now));
        assert!(state.start(&b, now));
        state.finish(b.clone(), ResultKind::CoverMatches, now);
        state.observations.remove(&a); // Explicit recheck after rereading SQLite.
        assert!(state.start(&a, now));
        state.finish(a.clone(), ResultKind::CoverDiffers, now);
        assert!(!state.start(&a, now + FRESH_FOR - Duration::from_secs(1)));
        assert!(state.start(&a, now + FRESH_FOR));
    }

    #[test]
    fn retry_after_blocks_requests_to_both_destinations_until_expiry() {
        let now = Instant::now();
        let mut state = Probe::default();
        let a = key("a");
        let mut b = key("b");
        b.name = "Another synthetic album".into();
        b.number += 1;
        let mut requests = Vec::new();
        let mut request = |state: &mut Probe, key: &Key, at: Instant| {
            if state.start(key, at) {
                requests.push(key.id.clone());
                let result = if requests.len() == 1 {
                    ResultKind::RateLimited(Duration::from_secs(300))
                } else {
                    ResultKind::Readable
                };
                state.finish(key.clone(), result, at);
            }
            requests.len()
        };
        assert_eq!(request(&mut state, &a, now), 1);
        assert_eq!(request(&mut state, &b, now), 1);
        // Even invalidating the observation for explicit recheck cannot bypass cooldown.
        state.observations.remove(&a);
        assert_eq!(request(&mut state, &a, now + Duration::from_secs(299)), 1);
        assert_eq!(request(&mut state, &b, now + Duration::from_secs(299)), 1);
        assert_eq!(request(&mut state, &b, now + Duration::from_secs(300)), 2);
        assert_eq!(request(&mut state, &b, now + Duration::from_secs(301)), 2);
        assert_eq!(requests, ["a", "b"]);

        let mut state = Probe::default();
        assert!(state.start(&a, now));
        state.finish(a, ResultKind::Unavailable, now);
        // Headerless 503 is an ordinary failed check, not a service-wide throttle.
        assert!(state.start(&b, now));
    }

    #[test]
    fn receipts_credentials_and_account_wide_backoff_are_not_interchangeable() {
        let mut state = Probe::default();
        let now = Instant::now();
        let mut a = key("a");
        a.receipt = Some("old".into());
        state.finish(a.clone(), ResultKind::CoverMatches, now);
        a.receipt = Some("replacement".into());
        assert!(state.start(&a, now));
        state.finish(a, ResultKind::RateLimited(Duration::from_secs(120)), now);
        let mut b = key("b");
        assert!(!state.start(&b, now + Duration::from_secs(119)));
        assert!(state.start(&b, now + Duration::from_secs(120)));
        state.finish(
            b.clone(),
            ResultKind::RateLimited(Duration::from_secs(120)),
            now + Duration::from_secs(120),
        );
        b.credentials += 1;
        // Saving a Weibo credential also advances this process-wide generation.
        // It must invalidate old observations without defeating Google Retry-After.
        assert!(!state.start(&b, now + Duration::from_secs(121)));
        assert!(state.start(&b, now + Duration::from_secs(240)));
    }
}
