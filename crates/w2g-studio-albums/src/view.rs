mod editor;
pub(super) mod review_dialog;
mod roster;

use crate::state::{AlbumReceipt, Stage};
use crate::view::review_dialog::album_action_handler;
use crate::{AlbumProblem, AlbumsPane, ROSTER_WIDTH, ReviewReturnFocus, scoped_sync_request};
use gpui::prelude::*;
use gpui::{Context, Div, Render, Role, SharedString, Stateful, Window, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _};
use w2g_studio_core::input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::sync_plan;
use w2g_studio_core::theme::paint_scope;

impl AlbumsPane {
    fn render_header(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let title = if self.creating {
            tr("New album profile")
        } else {
            self.selected.as_deref().unwrap_or(tr("Choose an album"))
        };
        let title = SharedString::from(title.to_owned());
        let title_tooltip = title.clone();
        let source_detail = self
            .selected
            .as_ref()
            .filter(|_| !self.creating)
            .and_then(|name| self.albums.iter().find(|album| &album.name == name))
            .map(|album| source_count(album.uids.len()));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(compact, Styled::gap_1)
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x_2()
                            .gap_y_0p5()
                            .child(
                                div()
                                    .id("selected-album-heading")
                                    .role(Role::Heading)
                                    .aria_label(title.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(title_tooltip.clone())
                                            .max_w(px(400.))
                                            .build(window, cx)
                                    })
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(title),
                            )
                            .children(source_detail.map(|text| {
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .whitespace_nowrap()
                                    .child(text)
                            })),
                    )
                    .child(self.render_album_tools(cx)),
            )
            .child(self.render_stage_tabs(cx))
            .when(self.is_dirty(), |this| {
                this.child(div().text_sm().text_color(cx.theme().warning).child(tr(
                    "Unsaved profile changes. Sync Album uses the saved profile.",
                )))
            })
    }

    fn render_album_tools(&self, cx: &mut Context<'_, Self>) -> Div {
        let has_selection = self.selected.is_some() && !self.creating;
        let preview_enabled = self.can_review_preview();
        let sync_enabled = self.can_start_selected_sync() && self.confirmation.is_none();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(if self.preview_cancel.is_some() {
                button(
                    "cancel-album-preview",
                    tr("Cancel preview"),
                    true,
                    false,
                    cx,
                    |pane, _, cx| {
                        pane.cancel_preview();
                        pane.notice = Some(Ok(AlbumReceipt::Label("Preview cancelled.")));
                        cx.notify();
                    },
                )
                .debug_selector(|| "cancel-album-preview".into())
            } else {
                button(
                    "preview-selected-album",
                    tr("Preview sync…"),
                    preview_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.review_preview(cx),
                )
                .when(preview_enabled, |button| {
                    button.track_focus(&self.preview_focus)
                })
                .debug_selector(|| "preview-selected-album".into())
            })
            .child(
                button(
                    "sync-selected-album",
                    tr("Sync Album"),
                    sync_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.start_selected_sync(cx),
                )
                .when(sync_enabled, |button| {
                    button.track_focus(&self.save_focus.sync_album)
                })
                .debug_selector(|| "sync-selected-album".into()),
            )
            .child(
                button(
                    "inspect-album-plan",
                    tr("Inspect plan"),
                    preview_enabled,
                    false,
                    cx,
                    |pane, window, cx| {
                        if let Some(name) = pane.selected.as_deref()
                            && let Some(album) = pane.albums.iter().find(|album| album.name == name)
                        {
                            match scoped_sync_request(name) {
                                Ok(_) => {
                                    let weak = cx.weak_entity();
                                    if sync_plan::open(
                                        pane.runtime.clone(),
                                        Some((album.name.clone(), album.uids.clone())),
                                        move |cx| {
                                            let _ = weak.update(cx, |pane, cx| {
                                                pane.invalidate_workspace_actions(cx);
                                            });
                                        },
                                        window,
                                        cx,
                                    ) {
                                        pane.invalidate_workspace_actions(cx);
                                    }
                                }
                                Err(error) => {
                                    pane.notice = Some(Err(AlbumProblem::Label(error)));
                                    cx.notify();
                                }
                            }
                        }
                    },
                )
                .debug_selector(|| "inspect-album-plan".into()),
            )
            .child(button(
                "view-album-photos",
                tr("View Photos"),
                has_selection,
                false,
                cx,
                |pane, _, cx| pane.relay_photos(cx),
            ))
    }

    pub(super) fn change_stage(
        &mut self,
        stage: Stage,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let reviewing = self.confirmation.is_some();
        if self.stage != stage {
            self.stage_scroll.set_offset(gpui::Point::default());
            self.stage = stage;
            self.dismiss_review(cx);
        }
        if reviewing && self.confirmation.is_none() {
            self.restore_review_focus(ReviewReturnFocus::Pane, window, cx);
        }
        self.resume_cover_thumbnails(cx);
        cx.notify();
    }

    fn render_stage_tabs(&self, cx: &mut Context<'_, Self>) -> Div {
        const STAGES: [(Stage, &str); 2] = [(Stage::Covers, "Cover"), (Stage::Profile, "Profile")];
        let focus_foreground = cx.theme().foreground;
        let selected = STAGES
            .iter()
            .position(|(stage, _)| *stage == self.stage)
            .unwrap_or_default();
        let tabs = TabBar::new("album-stage-navigation")
            .segmented()
            .small()
            .selected_index(selected)
            .children(STAGES.into_iter().enumerate().map(|(idx, (_, label))| {
                Tab::new()
                    .label(tr(label))
                    .focus(|style| {
                        style
                            .text_decoration_2()
                            .text_decoration_color(focus_foreground)
                    })
                    .debug_selector(move || format!("album-stage-{idx}"))
            }))
            .on_click(cx.listener(|pane, index: &usize, window, cx| {
                let Some((stage, _)) = STAGES.get(*index).copied() else {
                    return;
                };
                pane.change_stage(stage, window, cx);
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(tabs)
    }
}

impl Render for AlbumsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let viewport = content_viewport(window);
        let compact = viewport.height < px(810.) || viewport.width < px(1160.);
        let rail = if viewport.width < px(COMPACT_RAIL_BREAKPOINT) {
            f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
        } else {
            STUDIO_RAIL_WIDTH
        };
        let outer_x = if compact { 16. } else { 32. };
        let cover_width =
            (f32::from(viewport.width) - rail - ROSTER_WIDTH - outer_x - 4.).max(200.);
        // Keep the grid budget independent of notices and confirmation.
        let cover_height =
            (f32::from(viewport.height) - if compact { 340. } else { 344. }).max(140.);
        self.covers.sync_tile_focus(self.stage == Stage::Covers, cx);
        let content = match self.stage {
            Stage::Covers => self
                .render_covers((cover_width, cover_height), cx)
                .into_any_element(),
            Stage::Profile => GroupBox::new()
                .id("album-profile-group")
                .outline()
                .child(self.render_profile(window, cx))
                .into_any_element(),
        };
        let snapshot = self.roster_snapshot(cx);
        if self.roster.read(cx).delegate().snapshot != snapshot {
            cx.defer_in(window, Self::sync_roster);
        }
        let roster = self.render_roster(snapshot.visible_count(), window, cx);
        div()
            .size_full()
            .flex()
            .min_h_0()
            .track_focus(&self.pane_focus)
            .child(roster)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .when(compact, |pane| pane.gap_1p5().p_2())
                    .child(self.render_header(compact, cx))
                    .when_some(self.config_error.clone(), |this, err| {
                        this.child(div().text_color(cx.theme().danger).child(err))
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("album-stage-content")
                                    .debug_selector(|| "album-stage-content".into())
                                    .size_full()
                                    .track_scroll(&self.stage_scroll)
                                    .overflow_y_scroll()
                                    .child(content),
                            )
                            .vertical_scrollbar(&self.stage_scroll),
                    )
                    .when_some(
                        self.notice
                            .as_ref()
                            .filter(|_| self.stage == Stage::Profile),
                        |workspace, notice| {
                            let (color, label) = album_notice_label(notice, cx);
                            workspace.child(
                                div()
                                    .id("album-profile-notice")
                                    .debug_selector(|| "album-profile-notice".into())
                                    .role(Role::Status)
                                    .aria_label(label.clone())
                                    .flex_none()
                                    .text_sm()
                                    .text_color(color)
                                    .child(label),
                            )
                        },
                    )
                    .when(
                        self.stage == Stage::Profile
                            && (self.creating || self.draft.original_name.is_some()),
                        |workspace| {
                            workspace.child(
                                self.profile_buttons(cx)
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(cx.theme().border),
                            )
                        },
                    )
                    .when(
                        self.stage == Stage::Covers
                            && (!self.albums.is_empty()
                                || self.loading
                                || self.covers.has_notice()
                                || self.notice.is_some()),
                        |workspace| workspace.child(self.render_cover_feedback(cx)),
                    )
                    .when(
                        self.stage == Stage::Covers && (!self.albums.is_empty() || self.loading),
                        |workspace| workspace.child(self.render_cover_actions(compact, window, cx)),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
enum ButtonLook {
    Normal,
    Selected,
    Primary,
}

impl ButtonLook {
    const fn from_selected(selected: bool) -> Self {
        if selected {
            Self::Selected
        } else {
            Self::Normal
        }
    }
}

pub(super) fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    labeled_control(
        id,
        label,
        enabled,
        ButtonLook::from_selected(active),
        ReviewReturnFocus::Pane,
        cx,
        action,
    )
}

pub(super) fn primary_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    labeled_control(
        id,
        label,
        enabled,
        ButtonLook::Primary,
        ReviewReturnFocus::Pane,
        cx,
        action,
    )
}

fn labeled_control(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    look: ButtonLook,
    return_focus: ReviewReturnFocus,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    let mut item = Button::new(id)
        .small()
        .h(px(29.))
        .label(label)
        .disabled(!enabled);
    item = match look {
        ButtonLook::Primary => item.primary(),
        ButtonLook::Selected => item.selected(true),
        ButtonLook::Normal => item,
    };
    if enabled {
        item = item.on_click(cx.listener(album_action_handler(return_focus, action)));
    }
    item
}

pub(super) fn album_read_status(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label)
}

pub(super) fn album_notice_label(
    notice: &Result<AlbumReceipt, AlbumProblem>,
    cx: &gpui::App,
) -> (gpui::Hsla, String) {
    match notice {
        Ok(receipt) => (cx.theme().success, receipt.text()),
        Err(problem) => (cx.theme().danger, problem.text()),
    }
}

pub(super) fn source_count(total: usize) -> String {
    message(
        if total == 1 {
            "{} Weibo source"
        } else {
            "{} Weibo sources"
        },
        &[&total],
    )
}
