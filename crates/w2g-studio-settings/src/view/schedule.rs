mod anchor;

use crate::pickers::ScheduleClock;
use crate::state::{SettingsFlags, TimerField, Toggle};
use crate::view::{button, feedback, note, pending_line, warning};
use crate::{ARCHIVE_WARNING, CLEANUP_MODE_LABEL, SettingsPane, WATCH_CHECK_LABEL};
use gpui::prelude::*;
use gpui::{App, Context, Div, Window, div, px};
use gpui_component::button::ButtonVariants;
use gpui_component::form::{Field, Form};
use gpui_component::input::NumberInput;
use gpui_component::scroll::{ScrollableElement as _, ScrollableMask};
use gpui_component::select::Select;
use gpui_component::switch::Switch;
use gpui_component::time_field::TimeField;
use gpui_component::{ActiveTheme, Disableable, h_flex, v_flex};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::datetime::format_local_schedule_stamp;
use w2g_desktop::config_service::ConfigGroup;
use w2g_desktop::types::{
    AppStateDto, CleanupScopeDto, LiveWatchState, LiveWatchStatusDto, ScheduledCleanup,
};
use w2g_studio_core::input::{inert_input_mirror, modal_open, studio_input};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion;
use w2g_studio_core::route::SettingsSection as Section;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CleanupView {
    pub(crate) state: String,
    pub(crate) state_warning: bool,
    pub(crate) archive_warning: bool,
}

pub(crate) fn cleanup_view(
    app: Option<&AppStateDto>,
    selected_mode: ScheduledCleanup,
    draft_enabled: bool,
    draft_authorizes_archive: bool,
) -> CleanupView {
    let Some(app) = app else {
        return CleanupView {
            state: tr("Checking saved cleanup scope…").to_owned(),
            state_warning: false,
            archive_warning: false,
        };
    };
    let Some(scope) = app.schedule.cleanup_scope else {
        return CleanupView {
            state: if app.config_error.as_deref()
                == Some(w2g_core::config_profiles::UNSUPPORTED_COLLECTION)
            {
                tr("Open Cleanup to replace unsupported collections.")
            } else if app.config_error.is_some() {
                tr("Cleanup blocked: fix the errors in config.toml.")
            } else {
                tr("Saved cleanup scope is unavailable.")
            }
            .to_owned(),
            state_warning: true,
            archive_warning: selected_mode.includes_archive(),
        };
    };
    let archive_warning = selected_mode.includes_archive();
    let archive_allowed = archive_warning && (scope.archive_allowed || draft_authorizes_archive);
    let archive_blocked = archive_warning && !archive_allowed;
    let (mut state, state_warning) = if !app.schedule.auto_trash_enabled && !draft_enabled {
        (tr("Saved schedule: Off").to_owned(), false)
    } else if !app.db_exists {
        (
            tr("Cleanup blocked: no library database found.").to_owned(),
            true,
        )
    } else if selected_mode.includes_search() {
        cleanup_search_state(&scope, archive_allowed)
    } else if archive_allowed {
        (
            tr("Sweeps tracked uploads currently in Google Photos Archive.").to_owned(),
            false,
        )
    } else {
        (String::new(), false)
    };
    if archive_blocked {
        if !state.is_empty() {
            state.push(' ');
        }
        state.push_str(tr(
            "Archive to Trash is blocked. Select an Archive mode and save to allow it.",
        ));
    }
    CleanupView {
        state,
        state_warning: state_warning || archive_blocked,
        archive_warning,
    }
}

