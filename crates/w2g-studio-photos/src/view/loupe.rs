use super::{photo_status_label, row};
use crate::PhotosPane;
use crate::loupe::{CoverPickResult, Loupe, LoupeSnapshot};
use gpui::prelude::*;
use gpui::{
    App, ClickEvent, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, ObjectFit, Role,
    ScrollHandle, SharedString, Stateful, Window, div, img, point, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::description_list::{DescriptionItem, DescriptionList};
use gpui_component::dialog::{Dialog, DialogEntrance, DialogId};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};
use w2g_db::queries::PhotoDetail;
use w2g_studio_core::clipboard::CopyFeedback;
use w2g_studio_core::icons;
use w2g_studio_core::input::{content_viewport, number};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIcon, HoverIconExt as _, MotionOffset, SlideFadeSample};
use w2g_studio_core::theme::{eyebrow, paint_scope, recessed_well_surface};

pub(super) const LOUPE_IMAGE_FIT: ObjectFit = ObjectFit::Contain;
pub const LOUPE_WELL_SELECTOR: &str = "photos-loupe-well";
pub const LOUPE_IMAGE_SELECTOR: &str = "photos-loupe-image";
pub const LOUPE_WELL_LOADING_SELECTOR: &str = "photos-loupe-well-loading";
pub const LOUPE_PREVIEW_LOADING_SELECTOR: &str = "photos-loupe-preview-loading";
pub const LOUPE_PREVIEW_ERROR_SELECTOR: &str = "photos-loupe-preview-error";
pub const LOUPE_DETAILS_LOADING_SELECTOR: &str = "photos-loupe-details-loading";
pub const LOUPE_DETAILS_SELECTOR: &str = "photos-loupe-details";
pub const LOUPE_DETAILS_ACTIONS_SELECTOR: &str = "photos-loupe-details-actions";
pub const LOUPE_COPY_SELECTORS: [&str; 3] = [
    "photos-loupe-pid",
    "photos-loupe-post-id",
    "photos-loupe-media-key",
];

fn dialog_size(viewport: gpui::Size<gpui::Pixels>) -> gpui::Size<gpui::Pixels> {
    gpui::size(
        (viewport.width * 0.95).min(px(1200.)),
        viewport.height * 0.85,
    )
}

fn strip_width(well_width: gpui::Pixels, useful_width: u32, window: &Window) -> gpui::Pixels {
    let scale = window.scale_factor();
    window
        .pixel_snap(
            well_width
                .min(px(640.))
                .min(px(useful_width as f32 / scale)),
        )
        .clamp(px(1. / scale), well_width)
}

impl PhotosPane {
    pub(crate) fn loupe_dialog(
        &self,
        dialog: Dialog,
        id: DialogId,
        exit_snapshot: Rc<RefCell<Option<LoupeSnapshot>>>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let _palette = paint_scope(cx);
        let pane = cx.weak_entity();
        // Fullscreen Photos still gets the full gallery; the inspector stays
        // a modest dialog even on very wide displays.
        let size = dialog_size(content_viewport(window));
        dialog
            .title(tr("Photo preview"))
            .w(size.width)
            .h(size.height)
            .p_4()
            .centered()
            .entrance(DialogEntrance::FadeSlide)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_cancel({
                let cancel = cx.listener(move |pane, event, window, cx| {
                    if pane.owns_loupe(id) {
                        pane.close_active_loupe(event, window, cx);
                    }
                });
                move |event, window, cx| {
                    cancel(event, window, cx);
                    false
                }
            })
            // Kit derives the dialog name from a plain title. Fill the
            // title and body slots together so the album is the sole visible heading.
            .content(move |content, window, app| {
                let Some(pane) = pane.upgrade() else {
                    return content;
                };
                let _palette = paint_scope(app);
                pane.update(app, |pane, cx| {
                    let snapshot = exit_snapshot.borrow();
                    let exiting = !pane.owns_loupe(id);
                    if exiting && snapshot.is_none() {
                        return content;
                    }
                    content
                        .absolute()
                        .inset_0()
                        .size_full()
                        .py_1()
                        .bg(cx.theme().background)
                        .child(pane.loupe_content(snapshot.as_ref(), window, cx))
                })
            })
    }

    fn owns_loupe(&self, id: DialogId) -> bool {
        self.loupe_surface
            .as_ref()
            .is_some_and(|surface| surface.id == id)
            && self.loupe.target.is_some()
    }

