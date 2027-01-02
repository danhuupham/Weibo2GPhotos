//! A single time-only control edits the local clock, not the calendar.

use gpui::{App, Context, Entity, Subscription, Window, prelude::*};
use gpui_component::time_field::{TimeFieldEvent, TimeFieldState};
use jiff::{
    SignedDuration, Timestamp,
    civil::{DateTime, Time},
    tz::TimeZone,
};
use w2g_core::datetime::local_time_zone;
use w2g_studio_core::notices::NoticeSource;

use crate::{ScheduleProblem, SettingsPane, clear_notice};

pub(super) struct AnchorDraft {
    pub(super) clock: Entity<TimeFieldState>,
    // An unedited displayed minute must retain seconds, offset and interval phase.
    original: Option<(Time, String)>,
    start: Option<String>,
}

impl AnchorDraft {
    pub(super) fn new(
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let clock = cx.new(|cx| TimeFieldState::new(window, cx));
        subscriptions.push(
            cx.subscribe(&clock, move |pane, _, event: &TimeFieldEvent, cx| {
                if pane.schedule_flags_editable() {
                    let TimeFieldEvent::Change(time) = event;
                    pane.anchors[index].edit(*time, Timestamp::now(), &local_time_zone());
                    pane.refresh_dirty(cx);
                    pane.schedule_error = None;
                    clear_notice(NoticeSource::Schedule, cx);
                    cx.notify();
                }
            }),
        );
        Self {
            clock,
            original: None,
            start: None,
        }
    }

    pub(super) fn bind(&mut self, raw: Option<&str>, window: &mut Window, cx: &mut App) {
        self.original = raw.and_then(|raw| {
            let local = local_time_zone().to_datetime(raw.parse().ok()?);
            Some((
                local.date().at(local.hour(), local.minute(), 0, 0).time(),
                raw.to_owned(),
            ))
        });
        self.start = raw.map(str::to_owned);
        if let Some((time, _)) = &self.original {
            self.clock
                .update(cx, |clock, cx| clock.set_time(*time, window, cx));
        }
    }

    pub(super) fn begin(&mut self, window: &mut Window, cx: &mut App) {
        let now = Timestamp::now();
        let zone = local_time_zone();
        let next = zone.to_datetime(now + SignedDuration::from_hours(1));
        let time = next.date().at(next.hour(), next.minute(), 0, 0).time();
        self.edit(time, now, &zone);
        self.clock
            .update(cx, |clock, cx| clock.set_time(time, window, cx));
    }

    fn edit(&mut self, time: Time, now: Timestamp, zone: &TimeZone) {
        self.start = if let Some((shown, raw)) = &self.original
            && *shown == time
        {
            Some(raw.clone())
        } else {
            next_start(time, now, zone).map(|ts| ts.to_string())
        };
    }

    pub(super) fn request(&self) -> Result<String, ScheduleProblem> {
        self.start.clone().ok_or(ScheduleProblem::Label(
            "Could not find the next local start time.",
        ))
    }
}

// Resolve only when editing, not every render/save. A gap may erase the chosen
// minute (or a whole calendar day); a fold can provide two eligible instants.
fn next_start(time: Time, now: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
    let mut date = zone.to_datetime(now).date();
    for _ in 0..3 {
        let civil = DateTime::from_parts(date, time);
        let ambiguous = zone.to_ambiguous_timestamp(civil);
        if let Some(first) = [ambiguous.earlier(), ambiguous.later()]
            .into_iter()
            .flatten()
            .filter(|stamp| *stamp >= now && zone.to_datetime(*stamp) == civil)
            .min()
        {
            return Some(first);
        }
        date = date.tomorrow().ok()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_local_minute_respects_midnight_and_both_dst_transitions() {
        let zone = TimeZone::get("America/New_York").unwrap();
        for (at, time, expected) in [
            ("2027-01-01T19:00:00Z", "12:30", "2027-01-02T17:30:00Z"),
            ("2027-03-14T05:10:00Z", "02:30", "2027-03-15T06:30:00Z"),
            ("2027-11-07T05:00:00Z", "01:30", "2027-11-07T05:30:00Z"),
            ("2027-11-07T05:45:00Z", "01:30", "2027-11-07T06:30:00Z"),
        ] {
            assert_eq!(
                next_start(
                    Time::strptime("%H:%M", time).unwrap(),
                    at.parse().unwrap(),
                    &zone
                ),
                Some(expected.parse().unwrap())
            );
        }
    }
}
