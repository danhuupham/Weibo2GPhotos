//! Manual searches and scheduled cleanup have different permission checks.
use super::*;
use crate::view::{button, note, title, warning};
use gpui::{Div, div};
use gpui_component::{Disableable, checkbox::Checkbox, h_flex, v_flex};
use w2g_core::config_profiles::{
    COLLECTION_CHOICES, ScheduledCleanup, SearchTrashConfig, collection_choice, validate_config_doc,
};

const SEARCH: ConfigGroup = ConfigGroup::Search;

impl Draft {
    pub(super) fn collections(&self, disabled: bool, cx: &Context<'_, SettingsPane>) -> Div {
        let selections = &self.values.search_trash.collections;
        let mut panel = v_flex()
            .gap_3()
            .child(title(tr("1. Choose search sources")))
            .child(note(
                gpui::text!(tr("A photo can match any selected collection or keyword.")),
                cx,
            ));
        if selections.iter().any(|s| collection_choice(s).is_none()) {
            let text = tr(
                "Some saved collections are unsupported. Remove them and check the selection before saving.",
            );
            panel = panel.child(warning(gpui::text!(text), cx)).child(
                button(
                    "remove-unsupported",
                    tr("Remove unsupported collections"),
                    !disabled,
                    cx.listener(|pane, _, _, cx| {
                        pane.edit_library(
                            SEARCH,
                            |d| {
                                d.values
                                    .search_trash
                                    .collections
                                    .retain(|s| collection_choice(s).is_some());
                            },
                            cx,
                        )
                    }),
                )
                .self_start()
                .debug_selector(|| "remove-unsupported".into()),
            );
        }
        let options = COLLECTION_CHOICES.map(|choice| {
            div().w(gpui::rems(15.)).max_w_full().child(
                Checkbox::new(choice)
                    .label(tr(choice))
                    .disabled(disabled)
                    .checked(
                        selections
                            .iter()
                            .any(|s| collection_choice(s) == Some(choice)),
                    )
                    .debug_selector(move || format!("collection-{choice}"))
                    .on_change(cx.listener(move |pane, checked, _, cx| {
                        pane.edit_library(
                            SEARCH,
                            |d| {
                                let list = &mut d.values.search_trash.collections;
                                list.retain(|s| collection_choice(s) != Some(choice));
                                if *checked {
                                    list.push(choice.into());
                                }
                            },
                            cx,
                        );
                    })),
            )
        });
        let label = if self.keywords_open {
            tr("Hide keywords")
        } else {
            tr("Edit keywords")
        };
        panel
            .child(h_flex().w_full().flex_wrap().gap_2().children(options))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(gpui::text!(message(
                        "Keywords · {}",
                        &[&self.keywords.len()]
                    )))
                    .when(!self.keywords.is_empty(), |row| {
                        row.child(
                            button(
                                "edit-keywords",
                                label,
                                !disabled,
                                cx.listener(|pane, _, _, cx| {
                                    if let Some(d) =
                                        pane.library.iter_mut().find(|d| d.group == SEARCH)
                                    {
                                        d.keywords_open = !d.keywords_open;
                                        cx.notify();
                                    }
                                }),
                            )
                            .debug_selector(|| "edit-keywords".into()),
                        )
                    }),
            )
            .when(self.keywords_open, |panel| {
                panel.child(note(
                    gpui::text!(tr(
                        "Keywords run in order. Each keyword can narrow the shared album filters."
                    )),
                    cx,
                ))
            })
    }

    pub(super) fn keyword_row(
        &self,
        i: usize,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        let row = &self.keywords[i];
        let filter = if row.expanded {
            tr("Hide filters")
        } else if row.scope.limited || !row.scope.exclude.value(cx).trim().is_empty() {
            tr("Edit custom filters")
        } else {
            tr("Album filters")
        };
        let controls = h_flex()
            .flex_wrap()
            .gap_2()
            .child(button(
                "toggle-scope",
                filter,
                !disabled,
                cx.listener(move |pane, _, _, cx| {
                    if let Some(d) = pane.library.iter_mut().find(|d| d.group == SEARCH) {
                        d.keywords[i].expanded = !d.keywords[i].expanded;
                        cx.notify();
                    }
                }),
            ))
            .child(button(
                "remove-keyword",
                tr("Remove keyword"),
                !disabled,
                cx.listener(move |pane, _, _, cx| {
                    pane.edit_library(
                        SEARCH,
                        |d| {
                            d.keywords.remove(i);
                        },
                        cx,
                    )
                }),
            ));
        v_flex()
            .gap_2()
            .child(row.query.render(disabled, window, cx))
            .child(controls)
            .when(row.expanded, |panel| {
                panel.child(row.scope.render(Some(i), disabled, window, cx))
            })
    }

    pub(super) fn album_limits(
        &self,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        let scope = self.scope.as_ref().expect("search scope");
        let help = tr(
            "Use one album name per line. An empty include list matches no albums. Exclusions take priority.",
        );
        let mut panel = v_flex()
            .gap_2()
            .child(title(tr("2. Limit the search to albums")))
            .child(note(gpui::text!(help), cx))
            .child(scope.render(None, disabled, window, cx));
        if !scope.limited {
            panel = panel.child(note(
                gpui::text!(tr(
                    "Search starts with all tracked albums and removes exclusions."
                )),
                cx,
            ));
        }
        panel
    }
}