    fn loupe_content(
        &self,
        snapshot: Option<&LoupeSnapshot>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let active = snapshot.is_none();
        let photo = snapshot.map_or(&self.loupe, |snapshot| &snapshot.photo);
        let nav = [(-1, tr("Previous"), "←"), (1, tr("Next"), "→")];
        let compact = dialog_size(content_viewport(window)).width < window.rem_size() * 44.;
        div()
            .id("photo-loupe")
            .when(active, |body| {
                body.track_focus(&self.loupe_focus)
                    .key_context("StudioPhotoDialog")
                    .on_key_down(cx.listener(Self::loupe_key))
            })
            .flex()
            .flex_col()
            .gap_2()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                h_flex()
                    .gap_2()
                    .flex_none()
                    .child(Self::loupe_heading(
                        photo,
                        active,
                        &self.loupe_details_scroll.album,
                        cx,
                    ))
                    .children(
                        nav.into_iter()
                            .enumerate()
                            .map(|(index, (delta, label, key))| {
                                let enabled = active && self.neighbour(delta).is_some();
                                let id = ("photos-loupe-nav", index);
                                let arrow = if delta < 0 {
                                    IconName::ArrowLeft
                                } else {
                                    IconName::ArrowRight
                                };
                                let (icon, hover) = HoverIcon::from(arrow).bind(id, window, cx);
                                Button::new(id)
                                    .ghost()
                                    .when(!compact, |button| button.label(label))
                                    .accessibility_label(format!("{label} ({key})"))
                                    .debug_selector(|| format!("kbd:{key}"))
                                    .on_hover(hover)
                                    .map(|button| {
                                        if delta < 0 || compact {
                                            button.icon(icon)
                                        } else {
                                            button.child(icon.size_4())
                                        }
                                    })
                                    .disabled(!enabled)
                                    .when(enabled, |el| {
                                        el.on_click(cx.listener(move |this, _, window, cx| {
                                            this.step_loupe(delta, window, cx);
                                        }))
                                    })
                            }),
                    )
                    .child(
                        Button::new("photos-loupe-close")
                            .ghost()
                            .when(!compact, |button| button.label(tr("Close")))
                            .accessibility_label(tr("Close"))
                            .debug_selector(|| "photos-loupe-close".to_owned())
                            .disabled(!active)
                            .when(active, |button| {
                                button.on_click(cx.listener(Self::close_active_loupe))
                            })
                            .hover_icon(IconName::Close),
                    ),
            )
            .child(self.loupe_body(snapshot, window, cx))
    }

    fn loupe_heading(
        photo: &Loupe,
        active: bool,
        focus: &FocusHandle,
        cx: &Context<'_, Self>,
    ) -> Div {
        let album = photo.album_name();
        let title = SharedString::from(album.unwrap_or(tr("Photo preview")).to_owned());
        let enabled = active
            && photo.detail.is_some()
            && album.is_some()
            && photo.pending_offset.is_none()
            && photo.error.is_none();
        let revision = photo.action_revision;
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .id("photos-loupe-title")
                    .debug_selector(|| "photos-loupe-title".to_owned())
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .min_w_0()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(gpui::relative(1.25))
                    .truncate()
                    .child(title),
            )
            .child(
                Button::new(("photos-loupe-album", revision))
                    .debug_selector(|| "photos-loupe-album".to_owned())
                    .ghost()
                    .label(tr("View album"))
                    .disabled(!enabled)
                    .tab_stop(enabled)
                    .when(active, |button| button.track_focus(focus))
                    .when(enabled, |button| {
                        button.on_click(cx.listener(move |this, _, window, cx| {
                            if this.loupe.action_revision == revision
                                && this.loupe.pending_offset.is_none()
                                && this.loupe_is_active(window, cx)
                                && let Some(album) = this.loupe.album_name()
                            {
                                this.show_album(album.to_owned(), window, cx);
                                this.focus.focus(window, cx);
                            }
                        }))
                    })
                    .hover_icon(IconName::GalleryVerticalEnd),
            )
    }

    fn close_active_loupe(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.loupe_is_active(window, cx) {
            self.dismiss_loupe(window, cx);
        }
    }

    fn loupe_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        if event.keystroke.modifiers != gpui::Modifiers::none() || !self.loupe_is_active(window, cx)
        {
            return;
        }
        let scroll = &self.loupe.media_scroll;
        match event.keystroke.key.as_str() {
            "left" => self.step_loupe(-1, window, cx),
            "right" => self.step_loupe(1, window, cx),
            key if scroll.max_offset().y > px(0.) => {
                let y = scroll.offset().y;
                let page = scroll.bounds().size.height;
                let bottom = -scroll.max_offset().y;
                let next = match key {
                    "up" => y + window.rem_size() * 3.,
                    "down" => y - window.rem_size() * 3.,
                    "pageup" => y + page,
                    "pagedown" => y - page,
                    "home" => px(0.),
                    "end" => bottom,
                    _ => return,
                };
                scroll.set_offset(point(px(0.), next.clamp(bottom, px(0.))));
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn loupe_body(
        &self,
        snapshot: Option<&LoupeSnapshot>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let active = snapshot.is_none();
        let (photo, thumbnail, scroll) = match snapshot {
            Some(snapshot) => (
                &snapshot.photo,
                snapshot.thumbnail.as_ref(),
                &snapshot.scroll,
            ),
            None => (
                &self.loupe,
                self.loupe_thumbnail(),
                &self.loupe_details_scroll.handle,
            ),
        };
        let step = if photo.step_epoch == 0 || photo.pending_offset.is_some() || photo.turn_failed {
            SlideFadeSample::default()
        } else {
            motion::enter_slide_fade(
                gpui::ElementId::from(("loupe-step", photo.step_epoch)),
                point(
                    window.rem_size() * motion::LOUPE_SLIDE_REM * f32::from(photo.step_direction),
                    px(0.),
                ),
                motion::enter_transition(cx),
                window,
                cx,
            )
        };
        let gallery_refresh_failed = active
            && matches!(
                self.extension_failure,
                Some(crate::feed::FeedFailure::Refresh)
            );
        let (loading_label, preview_error) = match (&photo.detail, &photo.preview) {
            _ if photo.pending_offset.is_some() => (Some(tr("Loading photos…")), None),
            _ if photo.turn_failed => (None, Some(tr("Could not change photo. Try again."))),
            _ if gallery_refresh_failed => (None, Some(tr("Photo list not refreshed"))),
            _ if photo.detail_refreshing => (Some(tr("Refreshing photo details…")), None),
            _ if photo.gif_preview.is_some() && !cx.reduce_motion() => (
                None,
                photo
                    .gif_failed
                    .then(|| tr("Animation unavailable. Showing still preview.")),
            ),
            (None, _) if photo.error.is_none() => (Some(tr("Loading photo details…")), None),
            (Some(_), None) => (Some(tr("Loading preview…")), None),
            (Some(_), Some(Err(_))) if thumbnail.is_some() => (
                None,
                Some(tr("Full preview unavailable. Showing thumbnail.")),
            ),
            (Some(_), Some(Err(_))) => (None, Some(tr("Full preview unavailable from Sina CDN"))),
            (Some(_), Some(Ok(_))) if photo.gif_failed && !cx.reduce_motion() => (
                None,
                Some(tr("Animation unavailable. Showing still preview.")),
            ),
            _ => (None, None),
        };

        // The dialog is centered. Detail and preview updates must not resize it.
        div()
            .flex()
            .gap_3()
            .min_h_0()
            .flex_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(loupe_media_well(
                        photo,
                        thumbnail,
                        loading_label.is_some(),
                        step,
                        window,
                        cx,
                    ))
                    .child(
                        div()
                            .id("photos-loupe-preview-status")
                            .role(Role::Status)
                            .h_6()
                            .flex_none()
                            .flex()
                            .items_center()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .when_some(loading_label, StatefulInteractiveElement::aria_label)
                            .when(
                                loading_label.is_some()
                                    && (thumbnail.is_some()
                                        || photo.preview.as_ref().is_some_and(Result::is_ok)
                                        || photo.gif_preview.is_some()),
                                |slot| {
                                    slot.child(
                                        div()
                                            .id(LOUPE_PREVIEW_LOADING_SELECTOR)
                                            .debug_selector(|| {
                                                LOUPE_PREVIEW_LOADING_SELECTOR.to_owned()
                                            })
                                            .w_16()
                                            .child(Skeleton::new().h_2().rounded_full()),
                                    )
                                },
                            )
                            .when_some(preview_error, |slot, label| {
                                slot.aria_label(label).child(
                                    div()
                                        .debug_selector(|| LOUPE_PREVIEW_ERROR_SELECTOR.to_owned())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(label),
                                )
                            })
                            .when(gallery_refresh_failed, |slot| {
                                slot.child(
                                    Button::new("photos-loupe-retry-refresh")
                                        .debug_selector(|| "photos-loupe-retry-refresh".to_owned())
                                        .small()
                                        .ghost()
                                        .label(tr("Retry loading"))
                                        .disabled(self.loading)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if this.loupe_is_active(window, cx) {
                                                this.refresh(window, cx);
                                            }
                                        })),
                                )
                            }),
                    ),
            )
            // Only the image moves while stepping. Keep metadata and its controls still.
            .child(
                div()
                    .relative()
                    .w((window.rem_size() * 24.).min(px(400.)))
                    .max_w(gpui::relative(0.58))
                    .h_full()
                    .flex_none()
                    .child(self.loupe_details(photo, scroll, active, window, cx))
                    .when(active, |panel| panel.vertical_scrollbar(scroll)),
            )
    }

    fn loupe_details(
        &self,
        loupe: &Loupe,
        scroll: &ScrollHandle,
        active: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let panel = div()
            .id(LOUPE_DETAILS_SELECTOR)
            .debug_selector(|| LOUPE_DETAILS_SELECTOR.to_owned())
            .flex()
            .flex_col()
            .gap_1p5()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .size_full()
            .pl_2()
            .pr_4()
            .pt_1()
            .pb_3()
            .child(eyebrow(tr("LIBRARY RECORD"), cx));
        let Some(detail) = &loupe.detail else {
            return if let Some(error) = &loupe.error {
                panel.child(
                    Alert::error("photos-loupe-details-error", error.text().to_owned())
                        .title(tr("Photo details unavailable"))
                        .small(),
                )
            } else {
                let color = cx.theme().skeleton;
                panel.child(
                    div()
                        .debug_selector(|| LOUPE_DETAILS_LOADING_SELECTOR.to_owned())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_2()
                        .children([164., 112., 198.].map(|width| {
                            div()
                                .w(px(width))
                                .max_w_full()
                                .h_2()
                                .rounded_full()
                                .bg(color)
                        })),
                )
            };
        };
        let photo = &detail.item;
        let revision = loupe.action_revision;
        let cover_busy = loupe.cover_busy || self.cover_in_flight;
        let can_pick = active
            && !cover_busy
            && !loupe.detail_refreshing
            && loupe.error.is_none()
            && loupe.pending_offset.is_none()
            && loupe.cover_slot.is_some();
        let weibo_url = w2g_desktop::formatting::format_weibo_url(detail);
        panel
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .mb_1()
                    .child(gpui::text!({
                        let mut label = format!(
                            "{} · {}",
                            photo_status_label(&photo.status),
                            loupe.album_name().unwrap_or(tr("Unassigned")),
                        );
                        if let Some(name) = detail
                            .screen_name
                            .as_deref()
                            .filter(|name| !name.trim().is_empty())
                        {
                            label.push_str(" · ");
                            label.push_str(name);
                        }
                        label
                    })),
            )
            .child(
                row()
                    .mb_1()
                    .debug_selector(|| LOUPE_DETAILS_ACTIONS_SELECTOR.to_owned())
                    .child(
                        Button::new(("photos-loupe-cover", revision))
                            .debug_selector(|| "photos-loupe-cover".to_owned())
                            .label(if cover_busy {
                                tr("Setting cover…")
                            } else {
                                tr("Set as cover")
                            })
                            .tooltip(tr(
                                "Saves this selection and requests a Google Photos cover update.",
                            ))
                            .disabled(!can_pick)
                            .when(active, |button| {
                                button.track_focus(&self.loupe_details_scroll.actions[0])
                            })
                            .tab_stop(can_pick)
                            .when(can_pick, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    if this.loupe.action_revision == revision
                                        && this.loupe_is_active(window, cx)
                                    {
                                        this.pick_cover(cx);
                                    }
                                }))
                            }),
                    )
                    .when(!self.runtime.is_demo(), |row| {
                        row.child(
                            Button::new(("photos-loupe-weibo", revision))
                                .debug_selector(|| "photos-loupe-weibo".to_owned())
                                .label(tr("Open on Weibo"))
                                .disabled(!active)
                                .when(active, |button| {
                                    button
                                        .track_focus(&self.loupe_details_scroll.actions[1])
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if this.loupe.action_revision == revision
                                                && this.loupe_is_active(window, cx)
                                            {
                                                cx.open_url(&weibo_url);
                                            }
                                        }))
                                })
                                .hover_icon(IconName::ExternalLink),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap_2()
                    .when_some(
                        loupe.cover_result.as_ref().filter(|_| active),
                        |row, outcome| row.child(cover_feedback(outcome)),
                    )
                    .when_some(loupe.error.as_ref(), |row, error| {
                        row.child(
                            Alert::error("photos-loupe-refresh-error", error.text().to_owned())
                                .title(tr("Last recorded photo details"))
                                .small(),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("File name")),
                            )
                            .child(div().text_sm().whitespace_normal().child(gpui::text!(
                                    detail
                                        .item
                                        .filename
                                        .as_deref()
                                        .filter(|name| !name.trim().is_empty())
                                        .unwrap_or("—")
                                        .to_owned()
                                ))),
                    )
                    .child(ledger_metadata(detail, false, cx)),
            )
            .child(div().children(ledger_post(detail, cx)))
            .child(
                Button::new(("photos-loupe-technical", revision))
                    .debug_selector(|| "photos-loupe-technical".to_owned())
                    .ghost()
                    .w_full()
                    .label(tr("Technical details"))
                    .icon(if loupe.technical_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .aria_expanded(loupe.technical_expanded)
                    .disabled(!active)
                    .when(active, |button| {
                        button
                            .track_focus(&self.loupe_details_scroll.actions[2])
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.loupe.action_revision == revision
                                    && this.loupe_is_active(window, cx)
                                {
                                    this.toggle_technical_details(cx);
                                }
                            }))
                    }),
            )
            .when(loupe.technical_expanded, |panel| {
                panel
                    // DescriptionList clips its own overflow. Give all rows their intrinsic
                    // height so that only the inspector scrolls, above the copy buttons.
                    .child(div().flex_none().child(ledger_metadata(detail, true, cx)))
                    .children(ledger_copy_rows(
                        detail,
                        active.then_some(&self.loupe_details_scroll.copies),
                        window.use_keyed_state(("loupe-copy-feedback", revision), cx, |_, _| {
                            CopyFeedback::default()
                        }),
                        revision,
                        cx,
                    ))
                    .children(ledger_error(detail, cx))
            })
    }
}

