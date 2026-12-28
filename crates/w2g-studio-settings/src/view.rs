mod accounts;
mod diagnostics;
mod general;
pub(super) mod schedule;
mod widgets;

pub(super) use widgets::{button, note, pending_line, title, warning};

use crate::SettingsPane;
use crate::search::SectionExt;
use gpui::prelude::*;
use gpui::{Context, IntoElement, Render, Window, div};
use gpui_component::live_region::LiveRegion;
use gpui_component::setting::Settings;
use gpui_component::{ActiveTheme, IconName, h_flex, v_flex};
use std::rc::Rc;
use w2g_studio_core::input::{inert_text_mirror, modal_open};
use w2g_studio_core::locale::tr;
use w2g_studio_core::preferences::Style;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::paint_scope;
use widgets::{SETTINGS_ID, settings_resizable_state, settings_sidebar_width};

impl SettingsPane {
    pub fn open_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.settings.update(cx, |state, cx| {
            state.set_query("", window, cx);
            state.set_selected_index(section.index(), cx);
        });
    }
}

impl Render for SettingsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let modal_inert = modal_open(window, cx);
        let style = Style::current(cx);
        self.pickers.sync(&style, window, cx);
        self.sync_cleanup_mode_picker(&style, window, cx);
        // Kit keeps its last selection for an empty search. Only a rendered
        // page header can enable Save or clear the no-results announcement.
        let visible = Rc::clone(&self.visible_page);
        visible.set(None);
        // While a modal is open, omit Kit's live search Input via searchable(false)
        // so SettingsState's search_input keeps its text, selection, scroll, and undo
        // stack untouched while exposing zero SetValue/Focus actions, offset the
        // sidebar by the exact header height (pt_3() + h_8() = 2.75rem), and clear
        // Sidebar's h_full() so ResizablePanel stretches it to viewport - 2.75rem.
        let mut sidebar_style = gpui::StyleRefinement::default();
        if modal_inert {
            sidebar_style.margin.top = Some(gpui::rems(2.75).into());
            sidebar_style.size.height = Some(gpui::Length::Auto);
        }
        let settings = Settings::new(SETTINGS_ID)
            .state(&self.settings)
            .searchable(!modal_inert)
            .sidebar_style(&sidebar_style)
            .pages(Section::ALL.map(|section| self.page(section, &style, modal_inert, cx)));
        v_flex()
            .debug_selector(|| "settings-workspace".into())
            .size_full()
            .child(
                div()
                    .relative()
                    .overflow_hidden()
                    .flex_1()
                    .min_h_0()
                    .debug_selector(|| "settings-form-viewport".into())
                    .child(settings)
                    .when(modal_inert, |viewport| {
                        let query = self.settings.read(cx).query(cx);
                        let placeholder = gpui_component::_rust_i18n_translate(
                            &gpui_component::locale(),
                            "Settings.search_placeholder",
                        );
                        // Reads the exact keyed ResizableState that Kit's
                        // `Settings -> h_resizable(SETTINGS_ID)` uses (matching
                        // GPUI's stateless-component type_name stack), after
                        // `settings` has prepainted its panels.
                        viewport.child(
                            gpui::container_query(move |size, window, cx| {
                                let resizable = settings_resizable_state(window, cx);
                                let width =
                                    settings_sidebar_width(resizable.read(cx).sizes(), size.width);
                                div()
                                    .debug_selector(|| "settings-search-mirror".into())
                                    .w(width)
                                    .h_full()
                                    .pt_3()
                                    .px_3()
                                    .bg(cx.theme().tokens.sidebar)
                                    .child(inert_text_mirror(
                                        query.as_ref(),
                                        placeholder.as_ref(),
                                        false,
                                        false,
                                        gpui_component::Size::Medium,
                                        Some(IconName::Search),
                                        cx,
                                    ))
                            })
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(gpui::rems(2.75)),
                        )
                    })
                    .child(
                        gpui::container_query(move |_, _, _| {
                            // Kit draws the empty state as plain text outside the accessibility tree.
                            let status = if visible.get().is_none() {
                                gpui_component::_rust_i18n_translate(
                                    &gpui_component::locale(),
                                    "Settings.no_results",
                                )
                                .into_owned()
                            } else {
                                String::new()
                            };
                            LiveRegion::new("settings-search-status", status)
                                .size_0()
                                .overflow_hidden()
                        })
                        .absolute()
                        .size_0(),
                    ),
            )
            .when(self.previewing(), |pane| {
                pane.child(
                    h_flex()
                        .flex_none()
                        .flex_wrap()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().sidebar)
                        .gap_2()
                        .p_3()
                        .child(
                            button(
                                "apply-style",
                                tr("Apply appearance and language"),
                                true,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_style(Style::current(cx), cx);
                                }),
                            )
                            .map(w2g_studio_core::theme::save_shortcut)
                            .debug_selector(|| "apply-style".into()),
                        )
                        .child(
                            button(
                                "cancel-style",
                                tr("Cancel preview"),
                                true,
                                cx.listener(|this, _, _, cx| this.cancel_style(cx)),
                            )
                            .debug_selector(|| "cancel-style".into()),
                        ),
                )
            })
    }
}
