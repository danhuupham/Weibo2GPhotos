mod accounts;
mod diagnostics;
mod general;
pub(super) mod schedule;
mod updates;
mod widgets;

pub(super) use updates::UpdateState;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(crate) use updates::restart::UpdateFixture;

pub(super) use widgets::{button, feedback, note, pending_line, signin_body, title, warning};

use crate::SettingsPane;
use crate::search::SectionExt;
use gpui::prelude::*;
use gpui::{Context, Div, ElementId, IntoElement, Render, Window, div, point};
use gpui_component::live_region::LiveRegion;
use gpui_component::setting::Settings;
use gpui_component::{ActiveTheme, IconName, h_flex, v_flex};
use std::rc::Rc;
use w2g_studio_core::input::{inert_text_mirror, modal_open};
use w2g_studio_core::motion;
use w2g_studio_core::preferences::Style;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::{paint_scope, rail_surface};
use widgets::{SETTINGS_ID, settings_resizable_state, settings_sidebar_width};

pub(crate) const FORM_WIDTH: gpui::Rems = gpui::rems(48.);

impl SettingsPane {
    /// Retained controls from a previously displayed Settings page must not
    /// authorize any action while a different workspace is active.
    pub fn leave_workspace(&self) {
        self.updates.cancel_preparation();
        self.visible_page.set(None);
    }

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

    fn draft_footer(&self, inert: bool, cx: &Context<'_, Self>) -> Option<Div> {
        let state = self.settings.read(cx);
        let section = *Section::ALL.get(state.selected_index().page_ix)?;
        let actions = match section {
            Section::General if cfg!(windows) => self.general_actions(inert, cx),
            Section::Schedule => self.schedule_actions(inert, cx),
            Section::Assistant if !self.runtime.is_demo() => self.workflow_actions(inert, cx),
            Section::Library(group) => {
                let draft = self.library.iter().find(|d| d.group == group)?;
                self.library_actions(draft, inert, cx)
            }
            _ => return None,
        };
        // These pages contain only custom items, all sharing the page's search terms.
        // Kit retains the last selected index even when a search hides every item.
        let query = state.query(cx).trim().to_lowercase();
        if !query.is_empty()
            && !section
                .keywords()
                .iter()
                .any(|key| key.to_lowercase().contains(&query))
        {
            return None;
        }
        let visible = Rc::clone(&self.visible_page);
        Some(
            div()
                .flex_none()
                .h_12()
                .child(gpui::container_query(move |size, window, cx| {
                    // Kit may switch pages during layout. Never present another draft's commands.
                    if visible.get() != Some(section) {
                        return div();
                    }
                    let panels = settings_resizable_state(window, cx);
                    let sidebar = settings_sidebar_width(panels.read(cx).sizes(), size.width);
                    h_flex()
                        .size_full()
                        .child(div().w(sidebar).min_w_0())
                        .child(
                            h_flex()
                                .flex_1()
                                .h_full()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .child(actions.flex_none().px_4()),
                        )
                })),
        )
    }
}

impl Render for SettingsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let modal_inert = modal_open(window, cx);
        let style = Style::current(cx);
        self.pickers.sync(&style, window, cx);
        self.library_pickers.sync(
            &self.library,
            &self.devices,
            style.language.resolved(),
            window,
            cx,
        );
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
        let mut sidebar_style = gpui::StyleRefinement::default().bg(rail_surface(cx));
        if modal_inert {
            sidebar_style.margin.top = Some(gpui::rems(2.75).into());
            sidebar_style.size.height = Some(gpui::Length::Auto);
        }
        if self.section_epoch != 0 && self.section_direction != 0 {
            let dy =
                window.rem_size() * motion::SUBTAB_SLIDE_REM * f32::from(self.section_direction);
            self.section_slide = motion::enter_slide_fade(
                ElementId::from(("settings-section", self.section_epoch)),
                point(Default::default(), dy),
                motion::fast_enter_transition(cx),
                window,
                cx,
            );
            if self.section_slide.settled {
                self.section_direction = 0;
            }
        }
        let draft_footer = self.draft_footer(modal_inert, cx);
        let preview = self.preview_actions(modal_inert, draft_footer.is_none(), window, cx);
        // Keep the full-height sidebar beside both 3rem action rows. GPUI 0.3's
        // List repeats accessibility nodes when End has to reveal a clipped row.
        if !modal_inert {
            let rows = u8::from(draft_footer.is_some()) + u8::from(preview.is_some());
            sidebar_style.size.height = Some(gpui::Length::Auto);
            sidebar_style.margin.bottom = Some(gpui::rems(-3. * f32::from(rows)).into());
        }
        let settings = Settings::new(SETTINGS_ID)
            .state(&self.settings)
            .searchable(!modal_inert)
            .sidebar_style(&sidebar_style);
        // Keep one native sidebar menu: separate virtualized Kit sections can
        // publish duplicate accessibility IDs when End reveals a clipped row
        // on a short window. Category prefixes keep related leaf routes clear.
        let settings = settings.pages(
            Section::ALL
                .into_iter()
                .map(|section| self.page(section, &style, modal_inert, cx)),
        );
        v_flex()
            .debug_selector(|| "settings-workspace".into())
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .relative()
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
                                    .bg(rail_surface(cx))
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
            .children(draft_footer)
            .children(preview)
    }
}
