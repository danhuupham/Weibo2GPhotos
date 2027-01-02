use crate::search::SectionExt;
use crate::state::Toggle;
use crate::view::{button, feedback, note, title, warning};
use crate::{DEFAULT_FONT_LABEL, RESET_STYLE_LABEL, SettingsPane, WINDOW_SIZE_HINT};
use gpui::prelude::*;
use gpui::{Context, Div, Entity, Window, div};
use gpui_component::button::ButtonVariants;
use gpui_component::select::{Select, SelectState};
use gpui_component::setting::{SettingField, SettingGroup, SettingItem};
use gpui_component::{ActiveTheme, h_flex, v_flex};
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion::{self, MotionOffset};
use w2g_studio_core::preferences::Style;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::paint_scope;

impl SettingsPane {
    pub(crate) fn general(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let result = v_flex()
            .gap_3()
            .debug_selector(|| "settings-general-content".to_owned());
        if cfg!(windows) {
            let unavailable = self
                .app
                .as_ref()
                .is_some_and(|app| app.config_error.is_some());
            let (phase, status, color) = if let Some(error) = &self.general_error {
                ("error", error.clone(), cx.theme().warning)
            } else if self.saving_settings == Some(Section::General) {
                (
                    "saving",
                    tr("Saving…").to_owned(),
                    cx.theme().muted_foreground,
                )
            } else if unavailable {
                (
                    "unavailable",
                    tr("Configuration unavailable. Refresh Studio after fixing config.toml.")
                        .to_owned(),
                    cx.theme().warning,
                )
            } else if self.general_dirty() {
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
            result
                .child(title(tr("Startup and window")))
                .child(
                    v_flex().gap_3().items_start()
                        .child(div().debug_selector(|| "settings-at-login".into()).child(
                            self.toggle_control(
                                "at-login",
                                tr("Start in the tray when I sign in to Windows"),
                                Toggle::StartAtLogin,
                                window,
                                cx,
                            ),
                        ))
                        .child(
                            div()
                                .debug_selector(|| "settings-close-to-tray".into())
                                .child(self.toggle_control(
                                    "close-to-tray",
                                    tr("Keep Studio in the tray when I close the window"),
                                    Toggle::CloseToTray,
                                    window,
                                    cx,
                                )),
                        ),
                )
                .children(feedback(
                    ("general-status", phase),
                    (!status.is_empty()).then(|| {
                        note(gpui::text!(id = "settings-general-status", status), cx).text_color(color)
                    }),
                    window,
                    cx,
                ))
                .children(feedback(
                    "general-unavailable",
                    (unavailable && self.general_error.is_some()).then(|| warning(
                        gpui::text!(
                            id = "settings-general-config-unavailable",
                            tr("Configuration unavailable. Refresh Studio after fixing config.toml.")
                        ),
                        cx,
                    )),
                    window,
                    cx,
                ))
        } else {
            result.child(note(
                gpui::text!(
                    id = "settings-general-platform",
                    tr("Recurring jobs run while Studio is open. Linux Studio has no tray or login launcher and quits when you close the window.")
                ),
                cx,
            ))
        }
    }
}

impl SettingsPane {
    pub(super) fn general_actions(&self, inert: bool, cx: &Context<'_, Self>) -> Div {
        let can_save = !inert && self.general_dirty() && self.general_flags_editable();
        let can_revert = !inert
            && (self.general_dirty() || self.general_error.is_some())
            && self.saving_settings.is_none();
        h_flex()
            .gap_2()
            .child(
                button(
                    "save-general",
                    tr("Save changes"),
                    can_save,
                    cx.listener(|this, _, window, cx| this.save_general(window, cx)),
                )
                .primary()
                .map(w2g_studio_core::theme::save_shortcut)
                .debug_selector(|| "settings-save-general".into()),
            )
            .child(
                button(
                    "revert-general",
                    tr("Revert Draft"),
                    can_revert,
                    cx.listener(|this, _, _, cx| this.revert_general(cx)),
                )
                .debug_selector(|| "settings-revert-general".into()),
            )
    }

