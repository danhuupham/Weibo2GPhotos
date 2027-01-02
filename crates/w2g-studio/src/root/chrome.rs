use super::StudioRoot;
use super::events::refresh_in;
use gpui::prelude::*;
use gpui::{AnyView, App, Context, ElementId, Pixels, Render, Role, Window, div, point, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::kbd::Kbd;
use gpui_component::sidebar::{Sidebar, SidebarItem, SidebarMenu, SidebarMenuItem};
use gpui_component::tab::{Tab, TabBar};
use gpui_component::toolbar::{Toolbar, ToolbarGroup};
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Collapsible, Disableable as _, Icon, IconName, Sizable as _, h_flex,
};
use std::sync::Arc;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::assets::W2G_LOGO_PNG;
use w2g_studio_core::input::{
    COMPACT_RAIL_BREAKPOINT, STUDIO_HEADER_HEIGHT_REM, STUDIO_RAIL_WIDTH, content_viewport,
    modal_open,
};
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion::{HoverIcon, HoverIconExt as _, LiveIndicator};
use w2g_studio_core::route::{
    ALBUM_TABS, AlbumsTab, DashboardTab, FocusNext, FocusPrev, HistoryTab, IssuesTab, PhotosTab,
    RefreshStudio, SaveWorkspace, SettingsSection, SettingsTab, StudioRoute, ToggleActivity,
    ToggleLauncher, Workspace,
};
use w2g_studio_core::theme::paint_scope;
use w2g_studio_core::{icons, motion, theme};
use w2g_studio_monitor::dashboard;
use w2g_studio_monitor::dashboard::DashboardPane;
use w2g_studio_settings::SettingsPane;

pub(super) struct LivePulseBadge;

impl Render for LivePulseBadge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        LiveIndicator::Working.dot("toolbar-live-pulse", cx)
    }
}

// Kit omits item suffixes in the compact rail. Bind hover to the actual row in
// both layouts; Kit still owns selection, clicks and the shared keyboard path.
#[derive(Clone)]
struct RailEntry {
    item: SidebarMenuItem,
    ix: usize,
    active: bool,
}

impl Collapsible for RailEntry {
    fn collapsed(mut self, collapsed: bool) -> Self {
        self.item = self.item.collapsed(collapsed);
        self
    }

    fn is_collapsed(&self) -> bool {
        self.item.is_collapsed()
    }
}

impl SidebarItem for RailEntry {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let compact = self.is_collapsed();
        let page = Workspace::MAIN[self.ix];
        let number = self.ix + 1;
        let row_height = if compact { 2. } else { 2.5 };
        let row_gap = 0.5;
        let (icon, hover) = HoverIcon::from(page.icon()).bind(page.label(), window, cx);
        let icon = icon
            .when_else(compact, Styled::size_4, Styled::size_5)
            .when(!self.active, |icon| {
                icon.text_color(theme::muted_on_tint(cx))
            });
        let item = self
            .item
            .icon(icon)
            .min_h(gpui::rems(row_height))
            .when_else(compact, Styled::px_1, |item| item.px_2p5().gap_x_3());
        let menu = SidebarMenu::new().collapsed(compact).child(item);
        let row = div()
            .id("rail-entry")
            .debug_selector(move || format!("kbd:{number}"))
            .on_hover(hover)
            .when(!compact, |row| {
                row.tooltip(move |window, cx| {
                    Tooltip::element(move |_, _| {
                        theme::shortcut_hint(format!("Alt+{number}"), tr(page.label()))
                    })
                    .build(window, cx)
                })
            })
            .child(menu.render(id, window, cx));
        let group = div().flex().flex_col();
        match page {
            Workspace::Dashboard => group,
            Workspace::Issues => group
                .mt_3()
                .pt_3()
                .border_t_1()
                .border_color(cx.theme().sidebar_border),
            Workspace::Settings => {
                // Allocate the surplus to Settings while keeping short rails scrollable.
                let insets = if compact { 2.5 } else { 1.5 };
                let above =
                    STUDIO_HEADER_HEIGHT_REM + insets + 5. * row_height + 3. * row_gap + 1.5;
                group
                    .min_h(
                        (content_viewport(window).height - window.rem_size() * above - px(1.))
                            .max(window.rem_size() * (row_height + row_gap)),
                    )
                    .justify_end()
            }
            _ => group.pt(gpui::rems(row_gap)),
        }
        .child(row)
    }
}

