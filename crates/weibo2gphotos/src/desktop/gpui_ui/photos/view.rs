use std::sync::Arc;

use crate::desktop::gpui_ui::theme::{paint_scope, rgb};
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Div, ElementId, Focusable as _, KeyDownEvent,
    ObjectFit, Role, SharedString, Stateful, Window, div, img, prelude::*, px,
};
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};
use w2g_core::text::{vietnamese_fold, vietnamese_sort_key};
use w2g_db::queries::{PhotoDetail, PhotoItem, PhotoSortOrder};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome};

use super::PhotosPane;
use super::state::{PhotoKey, photo_key};

const TEXT: u32 = 0x00e5_edf7;
const MUTED: u32 = 0x00a4_b6cc;
const SURFACE: u32 = 0x0017_2638;
const OUTLINE: u32 = 0x0034_4b64;
const ACCENT: u32 = 0x0079_b8ff;
const ERROR: u32 = 0x00ff_a1a1;

const SORTS: &[(PhotoSortOrder, &str)] = &[
    (PhotoSortOrder::Newest, "Newest taken"),
    (PhotoSortOrder::Oldest, "Oldest taken"),
    (PhotoSortOrder::Uploads, "Latest uploaded"),
    (PhotoSortOrder::Score, "Highest score"),
];
const STATUSES: &[(&str, &str)] = &[
    ("", "All statuses"),
    ("uploaded", "Uploaded"),
    ("pending", "Pending"),
    ("failed", "Failed"),
    ("duplicate", "Duplicate"),
    ("gif", "GIF"),
    ("no_face", "No face"),
    ("multi_face", "Multiple faces"),
    ("invalid_ratio", "Invalid ratio"),
    ("trashed", "Trashed"),
];

#[derive(Clone, Copy)]
pub(super) enum Picker {
    Album,
    Account,
}

fn row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(enabled)
        .rounded_md()
        .border_1()
        .border_color(rgb(if active { ACCENT } else { OUTLINE }))
        .bg(rgb(SURFACE))
        .px_3()
        .py_1()
        .text_color(rgb(if enabled { TEXT } else { MUTED }))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|el| el.bg(rgb(0x0024_4565)))
                .focus_visible(|el| el.border_color(rgb(ACCENT)))
        })
        .child(label)
}