fn loupe_media_well(
    photo: &Loupe,
    thumbnail: Option<&Arc<gpui::RenderImage>>,
    loading: bool,
    step: SlideFadeSample,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let gif = photo.gif_preview.as_ref().filter(|_| !cx.reduce_motion());
    let preview = gif
        .filter(|image| image.frame_count() > 1)
        .or_else(|| {
            photo
                .preview
                .as_ref()
                .and_then(|result| result.as_ref().ok())
        })
        .or(gif);
    let version = photo.version;
    let opacity = if photo.fade_preview && preview.is_some() {
        motion::thumb_fade_opacity(gpui::ElementId::from(("loupe-hi-res", version)), window, cx)
    } else {
        1.
    };
    let image = preview.or(thumbnail).map(|image| {
        let underlay = thumbnail.filter(|_| opacity < 1.).cloned();
        let image = Arc::clone(image);
        let source = image.size(0);
        let provisional = preview.is_none();
        let known_long_width = photo
            .recorded_dimensions()
            .filter(|&(w, h)| h > w.saturating_mul(2))
            .map(|(w, _)| w);
        let scroll = photo.media_scroll.clone();
        let frame = gpui::container_query(move |well, window, cx| {
            let scale = window.scale_factor();
            let pixel = px(1. / scale);
            if well.width < pixel || well.height < pixel {
                return div().size_full();
            }
            if source.width.0 <= 0 || source.height.0 <= 0 {
                return div().size_full();
            }
            let step_opacity = (0.25 + 0.75 * step.opacity).min(1.);
            // A gallery tile may only show the beginning of a strip. Use its
            // recorded original width while loading; a settled preview may
            // be smaller, so never enlarge that raster beyond its device pixels.
            let long = source.height.0 > source.width.0.saturating_mul(2)
                || (provisional && known_long_width.is_some());
            let useful_width = if provisional {
                known_long_width.unwrap_or(source.width.0 as u32)
            } else {
                source.width.0 as u32
            };
            let strip_width = strip_width(well.width, useful_width, window);
            let scaled_height = |size: gpui::Size<gpui::DevicePixels>| {
                window
                    .pixel_snap(strip_width * (size.height.0 as f32 / size.width.0 as f32))
                    .max(pixel)
            };
            let underlay = underlay.map(|thumb| {
                let height = long.then(|| scaled_height(thumb.size(0)));
                (thumb, height)
            });
            let media =
                |width: gpui::Pixels, height: gpui::Pixels, window: &mut Window, cx: &mut App| {
                    let raster =
                        super::loupe_raster::display_still(&image, width, height, window, cx);
                    div()
                        .relative()
                        .flex_none()
                        .w(width)
                        .h(height)
                        .overflow_hidden()
                        .when_some(underlay, |frame, (thumb, thumb_height)| {
                            let strip = thumb_height.is_some();
                            let thumb_height = thumb_height.unwrap_or(height);
                            frame.child(
                                img(thumb)
                                    .debug_selector(|| "photos-loupe-underlay".to_owned())
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .w(width)
                                    .h(thumb_height)
                                    .aspect_ratio(width / thumb_height)
                                    .object_fit(if strip {
                                        ObjectFit::Fill
                                    } else {
                                        ObjectFit::Contain
                                    }),
                            )
                        })
                        .child(
                            // A keyed image lets GPUI advance GIF frames and reset on selection.
                            img(raster)
                                .id(("photos-loupe-media", version))
                                .size_full()
                                .aspect_ratio(width / height)
                                .object_fit(ObjectFit::Fill)
                                .opacity(opacity)
                                .debug_selector(|| LOUPE_IMAGE_SELECTOR.to_owned()),
                        )
                };
            if long {
                let height = scaled_height(source);
                let anchor_width =
                    window.use_keyed_state(("loupe-strip-width", version), cx, |_, _| strip_width);
                let previous_width = *anchor_width.read(cx);
                if previous_width != strip_width {
                    // A smaller fallback or a changed display scale should
                    // keep the same source row at the top, rather than the
                    // old logical-pixel offset. The scroll layout clamps it.
                    scroll.set_offset(point(
                        px(0.),
                        scroll.offset().y * (strip_width / previous_width),
                    ));
                    anchor_width.update(cx, |width, _| *width = strip_width);
                }
                return div()
                    .relative()
                    .size_full()
                    .opacity(step_opacity)
                    .child(
                        div()
                            .id(("photos-loupe-scroll", version))
                            .role(Role::Region)
                            .aria_label(tr("Photo preview"))
                            .size_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(media(strip_width, height, window, cx)),
                    )
                    .vertical_scrollbar(&scroll);
            }
            // Keep the first displayed ratio in either load order, but only for
            // differences within a single pixel of the smaller raster.
            let first = *window
                .use_keyed_state(("loupe-image-size", version), cx, |_, _| source)
                .read(cx);
            let (w, h) = (i64::from(source.width.0), i64::from(source.height.0));
            let (fw, fh) = (i64::from(first.width.0), i64::from(first.height.0));
            let reference = if (w * fh - h * fw).abs() <= w.max(h).max(fw).max(fh) {
                first
            } else {
                source
            };
            let frame =
                LOUPE_IMAGE_FIT.get_bounds(gpui::Bounds::new(Default::default(), well), reference);
            // Use the snapped Contain rectangle's ratio for the image leaf:
            // otherwise Taffy can re-expand the rounded width into a height
            // that exceeds the well. A subpixel short side still gets one
            // physical pixel, preserving visibility without clipping.
            let width = window.pixel_snap(frame.size.width).clamp(pixel, well.width);
            let height = window
                .pixel_snap(frame.size.height)
                .clamp(pixel, well.height);
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .opacity(step_opacity)
                .child(media(width, height, window, cx))
        })
        .absolute()
        .inset_0()
        .size_full();
        MotionOffset::new(frame, step.offset)
    });
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .bg(recessed_well_surface(cx))
        .debug_selector(|| LOUPE_WELL_SELECTOR.to_owned())
        .children(image)
        .when(
            loading && preview.is_none() && thumbnail.is_none(),
            |well| {
                well.child(
                    div()
                        .id(LOUPE_WELL_LOADING_SELECTOR)
                        .debug_selector(|| LOUPE_WELL_LOADING_SELECTOR.to_owned())
                        .absolute()
                        .inset_0()
                        .p_3()
                        .child(Skeleton::new().secondary().size_full().rounded_md()),
                )
            },
        )
}

