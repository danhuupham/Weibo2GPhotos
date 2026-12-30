//! Settings page descriptors, sidebar sizing, and shared widget helpers.

use crate::SettingsPane;
use crate::credentials::Service;
use crate::search::SectionExt;
use crate::view::FORM_WIDTH;
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClickEvent, Context, Div, ElementId, Entity, IntoElement, ListState, Pixels,
    Window, div, point, px, size,
};
use gpui_component::button::Button;
use gpui_component::setting::{SettingGroup, SettingItem, SettingPage, Settings};
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme, Disableable, IconName};
use std::rc::Rc;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, MotionOffset, RailSlots};
use w2g_studio_core::preferences::Style;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::paint_scope;

impl SettingsPane {
    pub(crate) fn custom_item(
        &self,
        section: Section,
        id: impl Into<gpui::ElementId>,
        render: impl Fn(&Self, &mut Window, &mut Context<'_, Self>) -> Div + 'static,
        cx: &Context<'_, Self>,
    ) -> SettingItem {
        let id = id.into();
        let reveal = id.clone();
        let owner = cx.entity();
        let settings = self.settings.clone();
        let slide = self.section_slide;
        SettingItem::render(move |_, window, cx| {
            let _palette = paint_scope(cx);
            let settings = settings.clone();
            let id = reveal.clone();
            let item = owner
                .update(cx, |this, cx| render(this, window, cx))
                .opacity(slide.opacity)
                .on_children_prepainted(move |_, window, cx| {
                    // GPUI 0.3's List retries autoscroll in the same frame,
                    // duplicating accessibility nodes. Let Kit reveal the field.
                    let Some(target) = window.take_autoscroll() else {
                        return;
                    };
                    let viewport = window.content_mask().bounds;
                    if target.top() < viewport.top() || target.bottom() > viewport.bottom() {
                        let settings = settings.clone();
                        let id = id.clone();
                        window.defer(cx, move |_, cx| {
                            settings.update(cx, |state, cx| state.reveal_item(id, cx));
                        });
                    }
                });
            MotionOffset::new(item, slide.offset)
        })
        .id(id)
        .keywords(section.keywords())
    }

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
            Section::Library(group) => self.library.iter().any(|d| d.group == group && d.dirty),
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
        .header_style(&gpui::StyleRefinement::default().font_weight(gpui::FontWeight::SEMIBOLD))
        .title_suffix(move |_, _| {
            visible.set(Some(section));
            gpui::Empty
        });
        let group = SettingGroup::new().max_w(FORM_WIDTH);
        let preview = tr("Preview changes throughout Studio. Apply to keep them on this computer.");
        let custom =
            |id: &'static str, render: fn(&Self, &mut Window, &mut Context<'_, Self>) -> Div| {
                self.custom_item(section, id, render, cx)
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
                    SettingGroup::new()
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
                        .item(custom("schedule-actions", Self::schedule_feedback)),
                ),
            Section::Appearance => page
                .icon(IconName::Palette)
                .description(preview)
                .group(self.appearance(modal_inert, cx)),
            Section::Library(group) => self.library_page(page, group, cx),
            Section::Storage => page
                .icon(IconName::HardDrive)
                .description(tr("Library database, configuration file and diagnostics."))
                .group(
                    group
                        .item(custom("diagnostics", Self::storage_diagnostics))
                        .item(custom("studio-updates", Self::studio_updates)),
                ),
        }
    }
}

pub(super) const SETTINGS_ID: &str = "studio-settings";
const SETTINGS_SIDEBAR_DEFAULT_WIDTH: gpui::Pixels = px(250.);
const SETTINGS_SIDEBAR_MIN_WIDTH: gpui::Pixels = px(160.);
const SETTINGS_SIDEBAR_MAX_WIDTH: gpui::Pixels = px(360.);
const RESIZABLE_PANEL_MIN_SIZE: gpui::Pixels = px(100.);