impl PhotosPane {
    fn panel_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            if self.cleanup_review.take().is_none() {
                if self.loupe.target.is_some() {
                    self.close_loupe(cx);
                } else if self.picker.take().is_none() {
                    self.selection.clear();
                }
            }
            cx.stop_propagation();
            cx.notify();
        } else if self.cleanup_review.is_none() && self.loupe.target.is_some() {
            let delta = match key {
                "left" => -1,
                "right" => 1,
                _ => 0,
            };
            if delta != 0
                && let Some((uid, pid)) = self.neighbour(delta)
            {
                self.open_photo(uid, pid, cx);
                cx.stop_propagation();
            }
        } else if self.cleanup_review.is_none() && ctrl {
            match key {
                "f" => self.focus_search(window, cx),
                "left" => self.set_page(self.filters.page.saturating_sub(1), cx),
                "right" => self.set_page(self.filters.page.saturating_add(1), cx),
                _ => return,
            }
            cx.stop_propagation();
        }
    }

    fn filter_bar(&self, cx: &mut Context<'_, Self>) -> Div {
        let album = if self.filters.album.is_empty() {
            "All albums"
        } else {
            &self.filters.album
        };
        let account = if self.filters.uid.is_empty() {
            "All accounts".to_owned()
        } else {
            self.users
                .iter()
                .find(|user| user.uid == self.filters.uid)
                .and_then(|user| user.screen_name.as_deref())
                .map_or_else(
                    || self.filters.uid.clone(),
                    |name| format!("{name} ({})", self.filters.uid),
                )
        };
        row()
            .child(
                button(
                    "photos-album",
                    album.to_owned(),
                    true,
                    !self.filters.album.is_empty(),
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_picker(Picker::Album, window, cx)),
                ),
            )
            .child(
                button(
                    "photos-account",
                    account,
                    true,
                    !self.filters.uid.is_empty(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_picker(Picker::Account, window, cx);
                })),
            )
            .child(
                div()
                    .w(px(245.))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            this.search_id = this.search_id.wrapping_add(1);
                            let value = this.note.read(cx).text().to_owned();
                            if this.filters.note != value {
                                this.filters.note = value;
                                this.change_filter(cx);
                            }
                        }
                    }))
                    .child(self.note.clone()),
            )
            .children(SORTS.iter().enumerate().map(|(index, (order, label))| {
                let order = *order;
                button(
                    ("photos-sort", index),
                    *label,
                    true,
                    order == self.filters.order,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.filters.order != order {
                        this.filters.order = order;
                        this.change_filter(cx);
                    }
                }))
            }))
            .child(
                button("photos-reset", "Reset filters", true, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.reset(cx);
                        this.refresh(cx);
                    },
                )),
            )
    }

    fn status_bar(&self, cx: &mut Context<'_, Self>) -> Div {
        row().children(STATUSES.iter().enumerate().map(|(index, (status, text))| {
            let status = *status;
            button(
                ("photos-status", index),
                *text,
                true,
                status == self.filters.status,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.filters.status != status {
                    status.clone_into(&mut this.filters.status);
                    this.change_filter(cx);
                }
            }))
        }))
    }

    fn open_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.picker = Some(picker);
        self.picker_search
            .update(cx, |input, cx| input.set_text("", cx));
        self.picker_search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn picker_options(&self, picker: Picker) -> Vec<(String, String)> {
        let mut options: Vec<_> = match picker {
            Picker::Album => self
                .albums
                .iter()
                .map(|album| {
                    (
                        album.album_name.clone(),
                        format!("{} ({})", album.album_name, album.uploaded),
                    )
                })
                .collect(),
            Picker::Account => self
                .users
                .iter()
                .filter(|user| {
                    self.filters.album.is_empty()
                        || user.albums.as_deref() == Some(&self.filters.album)
                })
                .map(|user| {
                    (
                        user.uid.clone(),
                        user.screen_name
                            .as_deref()
                            .filter(|name| !name.is_empty())
                            .map_or_else(
                                || user.uid.clone(),
                                |name| format!("{name} ({})", user.uid),
                            ),
                    )
                })
                .collect(),
        };
        options.sort_by_cached_key(|(_, label)| vietnamese_sort_key(label));
        options.insert(
            0,
            (
                String::new(),
                match picker {
                    Picker::Album => "All albums",
                    Picker::Account => "All accounts",
                }
                .to_owned(),
            ),
        );
        options
    }

    fn apply_picker(
        &mut self,
        picker: Picker,
        value: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.picker = None;
        match picker {
            Picker::Album if self.filters.album != value => {
                value.clone_into(&mut self.filters.album);
                if !value.is_empty()
                    && self
                        .users
                        .iter()
                        .filter(|user| user.uid == self.filters.uid)
                        .all(|user| user.albums.as_deref() != Some(value))
                {
                    self.filters.uid.clear();
                }
            }
            Picker::Account => value.clone_into(&mut self.filters.uid),
            Picker::Album => {}
        }
        self.focus.focus(window, cx);
        self.change_filter(cx);
    }

    fn picker_panel(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(picker) = self.picker else {
            return div().into_any_element();
        };
        let query = vietnamese_fold(self.picker_search.read(cx).text());
        let active = match picker {
            Picker::Album => &self.filters.album,
            Picker::Account => &self.filters.uid,
        };
        let options = self.picker_options(picker);
        div()
            .id("photos-picker")
            .border_1()
            .border_color(rgb(OUTLINE))
            .rounded_md()
            .bg(rgb(SURFACE))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.picker_search.clone())
            .child(
                div()
                    .id("photos-picker-options")
                    .overflow_y_scroll()
                    .max_h(px(180.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(
                        options
                            .into_iter()
                            .filter(|(value, label)| {
                                query.is_empty()
                                    || value.contains(&query)
                                    || vietnamese_fold(label).contains(&query)
                            })
                            .enumerate()
                            .map(|(index, (value, label))| {
                                let selected = &value == active;
                                button(("photos-picker-choice", index), label, true, selected)
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        this.apply_picker(picker, &value, win, cx);
                                    }))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn selection_bar(&self, cx: &mut Context<'_, Self>) -> Div {
        let items = self.page_items();
        let page_selected = self.selection.is_page_selected(items);
        let count = self.selection.selected.len();
        let visible = items
            .iter()
            .filter(|photo| self.selection.selected.contains_key(&photo_key(photo)))
            .count();
        let selected_label = if count > visible {
            format!("{count} selected ({} off this page)", count - visible)
        } else {
            format!("{count} selected")
        };
        let can_select = !self.loading && !self.busy && !items.is_empty();
        let select = button(
            "photos-select-page",
            if page_selected {
                "Deselect page"
            } else {
                "Select page"
            },
            can_select,
            page_selected,
        )
        .when(can_select, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                if let Some(page) = &this.page {
                    this.selection.toggle_page(&page.items);
                }
                cx.notify();
            }))
        });
        row()
            .child(selected_label)
            .child(select)
            .child(
                button(
                    "photos-clear",
                    "Clear selection",
                    count > 0 && !self.busy,
                    false,
                )
                .when(count > 0 && !self.busy, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| {
                        this.selection.clear();
                        cx.notify();
                    }))
                }),
            )
            .children(
                [
                    (PhotoActionKind::Trash, "Trash"),
                    (PhotoActionKind::Archive, "Archive"),
                    (PhotoActionKind::Unarchive, "Unarchive"),
                    (PhotoActionKind::Restore, "Restore"),
                ]
                .into_iter()
                .enumerate()
                .map(|(index, (kind, text))| {
                    let eligible = self.selection.targets(kind).len();
                    let enabled = !self.loading && !self.busy && eligible > 0;
                    button(
                        ("photos-action", index),
                        format!("{text} ({eligible})"),
                        enabled,
                        false,
                    )
                    .when(enabled, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.request_action(kind, cx)),
                        )
                    })
                }),
            )
            .when(self.busy, |el| el.child("Working…"))
    }

    fn gallery(&self, tile: f32, cx: &mut Context<'_, Self>) -> Stateful<Div> {
        let root = div()
            .id("photos-gallery")
            .flex()
            .flex_wrap()
            .gap_2()
            .overflow_y_scroll()
            .flex_1()
            .min_h_0();
        if self.loading && self.page.is_none() {
            return root.child("Loading photos…");
        }
        if let Some(error) = &self.error {
            return root.text_color(rgb(ERROR)).child(error.clone());
        }
        if self.page_items().is_empty() {
            return root.child("No photos match these filters.");
        }
        root.children(
            self.page_items()
                .iter()
                .enumerate()
                .map(|(index, photo)| self.tile(index, tile, photo, cx)),
        )
    }

    fn tile(&self, index: usize, size: f32, photo: &PhotoItem, cx: &mut Context<'_, Self>) -> Div {
        let key = photo_key(photo);
        let selected = self.selection.selected.contains_key(&key);
        let enabled = !self.loading && !self.busy;
        let preview = match self.thumbnails.get(&key) {
            Some(Ok(render)) => thumbnail(render, (size - 2., size - 52.), photo),
            Some(Err(_)) => div()
                .p_2()
                .child("Thumbnail unavailable")
                .into_any_element(),
            None => div().p_2().child("Loading thumbnail…").into_any_element(),
        };
        let can_open = enabled;
        let identify = photo.filename.as_deref().unwrap_or(&photo.pid).to_owned();
        let open = div()
            .id(("photo-tile", index))
            .role(Role::Button)
            .aria_label(format!("Inspect {identify}"))
            .w_full()
            .h(px(size - 52.))
            .overflow_hidden()
            .focusable()
            .tab_stop(can_open)
            .child(preview)
            .when(can_open, |el| {
                el.cursor_pointer().on_click(cx.listener(
                    move |this, event: &ClickEvent, window, cx| {
                        let modifiers = event.modifiers();
                        if modifiers.shift || modifiers.control || modifiers.platform {
                            this.select_tile(&key, modifiers.shift, cx);
                        } else {
                            this.open_photo(key.0.clone(), key.1.clone(), cx);
                        }
                        this.focus.focus(window, cx);
                    },
                ))
            });
        let key = photo_key(photo);
        let flags = format!(
            "{} • {:.1}{}{}",
            photo.status,
            photo.photo_score,
            if photo.is_favorite != 0 {
                " • ★"
            } else {
                ""
            },
            if photo.live_video_url.is_some() {
                " • LIVE"
            } else {
                ""
            }
        );
        div()
            .flex()
            .flex_col()
            .w(px(size))
            .h(px(size))
            .overflow_hidden()
            .rounded_md()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { OUTLINE }))
            .child(open)
            .child(
                row()
                    .px_1()
                    .justify_between()
                    .child(div().truncate().text_xs().child(flags))
                    .child(
                        button(
                            ("photos-checkbox", index),
                            if selected { "✓" } else { "Select" },
                            enabled,
                            selected,
                        )
                        .aria_label(format!("Select {identify}"))
                        .when(enabled, |el| {
                            el.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                this.select_tile(&key, event.modifiers().shift, cx);
                            }))
                        }),
                    ),
            )
            .child(
                div()
                    .px_1()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(identify),
            )
    }

    fn select_tile(&mut self, key: &PhotoKey, range: bool, cx: &mut Context<'_, Self>) {
        if self.loading || self.busy {
            return;
        }
        if let Some(page) = &self.page {
            if range {
                self.selection.range(&page.items, key);
            } else if let Some(photo) = page
                .items
                .iter()
                .find(|photo| photo.uid == key.0 && photo.pid == key.1)
            {
                self.selection.toggle(photo);
            }
        }
        cx.notify();
    }

    fn footer(&self, cx: &mut Context<'_, Self>) -> Div {
        let (pages, total) = self
            .page
            .as_ref()
            .map_or((1, 0), |page| (page.pages.max(1), page.total));
        let current = self.filters.page;
        let load_failed = self.page_items().iter().any(|photo| {
            self.thumbnails
                .get(&photo_key(photo))
                .is_some_and(Result::is_err)
        });
        let nav = [
            ("First", 1, current > 1),
            ("Previous", current.saturating_sub(1), current > 1),
            ("Next", current.saturating_add(1), current < pages),
            ("Last", pages, current < pages),
        ];
        row()
            .justify_between()
            .child(if self.loading {
                "Loading…".to_owned()
            } else {
                format!("{total} photos")
            })
            .when(load_failed, |el| {
                el.child(
                    button("photos-retry", "Retry thumbnails", true, false)
                        .on_click(cx.listener(|this, _, _, cx| this.retry_thumbnails(cx))),
                )
            })
            .child(
                row()
                    .children(
                        nav.into_iter()
                            .enumerate()
                            .map(|(id, (label, page, enabled))| {
                                button(("photos-page", id), label, enabled, false).when(
                                    enabled,
                                    |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_page(page, cx);
                                        }))
                                    },
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(75.))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if event.keystroke.key == "enter" {
                                    this.jump_to_page(cx);
                                }
                            }))
                            .child(self.jump.clone()),
                    )
                    .child(
                        button("photos-page-go", format!("Go / {pages}"), true, false)
                            .on_click(cx.listener(|this, _, _, cx| this.jump_to_page(cx))),
                    ),
            )
    }

    fn jump_to_page(&mut self, cx: &mut Context<'_, Self>) {
        let value = self.jump.read(cx).text().trim().parse::<i64>();
        if let Ok(page) = value {
            self.set_page(page, cx);
        }
        self.jump.update(cx, |input, cx| {
            input.set_text(&self.filters.page.to_string(), cx);
        });
        cx.notify();
    }

    fn cleanup_dialog(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(review) = self.cleanup_review.as_ref() else {
            return div().into_any_element();
        };
        let name = review.kind.display_label();
        let id = review.id;
        let can_apply = review
            .result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .is_some_and(|preview| preview.actionable_count() > 0);
        let content = match &review.result {
            None => div().child("Reading selected photos locally…"),
            Some(Err(message)) => div().child(message.clone()),
            Some(Ok(preview)) => div()
                .child(format!(
                    "{} distinct Google Photos item(s) can be changed.",
                    preview.actionable_count()
                ))
                .child(
                    div()
                        .id("cleanup-photo-list")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .children(preview.items().iter().map(|item| {
                            let album = item.album.as_deref().unwrap_or("Unknown album");
                            let uid = item.uid.as_deref().unwrap_or("?");
                            let pid = item.pid.as_deref().unwrap_or("?");
                            let label = if item.outcome == PhotoActionOutcome::DryRunEligible {
                                "Ready"
                            } else {
                                item.reason.as_deref().unwrap_or("Blocked")
                            };
                            div()
                                .py_1()
                                .child(format!("{album} · {uid}:{pid} · {label}"))
                        })),
                ),
        };
        let action_label = if review.kind == PhotoActionKind::Trash {
            "Move to Trash"
        } else {
            "Archive photos"
        };
        modal("photos-cleanup-overlay")
            .child(
                card()
                    .id("photos-cleanup-confirm")
                    .role(Role::Dialog)
                    .aria_label(format!("Review {name}"))
                    .child(div().text_xl().child(format!("Review {name} for this page")))
                    .child("This changes the Google Photos library item, not just its album.")
                    .child("The preview shows albums tracked by this app.")
                    .when(review.hidden > 0, |el| {
                        el.child(format!(
                            "{} selected photo(s) hidden by filters or on another page are excluded.",
                            review.hidden
                        ))
                    })
                    .child(content)
                    .child(
                        row()
                            .child(button("photos-cleanup-cancel", "Cancel", true, true).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.cleanup_review = None;
                                    cx.notify();
                                }),
                            ))
                            .child(
                                button("photos-cleanup-apply", action_label, can_apply, false)
                                    .when(review.kind == PhotoActionKind::Trash, |el| {
                                        el.text_color(rgb(ERROR))
                                    })
                                    .when(can_apply, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.confirm_cleanup(id, cx);
                                        }))
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn loupe(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some((uid, pid)) = &self.loupe.target else {
            return div().into_any_element();
        };
        let title = self
            .loupe
            .detail
            .as_ref()
            .and_then(|detail| detail.item.filename.clone())
            .unwrap_or_else(|| format!("{uid} / {pid}"));
        let nav = [(-1, "Previous (←)"), (1, "Next (→)")];
        let detail = self.loupe.detail.as_ref();
        let max_height = f32::from(window.viewport_size().height) * 0.75;
        modal("photos-preview-overlay")
            .child(
                card()
                    .id("photo-loupe")
                    .role(Role::Dialog)
                    .aria_label("Photo preview")
                    .w_full()
                    .max_w(px(1100.))
                    .max_h(px(max_height + 75.))
                    .child(
                        row()
                            .justify_between()
                            .child(div().text_xl().truncate().child(title))
                            .child(
                                button("photos-loupe-close", "Close (Esc)", true, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.close_loupe(cx);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(row().children(nav.into_iter().enumerate().map(
                        |(index, (delta, label))| {
                            let enabled = self.neighbour(delta).is_some();
                            button(("photos-loupe-nav", index), label, enabled, false).when(
                                enabled,
                                |el| {
                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some((uid, pid)) = this.neighbour(delta) {
                                            this.open_photo(uid, pid, cx);
                                        }
                                    }))
                                },
                            )
                        },
                    )))
                    .when_some(self.loupe.error.clone(), |el, error| {
                        el.child(div().text_color(rgb(ERROR)).child(error))
                    })
                    .child(self.loupe_body(detail, max_height, cx)),
            )
            .into_any_element()
    }

    fn loupe_body(
        &self,
        detail: Option<&PhotoDetail>,
        height: f32,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let Some(detail) = detail else {
            return div().child("Loading photo details…");
        };
        let photo = &detail.item;
        let key = photo_key(photo);
        let preview = self
            .loupe
            .preview
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .or_else(|| {
                self.thumbnails
                    .get(&key)
                    .and_then(|result| result.as_ref().ok())
            });
        let preview_status = match &self.loupe.preview {
            Some(Err(_)) => "Full preview unavailable from Sina CDN",
            Some(Ok(_)) => "",
            None => "Loading preview…",
        };
        let image = preview.map_or_else(
            || div().child(preview_status).into_any_element(),
            |image| {
                img(Arc::clone(image))
                    .w_full()
                    .h(px(height - 95.))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            },
        );
        let can_pick = !self.loupe.cover_busy && self.loupe.cover_slot.is_some();
        let weibo_url = crate::cli::photo::format_weibo_url(detail);
        div()
            .flex()
            .gap_3()
            .min_h_0()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(image)
                    .child(div().text_xs().text_color(rgb(MUTED)).child(preview_status)),
            )
            .child(
                div()
                    .id("photos-loupe-details")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .overflow_y_scroll()
                    .w(px(350.))
                    .max_h(px(height - 70.))
                    .child(format!(
                        "{} | {} | {}",
                        photo.status,
                        photo.album_name.as_deref().unwrap_or("Unassigned"),
                        detail.screen_name.as_deref().unwrap_or(&photo.uid)
                    ))
                    .child(
                        row()
                            .child(
                                button(
                                    "photos-loupe-cover",
                                    if self.loupe.cover_busy {
                                        "Setting cover…"
                                    } else {
                                        "Set as cover"
                                    },
                                    can_pick,
                                    false,
                                )
                                .when(can_pick, |el| {
                                    el.on_click(cx.listener(|this, _, _, cx| this.pick_cover(cx)))
                                }),
                            )
                            .child(
                                button("photos-loupe-weibo", "Open on Weibo", true, false)
                                    .on_click(move |_, _, cx| cx.open_url(&weibo_url)),
                            ),
                    )
                    .when_some(self.loupe.cover_result.clone(), ParentElement::child)
                    .child(ledger(detail)),
            )
    }
}

