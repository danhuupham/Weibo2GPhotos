//! Album workspace header, stage tabs, action toolbar, and shared button primitives.

use crate::state::{AlbumPreviewReceipt, Stage};
use crate::view::review_dialog::album_action_handler;
use crate::{AlbumProblem, AlbumsPane, ReviewReturnFocus, scoped_sync_request};
use gpui::prelude::*;
use gpui::{Context, Div, Role, SharedString, Stateful, Window, div, px, rems};
use gpui_component::button::{Button, ButtonGroup, ButtonVariants};
use gpui_component::tab::{Tab, TabBar};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _};
use w2g_studio_core::icons;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::sync_plan;
use w2g_studio_core::theme::{segmented_active_surface, segmented_track_surface};

impl AlbumsPane {
    pub(crate) fn render_header(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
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
                    .child(
                        div()
                            .min_w(rems(6.5))
                            .flex_1()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .when(compact, |title| title.flex_col().items_start().gap_0())
                            .child(
                                div()
                                    .id("selected-album-heading")
                                    .debug_selector(|| "selected-album-heading".into())
                                    .min_w_0()
                                    .max_w_full()
                                    .role(Role::Heading)
                                    .aria_label(title.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(title_tooltip.clone())
                                            .max_w(px(400.))
                                            .build(window, cx)
                                    })
                                    .text_lg()
                                    .when(compact, Styled::text_base)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(title),
                            )
                            .children(source_detail.map(|text| {
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .whitespace_nowrap()
                                    .child(text)
                            })),
                    )
                    .child(self.render_stage_tabs(compact, cx))
                    .child(self.render_album_tools(compact, cx)),
            )
            .when(self.is_dirty(), |this| {
                this.child(super::notice_entrance(
                    "album-dirty-notice",
                    div().text_sm().text_color(cx.theme().warning).child(tr(
                        "Unsaved profile changes. Sync Album uses the saved profile.",
                    )),
                    window,
                    cx,
                ))
            })
    }

    fn render_album_tools(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let secondary = |item: Button, label: &'static str, icon: IconName| {
            let item = item.small().ghost();
            if compact {
                item.accessibility_label(label)
                    .icon_tooltip(label)
                    .hover_icon(icon)
            } else {
                item.label(label).into_any_element()
            }
        };
        let has_selection = self.selected.is_some() && !self.creating;
        let sync_enabled = self.can_start_selected_sync() && self.confirmation.is_none();
        let live_sync_enabled = self.can_start_live_selected_sync() && self.confirmation.is_none();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(if self.preview_cancel.is_some() {
                button(
                    "cancel-album-preview",
                    tr("Cancel check"),
                    true,
                    false,
                    cx,
                    |pane, _, cx| {
                        pane.cancel_preview();
                        pane.album_receipt(
                            w2g_studio_core::notices::NoticeLevel::Success,
                            w2g_studio_core::notices::NoticeText::Label("Check cancelled."),
                            cx,
                        );
                        cx.notify();
                    },
                )
                .small()
                .compact()
                .when(compact, |item| item.xsmall().h_6())
                .debug_selector(|| "cancel-album-preview".into())
            } else {
                button(
                    "preview-selected-album",
                    tr("Check Weibo photos"),
                    sync_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.check_weibo_photos(cx),
                )
                .when(sync_enabled, |button| {
                    button.track_focus(&self.preview_focus)
                })
                .small()
                .compact()
                .when(compact, |item| item.xsmall().h_6())
                .debug_selector(|| "preview-selected-album".into())
            })
            .child(
                button(
                    "sync-selected-album",
                    tr("Sync Album"),
                    live_sync_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.start_selected_sync(cx),
                )
                .primary()
                .when(live_sync_enabled, |button| {
                    button.track_focus(&self.save_focus.sync_album)
                })
                .small()
                .compact()
                .when(compact, |item| item.xsmall().h_6())
                .debug_selector(|| "sync-selected-album".into()),
            )
            .child(
                command(
                    "inspect-album-plan",
                    sync_enabled,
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
                .debug_selector(|| "inspect-album-plan".into())
                .map(|item| secondary(item, tr("Inspect plan"), icons::INSPECT_PLAN)),
            )
            .child(
                command(
                    "view-album-photos",
                    has_selection,
                    false,
                    cx,
                    |pane, _, cx| pane.relay_photos(cx),
                )
                .debug_selector(|| "view-album-photos".into())
                .map(|item| secondary(item, tr("View Photos"), IconName::GalleryVerticalEnd)),
            )
    }

    pub(crate) fn change_stage(
        &mut self,
        stage: Stage,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let reviewing = self.confirmation.is_some();
        if self.stage != stage {
            self.stage_scroll.set_offset(gpui::Point::default());
            self.set_stage(stage);
            self.dismiss_review(cx);
            Self::clear_action_receipts(cx);
            self.cover_stage_changed(cx);
        }
        if reviewing && self.confirmation.is_none() {
            self.restore_review_focus(ReviewReturnFocus::Pane, window, cx);
        }
        cx.notify();
    }

    fn render_stage_tabs(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        const STAGES: [(Stage, &str); 2] = [(Stage::Covers, "Cover"), (Stage::Profile, "Profile")];
        let selected = STAGES
            .iter()
            .position(|(stage, _)| *stage == self.stage)
            .unwrap_or_default();
        let tabs = TabBar::new("album-stage-navigation")
            .segmented()
            .bg(segmented_track_surface(cx))
            .small()
            .when(compact, |tabs| tabs.xsmall())
            .selected_index(selected)
            .children(STAGES.into_iter().enumerate().map(|(idx, (_, label))| {
                Tab::new()
                    .label(tr(label))
                    .debug_selector(move || format!("album-stage-{idx}"))
            }))
            .on_click(cx.listener(|pane, index: &usize, window, cx| {
                let Some((stage, _)) = STAGES.get(*index).copied() else {
                    return;
                };
                pane.change_stage(stage, window, cx);
            }));
        div().flex().flex_none().items_center().child(tabs)
    }
}

pub(crate) fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    command(id, enabled, active, cx, action).label(label)
}

pub(crate) fn segments(id: &'static str, cx: &gpui::App) -> ButtonGroup {
    ButtonGroup::new(id)
        .small()
        .ghost()
        .flex_none()
        .rounded(cx.theme().radius)
        .bg(segmented_track_surface(cx))
}

fn command(
    id: impl Into<gpui::ElementId>,
    enabled: bool,
    active: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    Button::new(id)
        .selected(active)
        .when(active && enabled, |item| {
            item.bg(segmented_active_surface(cx))
                .text_color(cx.theme().foreground)
        })
        .disabled(!enabled)
        .when(enabled, |item| {
            item.on_click(cx.listener(album_action_handler(ReviewReturnFocus::Pane, action)))
        })
}

pub(crate) fn album_read_status(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label)
}

pub(crate) fn album_notice_label(
    notice: &Result<AlbumPreviewReceipt, AlbumProblem>,
    cx: &gpui::App,
) -> (gpui::Hsla, String) {
    match notice {
        Ok(receipt) => (cx.theme().success, receipt.text()),
        Err(problem) => (cx.theme().danger, problem.text()),
    }
}

pub(crate) fn source_count(total: usize) -> String {
    message(
        if total == 1 {
            "{} Weibo source"
        } else {
            "{} Weibo sources"
        },
        &[&total],
    )
}
