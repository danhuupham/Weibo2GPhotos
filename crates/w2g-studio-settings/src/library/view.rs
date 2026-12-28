use super::*;
use crate::view::{button, note, title, warning};
use gpui::{Div, div};
use gpui_component::{
    Disableable, IconName, Size,
    checkbox::Checkbox,
    h_flex,
    input::Textarea,
    radio::{Radio, RadioGroup},
    setting::{SettingGroup, SettingPage},
    v_flex,
};
use w2g_core::config_profiles::{MetadataMode, ScreeningMode};
use w2g_studio_core::input::{inert_text_mirror, modal_open, studio_input};

impl Text {
    pub(super) fn render(&self, disabled: bool, window: &mut Window, cx: &mut App) -> Div {
        let label = tr(self.label);
        let input = match &self.input {
            AnyInputState::Input(input) => studio_input(input, label, "", disabled, window, cx),
            AnyInputState::Textarea(_) if modal_open(window, cx) => {
                inert_text_mirror(&self.value(cx), "", false, disabled, Size::Medium, None, cx)
                    .into_any_element()
            }
            AnyInputState::Textarea(input) => Textarea::new(input)
                .aria_label(label)
                .disabled(disabled)
                .into_any_element(),
            _ => unreachable!("library fields are plain inputs or text areas"),
        };
        v_flex()
            .gap_1()
            .w_full()
            .text_sm()
            .child(label)
            .child(input)
    }
}

impl Scope {
    pub(super) fn render(
        &self,
        index: Option<usize>,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        v_flex()
            .gap_2()
            .child(
                Checkbox::new("limit-albums")
                    .label(tr("Limit to included albums"))
                    .checked(self.limited)
                    .debug_selector(move || match index {
                        None => "shared-limit-albums".into(),
                        Some(i) => format!("keyword-limit-{i}"),
                    })
                    .disabled(disabled)
                    .on_change(cx.listener(move |pane, value, _, cx| {
                        pane.edit_library(
                            ConfigGroup::Search,
                            |d| {
                                let scope = match index {
                                    Some(i) => &mut d.keywords[i].scope,
                                    None => d.scope.as_mut().expect("search scope"),
                                };
                                scope.limited = *value;
                            },
                            cx,
                        );
                    })),
            )
            .when(self.limited, |el| {
                el.child(self.include.render(disabled, window, cx))
            })
            .child(self.exclude.render(disabled, window, cx))
    }
}

#[derive(Clone, Copy, Debug)]
enum Part {
    Main,
    More,
    Keyword(usize),
    Override(usize),
    Add,
    Permissions,
    Actions,
}

impl SettingsPane {
    pub(super) fn reveal_library_error(&self, group: ConfigGroup, cx: &mut Context<'_, Self>) {
        if self.visible_page.get() == Some(Section::Library(group)) {
            self.settings.update(cx, |state, cx| {
                state.reveal_item(SharedString::from(format!("{group:?}-Actions")), cx)
            });
        }
    }

