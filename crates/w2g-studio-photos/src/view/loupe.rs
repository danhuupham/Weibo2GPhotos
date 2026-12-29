use super::{photo_status_label, row};
use crate::PhotosPane;
use gpui::prelude::*;
use gpui::{
    App, ClickEvent, ClipboardItem, Context, Div, FocusHandle, FontWeight, KeyDownEvent, ObjectFit,
    Role, SharedString, Stateful, Window, div, img, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::description_list::{DescriptionItem, DescriptionList};
use gpui_component::dialog::{Dialog, DialogEntrance};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex};
use std::sync::Arc;
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};
use w2g_db::queries::PhotoDetail;
use w2g_studio_core::input::{content_viewport, number};
use w2g_studio_core::locale::{message, tr};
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

impl PhotosPane {
    pub(crate) fn loupe_dialog(
        &self,
        dialog: Dialog,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let _palette = paint_scope(cx);
        let Some((uid, pid)) = self.loupe.target.as_ref() else {
            return dialog;
        };
        let title: SharedString = self
            .loupe
            .detail
            .as_ref()
            .and_then(|detail| detail.item.filename.as_deref())
            .filter(|filename| !filename.trim().is_empty())
            .map_or_else(|| format!("{uid} / {pid}"), str::to_owned)
            .into();
        let pane = cx.weak_entity();
        let viewport = content_viewport(window);
        let dialog_width = (viewport.width - window.rem_size() * 3.).min(px(1100.));
        dialog
            .title(tr("Photo preview"))
            .w(dialog_width)
            .h(viewport.height * 0.8)
            .p_4()
            .centered()
            .entrance(DialogEntrance::None)
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_cancel({
                let cancel = cx.listener(Self::close_active_loupe);
                move |event, window, cx| {
                    cancel(event, window, cx);
                    false
                }
            })
            // Kit derives the dialog name from a plain title. Fill the
            // title and body slots together so the filename is the sole visible heading.
            .content(move |content, _, app| {
                let Some(pane) = pane.upgrade() else {
                    return content;
                };
                let _palette = paint_scope(app);
                content
                    .absolute()
                    .inset_0()
                    .size_full()
                    .py_1()
                    .bg(app.theme().background)
                    .child(pane.update(app, |pane, cx| pane.loupe_content(title.clone(), cx)))
            })
    }

    fn loupe_content(&self, title: SharedString, cx: &mut Context<'_, Self>) -> Stateful<Div> {
        let nav = [(-1, tr("Previous"), "←"), (1, tr("Next"), "→")];
        div()
            .id("photo-loupe")
            .track_focus(&self.loupe_focus)
            .key_context("StudioPhotoDialog")
            .on_key_down(cx.listener(Self::loupe_key))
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
                    .child(
                        div()
                            .id("photos-loupe-title")
                            .debug_selector(|| "photos-loupe-title".to_owned())
                            .role(Role::Heading)
                            .aria_label(title.clone())
                            .tooltip({
                                let title = title.clone();
                                move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(title.clone())
                                        .build(window, cx)
                                }
                            })
                            .flex_1()
                            .min_w_0()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(gpui::relative(1.25))
                            .truncate()
                            .child(title),
                    )
                    .children(
                        nav.into_iter()
                            .enumerate()
                            .map(|(index, (delta, label, key))| {
                                let enabled = self.neighbour(delta).is_some();
                                Button::new(("photos-loupe-nav", index))
                                    .label(label)
                                    .accessibility_label(format!("{label} ({key})"))
                                    .debug_selector(|| format!("kbd:{key}"))
                                    .when_else(
                                        delta < 0,
                                        |button| button.icon(IconName::ArrowLeft),
                                        |button| {
                                            button.child(Icon::new(IconName::ArrowRight).size_4())
                                        },
                                    )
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
                            .icon(IconName::Close)
                            .label(tr("Close"))
                            .debug_selector(|| "photos-loupe-close".to_owned())
                            .on_click(cx.listener(Self::close_active_loupe)),
                    ),
            )
            .child(self.loupe_body(cx))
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
        if event.keystroke.modifiers == gpui::Modifiers::none() {
            let delta = match event.keystroke.key.as_str() {
                "left" => -1,
                "right" => 1,
                _ => return,
            };
            self.step_loupe(delta, window, cx);
            cx.stop_propagation();
        }
    }

