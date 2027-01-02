//! Collections and per-keyword cleanup rules.
use super::*;
use crate::view::{button, feedback, note, title, warning};
use gpui::{Div, div};
use gpui_component::{Disableable, checkbox::Checkbox, h_flex, v_flex};
use w2g_core::config_profiles::{COLLECTION_CHOICES, collection_choice};
use w2g_studio_core::motion;

const SEARCH: ConfigGroup = ConfigGroup::Search;

impl Draft {
    pub(super) fn collections(
        &self,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        let selections = &self.values.search_trash.collections;
        let mut panel = v_flex().gap_3().child(title(tr("Collections"))).child(note(
            gpui::text!(tr("A photo can match any selected collection or keyword.")),
            cx,
        ));
        if selections.iter().any(|s| collection_choice(s).is_none()) {
            let text = tr(
                "Some saved collections are unsupported. Remove them and check the selection before saving.",
            );
            panel = panel
                .children(feedback(
                    "collections-unsupported",
                    Some(warning(gpui::text!(text), cx)),
                    window,
                    cx,
                ))
                .child(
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
        let help = note(
            gpui::text!(tr(
                "Keywords run in order. Album filters apply only to their own keyword."
            )),
            cx,
        );
        panel
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .flex_wrap()
                    .gap_2()
                    .children(options),
            )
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
            .child(motion::reveal_vertical(
                "trash-keyword-help",
                self.keywords_open,
                || help.into_any_element(),
                window,
                cx,
            ))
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
            .child(
                button(
                    "toggle-scope",
                    filter,
                    !disabled,
                    cx.listener(move |pane, _, _, cx| {
                        if let Some(d) = pane.library.iter_mut().find(|d| d.group == SEARCH) {
                            d.keywords[i].expanded = !d.keywords[i].expanded;
                            cx.notify();
                        }
                    }),
                )
                .debug_selector(move || format!("keyword-filters-{i}")),
            )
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
            .children(feedback(
                (&row.query.input.focus_handle(cx), "keyword-scope"),
                row.expanded
                    .then(|| row.scope.render(i, disabled, window, cx)),
                window,
                cx,
            ))
    }
}