pub(crate) fn cleanup_search_state(
    scope: &CleanupScopeDto,
    archive_allowed: bool,
) -> (String, bool) {
    if scope.configured_search_sources == 0 {
        let text = if archive_allowed {
            tr(
                "Effective scope: Archive to Trash only. No search keywords or collections configured in config.toml.",
            )
        } else {
            tr("To enable cleanup, add keywords or collections in Cleanup.")
        };
        (text.to_owned(), true)
    } else if scope.active_search_sources == 0 {
        let text = if archive_allowed {
            tr(
                "Effective scope: Archive to Trash only. No search source is allowed by the scheduled search rules in config.toml.",
            )
        } else {
            tr("Cleanup blocked: scheduled search rules in config.toml do not allow any source.")
        };
        (text.to_owned(), true)
    } else if scope.restricted_albums && scope.unrestricted_search_sources > 0 {
        let text = if scope.unrestricted_search_sources == 1 {
            message(
                "{} of {} search sources active; 1 spans all tracked albums and the other active sources are filtered.",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                ],
            )
        } else {
            message(
                "{} of {} search sources active; {} span all tracked albums and the other active sources are filtered.",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                    &scope.unrestricted_search_sources,
                ],
            )
        };
        (text, true)
    } else if scope.skipped_search_sources > 0 {
        (
            message(
                "{} of {} search sources active ({} skipped by scheduled search rules in config.toml).",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                    &scope.skipped_search_sources,
                ],
            ),
            true,
        )
    } else {
        let text = match (scope.active_search_sources, scope.restricted_albums) {
            (1, true) => {
                tr("1 search source active (filtered by album rules in config.toml).").to_owned()
            }
            (1, false) => tr("1 search source active across all tracked albums.").to_owned(),
            (count, true) => message(
                "{} search sources active (filtered by album rules in config.toml).",
                &[&count],
            ),
            (count, false) => message(
                "{} search sources active across all tracked albums.",
                &[&count],
            ),
        };
        (text, false)
    }
}

pub(crate) fn watch_check_summary(status: &LiveWatchStatusDto) -> String {
    let last = status
        .last_check_at
        .as_deref()
        .map_or_else(|| tr("Pending").to_owned(), format_local_schedule_stamp);
    let next = status
        .next_check_at
        .as_deref()
        .map_or_else(|| "—".to_owned(), format_local_schedule_stamp);
    if status.total_new_posts == 1 {
        message(
            "Local time: Last {} · Next {} · 1 new post this session",
            &[&last, &next],
        )
    } else {
        message(
            "Local time: Last {} · Next {} · {} new posts this session",
            &[&last, &next, &status.total_new_posts],
        )
    }
}

pub(crate) fn watch_can_check(status: Option<&LiveWatchStatusDto>) -> bool {
    status.is_some_and(|s| s.enabled && s.state != LiveWatchState::Polling)
}

fn schedule_status_slot(
    id: &'static str,
    phase: &'static str,
    text: String,
    color: gpui::Hsla,
    scroll: &gpui::ScrollHandle,
    focus: &gpui::FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let keyboard = scroll.clone();
    let sample = if text.is_empty() {
        motion::SlideFadeSample::default()
    } else {
        motion::enter_slide_fade(
            (id, phase),
            gpui::point(Default::default(), -window.rem_size() * 0.25),
            motion::fast_enter_transition(cx),
            window,
            cx,
        )
    };
    let focus_accent = cx.theme().primary;
    div()
        .relative()
        .when_else(text.is_empty(), |slot| slot.h_1(), |slot| slot.h_12())
        .min_w_0()
        .child(motion::MotionOffset::new(
            div()
                .id(id)
                .opacity(sample.opacity)
                .debug_selector(move || id.to_owned())
                .when(!text.is_empty(), |slot| {
                    slot.role(gpui::Role::Status)
                        .aria_label(text.clone())
                        .track_focus(focus)
                })
                .size_full()
                .min_w_0()
                .border_1()
                .border_color(cx.theme().transparent)
                .focus_visible(move |style| style.border_color(focus_accent))
                .pr_3()
                .text_sm()
                .text_color(color)
                .overflow_x_hidden()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.modifiers != gpui::Modifiers::default() {
                        return;
                    }
                    let page = keyboard.bounds().size.height;
                    let step = match event.keystroke.key.as_str() {
                        "pageup" => page,
                        "pagedown" => -page,
                        _ => return,
                    };
                    let offset = keyboard.offset();
                    let y = (offset.y + step).clamp(-keyboard.max_offset().y, px(0.));
                    if y != offset.y {
                        keyboard.set_offset(gpui::point(offset.x, y));
                        window.refresh();
                    }
                    cx.stop_propagation();
                })
                .when(!text.is_empty(), |slot| slot.child(text)),
            sample.offset,
        ))
        // Own a wheel step only when this nested status can actually move.
        // The Kit capture mask bubbles at either edge and for short content.
        .child(ScrollableMask::new(gpui::Axis::Vertical, scroll).id(id))
        .vertical_scrollbar(scroll)
}