    fn loupe_body(&self, cx: &mut Context<'_, Self>) -> Div {
        let detail = self.loupe.detail.as_ref();
        let thumbnail = self
            .loupe
            .target
            .as_ref()
            .and_then(|key| self.thumbnails.get(key))
            .and_then(|result| result.as_ref().ok());
        let preview = self
            .loupe
            .preview
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .or(thumbnail);
        let (loading_label, preview_error) = match (detail, &self.loupe.preview) {
            (None, _) if self.loupe.error.is_none() => (Some(tr("Loading photo details…")), None),
            (Some(_), None) => (Some(tr("Loading preview…")), None),
            (Some(_), Some(Err(_))) => (None, Some(tr("Full preview unavailable from Sina CDN"))),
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
                        preview,
                        self.loupe.version,
                        loading_label.is_some(),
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
                            .when(loading_label.is_some() && preview.is_some(), |slot| {
                                slot.child(
                                    div()
                                        .id(LOUPE_PREVIEW_LOADING_SELECTOR)
                                        .debug_selector(|| {
                                            LOUPE_PREVIEW_LOADING_SELECTOR.to_owned()
                                        })
                                        .w_16()
                                        .child(Skeleton::new().h_2().rounded_full()),
                                )
                            })
                            .when_some(preview_error, |slot, label| {
                                slot.aria_label(label).child(
                                    div()
                                        .debug_selector(|| LOUPE_PREVIEW_ERROR_SELECTOR.to_owned())
                                        .min_w_0()
                                        .truncate()
                                        .child(label),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .relative()
                    .w(gpui::rems(20.))
                    .max_w(gpui::relative(0.58))
                    .h_full()
                    .flex_none()
                    .child(self.loupe_details(detail, cx))
                    .vertical_scrollbar(&self.loupe_details_scroll.handle),
            )
    }

    fn loupe_details(
        &self,
        detail: Option<&PhotoDetail>,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let scroll = &self.loupe_details_scroll;
        let panel = div()
            .id(LOUPE_DETAILS_SELECTOR)
            .debug_selector(|| LOUPE_DETAILS_SELECTOR.to_owned())
            .flex()
            .flex_col()
            .gap_1p5()
            .overflow_y_scroll()
            .track_scroll(&scroll.handle)
            .size_full()
            .pl_2()
            .pr_4()
            .pt_1()
            .pb_3()
            .child(eyebrow(tr("LIBRARY RECORD"), cx));
        let Some(detail) = detail else {
            return if let Some(error) = &self.loupe.error {
                panel.child(
                    Alert::error("photos-loupe-details-error", error.clone())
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
        let can_pick = !self.loupe.cover_busy && self.loupe.cover_slot.is_some();
        let weibo_url = w2g_desktop::formatting::format_weibo_url(detail);
        panel
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .mb_1()
                    .child(gpui::text!(format!(
                        "{} · {} · {}",
                        photo_status_label(&photo.status),
                        photo.album_name.as_deref().unwrap_or(tr("Unassigned")),
                        detail.screen_name.as_deref().unwrap_or(&photo.uid)
                    ))),
            )
            .child(
                row()
                    .mb_1()
                    .debug_selector(|| LOUPE_DETAILS_ACTIONS_SELECTOR.to_owned())
                    .child(
                        Button::new("photos-loupe-cover")
                            .label(if self.loupe.cover_busy {
                                tr("Setting cover…")
                            } else {
                                tr("Set as cover")
                            })
                            .tooltip(tr(
                                "Saves this selection and requests a Google Photos cover update.",
                            ))
                            .disabled(!can_pick)
                            .track_focus(&scroll.actions[0])
                            .tab_stop(can_pick)
                            .when(can_pick, |el| {
                                el.on_click(cx.listener(|this, _, window, cx| {
                                    if this.loupe_is_active(window, cx) {
                                        this.pick_cover(cx);
                                    }
                                }))
                            }),
                    )
                    .when(!self.runtime.is_demo(), |row| {
                        row.child(
                            Button::new("photos-loupe-weibo")
                                .icon(IconName::ExternalLink)
                                .label(tr("Open on Weibo"))
                                .track_focus(&scroll.actions[1])
                                .on_click(move |_, _, cx| cx.open_url(&weibo_url)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap_2()
                    .when_some(self.loupe.cover_result.as_ref(), |row, outcome| {
                        row.child(gpui::text!(outcome.text()))
                    })
                    .child(ledger_metadata(detail, cx)),
            )
            .children(ledger_copy_rows(detail, &scroll.copies, cx))
            .children(ledger_tail(detail, cx))
    }
}

fn loupe_media_well(
    preview: Option<&Arc<gpui::RenderImage>>,
    version: u64,
    loading: bool,
    cx: &App,
) -> Div {
    let image = preview.map(|image| {
        let image = Arc::clone(image);
        let source = image.size(0);
        gpui::container_query(move |well, window, cx| {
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
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(image)
                        .flex_none()
                        .w(frame.size.width)
                        .h(frame.size.height)
                        .aspect_ratio(reference.width.0 as f32 / reference.height.0 as f32)
                        .object_fit(ObjectFit::Fill)
                        .debug_selector(|| LOUPE_IMAGE_SELECTOR.to_owned()),
                )
        })
        .absolute()
        .inset_0()
        .size_full()
    });
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .border_1()
        .border_color(cx.theme().border)
        .rounded_lg()
        .overflow_hidden()
        .bg(recessed_well_surface(cx))
        .debug_selector(|| LOUPE_WELL_SELECTOR.to_owned())
        .children(image)
        .when(loading && preview.is_none(), |well| {
            well.child(
                div()
                    .id(LOUPE_WELL_LOADING_SELECTOR)
                    .debug_selector(|| LOUPE_WELL_LOADING_SELECTOR.to_owned())
                    .absolute()
                    .inset_0()
                    .p_3()
                    .child(Skeleton::new().secondary().size_full().rounded_md()),
            )
        })
}

fn ledger_metadata(detail: &PhotoDetail, cx: &App) -> DescriptionList {
    let p = &detail.item;
    let none = "—";
    let metadata = vec![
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
            tr("Dimensions"),
            p.width
                .zip(p.height)
                .map_or_else(|| none.to_owned(), |(w, h)| format!("{w} × {h}")),
        ),
        (
            tr("File bytes"),
            p.final_bytes.map_or_else(|| none.to_owned(), number),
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
            tr("Upload time (device time zone)"),
            p.uploaded_at
                .as_deref()
                .and_then(parse_stored_datetime)
                .and_then(w2g_core::datetime::ArchiveTimestamp::in_local_zone)
                .map(w2g_core::datetime::ArchiveTimestamp::minute_label)
                .or_else(|| p.uploaded_at.clone())
                .unwrap_or_else(|| none.to_owned()),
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
    ];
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
                            .child(gpui::text!(id = ("loupe-metadata-label", index), label))
                            .into_any_element(),
                    )
                    .value(
                        div()
                            .py_0p5()
                            .text_sm()
                            .when(value == none, |el| {
                                el.text_color(cx.theme().muted_foreground)
                            })
                            .child(gpui::text!(id = ("loupe-metadata-value", index), value))
                            .into_any_element(),
                    )
                }),
        )
}

fn ledger_copy_rows(
    detail: &PhotoDetail,
    handles: &[FocusHandle; 3],
    cx: &App,
) -> impl Iterator<Item = Button> {
    let muted = cx.theme().muted_foreground;
    let photo = &detail.item;
    [
        ("PID", Some(&photo.pid)),
        (tr("Post ID"), Some(&photo.post_id)),
        (tr("Media key"), detail.media_key.as_ref()),
    ]
    .into_iter()
    .zip(handles)
    .zip(LOUPE_COPY_SELECTORS)
    .filter_map(move |(((label, value), handle), selector)| {
        let value = value?.clone();
        Some(
            Button::new(SharedString::from(format!("photos-copy-{label}")))
                .small()
                .ghost()
                .w_full()
                .icon(IconName::Copy)
                .track_focus(handle)
                .debug_selector(move || selector.to_owned())
                .accessibility_label(message("Copy {}: {}", &[&label, &value]))
                .label(message("Copy {}", &[&label]))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(value.clone()),
                )
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                }),
        )
    })
}

fn ledger_tail(detail: &PhotoDetail, cx: &App) -> impl Iterator<Item = Div> {
    let photo = &detail.item;
    let error = photo.last_error.as_ref().map(|error| {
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
    });
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    error
        .into_iter()
        .chain(detail.post_content.clone().map(move |post| {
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
        }))
}
