mod controls;
mod editor;
mod overrides;
pub(super) use overrides::OverridePickers;
pub(super) mod review_dialog;
mod roster;

pub(super) use controls::{album_notice_label, album_read_status, button, segments, source_count};

use crate::AlbumsPane;
use crate::state::Stage;
use gpui::prelude::*;
use gpui::{Context, Render, Window, div, point, px, rems};
use gpui_component::ActiveTheme as _;
use gpui_component::scroll::ScrollableElement as _;
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::motion::{self, MotionOffset};
use w2g_studio_core::theme::paint_scope;

// Only animate mounted content: removed messages and actions leave the accessibility tree immediately.
pub(super) fn notice_entrance(
    id: &'static str,
    body: impl IntoElement + Styled,
    window: &mut Window,
    cx: &mut gpui::App,
) -> MotionOffset {
    let sample = motion::enter_slide_fade(
        id,
        point(px(0.), window.rem_size() * 0.25),
        motion::fast_enter_transition(cx),
        window,
        cx,
    );
    MotionOffset::new(body.opacity(sample.opacity), sample.offset)
}

impl Render for AlbumsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let viewport = content_viewport(window);
        let compact = viewport.height < px(810.) || viewport.width < window.rem_size() * 73.;
        self.covers.sync_tile_focus(self.stage == Stage::Covers, cx);
        let stage = if self.stage_epoch == 0 {
            motion::SlideFadeSample::default()
        } else {
            motion::enter_slide_fade(
                gpui::ElementId::from(("album-stage-body", self.stage_epoch)),
                point(
                    window.rem_size() * motion::SUBTAB_SLIDE_REM * f32::from(self.stage_direction),
                    px(0.),
                ),
                motion::fast_enter_transition(cx),
                window,
                cx,
            )
        };
        let content = match self.stage {
            Stage::Covers => self
                .render_covers(compact, window, cx)
                .debug_selector(|| "album-stage-body".into())
                .opacity(stage.opacity)
                .into_any_element(),
            Stage::Profile => div()
                .id("album-profile-group")
                .debug_selector(|| "album-stage-body".into())
                .opacity(stage.opacity)
                .w_full()
                .max_w(rems(52.))
                .py_1()
                .child(self.render_profile(window, cx))
                .into_any_element(),
        };
        let snapshot = self.roster_snapshot(cx);
        if self.roster.read(cx).delegate().snapshot != snapshot {
            cx.defer_in(window, Self::sync_roster);
        }
        let roster = self.render_roster(snapshot.visible_count(), window, cx);
        let notice_top = match self.stage {
            Stage::Profile => Some(px(0.)),
            Stage::Covers => self
                .covers
                .grid_height()
                .map(|height| (self.stage_scroll.bounds().size.height - height).max(px(0.))),
        };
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
                    .child(self.render_header(compact, window, cx))
                    .when_some(self.config_error.clone(), |this, err| {
                        this.child(notice_entrance(
                            "album-config-error",
                            div().text_color(cx.theme().danger).child(err),
                            window,
                            cx,
                        ))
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
                                    .child(MotionOffset::new(content, stage.offset)),
                            )
                            .vertical_scrollbar(&self.stage_scroll)
                            .when_some(
                                self.notices.as_ref().zip(notice_top),
                                |stage, (notices, top)| {
                                    stage.child(
                                        w2g_studio_core::notices::Notices::layer(notices, cx)
                                            .top(top),
                                    )
                                },
                            ),
                    )
                    .children(self.profile_notice(window, cx))
                    .when(
                        self.stage == Stage::Profile
                            && (self.creating || self.draft.original_name.is_some()),
                        |workspace| {
                            workspace.child(
                                self.profile_buttons(cx)
                                    .max_w(rems(52.))
                                    .flex_none()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(cx.theme().border),
                            )
                        },
                    )
                    .when(
                        self.stage == Stage::Covers
                            && (!self.albums.is_empty() || self.loading || self.notice.is_some()),
                        |workspace| {
                            if self.albums.is_empty() && !self.loading {
                                workspace.child(
                                    self.render_cover_feedback(window, cx)
                                        .debug_selector(|| "cover-feedback-zone".into()),
                                )
                            } else {
                                workspace.child(self.render_cover_actions(compact, window, cx))
                            }
                        },
                    ),
            )
    }
}