    pub(crate) fn library_page(
        &self,
        page: SettingPage,
        group: ConfigGroup,
        cx: &Context<'_, Self>,
    ) -> SettingPage {
        let (icon, desc) = match group {
            ConfigGroup::Performance => (
                IconName::LayoutDashboard,
                tr("Manage worker limits, memory and feed discovery."),
            ),
            ConfigGroup::Photos => (
                IconName::GalleryVerticalEnd,
                tr("Choose defaults for albums without their own settings."),
            ),
            ConfigGroup::Duplicates => (
                IconName::Copy,
                tr("Set perceptual hash distances. Higher values match more photos."),
            ),
            ConfigGroup::Search => (
                IconName::Search,
                tr("Choose which tracked photos to find and what cleanup may move to Trash."),
            ),
        };
        let mut items = SettingGroup::new();
        let mut parts = vec![Part::Main];
        if let Some(d) = self.library.iter().find(|d| d.group == group) {
            if group == ConfigGroup::Search {
                if d.keywords_open {
                    parts.extend((0..d.keywords.len()).map(Part::Keyword));
                }
                parts.extend([Part::Add, Part::More, Part::Permissions, Part::Actions]);
            } else {
                parts.push(Part::More);
                if group == ConfigGroup::Duplicates {
                    parts.extend((0..d.overrides.len()).map(Part::Override));
                    parts.push(Part::Add);
                }
                parts.push(Part::Actions);
            }
        }
        for part in parts {
            let id = SharedString::from(format!("{group:?}-{part:?}"));
            let render = move |pane: &Self, window: &mut Window, cx: &mut Context<'_, Self>| {
                let Some(draft) = pane.library.iter().find(|d| d.group == group) else {
                    return if pane.app.is_none() {
                        note(gpui::text!(tr("Checking Studio status…")), cx)
                    } else {
                        warning(
                            gpui::text!(tr(
                                "Configuration unavailable. Refresh Studio after fixing config.toml."
                            )),
                            cx,
                        )
                    };
                };
                let disabled = !pane.library_editable(group) || modal_open(window, cx);
                match part {
                    Part::Actions => pane.library_actions(draft, disabled, cx),
                    Part::Permissions => pane.trash_schedule(draft, disabled, window, cx),
                    _ => draft.render_part(part, disabled, window, cx),
                }
            };
            items = items.item(self.custom_item(Section::Library(group), id, render, cx));
        }
        page.icon(icon).description(desc).group(items)
    }

    fn library_actions(&self, d: &Draft, disabled: bool, cx: &Context<'_, Self>) -> Div {
        let group = d.group;
        let status = if let Some(err) = &d.error {
            warning(err.clone(), cx).child(
                gpui_component::live_region::LiveRegion::new("library-error", err.clone())
                    .size_0()
                    .overflow_hidden(),
            )
        } else if self.saving_settings == Some(Section::Library(group)) {
            note(gpui::text!(tr("Saving…")), cx)
        } else if d.just_saved {
            note(gpui::text!(tr("Changes saved")), cx)
        } else if d.dirty {
            note(gpui::text!(tr("Unsaved changes")), cx)
        } else {
            div()
        };
        v_flex().gap_2().child(status).child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    button(
                        "library-save",
                        if group == ConfigGroup::Search {
                            tr("Save Trash rules")
                        } else {
                            tr("Save changes")
                        },
                        !disabled && d.dirty,
                        cx.listener(move |pane, _, window, cx| {
                            pane.save_library(group, window, cx)
                        }),
                    )
                    .debug_selector(|| "library-save".into()),
                )
                .child(
                    button(
                        "library-revert",
                        tr("Revert Draft"),
                        d.dirty && self.saving_settings.is_none(),
                        cx.listener(move |pane, _, window, cx| {
                            pane.revert_library(Some(group), window, cx)
                        }),
                    )
                    .debug_selector(|| "library-revert".into()),
                ),
        )
    }
}