// Exercise the real caption widths and toolbar padding on a TestPlatform,
// including non-Windows hosts. This changes no native window behavior.
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
struct TestWindowsCaptionGeometry;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
impl gpui::Global for TestWindowsCaptionGeometry {}

const TOOLBAR_PADDING_REM: f32 = 1.25;
const CAPTION_PADDING_REM: f32 = 0.75;
const CAPTION_BUTTON_WIDTH_REM: f32 = 2.75;

fn has_caption_geometry(cx: &App) -> bool {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    if cx.try_global::<TestWindowsCaptionGeometry>().is_some() {
        return true;
    }
    let _ = cx;
    cfg!(windows)
}

impl StudioRoot {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub fn simulate_windows_caption_geometry(cx: &mut App) {
        cx.set_global(TestWindowsCaptionGeometry);
    }

    fn scaled_logo(&mut self, window: &mut Window, cx: &mut App) -> Arc<gpui::RenderImage> {
        let target_px = logo_target_px(window.rem_size(), window.scale_factor());
        if let Some((cached_px, image)) = &self.logo
            && *cached_px == target_px
        {
            return Arc::clone(image);
        }
        let image = render_scaled_logo(target_px);
        if let Some((_, previous)) = self.logo.replace((target_px, Arc::clone(&image))) {
            cx.drop_image(previous, Some(window));
        }
        image
    }

