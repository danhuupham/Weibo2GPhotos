mod controls;
mod editor;
pub(super) mod review_dialog;
mod roster;

pub(super) use controls::{
    album_notice_label, album_read_status, button, primary_button, source_count,
};

use crate::state::Stage;
use crate::{AlbumsPane, ROSTER_WIDTH};
use gpui::prelude::*;
use gpui::{Context, Render, Role, Window, div, px};
use gpui_component::ActiveTheme as _;
use gpui_component::group_box::{GroupBox, GroupBoxVariants as _};
use gpui_component::scroll::ScrollableElement as _;
use w2g_studio_core::input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport};
use w2g_studio_core::theme::paint_scope;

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