// Match the layout of the labeled Kit fields when aligning an inline
// action row, including the Field's trailing space for help/error text.
fn inline_action_field(content: impl IntoElement) -> Form {
    Form::new()
        .w_auto()
        .child(Field::new().label_indent(false).child(content))
}

impl SettingsPane {
    fn timer_input(
        &self,
        label: impl Into<gpui::SharedString>,
        field: TimerField,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let input = studio_input(
            &self.timers[field as usize],
            field.name(),
            field.placeholder(),
            !self.schedule_flags_editable(),
            window,
            cx,
        );
        div().w(gpui::rems(field.input_width())).max_w_full().child(
            Form::new().child(
                Field::new().label(label.into()).child(
                    div()
                        .debug_selector(move || format!("timer-{}", field as usize))
                        .child(input),
                ),
            ),
        )
    }

    pub(crate) fn toggle_control(
        &self,
        id: &'static str,
        label: &'static str,
        toggle: Toggle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Switch {
        let checked = self.flags.selected(toggle);
        let saved = if toggle == Toggle::CloseToTray {
            self.saved_tray()
        } else {
            self.app
                .as_ref()
                .map(|app| SettingsFlags::from_dto(&app.schedule).selected(toggle))
        };
        let caption = if saved.is_some_and(|saved| checked != saved) {
            format!("{label}{}", tr(" (draft)"))
        } else {
            label.to_owned()
        };
        Switch::new(id)
            .label(caption)
            .accessibility_label(label)
            .checked(checked)
            .disabled(!self.flag_editable(toggle) || modal_open(window, cx))
            .on_change(cx.listener(move |this, checked, _, cx| {
                this.set_schedule_flag(toggle, *checked, cx);
            }))
    }

    fn watch_status(
        &self,
        watch: Option<&LiveWatchStatusDto>,
        cx: &App,
    ) -> (&'static str, String, gpui::Hsla) {
        let mut lines = Vec::new();
        if let Some(error) = &self.watch_error {
            lines.push(error.clone());
        }
        if let Some(error) = watch.and_then(|watch| watch.last_error.as_ref())
            && self.watch_error.as_ref() != Some(error)
        {
            lines.push(error.clone());
        }
        let (phase, color) = if !lines.is_empty() {
            ("error", cx.theme().warning)
        } else if self.checking {
            ("checking", cx.theme().muted_foreground)
        } else {
            ("status", cx.theme().muted_foreground)
        };
        if self.checking {
            lines.push(tr("Checking…").to_owned());
        }
        match watch {
            None => lines.push(tr("Checking Studio status…").to_owned()),
            Some(status) if status.enabled || self.flags.watch => {
                lines.push(tr(status.state.display_label()).to_owned());
                if status.enabled && status.last_error.is_none() {
                    lines.push(watch_check_summary(status));
                }
            }
            Some(_) => {}
        }
        (phase, lines.join("\n"), color)
    }

    pub(crate) fn watch_settings(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let watch = self.app.as_ref().map(|a| &a.live_watch);
        let (phase, status, color) = self.watch_status(watch, cx);
        let indicator = self.app.as_ref().and_then(motion::LiveIndicator::watch);
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .debug_selector(|| "settings-watch-switch".into())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(self.toggle_control(
                                "watch-toggle",
                                tr("Live Feed Watch"),
                                Toggle::Watch,
                                window,
                                cx,
                            )),
                    )
                    .child(div().flex_1())
                    .child(
                        button(
                            "watch-check",
                            tr(WATCH_CHECK_LABEL),
                            !self.checking && !modal_open(window, cx) && watch_can_check(watch),
                            cx.listener(|this, _, window, cx| this.check_watch(window, cx)),
                        )
                        .debug_selector(|| "watch-check".into()),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_end()
                    .child(self.timer_input(
                        message(
                            "Poll minutes ({}–{})",
                            &[&MIN_WATCH_INTERVAL_MINUTES, &MAX_WATCH_INTERVAL_MINUTES],
                        ),
                        TimerField::WatchMinutes,
                        window,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap_1()
                    .when_some(indicator, |row, indicator| {
                        row.child(
                            div()
                                .mt_1()
                                .child(indicator.dot("settings-watch-pulse", cx)),
                        )
                    })
                    .child(
                        schedule_status_slot(
                            "settings-watch-status",
                            phase,
                            status,
                            color,
                            &self.watch_status_scroll,
                            &self.watch_status_focus,
                            window,
                            cx,
                        )
                        .flex_1(),
                    ),
            )
    }

    pub(crate) fn schedule_rule(
        &self,
        cleanup: Option<CleanupView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let (id, label, toggle, times, interval) = if cleanup.is_some() {
            (
                "cleanup-toggle",
                tr("Scheduled Cleanup"),
                Toggle::Cleanup,
                TimerField::CleanupTimes,
                TimerField::CleanupHours,
            )
        } else {
            (
                "sync-toggle",
                tr("Scheduled Sync"),
                Toggle::Sync,
                TimerField::SyncTimes,
                TimerField::SyncHours,
            )
        };
        let saved = self.app.as_ref().map(|a| &a.schedule);
        let index = usize::from(cleanup.is_some());
        let upcoming = saved.map(|schedule| {
            if index == 1 {
                &schedule.upcoming_trash_at
            } else {
                &schedule.upcoming_sync_at
            }
        });
        let raw_hours = self.timers[interval as usize].read(cx).value();
        let hours = raw_hours.parse::<u32>().unwrap_or(0);
        let raw_times = self.timers[times as usize].read(cx).value();
        let anchored = self.anchored_mode[index];
        let legacy = !anchored && hours > 0;
        let inert = modal_open(window, cx);
        let editable = self.schedule_flags_editable() && !inert;
        // Legacy schedules may combine both clocks. Leaving the selector blank
        // makes conversion explicit and preserves their semantics on other edits.
        let selected = (!legacy).then_some(if anchored {
            ScheduleClock::Interval
        } else {
            ScheduleClock::Daily
        });
        let selector = &self.clock_select[index];
        if selector.read(cx).selected_value().copied() != selected {
            selector.update(cx, |select, cx| match selected {
                Some(value) => select.set_selected_value(&value, window, cx),
                None => select.set_selected_index(None, window, cx),
            });
        }
        let frequency = if index == 0 {
            tr("Sync frequency")
        } else {
            tr("Cleanup frequency")
        };
        let mut clocks = v_flex().gap_2().child(
            div().w_64().max_w_full().child(
                Form::new().child(
                    Field::new().label(frequency).child(
                        div()
                            .debug_selector(move || format!("{id}-frequency"))
                            .child(
                                Select::new(selector)
                                    .id(gpui::SharedString::from(format!("{id}-frequency-select")))
                                    .placeholder(tr("Choose a frequency"))
                                    .accessibility_label(frequency)
                                    .disabled(!editable)
                                    .w_full(),
                            ),
                    ),
                ),
            ),
        );
        if legacy {
            clocks = clocks
                .child(note(
                    gpui::text!(
                        id = gpui::SharedString::from(format!("{id}-legacy-note")),
                        tr("Existing schedule: choose a new mode to change its timing.")
                    ),
                    cx,
                ))
                .child(note(
                    gpui::text!(
                        id = gpui::SharedString::from(format!("{id}-legacy-timing")),
                        message(
                            "Daily times: {} · Interval: {} h (from app start)",
                            &[&raw_times, &hours],
                        )
                    ),
                    cx,
                ));
        } else if anchored {
            let number = div()
                .w(gpui::rems(interval.input_width()))
                .max_w_full()
                .child(
                    Form::new().child(
                        Field::new()
                            .label(message("Interval hours (1–{})", &[&MAX_INTERVAL_HOURS]))
                            .child(
                                div()
                                    .debug_selector(move || format!("timer-{}", interval as usize))
                                    .child(if inert {
                                        inert_input_mirror(
                                            &self.timers[interval as usize],
                                            interval.placeholder(),
                                            true,
                                            gpui_component::Size::Medium,
                                            cx,
                                        )
                                        .into_any_element()
                                    } else {
                                        NumberInput::new(&self.timers[interval as usize])
                                            .accessibility_label(tr(interval.name()))
                                            .disabled(!editable)
                                            .into_any_element()
                                    }),
                            ),
                    ),
                );
            let start = self.anchor_editor(index, id, window, cx);
            clocks = clocks
                .child(
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .items_end()
                        .child(number)
                        .child(start),
                )
                .child(note(
                    gpui::text!(
                        id = gpui::SharedString::from(format!("{id}-interval-note")),
                        tr("Repeats from the saved start time, even after an app restart.")
                    ),
                    cx,
                ));
        } else {
            clocks = clocks.child(self.daily_times_editor(index, times, id, window, cx));
        }
        let saved_preview = upcoming.filter(|slots| !slots.is_empty()).map(|slots| {
            let slots = slots
                .iter()
                .map(|slot| format_local_schedule_stamp(slot))
                .collect::<Vec<_>>();
            note(
                gpui::text!(
                    id = gpui::SharedString::from(format!("{id}-upcoming")),
                    message("Saved upcoming runs (local): {}", &[&slots.join(" · ")],)
                ),
                cx,
            )
        });
        let mut rule = v_flex()
            .pt_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div().flex_1().min_w_0().child(
                            self.toggle_control(id, label, toggle, window, cx)
                                .font_weight(gpui::FontWeight::SEMIBOLD),
                        ),
                    )
                    .child(
                        button(
                            gpui::SharedString::from(format!("{id}-run-now")),
                            if index == 1 {
                                tr("Cleanup now")
                            } else {
                                tr("Sync now")
                            },
                            editable && self.can_run_now(index == 1, cx),
                            cx.listener(move |pane, _, window, cx| {
                                pane.request_run_now(index == 1, window, cx)
                            }),
                        )
                        .debug_selector(move || format!("{id}-run-now")),
                    ),
            )
            .children(feedback((id, "next-run"), saved_preview, window, cx))
            .child(clocks);
        if let Some(view) = cleanup {
            rule = rule.child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .flex_wrap()
                    .child(
                        div().w_64().max_w_full().child(
                            Form::new().child(
                                Field::new().label(tr(CLEANUP_MODE_LABEL)).child(
                                    div()
                                        .debug_selector(|| "settings-cleanup-mode".into())
                                        .child(
                                            Select::new(&self.cleanup_mode_select)
                                                .id("settings-cleanup-mode-select")
                                                .w_full()
                                                .disabled(!editable)
                                                .accessibility_label(tr(CLEANUP_MODE_LABEL)),
                                        ),
                                ),
                            ),
                        ),
                    )
                    .child(inline_action_field(
                        button(
                            "edit-trash-rules",
                            tr("Edit cleanup rules"),
                            !inert,
                            cx.listener(|pane, _, window, cx| {
                                pane.open_section(Section::Library(ConfigGroup::Search), window, cx)
                            }),
                        )
                        .ghost()
                        .debug_selector(|| "edit-trash-rules".into()),
                    )),
            );
            rule = if saved.is_some() {
                let status = if view.state_warning {
                    warning(gpui::text!(view.state), cx)
                } else {
                    note(gpui::text!(view.state), cx)
                };
                rule.children(feedback(
                    "cleanup-scope",
                    Some(status.debug_selector(|| "settings-cleanup-effective-scope".into())),
                    window,
                    cx,
                ))
            } else {
                rule.child(pending_line(
                    "settings-cleanup-scope-pending",
                    180.,
                    Some(&view.state),
                    cx,
                ))
            };
            let unsaved = self
                .library
                .iter()
                .any(|d| d.group == ConfigGroup::Search && d.dirty);
            let rules_warning = unsaved.then(|| {
                let text =
                    tr("This schedule uses saved rules. You have unsaved changes in Cleanup.");
                warning(gpui::text!(text), cx)
            });
            let archive_warning = view.archive_warning.then(|| {
                warning(gpui::text!(tr(ARCHIVE_WARNING)), cx)
                    .debug_selector(|| "settings-cleanup-archive-warning".into())
            });
            rule = rule
                .children(feedback("cleanup-unsaved", rules_warning, window, cx))
                .children(feedback("cleanup-archive", archive_warning, window, cx));
        }
        rule
    }

    fn daily_times_editor(
        &self,
        index: usize,
        field: TimerField,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let state = &self.timers[field as usize];
        let valid = state
            .read(cx)
            .value()
            .split(',')
            .map(str::trim)
            .filter(|slot| !slot.is_empty())
            .all(|slot| w2g_core::config_profiles::validate_hhmm(slot).is_ok());
        let inert = modal_open(window, cx);
        let editable = self.schedule_flags_editable() && !inert;
        let list = studio_input(
            state,
            field.name(),
            field.placeholder(),
            !editable,
            window,
            cx,
        );
        let entry = div().w_64().max_w_full().child(
            Form::new().child(
                Field::new()
                    .label(tr("Local times · HH:mm (24-hour)"))
                    .child(
                        div()
                            .debug_selector(move || format!("{id}-daily-list"))
                            .child(list),
                    ),
            ),
        );
        let picker = if inert {
            note(
                self.slot_picker[index]
                    .read(cx)
                    .time()
                    .strftime("%H:%M")
                    .to_string(),
                cx,
            )
            .into_any_element()
        } else {
            TimeField::new(&self.slot_picker[index])
                .disabled(!editable)
                .into_any_element()
        };
        // Edit or remove any slot in one field. The bounded picker is an
        // alternative, not an additional row and remove button for every slot.
        let add = h_flex()
            .id(gpui::SharedString::from(format!("{id}-new-time")))
            .role(gpui::Role::Group)
            .aria_label(if index == 0 {
                tr("Add a daily sync time")
            } else {
                tr("Add a daily cleanup time")
            })
            .gap_1()
            .items_center()
            .child(
                div()
                    .debug_selector(move || format!("timer-{}", field as usize))
                    .child(picker),
            )
            .child(
                button(
                    gpui::SharedString::from(format!("{id}-add-time")),
                    tr("Add time"),
                    editable && valid,
                    cx.listener(move |pane, _, window, cx| {
                        pane.add_daily_slot(index, field, window, cx)
                    }),
                )
                .debug_selector(move || format!("{id}-add-time")),
            );
        let hint = if valid {
            tr("Separate times with a comma, for example 08:30, 21:00.")
        } else {
            tr("Enter a valid 24-hour time for each entry, for example 08:30, 21:00.")
        };
        let hint = gpui::text!(
            id = gpui::SharedString::from(format!("{id}-daily-note")),
            hint
        );
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .flex_wrap()
                    .child(entry)
                    .child(inline_action_field(add)),
            )
            .child(if valid {
                note(hint, cx)
            } else {
                warning(hint, cx)
            })
    }

    pub(crate) fn cleanup(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let cleanup = cleanup_view(
            self.app.as_ref(),
            self.cleanup_mode_choice,
            self.flags.cleanup,
            self.cleanup_mode_edit()
                .is_some_and(ScheduledCleanup::includes_archive),
        );
        self.schedule_rule(Some(cleanup), window, cx)
    }

    pub(super) fn schedule_feedback(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let (phase, status, color) = if let Some(error) = &self.schedule_error {
            ("error", error.display(), cx.theme().warning)
        } else if self.saving_settings == Some(Section::Schedule) {
            (
                "saving",
                tr("Saving…").to_owned(),
                cx.theme().muted_foreground,
            )
        } else if self.cleanup_schedule_dirty(cx) {
            (
                "cleanup-dirty",
                tr("Unsaved cleanup changes. Select Save changes to apply.").to_owned(),
                cx.theme().warning,
            )
        } else if self.schedule_dirty {
            (
                "dirty",
                tr("Unsaved preferences").to_owned(),
                cx.theme().muted_foreground,
            )
        } else if self.app.is_none() {
            (
                "pending",
                tr("Checking Studio status…").to_owned(),
                cx.theme().muted_foreground,
            )
        } else {
            ("idle", String::new(), cx.theme().muted_foreground)
        };
        schedule_status_slot(
            "settings-schedule-status",
            phase,
            status,
            color,
            &self.schedule_status_scroll,
            &self.schedule_status_focus,
            window,
            cx,
        )
    }

    pub(super) fn schedule_actions(&self, inert: bool, cx: &Context<'_, Self>) -> Div {
        let enabled = !inert && self.schedule_dirty && self.saving_settings.is_none();
        h_flex()
            .gap_2()
            .child(
                button(
                    "schedule-save",
                    tr("Save changes"),
                    enabled,
                    cx.listener(|this, _, window, cx| this.save_schedule(window, cx)),
                )
                .primary()
                .map(w2g_studio_core::theme::save_shortcut)
                .debug_selector(|| "settings-save-schedule".into()),
            )
            .child(
                button(
                    "schedule-revert",
                    tr("Revert Draft"),
                    enabled,
                    cx.listener(|this, _, window, cx| this.revert_schedule(window, cx)),
                )
                .debug_selector(|| "settings-revert-schedule".into()),
            )
    }
}