impl Draft {
    fn render_part(
        &self,
        part: Part,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        let group = self.group;
        let doc = &self.values;
        let panel = v_flex().gap_3().w_full();
        macro_rules! toggle {
            ($section:ident.$key:ident, $label:expr) => {
                Checkbox::new(stringify!($key))
                    .label($label)
                    .checked(doc.$section.$key)
                    .debug_selector(|| stringify!($key).into())
                    .disabled(disabled)
                    .on_change(cx.listener(move |pane, value, _, cx| {
                        pane.edit_library(group, |d| d.values.$section.$key = *value, cx);
                    }))
            };
        }
        let fields = |range: std::ops::Range<usize>, window: &mut Window, cx: &mut App| {
            h_flex()
                .flex_wrap()
                .items_end()
                .gap_3()
                .children(self.fields[range].iter().map(|field| {
                    let id = field.id;
                    field
                        .text
                        .render(disabled, window, cx)
                        .flex_1()
                        .min_w(gpui::rems(15.))
                        .debug_selector(move || id.into())
                }))
        };
        match (group, part) {
            (ConfigGroup::Performance, Part::Main) => panel
                .child(title(tr("Worker limits")))
                .child(note(
                    gpui::text!(tr("Use 0 for automatic limits or the default queue size.")),
                    cx,
                ))
                .child(fields(0..4, window, cx)),
            (ConfigGroup::Performance, Part::More) => panel
                .child(title(tr("Discovery")))
                .child(toggle!(
                    discovery.feed_discovery,
                    tr("Check the feed for new posts")
                ))
                .child(fields(4..6, window, cx)),
            (ConfigGroup::Photos, Part::Main) => panel
                .child(title(tr("Screening")))
                .child(
                    RadioGroup::new("screening-mode")
                        .child(Radio::new("all-photos").label(tr("All photos")))
                        .child(Radio::new("portrait").label(tr("Portraits")))
                        .selected_index(Some(usize::from(
                            doc.screening.mode == ScreeningMode::Portrait,
                        )))
                        .disabled(disabled)
                        .on_change(cx.listener(move |pane, i, _, cx| {
                            pane.edit_library(
                                group,
                                |d| {
                                    d.values.screening.mode = if *i == 0 {
                                        ScreeningMode::AllPhotos
                                    } else {
                                        ScreeningMode::Portrait
                                    };
                                },
                                cx,
                            )
                        })),
                )
                .child(note(
                    gpui::text!(tr("Face and aspect ratio filters apply to portraits.")),
                    cx,
                ))
                .child(toggle!(screening.solo_only, tr("Only one person")))
                .child(fields(0..3, window, cx))
                .child(toggle!(
                    screening.enable_aspect_ratio_filter,
                    tr("Filter by aspect ratio")
                ))
                .child(fields(3..4, window, cx)),
            (ConfigGroup::Photos, Part::More) => panel
                .child(title(tr("Favorites")))
                .child(toggle!(
                    favorites.best_photos,
                    tr("Mark high-scoring photos as favorites")
                ))
                .child(fields(4..5, window, cx))
                .child(title(tr("Metadata")))
                .child(
                    RadioGroup::new("metadata-mode")
                        .child(Radio::new("preserve").label(tr("Preserve original metadata")))
                        .child(Radio::new("curate").label(tr("Curate metadata")))
                        .selected_index(Some(usize::from(
                            doc.metadata.mode == MetadataMode::Curate,
                        )))
                        .disabled(disabled)
                        .on_change(cx.listener(move |pane, i, _, cx| {
                            pane.edit_library(
                                group,
                                |d| {
                                    d.values.metadata.mode = if *i == 0 {
                                        MetadataMode::Preserve
                                    } else {
                                        MetadataMode::Curate
                                    };
                                },
                                cx,
                            )
                        })),
                ),
            (ConfigGroup::Duplicates, Part::Main) => panel
                .child(title(tr("Duplicate detection")))
                .child(fields(0..2, window, cx))
                .child(toggle!(
                    safety.check_remote_duplicates,
                    tr("Check for duplicates in Google Photos")
                ))
                .child(toggle!(
                    safety.trash_displaced_duplicates,
                    tr("Move replaced duplicates to Trash")
                ))
                .child(warning(
                    gpui::text!(tr(
                        "This can move previously uploaded photos to Google Photos Trash."
                    )),
                    cx,
                )),
            (ConfigGroup::Duplicates, Part::More) => {
                panel.child(title(tr("Distance overrides by UID")))
            }
            (_, Part::Override(i)) => {
                let row = &self.overrides[i];
                panel
                    .child(row.threshold.render(disabled, window, cx))
                    .child(row.uids.render(disabled, window, cx))
                    .child(button(
                        "remove-override",
                        tr("Remove override"),
                        !disabled,
                        cx.listener(move |pane, _, _, cx| {
                            pane.edit_library(
                                group,
                                |d| {
                                    d.overrides.remove(i);
                                },
                                cx,
                            );
                        }),
                    ))
            }
            (ConfigGroup::Search, Part::Main) => self.collections(disabled, cx),
            (ConfigGroup::Search, Part::More) => self.album_limits(disabled, window, cx),
            (_, Part::Keyword(i)) => self.keyword_row(i, disabled, window, cx),
            (_, Part::Add) => panel.child(
                button(
                    "add-row",
                    if group == ConfigGroup::Search {
                        tr("Add keyword")
                    } else {
                        tr("Add override")
                    },
                    !disabled,
                    cx.listener(move |pane, _, window, cx| {
                        if group == ConfigGroup::Search {
                            let row = Keyword::new("", &KeywordScope::All, window, cx);
                            let focus = row.query.input.focus_handle(cx);
                            pane.edit_library(
                                group,
                                |d| {
                                    d.keywords_open = true;
                                    d.keywords.push(row);
                                },
                                cx,
                            );
                            focus.focus(window, cx);
                        } else {
                            let row = Override::new("", &[], window, cx);
                            pane.edit_library(group, |d| d.overrides.push(row), cx);
                        }
                    }),
                )
                .debug_selector(|| "library-add".into()),
            ),
            _ => unreachable!(),
        }
    }
}