impl SettingsPane {
    pub(super) fn trash_schedule(
        &self,
        d: &Draft,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let search = &d.values.search_trash;
        let mode = self
            .app
            .as_ref()
            .and_then(|app| app.schedule.cleanup_scope)
            .map_or(search.scheduled_cleanup, |scope| scope.configured_mode);
        let label = match mode {
            ScheduledCleanup::SearchAndTrash => tr("Search & Trash"),
            ScheduledCleanup::ArchiveToTrash => tr("Archive to Trash"),
            ScheduledCleanup::Both => tr("Search & Trash + Archive to Trash"),
        };
        let schedule = self.app.as_ref().map(|app| &app.schedule);
        let enabled = schedule.is_some_and(|s| s.auto_trash_enabled);
        let state = if enabled { tr("On") } else { tr("Off") };
        let mut panel = v_flex()
            .gap_2()
            .child(title(tr("3. Review scheduled cleanup")))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(gpui::text!(message(
                        "Saved schedule · {} · {}",
                        &[&state, &label]
                    )))
                    .child(
                        button(
                            "edit-schedule",
                            tr("Edit schedule"),
                            !w2g_studio_core::input::modal_open(window, cx),
                            cx.listener(|pane, _, window, cx| {
                                pane.open_section(Section::Schedule, window, cx)
                            }),
                        )
                        .debug_selector(|| "edit-schedule".into()),
                    ),
            )
            .when(self.cleanup_schedule_dirty(cx), |el| {
                el.child(warning(
                    gpui::text!(tr(
                        "Save your schedule changes separately in Sync & schedules."
                    )),
                    cx,
                ))
            })
            .child(
                Checkbox::new("allow-scheduled-search")
                    .label(tr("Allow scheduled searches without an include list"))
                    .debug_selector(|| "allow-scheduled-search".into())
                    .checked(search.scheduled_search_allow_all_albums)
                    .disabled(disabled)
                    .on_change(cx.listener(|pane, value, _, cx| {
                        pane.edit_library(
                            SEARCH,
                            |d| {
                                d.values.search_trash.scheduled_search_allow_all_albums = *value;
                            },
                            cx,
                        )
                    })),
            );
        let rules = d.request(cx).and_then(|doc| {
            validate_config_doc(&doc)
                .map(|checked| checked.search_trash)
                .map_err(|err| err.to_string())
        });
        panel = panel.child(match rules {
            Ok(mut search) => {
                search.scheduled_cleanup = mode;
                search_summary(&search, cx)
            }
            Err(err) => warning(gpui::text!(err), cx),
        });
        panel = panel
            .child(title(tr("Archive to Trash")))
            .when(
                mode.includes_archive() || search.scheduled_archive_allow_all_albums,
                |el| el.child(warning(gpui::text!(tr(crate::ARCHIVE_WARNING)), cx)),
            )
            .when(!mode.includes_archive(), |el| {
                el.child(note(
                    gpui::text!(tr("Archive is off in the saved schedule.")),
                    cx,
                ))
            })
            .child(
                Checkbox::new("allow-scheduled-archive")
                    .label(tr("Allow scheduled Archive to Trash across all albums"))
                    .checked(search.scheduled_archive_allow_all_albums)
                    .disabled(disabled)
                    .on_change(cx.listener(|pane, value, _, cx| {
                        pane.edit_library(
                            SEARCH,
                            |d| {
                                d.values.search_trash.scheduled_archive_allow_all_albums = *value;
                            },
                            cx,
                        )
                    })),
            );
        if enabled && d.dirty {
            panel = panel.child(warning(
                gpui::text!(tr("Saving changes affects the next scheduled cleanup.")),
                cx,
            ));
        }
        panel
    }
}

fn search_summary(search: &SearchTrashConfig, cx: &App) -> Div {
    let manual = search.manual_search_scope_summary();
    let scheduled = search.search_scope_summary();
    let mut result = v_flex().gap_1().debug_selector(|| "trash-scope".into());
    if manual.configured_sources == 0 {
        return result.child(note(
            gpui::text!(tr(
                "No search sources selected. Choose a collection or add a keyword."
            )),
            cx,
        ));
    }
    let selected = search.scheduled_cleanup.includes_search();
    let eligible = if selected {
        scheduled.active_sources
    } else {
        0
    };
    result = result.child(gpui::text!(message(
        "Eligible sources · {} manual · {} scheduled · {} total",
        &[
            &manual.active_sources,
            &eligible,
            &manual.configured_sources
        ]
    )));
    if manual.skipped_sources > 0 {
        let text = if manual.skipped_sources == 1 {
            tr("1 source has no eligible albums. Check the include and exclude lists.").to_owned()
        } else {
            message(
                "{} sources have no eligible albums. Check the include and exclude lists.",
                &[&manual.skipped_sources],
            )
        };
        result = result.child(warning(gpui::text!(text), cx));
    }
    if !selected {
        return result.child(note(gpui::text!(tr("The current mode only moves archived photos. Search rules apply to manual searches.")),cx));
    }
    let blocked = manual
        .active_sources
        .saturating_sub(scheduled.active_sources);
    if blocked > 0 {
        let text = if blocked == 1 {
            tr("1 source needs included albums or permission to search without a list.").to_owned()
        } else {
            message(
                "{} sources need included albums or permission to search without a list.",
                &[&blocked],
            )
        };
        result = result.child(warning(gpui::text!(text), cx));
    }
    if scheduled.unrestricted_search_sources > 0 {
        result = result.child(warning(
            gpui::text!(tr(
                "Unrestricted searches can move matches from all tracked albums to Trash."
            )),
            cx,
        ));
    }
    result
}