fn thumbnail(
    render: &Arc<gpui::RenderImage>,
    viewport: (f32, f32),
    photo: &PhotoItem,
) -> AnyElement {
    let source = render.size(0);
    let size = (source.width.0 as f32, source.height.0 as f32);
    let Some((left, top, width, height)) = photo
        .face_box_norm
        .and_then(|focus| super::faces::cover_geometry(size, viewport, focus))
    else {
        return img(Arc::clone(render))
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element();
    };
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(
            img(Arc::clone(render))
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .object_fit(ObjectFit::Fill),
        )
        .into_any_element()
}

fn modal(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .inset_0()
        .bg(gpui::rgba(0x0000_00bf))
        .flex()
        .items_center()
        .justify_center()
        .p_4()
}

fn card() -> Div {
    div()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(OUTLINE))
        .rounded_lg()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
}

fn ledger(detail: &PhotoDetail) -> Div {
    let p = &detail.item;
    let none = "—";
    let metadata = vec![
        ("Photo score", format!("{:.1}", p.photo_score)),
        (
            "Face confidence",
            p.face_confidence
                .map_or_else(|| none.to_owned(), |v| format!("{:.1}%", v * 100.0)),
        ),
        (
            "Face count",
            detail
                .face_count
                .map_or_else(|| none.to_owned(), |v| v.to_string()),
        ),
        (
            "Dimensions",
            p.width
                .zip(p.height)
                .map_or_else(|| none.to_owned(), |(w, h)| format!("{w} × {h}")),
        ),
        (
            "File bytes",
            p.final_bytes
                .map_or_else(|| none.to_owned(), |v| v.to_string()),
        ),
        (
            "Taken (UTC+8)",
            p.taken_at
                .as_deref()
                .and_then(format_weibo_datetime)
                .or_else(|| p.taken_at.clone())
                .unwrap_or_else(|| none.to_owned()),
        ),
        (
            "Uploaded (local)",
            p.uploaded_at
                .as_deref()
                .and_then(parse_stored_datetime)
                .map(|stamp| {
                    stamp
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .or_else(|| p.uploaded_at.clone())
                .unwrap_or_else(|| none.to_owned()),
        ),
        (
            "Post frame",
            format!("{} / {} ({})", p.pic_idx, p.total_pics, p.ext),
        ),
        (
            "Caption",
            format!(
                "{} ({} attempts)",
                p.caption_status, detail.caption_attempts
            ),
        ),
        (
            "pHash",
            detail.phash.clone().unwrap_or_else(|| none.to_owned()),
        ),
    ];
    div()
        .flex()
        .flex_col()
        .gap_1()
        .children(
            metadata
                .into_iter()
                .map(|(label, value)| div().child(format!("{label}: {value}"))),
        )
        .children(
            [
                ("PID", Some(&p.pid)),
                ("Post ID", Some(&p.post_id)),
                ("Media key", detail.media_key.as_ref()),
            ]
            .into_iter()
            .filter_map(|(label, value)| value.map(|value| (label, value.clone())))
            .map(|(label, value)| {
                button(
                    SharedString::from(format!("photos-copy-{label}")),
                    format!("{label}: {value} (copy)"),
                    true,
                    false,
                )
                .truncate()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                })
            }),
        )
        .when_some(p.last_error.clone(), |el, last_error| {
            el.child(
                div()
                    .text_color(rgb(ERROR))
                    .child(format!("Last error (attempt {}): {last_error}", p.attempts)),
            )
        })
        .when_some(detail.post_content.clone(), |el, post| {
            el.child(div().p_2().child(post))
        })
}