fn file_size(bytes: i64) -> String {
    if bytes < 0 {
        return "—".to_owned();
    }
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", value / 1024.)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MiB", value / (1024. * 1024.))
    } else {
        format!("{:.2} GiB", value / (1024. * 1024. * 1024.))
    }
}

fn ledger_metadata(detail: &PhotoDetail, technical: bool, cx: &App) -> DescriptionList {
    let p = &detail.item;
    let none = "—";
    let metadata = if technical {
        vec![
            ("UID", p.uid.clone()),
            (tr("Photo score"), format!("{:.1}", p.photo_score)),
            (
                tr("Face confidence"),
                p.face_confidence
                    .map_or_else(|| none.to_owned(), |v| format!("{:.1}%", v * 100.0)),
            ),
            (
                tr("Face count"),
                detail
                    .face_count
                    .map_or_else(|| none.to_owned(), |v| v.to_string()),
            ),
            (
                tr("File bytes"),
                p.final_bytes
                    .filter(|bytes| *bytes >= 0)
                    .map_or_else(|| none.to_owned(), number),
            ),
            (
                tr("Post frame"),
                format!("{} / {} ({})", p.pic_idx, p.total_pics, p.ext),
            ),
            (
                tr("Caption"),
                message(
                    if detail.caption_attempts == 1 {
                        "{} ({} attempt)"
                    } else {
                        "{} ({} attempts)"
                    },
                    &[
                        &match p.caption_status.as_str() {
                            "" => tr("Pending"),
                            "applied" => tr("Applied"),
                            "failed" => tr("Failed"),
                            unknown => unknown,
                        },
                        &detail.caption_attempts,
                    ],
                ),
            ),
            (
                "pHash",
                detail.phash.clone().unwrap_or_else(|| none.to_owned()),
            ),
        ]
    } else {
        vec![
            (
                tr("Dimensions"),
                p.width
                    .zip(p.height)
                    .map_or_else(|| none.to_owned(), |(w, h)| format!("{w} × {h}")),
            ),
            (
                tr("File size"),
                p.final_bytes.map_or_else(|| none.to_owned(), file_size),
            ),
            (
                tr("Taken (UTC+8)"),
                p.taken_at
                    .as_deref()
                    .and_then(format_weibo_datetime)
                    .or_else(|| p.taken_at.clone())
                    .unwrap_or_else(|| none.to_owned()),
            ),
            (
                tr("Uploaded"),
                p.uploaded_at
                    .as_deref()
                    .and_then(parse_stored_datetime)
                    .and_then(w2g_core::datetime::ArchiveTimestamp::in_local_zone)
                    .map(|stamp| stamp.date_and_tooltip().1)
                    .or_else(|| p.uploaded_at.clone())
                    .unwrap_or_else(|| none.to_owned()),
            ),
        ]
    };
    DescriptionList::horizontal()
        .bordered(false)
        .columns(1)
        .label_width(gpui::relative(0.40))
        .small()
        .children(
            metadata
                .into_iter()
                .enumerate()
                .map(|(index, (label, value))| {
                    DescriptionItem::new(
                        div()
                            .py_0p5()
                            .pr_2()
                            .text_color(cx.theme().muted_foreground)
                            .child(gpui::text!(
                                id = (
                                    if technical {
                                        "loupe-technical-label"
                                    } else {
                                        "loupe-metadata-label"
                                    },
                                    index
                                ),
                                label
                            ))
                            .into_any_element(),
                    )
                    .value(
                        div()
                            .when(technical, |el| {
                                el.debug_selector(move || {
                                    format!("photos-loupe-technical-value-{index}")
                                })
                            })
                            .py_0p5()
                            .text_sm()
                            .when(value == none, |el| {
                                el.text_color(cx.theme().muted_foreground)
                            })
                            .child(gpui::text!(
                                id = (
                                    if technical {
                                        "loupe-technical-value"
                                    } else {
                                        "loupe-metadata-value"
                                    },
                                    index
                                ),
                                value
                            ))
                            .into_any_element(),
                    )
                }),
        )
}

