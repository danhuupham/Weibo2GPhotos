use super::*;
use crate::view::{FORM_WIDTH, button, feedback, note, title, warning};
use gpui::{Div, div};
use gpui_component::{
    Disableable, IconName, Size,
    button::ButtonVariants,
    checkbox::Checkbox,
    h_flex,
    input::Textarea,
    setting::{SettingGroup, SettingPage},
    v_flex,
};
use w2g_studio_core::input::{StudioInput, inert_text_mirror, modal_open};
use w2g_studio_core::motion::HoverIconExt as _;

const FIELD_COLUMN: gpui::Rems = gpui::rems(15.);
// The ratio list needs more space than a single numeric value or feed ID.
const RATIO_LIST_COLUMN: gpui::Rems = gpui::rems(24.);

impl Text {
    pub(super) fn render(&self, disabled: bool, window: &mut Window, cx: &mut App) -> Div {
        self.render_field(disabled, None, window, cx)
    }

    fn render_field(
        &self,
        disabled: bool,
        short_id: Option<&'static str>,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        let label = tr(self.label);
        let input = match &self.input {
            AnyInputState::Input(input) => StudioInput::new(input, label)
                .placeholder("")
                .disabled(disabled)
                .render(window, cx),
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
            .child(match short_id {
                Some(id) => div()
                    .w(w2g_studio_core::input::SHORT_FIELD)
                    .max_w_full()
                    .debug_selector(move || format!("{id}-input"))
                    .child(input)
                    .into_any_element(),
                None => input,
            })
    }
}

impl Scope {
    pub(super) fn render(
        &self,
        index: usize,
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
                    .debug_selector(move || format!("keyword-limit-{index}"))
                    .disabled(disabled)
                    .on_change(cx.listener(move |pane, value, _, cx| {
                        pane.edit_library(
                            ConfigGroup::Search,
                            |d| {
                                d.keywords[index].scope.limited = *value;
                            },
                            cx,
                        );
                    })),
            )
            .children(feedback(
                (&self.include.input.focus_handle(cx), "included-albums"),
                self.limited
                    .then(|| self.include.render(disabled, window, cx)),
                window,
                cx,
            ))
            .when(!self.limited, |panel| panel.child(self.exclude.render(disabled, window, cx)))
            .child(note(gpui::text!(if self.limited {
                tr("Enter one album per line. Any known owner in this list qualifies, even for a shared photo. An empty list matches nothing.")
            } else {
                tr("Enter one album per line. A known owner in this list protects the match; a photo with no known owner is still eligible.")
            }), cx))
    }
}

#[derive(Clone, Copy, Debug)]
enum Part {
    Main,
    Inference,
    More,
    Keyword(usize),
    Override(usize),
    Add,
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
                IconName::Cpu,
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
                tr(
                    "Collections and unfiltered keywords match across Google Photos, including untracked and restored photos.",
                ),
            ),
        };
        let mut items = SettingGroup::new().max_w(FORM_WIDTH);
        let mut parts = vec![Part::Main];
        if let Some(d) = self.library.iter().find(|d| d.group == group) {
            if group == ConfigGroup::Search {
                if d.keywords_open {
                    parts.extend((0..d.keywords.len()).map(Part::Keyword));
                }
                parts.push(Part::Add);
            } else {
                if group == ConfigGroup::Performance {
                    parts.push(Part::Inference);
                }
                parts.push(Part::More);
                if group == ConfigGroup::Duplicates {
                    parts.extend((0..d.overrides.len()).map(Part::Override));
                    parts.push(Part::Add);
                }
            }
            if d.dirty || d.error.is_some() || self.saving_settings == Some(Section::Library(group))
            {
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
                    Part::Actions => pane.library_feedback(draft, window, cx),
                    Part::Inference => pane.inference_settings(draft, disabled, cx),
                    _ => draft.render_part(part, disabled, &pane.library_pickers, window, cx),
                }
                .when(matches!(part, Part::More | Part::Inference), Styled::pt_2)
            };
            items = items.item(self.custom_item(Section::Library(group), id, render, cx));
        }
        page.icon(icon).description(desc).group(items)
    }

    fn library_feedback(&self, d: &Draft, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let (id, message) = if let Some(err) = &d.error {
            (
                "library-error",
                warning(err.clone(), cx).child(
                    gpui_component::live_region::LiveRegion::new("library-error", err.clone())
                        .size_0()
                        .overflow_hidden(),
                ),
            )
        } else if self.saving_settings == Some(Section::Library(d.group)) {
            ("library-saving", note(gpui::text!(tr("Saving…")), cx))
        } else if d.dirty {
            (
                "library-dirty",
                note(gpui::text!(tr("Unsaved changes")), cx),
            )
        } else {
            return div();
        };
        div().children(feedback(id, Some(message), window, cx))
    }

    pub(crate) fn library_actions(
        &self,
        draft: &Draft,
        inert: bool,
        cx: &Context<'_, Self>,
    ) -> Div {
        let group = draft.group;
        let enabled = !inert && draft.dirty && self.saving_settings.is_none();
        h_flex()
            .gap_2()
            .child(
                button(
                    "library-save",
                    tr("Save changes"),
                    enabled && self.library_editable(group),
                    cx.listener(move |pane, _, window, cx| pane.save_library(group, window, cx)),
                )
                .primary()
                .map(w2g_studio_core::theme::save_shortcut)
                .debug_selector(|| "library-save".into()),
            )
            .child(
                button(
                    "library-revert",
                    tr("Revert Draft"),
                    enabled,
                    cx.listener(move |pane, _, window, cx| {
                        pane.revert_library(Some(group), window, cx)
                    }),
                )
                .debug_selector(|| "library-revert".into()),
            )
    }
}