    fn rail_brand(logo: Arc<gpui::RenderImage>, compact: bool, cx: &App) -> gpui::Div {
        h_flex()
            .debug_selector(|| "studio-brand".into())
            .when(cfg!(windows), |bar| {
                bar.window_control_area(gpui::WindowControlArea::Drag)
            })
            .flex_none()
            .h(gpui::rems(STUDIO_HEADER_HEIGHT_REM))
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .text_color(cx.theme().sidebar_foreground)
            .gap_1p5()
            .when_else(compact, Styled::justify_center, Styled::pl_4)
            .child(gpui::img(logo).size_8().flex_none())
            .when(!compact, |row| {
                row.child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .child("Weibo2GPhotos"),
                )
            })
    }

    fn render_rail(&self, compact: bool, cx: &Context<'_, Self>) -> Sidebar<RailEntry> {
        let entries = Workspace::MAIN.into_iter().enumerate().map(|(ix, page)| {
            let label = tr(page.label());
            let active = page == self.page.tab();
            // Kit uses the item text as the collapsed icon's tooltip.
            let title = if compact {
                format!("{label}  Alt+{}", ix + 1).into()
            } else {
                gpui::SharedString::from(label)
            };
            let item = SidebarMenuItem::new(title)
                .id(page.label())
                .accessibility_label(label)
                .when(active, |item| {
                    item.label_style(
                        gpui::StyleRefinement::default().font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                })
                .active(active)
                .on_click(cx.listener(move |root, _, window, cx| {
                    root.navigate(StudioRoute::Workspace(page), window, cx);
                }));
            RailEntry { item, ix, active }
        });
        Sidebar::new("studio-navigation")
            .bg(theme::rail_surface(cx))
            .border_0()
            // Snap to the same width the gallery uses, without Kit's animated pixel wrapper.
            .when_else(
                compact,
                |rail| rail.w_auto().collapsed(true),
                |rail| rail.w(px(STUDIO_RAIL_WIDTH)).collapsible(false),
            )
            .children(entries)
    }

    fn launcher_button(&self, compact: bool, cx: &Context<'_, Self>) -> Button {
        let launcher_hint = if cfg!(target_os = "macos") {
            "Cmd+K"
        } else {
            "Ctrl+K"
        };
        Button::new("open-studio-launcher")
            .debug_selector(|| "studio-search".into())
            .secondary()
            .bg(theme::segmented_track_surface(cx))
            .text_color(theme::muted_on_tint(cx))
            .flex_1()
            .when(!compact, Styled::px_4)
            .min_w(gpui::rems(if compact { 7. } else { 12. }))
            .max_w(gpui::rems(32.))
            .track_focus(&self.launcher_button_focus)
            .accessibility_label(tr("Quick launcher"))
            .icon_tooltip(tr("Quick launcher"))
            .child(div().flex_1().min_w_0().truncate().child(if compact {
                tr("Search Studio…")
            } else {
                tr("Search albums and commands…")
            }))
            .child(Kbd::label(launcher_hint).outline())
            .on_click(cx.listener(|studio, _, window, cx| {
                studio.toggle_launcher(window, cx);
            }))
    }

    fn render_toolbar(
        &self,
        compact: bool,
        narrow: bool,
        fullscreen_recovery: Option<(bool, bool)>,
        cx: &Context<'_, Self>,
    ) -> gpui::Div {
        let captions = has_caption_geometry(cx);
        let app = self.dashboard.read(cx).app.as_ref();
        let library_locked = app.is_some_and(|app| app.external_lock_holder.is_some());
        let refresh_hint = if cfg!(target_os = "macos") {
            "Cmd+R"
        } else {
            "Ctrl+R"
        };
        let (appearance, theme_label) = theme::toggle_action(cx);
        let divider = |cx: &Context<'_, Self>| {
            div()
                .w(px(1.))
                .h_5()
                .mx_0p5()
                .flex_none()
                .bg(cx.theme().border)
        };
        let active_job_running =
            app.is_some_and(|app| app.active_job.is_some() || app.maintenance_job.is_some());
        let indicator = active_job_running
            .then_some(LiveIndicator::Working)
            .or_else(|| app.and_then(LiveIndicator::watch));
        let compact_actions =
            compact && (self.page.tab() == Workspace::Albums || active_job_running);
        let heading_area = h_flex()
            .flex_none()
            .min_w(gpui::rems(8.))
            .when_else(compact_actions, Styled::gap_1, Styled::gap_3)
            .child(
                div()
                    .id("workspace-heading")
                    .debug_selector(|| "workspace-heading".into())
                    .role(Role::Heading)
                    .text_xl()
                    .line_height(gpui::relative(1.25))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr(self.page.tab().label())),
            )
            .when(self.page.tab() == Workspace::Albums, |row| {
                row.child(
                    div()
                        .occlude()
                        .child(self.render_album_navigation(compact, cx)),
                )
            });
        let toolbar = div()
            .debug_selector(|| "studio-toolbar".into())
            .when(!narrow, |bar| bar.h(gpui::rems(STUDIO_HEADER_HEIGHT_REM)))
            .relative()
            .flex()
            .items_stretch()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // Only the heading and unoccupied space should return HTCAPTION.
                    .when(cfg!(windows), |bar| {
                        bar.window_control_area(gpui::WindowControlArea::Drag)
                    })
                    .child(
                        Toolbar::new("studio-action-bar")
                            .px(gpui::rems(TOOLBAR_PADDING_REM))
                            .when(captions, |bar| bar.pr(gpui::rems(CAPTION_PADDING_REM)))
                            .min_h_0()
                            .py_1()
                            .w_full()
                            .when_else(narrow, Styled::flex_wrap, |bar| bar.h_full().flex_nowrap())
                            .justify_between()
                            .when_else(compact_actions, Styled::gap_1, Styled::gap_2)
                            .content(heading_area)
                            .content(
                                self.launcher_button(compact, cx)
                                    .occlude()
                                    .hover_icon(IconName::Search),
                            )
                            .child(
                                ToolbarGroup::new("studio-workspace-actions")
                                    .flex_none()
                                    .when_else(compact_actions, Styled::gap_1, Styled::gap_1p5)
                                    .when_some(fullscreen_recovery, |group, (waiting, unconfirmed)| {
                                        let epoch = self.workspace_epoch;
                                        if waiting && unconfirmed {
                                            // An unacknowledged toggle cannot safely be repeated.
                                            // Explicit Quit uses the normal native runtime shutdown,
                                            // never close-to-tray or an automatic forced exit.
                                            let blocked = self.has_unsaved_form(cx) || self.runtime.tray_snapshot().any_job_active;
                                            let reason = if blocked {
                                                tr("Finish active work and save changes before quitting.")
                                            } else {
                                                tr("Fullscreen change not confirmed")
                                            };
                                            group.content(
                                                Button::new("studio-quit-fullscreen-recovery")
                                                    .ghost()
                                                    .occlude()
                                                    .label(tr("Quit Studio"))
                                                    .accessibility_label(tr("Quit Studio"))
                                                    .icon_tooltip(reason)
                                                    .debug_selector(|| "studio-quit-fullscreen-recovery".into())
                                                    .disabled(blocked)
                                                    .on_click(cx.listener(move |root, _, window, cx| {
                                                        if root.workspace_epoch == epoch
                                                            && window.is_fullscreen()
                                                            && !modal_open(window, cx)
                                                            && root.photos.as_ref().is_some_and(|pane| {
                                                                let pane = pane.read(cx);
                                                                pane.waiting_to_exit_fullscreen(window) && pane.fullscreen_change_unconfirmed()
                                                            })
                                                            && !root.runtime.tray_snapshot().any_job_active
                                                            && !root.has_unsaved_form(cx)
                                                            && root.request_window_close(window, cx)
                                                        {
                                                            root.runtime.request_quit();
                                                        }
                                                    })),
                                            )
                                        } else {
                                            let label = if waiting { tr("Waiting to exit fullscreen") } else { tr("Exit fullscreen") };
                                            group.content(
                                                Button::new("studio-exit-gallery-fullscreen")
                                                    .ghost()
                                                    .occlude()
                                                    .accessibility_label(label)
                                                    .icon_tooltip(label)
                                                    .debug_selector(|| "studio-exit-gallery-fullscreen".into())
                                                    .disabled(waiting)
                                                    .when(!compact, |button| button.label(label))
                                                    .icon(icons::EXIT_FULLSCREEN)
                                                    .on_click(cx.listener(move |root, _, window, cx| {
                                                        if !waiting && root.workspace_epoch == epoch && root.page != Workspace::Photos
                                                            && window.is_fullscreen() && !modal_open(window, cx)
                                                            && let Some(pane) = &root.photos
                                                        {
                                                            pane.update(cx, |pane, cx| pane.exit_gallery_fullscreen(window, cx));
                                                        }
                                                    })),
                                            )
                                        }
                                    })
                                    .content(
                                        Button::new("studio-theme")
                                            .ghost()
                                            .occlude()
                                            .accessibility_label(theme_label)
                                            .icon_tooltip(theme_label)
                                            .debug_selector(|| "studio-theme".to_owned())
                                            .on_click(cx.listener(|studio, _, window, cx| {
                                                studio.toggle_theme(window, cx);
                                            }))
                                            .hover_icon(appearance),
                                    )
                                    .content(
                                        Button::new("refresh-studio")
                                            .ghost()
                                            .occlude()
                                            .track_focus(&self.dashboard.read(cx).refresh_focus)
                                            .accessibility_label(tr("Refresh Studio"))
                                            .debug_selector(|| "refresh-studio".into())
                                            .map(|button| {
                                                theme::shortcut_tooltip(
                                                    button,
                                                    refresh_hint,
                                                    tr("Refresh Studio"),
                                                )
                                            })
                                            .on_click(cx.listener(|studio, _, window, cx| {
                                                studio.refresh_status(window, cx);
                                            }))
                                            .hover_icon(icons::REFRESH),
                                    )
                                    .content(divider(cx))
                                    .content(self.render_activity_button(
                                        compact_actions,
                                        library_locked,
                                        indicator,
                                        cx,
                                    ))
                                    .when(!self.runtime.is_demo(), |group| {
                                        // Preserve launcher space even when the compact toolbar
                                        // is idle: Agent keeps its icon, name and tooltip.
                                        group.content(self.render_agent_button(compact, cx))
                                    })
                                    .content(
                                        DashboardPane::controls(
                                            &self.dashboard,
                                            compact_actions,
                                            cx,
                                        )
                                        .occlude(),
                                    ),
                            ),
                    ),
            );
        #[cfg(any(windows, all(feature = "gpui-ui-test", debug_assertions)))]
        let toolbar = toolbar.when(captions, |bar| bar.child(window_controls(cx)));
        toolbar.child(self.navigation_cue.clone())
    }

    fn render_agent_button(&self, compact: bool, cx: &Context<Self>) -> gpui::AnyElement {
        let label = tr("Agent");
        Button::new("open-studio-agent")
            .ghost()
            .occlude()
            .accessibility_label(label)
            .icon_tooltip(label)
            .debug_selector(|| "open-studio-agent".into())
            .when(!compact, |button| button.label(label))
            .on_click(cx.listener(|studio, _, w, cx| studio.open_agent(w, cx)))
            .hover_icon(Icon::new(icons::AGENT))
    }

    fn render_activity_button(
        &self,
        icon_only: bool,
        library_locked: bool,
        indicator: Option<LiveIndicator>,
        cx: &Context<'_, Self>,
    ) -> gpui::AnyElement {
        let button = Button::new("open-activity")
            .ghost()
            .occlude()
            .track_focus(&self.activity_button_focus)
            .accessibility_label(tr("Activity"))
            .when(!icon_only, |button| button.label(tr("Activity")))
            .when_some(indicator, |button, indicator| match indicator {
                LiveIndicator::Working => button.child(self.live_pulse.clone()),
                LiveIndicator::Watching => button.child(indicator.dot("toolbar-live-pulse", cx)),
            })
            .when(!self.activity_open, |button| {
                button.when_else(
                    library_locked,
                    |button| button.tooltip(tr(dashboard::EXTERNAL_LIBRARY_LOCK_REASON)),
                    |button| theme::shortcut_tooltip(button, "Ctrl+J", tr("Activity")),
                )
            })
            .debug_selector(|| "open-activity".into())
            .on_click(cx.listener(|root, _, window, cx| {
                root.toggle_activity(window, cx);
            }));
        if library_locked {
            button.icon(IconName::TriangleAlert).into_any_element()
        } else {
            button.hover_icon(Icon::new(icons::ACTIVITY))
        }
    }

    fn render_album_navigation(&self, compact: bool, cx: &Context<'_, Self>) -> TabBar {
        let selected = ALBUM_TABS
            .iter()
            .position(|(workspace, _, _)| *workspace == self.page)
            .unwrap_or_default();
        TabBar::new("album-navigation")
            .segmented()
            .small()
            .selected_index(selected)
            .children(ALBUM_TABS.into_iter().map(|(page, label, selector)| {
                // The adjacent Albums heading already supplies the subject.
                // Keep its full accessible name while shortening only the
                // redundant visible noun in the constrained row.
                let visible = if compact && page == Workspace::AlbumStatus {
                    "Status"
                } else {
                    label
                };
                Tab::new()
                    .label(tr(visible))
                    .aria_label(tr(label))
                    .debug_selector(move || selector.to_owned())
            }))
            .on_click(cx.listener(|root, index: &usize, window, cx| {
                if let Some((workspace, _, _)) = ALBUM_TABS.get(*index) {
                    root.navigate(StudioRoute::Workspace(*workspace), window, cx);
                }
            }))
    }

    fn render_workspace(&mut self, window: &mut Window, cx: &mut App) -> Option<gpui::AnyElement> {
        let body = div()
            .flex_1()
            .min_h_0()
            .debug_selector(|| "studio-active-pane".into())
            .child(self.active_pane()?);
        if self.workspace_epoch == 0 || self.workspace_direction == 0 {
            return Some(body.into_any_element());
        }
        let dx =
            window.rem_size() * motion::WORKSPACE_SLIDE_REM * f32::from(self.workspace_direction);
        let sample = motion::enter_slide_fade(
            ElementId::from(("workspace-body", self.workspace_epoch)),
            point(dx, Pixels::default()),
            motion::enter_transition(cx),
            window,
            cx,
        );
        if sample.settled {
            // Do not replay a completed route when motion is re-enabled.
            self.workspace_direction = 0;
        }
        Some(
            // Settings has its own section fade. Keep its active sidebar fill opaque.
            motion::MotionOffset::new(
                body.when(self.page != Workspace::Settings, |pane| {
                    pane.opacity(sample.opacity)
                }),
                sample.offset,
            )
            .into_any_element(),
        )
    }

    #[doc(hidden)]
    #[must_use]
    pub fn active_pane(&self) -> Option<AnyView> {
        match self.page {
            Workspace::Dashboard => Some(self.dashboard.clone().into()),
            Workspace::AlbumStatus => self.status.clone().map(AnyView::from),
            Workspace::Albums => self.albums.clone().map(AnyView::from),
            Workspace::Photos => self.photos.clone().map(AnyView::from),
            Workspace::Issues => self.issues.clone().map(AnyView::from),
            Workspace::History => self.history.clone().map(AnyView::from),
            Workspace::Settings => self.settings.clone().map(AnyView::from),
        }
    }
}