/// Resolve the exact laid-out width of Kit `Settings`'s sidebar panel from
/// `h_resizable(SETTINGS_ID)`'s live `ResizableState`, independent of whether
/// any setting pages match the current search query.
pub(super) fn settings_sidebar_width(
    sizes: &[gpui::Pixels],
    container_width: gpui::Pixels,
) -> gpui::Pixels {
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

fn with_settings_panels<T>(window: &mut Window, read: impl FnOnce(&mut Window) -> T) -> T {
    window.with_id(std::any::type_name::<Settings>(), |window| {
        window.with_id(
            std::any::type_name::<gpui_component::resizable::ResizablePanelGroup>(),
            read,
        )
    })
}

pub(super) fn settings_resizable_state(
    window: &mut Window,
    cx: &mut App,
) -> Entity<gpui_component::resizable::ResizableState> {
    with_settings_panels(window, |window| {
        window.use_keyed_state(SETTINGS_ID, cx, |_, _| Default::default())
    })
}

/// Kit 1.2 builds the menu privately, with a single flat list item. Follow
/// its measured, scrolled origin rather than overlaying another interactive menu.
pub(super) fn record_sidebar_item(
    slots: &RailSlots,
    bounds: Bounds<Pixels>,
    page: Section,
    query: gpui::SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_component::resizable::ResizablePanel;
    // Same component stack as settings_resizable_state, through the first panel.
    const SIDEBAR: &str =
        "gpui_component::sidebar::Sidebar<gpui_component::setting::settings::SidebarSection>";
    let list = with_settings_panels(window, |window| {
        window.with_id(SETTINGS_ID, |window| {
            window.with_id(std::any::type_name::<ResizablePanel>(), |window| {
                window.with_id(("resizable-panel", 0usize), |window| {
                    window.with_id(SIDEBAR, |window| {
                        window.use_keyed_state("settings-sidebar-list-state", cx, |_, _| {
                            ListState::new(0, gpui::ListAlignment::Top, Default::default())
                        })
                    })
                })
            })
        })
    });
    let list = list.read(cx);
    let Some(menu) = list.bounds_for_item(0) else {
        return;
    };
    let ix = page.index().page_ix;
    let query = query.trim().to_lowercase();
    // Only Appearance has item titles and descriptions. Count custom (keyword-only)
    // pages from the opposite end so Kit's measured menu accounts for every match.
    let from_bottom = ix > Section::Appearance.index().page_ix;
    let siblings = if from_bottom {
        &Section::ALL[ix + 1..]
    } else {
        &Section::ALL[..ix]
    };
    let distance = siblings
        .iter()
        .filter(|section| {
            query.is_empty()
                || section
                    .keywords()
                    .iter()
                    .any(|key| key.to_lowercase().contains(&query))
        })
        .count();
    // Sidebar's pt_3/pb_3, SidebarMenu's gap_2 and SidebarMenuItem's h_7.
    let rem = window.rem_size();
    let inset = rem * (0.75 + distance as f32 * 2.25);
    let mut row = menu;
    row.size.height = rem * 1.75;
    row.origin.y = if from_bottom {
        menu.bottom() - inset - row.size.height
    } else {
        menu.top() + inset
    };
    let viewport = list.viewport_bounds();
    if viewport.intersects(&row) {
        // Align to the sidebar edge, but clip vertically to the scrolled list.
        slots.record_container(Bounds::new(
            point(bounds.left(), viewport.top()),
            size(bounds.size.width, viewport.size.height),
        ));
        slots.record_item(ix, row);
    }
}

/// Removed commands and stale messages never linger in the accessibility tree.
pub(crate) fn feedback(
    id: impl Into<motion::TransitionId>,
    child: Option<Div>,
    window: &mut Window,
    cx: &mut App,
) -> Option<MotionOffset> {
    let child = child?;
    let sample = motion::enter_slide_fade(
        id,
        point(Default::default(), -window.rem_size() * 0.25),
        motion::fast_enter_transition(cx),
        window,
        cx,
    );
    Some(MotionOffset::new(
        child.opacity(sample.opacity),
        sample.offset,
    ))
}

pub(crate) fn signin_body(
    phase: &'static str,
    generation: Option<u64>,
    body: gpui::Stateful<Div>,
    window: &mut Window,
    cx: &mut App,
) -> MotionOffset {
    let sample = generation.map_or_else(Default::default, |generation| {
        motion::enter_slide_fade(
            ElementId::from((phase, generation)),
            point(Default::default(), window.rem_size() * 0.25),
            motion::fast_enter_transition(cx),
            window,
            cx,
        )
    });
    MotionOffset::new(body.opacity(sample.opacity), sample.offset)
}

pub(crate) fn title(text: &str) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(text.to_owned()))
        .role(gpui::Role::Heading)
        .text_base()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.to_owned())
}

// One animation/announcement for a related group of placeholder lines.
pub(crate) fn pending_line(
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

pub(crate) fn note(text: impl IntoElement, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

pub(crate) fn warning(text: impl IntoElement, cx: &App) -> Div {
    note(text, cx).text_color(cx.theme().warning)
}

pub(crate) fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .label(label)
        .disabled(!enabled)
        .on_click(on_click)
}
