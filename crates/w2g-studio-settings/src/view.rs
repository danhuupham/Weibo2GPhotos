mod accounts;
mod diagnostics;
mod general;
pub(super) mod schedule;

use crate::SettingsPane;
use crate::credentials::Service;
use crate::search::SectionExt;
use gpui::prelude::*;
use gpui::{App, ClickEvent, Context, Div, Entity, IntoElement, Render, Window, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::live_region::LiveRegion;
use gpui_component::setting::{SettingGroup, SettingItem, SettingPage, Settings};
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme, Disableable, IconName, h_flex, v_flex};
use std::rc::Rc;
use w2g_studio_core::input::{inert_text_mirror, modal_open};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::preferences::Style;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::paint_scope;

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

impl SettingsPane {
    pub(super) fn page(
        &self,
        section: Section,
        style: &Style,
        modal_inert: bool,
        cx: &Context<'_, Self>,
    ) -> SettingPage {
        let dirty = match section {
            Section::General => self.general_dirty(),
            Section::Connections => self.credentials.as_ref().is_some_and(|form| form.dirty),
            Section::Appearance => self
                .original
                .as_ref()
                .is_some_and(|original| section.style_changes(original, style).is_some()),
            Section::Schedule => self.schedule_dirty,
            Section::Storage => false,
        };
        let label = section.label();
        let visible = Rc::clone(&self.visible_page);
        let page = SettingPage::new(if dirty {
            // The sidebar can truncate the trailing status at large text sizes.
            format!("• {}", message("{} · Unsaved changes", &[&label]))
        } else {
            label.to_owned()
        })
        .title_suffix(move |_, _| {
            visible.set(Some(section));
            gpui::Empty
        });
        let group = SettingGroup::new();
        let preview = tr("Preview changes throughout Studio. Apply to keep them on this computer.");
        let custom =
            |id: &'static str, render: fn(&Self, &mut Window, &mut Context<'_, Self>) -> Div| {
                let owner = cx.entity();
                let settings = self.settings.clone();
                SettingItem::render(move |_, window, cx| {
                    let _palette = paint_scope(cx);
                    let settings = settings.clone();
                    owner
                        .update(cx, |this, cx| render(this, window, cx))
                        .on_children_prepainted(move |_, window, cx| {
                            // GPUI 0.3's List retries autoscroll in the same frame,
                            // duplicating accessibility nodes. Let Kit reveal the field.
                            let Some(target) = window.take_autoscroll() else {
                                return;
                            };
                            let viewport = window.content_mask().bounds;
                            if target.top() < viewport.top() || target.bottom() > viewport.bottom()
                            {
                                let settings = settings.clone();
                                window.defer(cx, move |_, cx| {
                                    settings.update(cx, |state, cx| state.reveal_item(id, cx));
                                });
                            }
                        })
                })
                .id(id)
                .keywords(section.keywords())
            };
        match section {
            Section::General => page
                .icon(IconName::Settings)
                .description(tr(
                    "Choose how Studio starts and behaves when its window closes.",
                ))
                .group(
                    (if cfg!(windows) {
                        group.title(tr("Startup and window"))
                    } else {
                        group
                    })
                    .item(custom("general", |pane, window, cx| {
                        pane.general(window, cx)
                    })),
                ),
            Section::Connections => page
                .icon(IconName::Network)
                .description(self.account_description())
                .group(
                    group
                        .item(custom("weibo", |pane, window, cx| {
                            pane.connection(Service::Weibo, window, cx)
                        }))
                        .item(custom("google", |pane, window, cx| {
                            pane.connection(Service::GooglePhotos, window, cx)
                        })),
                ),
            Section::Schedule => page
                .icon(IconName::Calendar)
                .description(tr(
                    "Choose when Studio checks your feed, syncs photos and runs cleanup.",
                ))
                .group(
                    group
                        .item(custom("watch", Self::watch_settings))
                        .item(custom("sync", |pane, window, cx| {
                            pane.schedule_rule(None, window, cx)
                        }))
                        .item(custom("cleanup", Self::cleanup))
                        .item(custom("schedule-actions", |pane, _, cx| {
                            pane.schedule_actions(cx)
                        })),
                ),
            Section::Appearance => page
                .icon(IconName::Palette)
                .description(preview)
                .group(self.appearance(modal_inert, cx)),
            Section::Storage => page
                .icon(IconName::HardDrive)
                .description(tr("Local database, configuration file and diagnostics."))
                .group(group.item(custom("diagnostics", |pane, _, cx| {
                    pane.storage_diagnostics(cx)
                }))),
        }
    }
}