    pub(super) fn preview_actions(
        &self,
        inert: bool,
        primary: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<MotionOffset> {
        if !self.previewing() {
            return None;
        }
        let sample = motion::enter_slide_fade(
            "settings-preview",
            gpui::point(Default::default(), window.rem_size() * 0.25),
            motion::fast_enter_transition(cx),
            window,
            cx,
        );
        let editing =
            self.settings.read(cx).selected_index().page_ix == Section::Appearance.index().page_ix;
        let resizable = super::widgets::settings_resizable_state(window, cx);
        let sidebar = super::widgets::settings_sidebar_width(
            resizable.read(cx).sizes(),
            window.viewport_size().width,
        );
        let actions = h_flex()
            .ml(sidebar)
            .opacity(sample.opacity)
            .flex_none()
            .flex_wrap()
            .border_t_1()
            .border_color(cx.theme().border)
            .gap_2()
            .px_4()
            .py_2()
            .child(
                button(
                    "apply-style",
                    tr("Apply appearance and language"),
                    !inert,
                    cx.listener(|this, _, _, cx| this.apply_style(Style::current(cx), cx)),
                )
                .when(primary, ButtonVariants::primary)
                .when(editing, w2g_studio_core::theme::save_shortcut)
                .debug_selector(|| "apply-style".into()),
            )
            .child(
                button(
                    "cancel-style",
                    tr("Cancel preview"),
                    !inert,
                    cx.listener(|this, _, _, cx| this.cancel_style(cx)),
                )
                .debug_selector(|| "cancel-style".into()),
            );
        Some(MotionOffset::new(actions, sample.offset))
    }

    pub(crate) fn appearance(&self, modal_inert: bool, cx: &Context<'_, Self>) -> SettingGroup {
        let pane = cx.entity();
        let reset = pane.clone();
        let offset = self.section_slide.offset;
        let group_heading = |id: &'static str, label: &'static str| {
            SettingItem::render(move |_, _, cx| {
                let _palette = paint_scope(cx);
                MotionOffset::new(title(tr(label)), offset)
            })
            .id(id)
        };
        let items = [
            group_heading("appearance-colors", "Colors and themes"),
            picker(
                offset,
                "Color scheme",
                "style-color-scheme",
                &self.pickers.scheme,
                None,
            ),
            picker(
                offset,
                "Light theme",
                "style-light-theme-picker",
                &self.pickers.light_theme,
                Some(tr("Search themes")),
            ),
            picker(
                offset,
                "Dark theme",
                "style-dark-theme-picker",
                &self.pickers.dark_theme,
                Some(tr("Search themes")),
            ),
            group_heading("appearance-text", "Language and text"),
            picker(
                offset,
                "Language",
                "style-language-picker",
                &self.pickers.interface_language,
                Some(tr("Search options")),
            ),
            picker(
                offset,
                DEFAULT_FONT_LABEL,
                "style-font-picker",
                &self.pickers.font.state,
                Some(tr("Search fonts")),
            ),
            picker(
                offset,
                "Text size",
                "style-text-size-picker",
                &self.pickers.text_size,
                Some(tr("Search options")),
            ),
            group_heading("appearance-window", "Window and motion"),
            picker(
                offset,
                "Window size",
                "style-window-size-picker",
                &self.pickers.window_size,
                Some(tr("Search options")),
            ),
            // A full-width hint leaves the picker lane independent of translated prose.
            SettingItem::render(move |_, _, cx| {
                let _palette = paint_scope(cx);
                MotionOffset::new(note(tr(WINDOW_SIZE_HINT), cx), offset)
            })
            .id("window-size-hint"),
            SettingItem::new(
                tr("Reduce motion"),
                SettingField::switch(
                    |cx| Style::current(cx).reduce_motion,
                    move |checked, cx| {
                        pane.update(cx, |pane, cx| {
                            let mut style = Style::current(cx);
                            style.reduce_motion = checked;
                            pane.preview(style, cx);
                        });
                    },
                ),
            )
            .disabled(modal_inert)
            .id("reduce-motion"),
            SettingItem::render(move |_, _, cx| {
                let _palette = paint_scope(cx);
                let row = h_flex().child(reset.update(cx, |_, cx| {
                    button(
                        "reset-style",
                        tr(RESET_STYLE_LABEL),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.preview(
                                Style::default().with_language(Style::current(cx).language),
                                cx,
                            );
                        }),
                    )
                    .debug_selector(|| "reset-style".into())
                }));
                MotionOffset::new(row, offset)
            })
            .id("reset"),
        ];
        SettingGroup::new()
            .opacity(self.section_slide.opacity)
            .max_w(gpui::rems(36.))
            .gap_2()
            .items(items.map(|item| item.keywords(Section::Appearance.keywords())))
    }
}

fn picker<D: gpui_component::select::SelectDelegate + 'static>(
    offset: gpui::Point<gpui::Pixels>,
    label: &'static str,
    id: &'static str,
    state: &Entity<SelectState<D>>,
    search: Option<&'static str>,
) -> SettingItem {
    let state = state.clone();
    let title = tr(label);
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let field = div()
                .id((gpui::ElementId::from("settings-picker-host"), id))
                // Alternate menu contents, not trigger geometry. Long theme/font
                // choices and shorter options share both edges of the same lane.
                .w(gpui::rems(15.))
                .max_w_full()
                .debug_selector(move || id.to_owned())
                .child(
                    Select::new(&state)
                        .id(id)
                        .w_full()
                        .disabled(modal_open(window, cx))
                        .accessibility_label(title)
                        .when_some(search, |select, placeholder| {
                            select
                                .search_placeholder(placeholder)
                                .highlight_matches(true)
                        })
                        .when(label == DEFAULT_FONT_LABEL, |select| {
                            // Leave room for search and the title bar when the menu opens upward.
                            select.menu_width(gpui::rems(24.)).menu_max_h(
                                (window.viewport_size().height * 0.4).min(window.rem_size() * 20.),
                            )
                        }),
                );
            MotionOffset::new(field, offset)
        }),
    )
    .id(id)
}
