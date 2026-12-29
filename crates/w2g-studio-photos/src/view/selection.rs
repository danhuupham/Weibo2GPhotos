use super::{hint, row};
use crate::PhotosPane;
use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, Role, div};
use gpui_component::button::Button;
use gpui_component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::theme::card_surface;
use w2g_sync::maint::photo_actions::PhotoActionKind;

impl PhotosPane {
    pub(super) fn select_page_button(&self, page_selected: bool, cx: &Context<'_, Self>) -> Button {
        let can_select = !self.loading && !self.busy && !self.page_items().is_empty();
        Button::new("photos-select-page")
            .debug_selector(|| "photos-select-page".to_owned())
            .label(if page_selected {
                tr("Deselect page")
            } else {
                tr("Select page")
            })
            .selected(page_selected)
            .disabled(!can_select)
            .when(can_select, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    if let Some(page) = &this.page {
                        this.selection.toggle_page(&page.items);
                    }
                    cx.notify();
                }))
            })
    }

    pub(super) fn selection_bar(&self, cx: &mut Context<'_, Self>) -> Div {
        let generation = self.workspace_generation;
        let items = self.page_items();
        let (visible, uploaded) = self.selection.page_counts(items);
        let count = self.selection.selected.len();
        let selected_label = if count > visible {
            message(
                "{} selected ({} off this page)",
                &[&count, &(count - visible)],
            )
        } else {
            message("{} selected", &[&count])
        };
        let clear = Button::new("photos-clear")
            .small()
            .label(tr("Clear"))
            .accessibility_label(tr("Clear selection"))
            .debug_selector(|| "photos-clear".to_owned())
            .disabled(self.busy)
            .when(!self.busy, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx) {
                        return;
                    }
                    this.selection.clear();
                    // Clearing hides the selection bar; keep focus mounted on Photos.
                    this.focus.focus(window, cx);
                    cx.notify();
                }))
            });
        row()
            .debug_selector(|| "photos-selection-bar".to_owned())
            .flex_none()
            .w_full()
            .justify_between()
            .gap_x_3()
            .gap_y_1()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .bg(card_surface(cx).blend(cx.theme().list_active.opacity(0.45)))
            .border_1()
            .border_color(cx.theme().primary.opacity(0.35))
            .child(
                row()
                    .min_w_0()
                    .child(
                        div()
                            .id("photos-selection-count")
                            .role(Role::Status)
                            .aria_label(selected_label.clone())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_sm()
                            .child(selected_label),
                    )
                    .when(count > 0, |el| el.child(clear)),
            )
            .when(count > 0, |el| {
                el.child(self.selection_action_controls(count, visible, uploaded, cx))
                    .when(uploaded == 0 && !self.busy, |el| {
                        el.child(hint(
                            tr("Select an uploaded photo on this page to review Archive or Trash."),
                            cx,
                        ))
                    })
            })
            .when(self.busy, |el| {
                el.child(
                    div()
                        .id("photos-working")
                        .role(Role::Status)
                        .child(hint(tr("Working…"), cx)),
                )
            })
    }

    fn selection_action_controls(
        &self,
        count: usize,
        visible: usize,
        uploaded: usize,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let page_ready = !self.results_loading(cx);
        let generation = self.workspace_generation;
        let actions = [
            (PhotoActionKind::Trash, tr("Review Trash")),
            (PhotoActionKind::Archive, tr("Review Archive")),
            (PhotoActionKind::Unarchive, tr("Unarchive")),
            (PhotoActionKind::Restore, tr("Restore")),
        ];
        let mut controls = row()
            .min_w_0()
            .gap_1()
            .debug_selector(|| "photos-selection-actions".to_owned())
            .child(hint(tr("This page"), cx).mr_1());
        let mut show_scope = count > visible;
        for (index, (kind, text)) in actions.into_iter().enumerate() {
            let review = matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash);
            let eligible = if review {
                uploaded
            } else {
                self.selection.targets(kind).count()
            };
            if !review && eligible == 0 {
                continue;
            }
            if !review && show_scope {
                controls = controls.child(
                    hint(tr("All pages"), cx)
                        .ml_3()
                        .debug_selector(|| "photos-all-pages".to_owned()),
                );
                show_scope = false;
            }
            let ready = if review { page_ready } else { !self.loading };
            let enabled = ready && !self.busy && eligible > 0;
            let label = if review {
                text.to_owned()
            } else {
                format!("{text} ({eligible})")
            };
            controls = controls.child(
                Button::new(("photos-action", index))
                    .small()
                    .label(label)
                    .disabled(!enabled)
                    .debug_selector(move || text.to_owned())
                    .when(review, |el| {
                        let trigger = match kind {
                            PhotoActionKind::Trash => &self.cleanup_triggers[0],
                            _ => &self.cleanup_triggers[1],
                        };
                        el.track_focus(trigger).accessibility_label(message(
                            "{} for selected photos on this page",
                            &[&text],
                        ))
                    })
                    .when(enabled, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            if this.accepts_rendered_action(generation, window, cx) {
                                this.request_action(kind, window, cx);
                            }
                        }))
                    }),
            );
        }
        controls
    }
}