const SETTINGS_ID: &str = "studio-settings";
const SETTINGS_SIDEBAR_DEFAULT_WIDTH: gpui::Pixels = px(250.);
const SETTINGS_SIDEBAR_MIN_WIDTH: gpui::Pixels = px(160.);
const SETTINGS_SIDEBAR_MAX_WIDTH: gpui::Pixels = px(360.);
const RESIZABLE_PANEL_MIN_SIZE: gpui::Pixels = px(100.);

/// Resolve the exact laid-out width of Kit `Settings`'s sidebar panel from
/// `h_resizable(SETTINGS_ID)`'s live `ResizableState`, independent of whether
/// any setting pages match the current search query.
fn settings_sidebar_width(sizes: &[gpui::Pixels], container_width: gpui::Pixels) -> gpui::Pixels {
    let [raw_sidebar, raw_content, ..] = sizes else {
        return SETTINGS_SIDEBAR_DEFAULT_WIDTH
            .min((container_width - RESIZABLE_PANEL_MIN_SIZE).max(SETTINGS_SIDEBAR_MIN_WIDTH));
    };
    if *raw_sidebar == RESIZABLE_PANEL_MIN_SIZE
        && *raw_content == RESIZABLE_PANEL_MIN_SIZE
        && container_width > RESIZABLE_PANEL_MIN_SIZE * 2.
    {
        return SETTINGS_SIDEBAR_DEFAULT_WIDTH;
    }
    let basis0 = (*raw_sidebar).clamp(SETTINGS_SIDEBAR_MIN_WIDTH, SETTINGS_SIDEBAR_MAX_WIDTH);
    let basis1 = (*raw_content).max(RESIZABLE_PANEL_MIN_SIZE);
    if basis0 + basis1 > container_width {
        (container_width - basis1).clamp(SETTINGS_SIDEBAR_MIN_WIDTH, basis0)
    } else {
        basis0
    }
}

fn settings_resizable_state(
    window: &mut Window,
    cx: &mut App,
) -> Entity<gpui_component::resizable::ResizableState> {
    window.with_id(std::any::type_name::<Settings>(), |window| {
        window.with_id(
            std::any::type_name::<gpui_component::resizable::ResizablePanelGroup>(),
            |window| {
                window.use_keyed_state(SETTINGS_ID, cx, |_, _| {
                    gpui_component::resizable::ResizableState::default()
                })
            },
        )
    })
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
                            .primary()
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

pub(super) fn title(text: &str) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(text.to_owned()))
        .role(gpui::Role::Heading)
        .text_base()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.to_owned())
}

// One animation/announcement for a related group of placeholder lines.
pub(super) fn pending_line(
    id: &'static str,
    width: f32,
    announcement: Option<&str>,
    cx: &App,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .w(px(width))
        .max_w_full()
        .h_5()
        .flex_none()
        .flex()
        .items_center()
        .when_some(announcement, |line, label| {
            line.role(gpui::Role::Status).aria_label(label.to_owned())
        })
        .when_else(
            announcement.is_some(),
            |line| line.child(Skeleton::new().h_3().rounded_sm()),
            |line| line.child(div().w_full().h_3().rounded_sm().bg(cx.theme().skeleton)),
        )
}

pub(super) fn note(text: impl IntoElement, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

pub(super) fn warning(text: impl IntoElement, cx: &App) -> Div {
    note(text, cx).text_color(cx.theme().warning)
}

pub(super) fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .label(label)
        .outline()
        .disabled(!enabled)
        .on_click(on_click)
}