impl Render for PhotosPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        self.sync_field_availability(cx);
        if self.focus_loupe {
            self.focus_loupe = false;
            self.focus.focus(window, cx);
        }
        let width = (f32::from(window.viewport_size().width) - 24.).max(330.);
        let height = (f32::from(window.viewport_size().height) - 260.).max(200.);
        let cols = ((width / 176.).floor() as i64).clamp(2, 10);
        let tile = (width / cols as f32 - 12.).clamp(130., 220.);
        let rows = ((height / (tile + 8.)).floor() as i64).clamp(1, 10);
        let columns = usize::try_from(cols).unwrap_or_default();
        if self.visible_columns != columns {
            self.visible_columns = columns;
            self.prefetch_first_row(cx);
        }
        if self.filters.resize_page(cols * rows) {
            self.load(false, cx);
        }
        div()
            .id("photos-pane")
            .track_focus(&self.focus)
            .role(Role::Region)
            .aria_label("Photos")
            .on_key_down(cx.listener(Self::panel_key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap_2()
            .p_3()
            .text_color(rgb(TEXT))
            .child(div().text_2xl().child("Photos"))
            .child(self.filter_bar(cx))
            .child(self.status_bar(cx))
            .child(self.picker_panel(cx))
            .child(self.selection_bar(cx))
            .when_some(self.outcome.clone(), |el, result| {
                el.child(div().text_color(rgb(MUTED)).child(result))
            })
            .child(self.gallery(tile, cx))
            .child(self.footer(cx))
            .child(self.loupe(window, cx))
            .child(self.cleanup_dialog(cx))
    }
}