// Keep the possibly partial outcome with its action in the modal, not in a hidden shell toast.
fn cover_feedback(outcome: &CoverPickResult) -> Div {
    let text = outcome.text();
    let message = match outcome {
        CoverPickResult::Applying(_) => div()
            .id("loupe-cover-started")
            .role(Role::Status)
            .aria_label(text.clone())
            .text_sm()
            .child(gpui::text!(text))
            .into_any_element(),
        CoverPickResult::Moved
        | CoverPickResult::NoDestination(_)
        | CoverPickResult::NoMatch(_) => Alert::warning("loupe-cover-warning", text)
            .small()
            .into_any_element(),
        CoverPickResult::ApplyFailed { .. } | CoverPickResult::PickFailed(_) => {
            Alert::error("loupe-cover-error", text)
                .small()
                .into_any_element()
        }
    };
    div()
        .debug_selector(|| "photos-loupe-cover-receipt".into())
        .child(message)
}

fn ledger_copy_rows(
    detail: &PhotoDetail,
    handles: Option<&[FocusHandle; 3]>,
    receipt: Entity<CopyFeedback>,
    revision: u64,
    cx: &Context<'_, PhotosPane>,
) -> impl Iterator<Item = gpui::AnyElement> {
    let muted = cx.theme().muted_foreground;
    let photo = &detail.item;
    [
        ("PID", Some(&photo.pid)),
        (tr("Post ID"), Some(&photo.post_id)),
        (tr("Media key"), detail.media_key.as_ref()),
    ]
    .into_iter()
    .zip(LOUPE_COPY_SELECTORS)
    .enumerate()
    .filter_map(move |(ix, ((label, value), selector))| {
        let value = value?.clone();
        let receipt = receipt.clone();
        let copied = handles.is_some() && receipt.read(cx).copied(selector);
        Some(
            Button::new((selector, revision))
                .small()
                .ghost()
                .w_full()
                .disabled(handles.is_none())
                .when_some(handles, |button, handles| button.track_focus(&handles[ix]))
                .debug_selector(move || selector.to_owned())
                .accessibility_label(message("Copy {}: {}", &[&label, &value]))
                .when_else(
                    copied,
                    |button| {
                        let status = message("Copied {}", &[&label]);
                        button.label(status.clone()).accessible_description(status)
                    },
                    |button| button.label(message("Copy {}", &[&label])),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(value.clone()),
                )
                .when(handles.is_some(), |button| {
                    button.on_click(cx.listener(move |this, _, window, cx| {
                        if this.loupe.action_revision == revision
                            && this.loupe_is_active(window, cx)
                        {
                            receipt.update(cx, |state, cx| state.copy(selector, value.clone(), cx));
                        }
                    }))
                })
                .hover_icon(if copied { IconName::Check } else { icons::COPY }),
        )
    })
}