impl Render for StudioRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        {
            self.render_count += 1;
        }
        let _palette = paint_scope(cx);
        let shell_overlay_open = self.discard_dialog.is_some()
            || self.activity_open
            || self.agent_open
            || self.launcher.is_some();
        let page = self.page;
        let dialog_open = page == Workspace::Photos
            && self
                .photos
                .as_ref()
                .is_some_and(|pane| pane.read(cx).dialog_is_open());
        let width = content_viewport(window).width;
        // Native fullscreen in Photos is a focused gallery, not another size preset.
        let immersive = page == Workspace::Photos
            && self
                .photos
                .as_ref()
                .is_some_and(|pane| pane.read(cx).immersive_gallery(window));
        // If a compositor is still exiting after route navigation, the normal
        // shell stays usable. A pending native toggle must not be sent again.
        let fullscreen_recovery = if !immersive && window.is_fullscreen() {
            self.photos.as_ref().map(|pane| {
                let pane = pane.read(cx);
                (
                    pane.waiting_to_exit_fullscreen(window),
                    pane.fullscreen_change_unconfirmed(),
                )
            })
        } else {
            None
        };
        let compact = width < px(COMPACT_RAIL_BREAKPOINT);
        let rail_width = if immersive {
            px(0.)
        } else if compact {
            gpui_component::sidebar::COLLAPSED_WIDTH
        } else {
            px(STUDIO_RAIL_WIDTH)
        };
        let workspace_width = width - rail_width;
        let rem = window.rem_size();
        // Compare the space left for the action row, not the menu's total
        // workspace width. Caption buttons reserve two widths, offset by the
        // smaller padding on their side of the toolbar.
        let toolbar_budget = workspace_width
            - if has_caption_geometry(cx) {
                rem * (2. * CAPTION_BUTTON_WIDTH_REM - (TOOLBAR_PADDING_REM - CAPTION_PADDING_REM))
            } else {
                px(0.)
            };
        // Albums includes the Library/Status tabs as well as the title. Keep
        // its compact affordances available earlier than the simpler pages.
        let roomy_row = if page.tab() == Workspace::Albums {
            70.
        } else {
            61.
        };
        let compact_toolbar = compact || toolbar_budget < rem * roomy_row;
        let blocked = dialog_open || shell_overlay_open;
        let rail = (!immersive).then(|| {
            let logo = self.scaled_logo(window, cx);
            self.render_rail_shell(logo, compact, blocked, window, cx)
                .w(rail_width)
        });
        let status = (!immersive).then(|| {
            self.dashboard.read(cx).status_bar(
                workspace_width,
                blocked,
                window,
                cx.listener(|root, _, window, cx| {
                    root.navigate(
                        StudioRoute::Settings(SettingsSection::Connections),
                        window,
                        cx,
                    );
                }),
                cx,
            )
        });
        div()
            .id("studio")
            .debug_selector(|| "studio-frame".into())
            .key_context("Studio")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Keep the live shell mounted beneath Kit Dialog/Sheet modals so
            // opening or closing Quick Launcher, Activity, or Discard never
            // blanks or shifts the workspace. Suppress Studio shortcuts while a
            // shell overlay is open; Kit's modal Dialog/Sheet owns pointer
            // occlusion, focus trapping, and modal accessibility isolation.
            .when(!shell_overlay_open, |frame| {
                frame
                    // Until Tab enters a control, route Photos keys without moving the tab order.
                    .on_key_down(cx.listener(|root, event, window, cx| {
                        if root.page == Workspace::Photos && root.focus.is_focused(window)
                            && let Some(photos) = &root.photos
                        {
                            photos.update(cx, |pane, cx| pane.panel_key(event, window, cx));
                        }
                    }))
                    .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
                    .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
                    .on_action(cx.listener(|root, _: &ToggleActivity, window, cx| {
                        root.toggle_activity(window, cx);
                    }))
                    .on_action(cx.listener(|root, _: &ToggleLauncher, window, cx| {
                        root.toggle_launcher(window, cx);
                    }))
                    .on_action(cx.listener(|root, _: &DashboardTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::Dashboard), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &IssuesTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::Issues), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &HistoryTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::History), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &PhotosTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::Photos), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &AlbumsTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::Albums), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &SettingsTab, w, cx| {
                        root.navigate(StudioRoute::Workspace(Workspace::Settings), w, cx);
                    }))
                    .on_action(cx.listener(|root, _: &RefreshStudio, window, cx| {
                        root.refresh_status(window, cx);
                    }))
                    .on_action(
                        cx.listener(|root, _: &SaveWorkspace, window, cx| match root.page {
                            Workspace::Settings => {
                                refresh_in(root.settings.as_ref(), window, cx, SettingsPane::save);
                            }
                            Workspace::Albums => refresh_in(
                                root.albums.as_ref(),
                                window,
                                cx,
                                AlbumsPane::save_from_shortcut,
                            ),
                            _ => {}
                        }),
                    )
            })
            .child(
                div().flex().flex_1().min_h_0().children(rail).child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(!immersive, |workspace| workspace.child(
                            self.render_toolbar(compact_toolbar, toolbar_budget < rem * 45., fullscreen_recovery, cx).when(
                                blocked,
                                |toolbar| {
                                    toolbar.child(loupe_input_shield("studio-loupe-toolbar-shield"))
                                },
                            ),
                        ))
                        .when(self.style_failed, |workspace| workspace.child(
                            div().px_5().text_color(cx.theme().warning).child(tr("Appearance could not be saved. Changes apply only to this session."))
                        ))
                        .child(
                            div().relative().flex_1().min_h_0().flex().flex_col()
                                .children(self.render_workspace(window, cx))
                                .when(!matches!(page, Workspace::Photos | Workspace::Albums), |body| {
                                    body.child(w2g_studio_core::notices::Notices::layer(&self.notices, cx))
                                })
                        )
                        .when_some(status, |workspace, status| workspace.child(
                            div()
                                .relative()
                                .flex_none()
                                .debug_selector(|| "studio-status-bar".into())
                                .child(status)
                                .when(blocked, |bar| bar.child(loupe_input_shield("studio-status-shield"))),
                        )),
                ),
            )
            .child(motion::theme_crossfade_veil(rail_width, window, cx))
    }
}

