//! A schedule start is a local civil draft until Save resolves it to an instant.

use gpui::{App, Context, Entity, Subscription, Window, prelude::*};
use gpui_component::{
    date_picker::{DatePickerEvent, DatePickerState, DateTime as PickerDateTime},
    input::{InputEvent, InputState},
    time_field::TimePrecision,
};
use jiff::{Timestamp, civil::DateTime};
use w2g_core::datetime::local_time_zone;
use w2g_studio_core::notices::NoticeSource;

use crate::{ScheduleProblem, SettingsPane, clear_notice};

const FORMAT: &str = "%Y-%m-%d %H:%M";

fn display(dt: Option<DateTime>) -> String {
    dt.map(|dt| dt.strftime(FORMAT).to_string())
        .unwrap_or_default()
}

fn parse(text: &str) -> Option<DateTime> {
    if text.len() != "YYYY-MM-DD HH:mm".len() {
        return None;
    }
    let dt = DateTime::strptime(FORMAT, text).ok()?;
    (display(Some(dt)) == text).then_some(dt)
}

pub(super) struct AnchorDraft {
    pub(super) input: Entity<InputState>,
    pub(super) picker: Entity<DatePickerState>,
    // Keep the exact original instant (including seconds and offset) for an
    // unchanged civil minute, even if that minute lies in a local DST fold.
    original: Option<(String, String)>,
}

impl AnchorDraft {
    pub(super) fn new(
        index: usize,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let picker = cx.new(|cx| {
            DatePickerState::new(window, cx)
                .time_precision(TimePrecision::Minute)
                .date_formatter(|_| "")
                .time_zone(local_time_zone())
        });
        subscriptions.push(cx.subscribe_in(
            &input,
            window,
            move |pane, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) && pane.schedule_flags_editable() {
                    // The text owns the draft, including invalid or partial input.
                    let local = parse(&input.read(cx).value());
                    pane.anchors[index].sync_picker(local, window, cx);
                    pane.refresh_dirty(cx);
                    pane.schedule_error = None;
                    clear_notice(NoticeSource::Schedule, cx);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &picker,
            window,
            move |pane, _, DatePickerEvent::Change(value), window, cx| {
                if pane.schedule_flags_editable() {
                    let input = &pane.anchors[index].input;
                    let next = display(value.start());
                    if input.read(cx).value() != next {
                        // A user selection is an ordinary undoable edit; unlike
                        // set_value, replace_all emits the shared Change event.
                        input.update(cx, |input, cx| input.replace_all(next, window, cx));
                    }
                }
            },
        ));
        Self {
            input,
            picker,
            original: None,
        }
    }

    fn sync_picker(&self, local: Option<DateTime>, window: &mut Window, cx: &mut App) {
        if self.picker.read(cx).date_time().start() != local {
            self.picker.update(cx, |picker, cx| {
                picker.set_date_time(PickerDateTime::Single(local), window, cx)
            });
        }
    }

    pub(super) fn set(&self, local: Option<DateTime>, window: &mut Window, cx: &mut App) {
        let value = display(local);
        if self.input.read(cx).value() != value {
            self.input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
        self.sync_picker(local, window, cx);
    }

    pub(super) fn bind(&mut self, raw: Option<&str>, window: &mut Window, cx: &mut App) {
        let local = raw
            .and_then(|s| s.parse::<Timestamp>().ok())
            .map(|ts| local_time_zone().to_datetime(ts))
            .map(|dt| dt.date().at(dt.hour(), dt.minute(), 0, 0));
        self.original = raw
            .zip(local)
            .map(|(s, dt)| (s.to_owned(), display(Some(dt))));
        self.set(local, window, cx);
    }

    pub(super) fn request(&self, cx: &App) -> Result<String, ScheduleProblem> {
        let raw = self.input.read(cx).value();
        if let Some((original, shown)) = &self.original
            && raw == *shown
        {
            return Ok(original.clone());
        }
        resolve_local(&raw, &local_time_zone())
    }
}

fn resolve_local(raw: &str, zone: &jiff::tz::TimeZone) -> Result<String, ScheduleProblem> {
    let local = parse(raw).ok_or(ScheduleProblem::Label(
        "Enter a valid local date and time as YYYY-MM-DD HH:mm (24-hour).",
    ))?;
    zone.to_ambiguous_zoned_datetime(local)
        .unambiguous()
        .map(|z| z.timestamp().to_string())
        .map_err(|_| {
            ScheduleProblem::Label("Choose a local start time that exists and is not ambiguous.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_anchor_requires_an_exact_format_and_a_unique_wall_minute() {
        let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
        for rejected in [
            "2027-3-04 01:23",
            "-0001-03-04 01:23",
            "2027-02-29 01:23",
            "2027-01-30 24:00",
            "2027-01-30 01:23:00",
            "2027-03-14 02:15", // spring gap
            "2027-11-07 01:15", // autumn fold
        ] {
            assert!(resolve_local(rejected, &zone).is_err(), "{rejected}");
        }
        assert_eq!(
            resolve_local("2027-03-14 03:15", &zone).unwrap(),
            "2027-03-14T07:15:00Z"
        );
    }
}