fn ledger_error(detail: &PhotoDetail, cx: &App) -> Option<Div> {
    let photo = &detail.item;
    photo.last_error.as_ref().map(|error| {
        div()
            .mt_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().danger.opacity(0.10))
            .text_xs()
            .text_color(cx.theme().danger)
            .child(message(
                "Last error (attempt {}): {}",
                &[&photo.attempts, &error],
            ))
    })
}

fn ledger_post(detail: &PhotoDetail, cx: &App) -> Option<Div> {
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    detail.post_content.clone().map(move |post| {
        div()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(tr("Weibo post")),
            )
            .child(div().text_sm().whitespace_normal().child(post))
    })
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn loupe_media_well_respects_zero_and_one_device_pixel_viewports(cx: &mut gpui::TestAppContext) {
    use gpui::{Pixels, RenderImage, Size, size};
    use image::{Frame, Rgba, RgbaImage};

    struct Probe {
        photo: Loupe,
        viewport: Size<Pixels>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .w(self.viewport.width)
                    .h(self.viewport.height)
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(loupe_media_well(
                        &self.photo,
                        None,
                        false,
                        SlideFadeSample::default(),
                        window,
                        cx,
                    )),
            )
        }
    }

    cx.update(w2g_studio_core::theme::init_kit);
    let (probe, cx) = cx.add_window_view(|_, _| Probe {
        photo: Loupe::default(),
        viewport: size(px(1.), px(1.)),
    });
    for (width, height) in [(1, 1280), (1280, 1)] {
        let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
            width,
            height,
            Rgba([30, 90, 180, 255]),
        ))]));
        probe.update(cx, |probe, cx| {
            probe.photo.preview = Some(Ok(image));
            probe.photo.version += 1;
            cx.notify();
        });
        for scale in [1., 1.25, 1.5, 2.] {
            cx.simulate_scale_factor_change(scale);
            for (w, h) in [(0., 4.), (4., 0.), (1., 4.), (4., 1.), (1., 1.)] {
                probe.update(cx, |probe, cx| {
                    probe.viewport = size(px(w / scale), px(h / scale));
                    cx.notify();
                });
                cx.run_until_parked();
                cx.update(|window, app| window.draw(app).clear(app));
                let well = cx.debug_bounds(LOUPE_WELL_SELECTOR).unwrap();
                assert_eq!((f32::from(well.size.width) * scale).round(), w);
                assert_eq!((f32::from(well.size.height) * scale).round(), h);
                let image = cx.debug_bounds(LOUPE_IMAGE_SELECTOR);
                if w == 0. || h == 0. {
                    assert!(
                        image.is_none(),
                        "zero-sized axis must not paint a fake pixel"
                    );
                } else {
                    let image = image.expect("a real device pixel remains visible");
                    let edges = |bounds: gpui::Bounds<Pixels>| {
                        [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
                            .map(|edge| (f32::from(edge) * scale).round() as i32)
                    };
                    let [left, top, right, bottom] = edges(well);
                    let [il, it, ir, ib] = edges(image);
                    assert!(left <= il && top <= it && right >= ir);
                    if height > 2 * width {
                        assert_eq!(it, top);
                        assert!(ib >= bottom);
                    } else {
                        assert!(ib <= bottom);
                    }
                    assert!(ir > il && ib > it);
                }
            }
        }
    }

    // A very wide well must not enlarge a narrow 551px source, and a
    // higher-resolution strip is intentionally capped at a reading width.
    for scale in [1., 1.25, 1.5, 2.] {
        cx.simulate_scale_factor_change(scale);
        cx.update(|window, _| {
            let width = strip_width(px(1458.), 551, window);
            assert!((f32::from(width) * scale - 551.).abs() < 0.01);
            assert_eq!(strip_width(px(1458.), 2000, window), px(640.));
            assert_eq!(strip_width(px(200.), 2000, window), px(200.));
        });
    }
}