impl StudioRoot {
    fn render_rail_shell(
        &self,
        logo: Arc<gpui::RenderImage>,
        compact: bool,
        shield_input: bool,
        window: &Window,
        cx: &Context<'_, Self>,
    ) -> gpui::Div {
        let viewport = window.viewport_size();
        // Kit retains the Sidebar list's overdraw from its first viewport height.
        // A hidden window can be drawn before its native bounds are initialized.
        let rail = if [viewport.width, viewport.height]
            .into_iter()
            .all(|extent| extent > px(0.) && extent.as_f32().is_finite())
        {
            self.render_rail(compact, cx).into_any_element()
        } else {
            div().into_any_element()
        };
        // Keep the wrapper nesting identical whether or not an overlay shields
        // input so Sidebar retains its GPUI element identity and layout bounds.
        div()
            .debug_selector(|| "studio-rail".into())
            .bg(theme::rail_surface(cx))
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .child(Self::rail_brand(logo, compact, cx))
            .child(div().flex_1().min_h_0().child(rail))
            .when(shield_input, |shell| {
                shell.child(loupe_input_shield("studio-loupe-rail-shield"))
            })
    }
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
#[must_use]
pub fn logo_target_px(rem_size: Pixels, scale_factor: f32) -> u32 {
    logo_target_px_inner(rem_size, scale_factor)
}

#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
fn logo_target_px(rem_size: Pixels, scale_factor: f32) -> u32 {
    logo_target_px_inner(rem_size, scale_factor)
}

fn logo_target_px_inner(rem_size: Pixels, scale_factor: f32) -> u32 {
    let physical = f32::from(rem_size) * 2. * scale_factor.max(1.);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped positive pixel edge in 16..=512 fits cleanly in u32"
    )]
    {
        physical.round().clamp(16., 512.) as u32
    }
}