impl Draft {
    fn render_part(
        &self,
        part: Part,
        disabled: bool,
        pickers: &super::selectors::LibraryPickers,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Div {
        let group = self.group;
        let doc = &self.values;
        let favorites_available = |doc: &ConfigDocument| doc.screening.uses_face_screening();
        let panel = v_flex().gap_3().w_full();
        macro_rules! toggle {
            ($section:ident.$key:ident, $label:expr) => {
                toggle!($section.$key, $label, |_: &ConfigDocument| true)
            };
            ($section:ident.$key:ident, $label:expr, $active:expr) => {
                Checkbox::new(stringify!($key))
                    .label($label)
                    .checked(doc.$section.$key)
                    .debug_selector(|| stringify!($key).into())
                    .disabled(disabled || !($active)(doc))
                    .on_change(cx.listener(move |pane, value, _, cx| {
                        pane.edit_library(
                            group,
                            |d| {
                                if ($active)(&d.values) {
                                    d.values.$section.$key = *value;
                                }
                            },
                            cx,
                        );
                    }))
            };
        }
        let fields =
            |range: std::ops::Range<usize>, active: bool, window: &mut Window, cx: &mut App| {
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .children(self.fields[range].iter().map(|field| {
                        let id = field.id;
                        field
                            .text
                            // An edit made before changing modes must remain correctable.
                            .render_field(
                                disabled || (!active && !field.text.changed(cx)),
                                (!matches!(id, "aspect_ratios" | "feed_group_id")).then_some(id),
                                window,
                                cx,
                            )
                            .flex_1()
                            .flex_basis(FIELD_COLUMN)
                            .min_w_0()
                            .max_w(if id == "aspect_ratios" {
                                RATIO_LIST_COLUMN
                            } else {
                                FIELD_COLUMN
                            })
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
                .child(fields(0..4, true, window, cx)),
            (ConfigGroup::Performance, Part::More) => panel
                .child(title(tr("Discovery")))
                .child(toggle!(
                    discovery.feed_discovery,
                    tr("Check the feed for new posts")
                ))
                .child(fields(4..6, true, window, cx)),
            (ConfigGroup::Photos, Part::Main) => panel
                .child(title(tr("Screening")))
                .child(pickers.screening(disabled))
                .child(note(
                    gpui::text!(if doc.screening.uses_face_screening() {
                        tr("Faces only applies the face filters and optional aspect ratio filter.")
                    } else {
                        tr("All photos skips face and aspect-ratio filters. Your settings are kept for Faces only.")
                    }),
                    cx,
                ))
                .child(toggle!(screening.solo_only, tr("Only one person"), |doc: &ConfigDocument| doc.screening.uses_face_screening()))
                .child(fields(0..3, doc.screening.uses_face_screening(), window, cx))
                .child(toggle!(
                    screening.enable_aspect_ratio_filter,
                    tr("Filter by aspect ratio"), |doc: &ConfigDocument| doc.screening.uses_face_screening()
                ))
                .child(fields(3..4, doc.screening.uses_aspect_ratio_filter(), window, cx)),
            (ConfigGroup::Photos, Part::More) => panel
                .child(title(tr("Favorites")))
                .child(toggle!(
                    favorites.best_photos,
                    tr("Mark high-scoring photos as favorites"), favorites_available
                ))
                .child(fields(4..5, favorites_available(doc), window, cx))
                .when(favorites_available(doc) && !doc.favorites.best_photos, |panel| {
                    panel.child(note(gpui::text!(tr("Albums that enable favorites can still use this minimum score.")), cx))
                })
                .when(!favorites_available(doc), |panel| {
                    panel.child(note(gpui::text!(tr("Automatic favorites require Faces only. Your preferences are kept.")), cx))
                })
                .child(title(tr("Weibo metadata")).mt_3())
                .child(note(
                    gpui::text!(tr(
                        "Uploads use the Weibo post time and add the post caption when available."
                    )),
                    cx,
                )),
            (ConfigGroup::Duplicates, Part::Main) => panel
                .child(title(tr("Duplicate detection")))
                .child(note(
                    gpui::text!(message(
                        "Use 0–{} bits. Same-UID limits, including overrides, cannot exceed the cross-UID limit.",
                        &[&w2g_core::constants::PIGEONHOLE_MAX_DISTANCE],
                    )),
                    cx,
                ))
                .child(fields(0..2, true, window, cx))
                .child(warning(
                    gpui::text!(tr(
                        "After a better duplicate uploads successfully, eligible replaced photos move to Google Photos Trash."
                    )),
                    cx,
                )),
            (ConfigGroup::Duplicates, Part::More) => {
                panel.child(title(tr("Distance overrides by UID")))
            }
            (_, Part::Override(i)) => {
                let row = &self.overrides[i];
                panel
                    .child(row.threshold.render_field(disabled, Some("override-threshold"), window, cx).max_w(FIELD_COLUMN))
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
                    ).self_start())
            }
            (ConfigGroup::Search, Part::Main) => self.collections(disabled, window, cx),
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
                .self_start()
                .debug_selector(|| "library-add".into())
                .hover_icon(IconName::Plus),
            ),
            _ => unreachable!(),
        }
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Modifiers, MouseButton, TestAppContext, point, px, size};
    use std::sync::Arc;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_desktop::runtime::DesktopRuntime;
    use w2g_studio_core::preferences::{Language, Style};

    #[gpui::test]
    fn numeric_library_fields_wrap_within_narrow_settings(cx: &mut TestAppContext) {
        let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(&config, "").unwrap();
        let runtime = DesktopRuntime::with_credential_store(
            home.path().to_owned(),
            config,
            home.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            style.size = 18;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(cx, style, window.appearance());
            window.set_rem_size(px(18.));
            SettingsPane::new(runtime, window, cx)
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.open_section(Section::Library(ConfigGroup::Performance), window, cx);
        });
        // 640px logical window minus the 48px compact Studio rail. Widen
        // the real Settings divider using pointer input before selecting fields.
        cx.simulate_resize(size(px(592.), px(1000.)));
        pane.update_in(cx, |pane, window, cx| {
            pane.settings.update(cx, |settings, cx| {
                settings.set_query("no-such-library-setting", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let viewport = cx.debug_bounds("settings-form-viewport").unwrap();
        let boundary = cx.debug_bounds("settings-no-results").unwrap().left();
        let y = viewport.top() + px(120.);
        let target = viewport.left() + px(350.);
        cx.simulate_mouse_down(
            point(boundary - px(1.), y),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            point(boundary + px(8.), y),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        cx.simulate_mouse_move(point(target, y), Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(point(target, y), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let resized = cx.debug_bounds("settings-no-results").unwrap().left() - viewport.left();
        assert!(resized >= px(330.), "sidebar width: {resized:?}");
        pane.update_in(cx, |pane, window, cx| {
            pane.open_section(Section::Library(ConfigGroup::Performance), window, cx);
        });
        for width in [592., 1200.] {
            cx.simulate_resize(size(px(width), px(1000.)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                assert_eq!(window.rem_size(), px(18.));
            });
            let viewport = cx.debug_bounds("settings-form-viewport").unwrap();
            let first = cx.debug_bounds("download_ceiling").unwrap();
            let second = cx.debug_bounds("upload_ceiling").unwrap();
            for field in [first, second] {
                assert!(field.size.width > px(0.));
                assert!(field.left() >= viewport.left());
                assert!(
                    field.right() <= viewport.right(),
                    "{field:?} extends beyond {viewport:?} at {width}px"
                );
            }
            if width == 592. {
                assert_eq!(first.left(), second.left());
                assert!(first.bottom() < second.top());
            } else {
                assert!(first.right() < second.left());
                assert_eq!(first.bottom(), second.bottom());
            }
        }
    }
}