fn decoded_logo_source() -> &'static image::RgbaImage {
    static SOURCE: std::sync::OnceLock<image::RgbaImage> = std::sync::OnceLock::new();
    SOURCE.get_or_init(|| {
        image::load_from_memory(W2G_LOGO_PNG)
            .map_or_else(|_| image::RgbaImage::new(1, 1), |img| img.to_rgba8())
    })
}

/// Pre-scale the bundled 512x512 logo to exact physical pixels using
/// premultiplied-alpha Lanczos3 resampling so GPUI renders smooth edges at
/// every text size and display scale factor without haloing.
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
#[must_use]
pub fn render_scaled_logo(target_px: u32) -> Arc<gpui::RenderImage> {
    render_scaled_logo_inner(target_px)
}

#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
fn render_scaled_logo(target_px: u32) -> Arc<gpui::RenderImage> {
    render_scaled_logo_inner(target_px)
}

fn render_scaled_logo_inner(target_px: u32) -> Arc<gpui::RenderImage> {
    let source = decoded_logo_source();
    let resized_bgra = if source.width() == target_px && source.height() == target_px {
        let mut bgra = source.clone();
        for pixel in bgra.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        bgra
    } else {
        let mut premul = image::Rgba32FImage::new(source.width(), source.height());
        for (dst, src) in premul.pixels_mut().zip(source.pixels()) {
            let a = f32::from(src[3]) / 255.;
            dst.0 = [
                (f32::from(src[0]) / 255.) * a,
                (f32::from(src[1]) / 255.) * a,
                (f32::from(src[2]) / 255.) * a,
                a,
            ];
        }
        let scaled = image::imageops::resize(
            &premul,
            target_px,
            target_px,
            image::imageops::FilterType::Lanczos3,
        );
        let mut bgra = image::RgbaImage::new(target_px, target_px);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "normalized channel values are clamped to 0.0..=1.0 before scaling to 0..=255"
        )]
        for (dst, src) in bgra.pixels_mut().zip(scaled.pixels()) {
            let a = src[3].clamp(0., 1.);
            let alpha = (a * 255.).round() as u8;
            if alpha > 0 {
                let r = ((src[0] / a).clamp(0., 1.) * 255.).round() as u8;
                let g = ((src[1] / a).clamp(0., 1.) * 255.).round() as u8;
                let b = ((src[2] / a).clamp(0., 1.) * 255.).round() as u8;
                dst.0 = [b, g, r, alpha];
            } else {
                dst.0 = [0, 0, 0, 0];
            }
        }
        bgra
    };
    Arc::new(gpui::RenderImage::new([image::Frame::new(resized_bgra)]))
}

// The fixed-size host has no Maximize action. As in Kit's TitleBar, native
// hit testing dispatches Minimize and WM_CLOSE through the window close guard.
#[cfg(any(windows, all(feature = "gpui-ui-test", debug_assertions)))]
fn window_controls(cx: &App) -> impl IntoElement {
    use gpui::WindowControlArea::{Close, Min};
    use gpui_component::Icon;

    let button = |id: &'static str, label, icon, area| {
        let button = h_flex()
            .id(id)
            .debug_selector(move || id.into())
            .role(Role::Button)
            .aria_label(label);
        #[cfg(windows)]
        let button = button
            .window_control_area(area)
            // GPUI already handles native mouse clicks. Invoke must not dispatch them twice.
            .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, _| {
                if area == Min {
                    window.minimize_window();
                } else {
                    crate::shell::window::request_close(window);
                }
            });
        button
            .w(gpui::rems(CAPTION_BUTTON_WIDTH_REM))
            .h_full()
            .justify_center()
            .hover(|style| {
                if area == Close {
                    style
                        .bg(cx.theme().danger)
                        .text_color(cx.theme().danger_foreground)
                } else {
                    style.bg(cx.theme().secondary_hover)
                }
            })
            .child(Icon::new(icon).small())
    };
    h_flex()
        .flex_none()
        .child(button(
            "studio-window-minimize",
            tr("Minimize"),
            IconName::WindowMinimize,
            Min,
        ))
        .child(button(
            "studio-window-close",
            tr("Close"),
            IconName::WindowClose,
            Close,
        ))
}

fn loupe_input_shield(id: &'static str) -> impl IntoElement {
    div().id(id).absolute().inset_0().occlude()
}
