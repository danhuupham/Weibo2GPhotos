use super::hint;
use crate::PhotosPane;
use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, Role, Window, div, point, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, IconName, Selectable as _, Sizable as _, h_flex};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIcon, HoverIconExt as _, MotionOffset};
use w2g_sync::maint::photo_actions::PhotoActionKind;

// These four Lucide icons are outside Kit's default component bundle.
fn action_icon(kind: PhotoActionKind) -> Option<HoverIcon> {
    use gpui::AssetSource as _;
    use gpui_kit_assets::IconName as Asset;
    gpui_kit_assets::icon_assets!(PhotoActions, [Trash, Archive, ArchiveRestore, RotateCcw]);
    let glyph = |asset: Asset| {
        let svg = PhotoActions.load(&asset.path()).ok()??;
        Some(gpui_component::Icon::empty().data(&svg))
    };
    Some(match kind {
        PhotoActionKind::Trash => HoverIcon::tilt(glyph(Asset::Trash)?, -8.),
        PhotoActionKind::Archive => HoverIcon::vertical(glyph(Asset::Archive)?, true),
        PhotoActionKind::Unarchive => HoverIcon::vertical(glyph(Asset::ArchiveRestore)?, false),
        PhotoActionKind::Restore => HoverIcon::tilt(glyph(Asset::RotateCcw)?, -35.),
    })
}

#[derive(Clone, Copy, Default)]
struct SelectionCounts {
    count: usize,
    visible: usize,
    uploaded: usize,
    unarchive: usize,
    restore: usize,
}

impl SelectionCounts {
    fn from_pane(pane: &PhotosPane) -> Self {
        let (visible, uploaded) = pane.selection.page_counts(pane.page_items());
        Self {
            count: pane.selection.selected.len(),
            visible,
            uploaded,
            unarchive: pane.selection.targets(PhotoActionKind::Unarchive).count(),
            restore: pane.selection.targets(PhotoActionKind::Restore).count(),
        }
    }
}

impl PhotosPane {
    pub(super) fn select_page_button(&self, page_selected: bool, cx: &Context<'_, Self>) -> Button {
        let can_select = !self.results_loading(cx) && !self.busy && !self.page_items().is_empty();
        let generation = self.workspace_generation;
        Button::new("photos-select-page")
            .debug_selector(|| "photos-select-page".to_owned())
            .label(if page_selected {
                tr("Deselect page")
            } else {
                tr("Select page")
            })
            .selected(page_selected)
            .toggled(page_selected)
            .disabled(!can_select)
            .when(can_select, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx)
                        || this.results_loading(cx)
                        || this.busy
                    {
                        return;
                    }
                    if let Some(page) = &this.page {
                        this.selection.toggle_page(&page.items);
                    }
                    cx.notify();
                }))
            })
    }

    pub(super) fn selection_bar(
        &self,
        available_rem: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<MotionOffset> {
        let present = !self.selection.selected.is_empty() || self.busy;
        let sample = motion::presence_slide_fade(
            "photos-selection-bar-presence",
            present,
            point(window.rem_size() * 0.25, px(0.)),
            window,
            cx,
        )?;
        // Keep the same labels and width while the now-inert actions leave.
        let counts = window.with_global_id("photos-selection-summary".into(), |id, window| {
            window.with_element_state(id, |previous: Option<SelectionCounts>, _| {
                let counts = if present {
                    SelectionCounts::from_pane(self)
                } else {
                    previous.unwrap_or_default()
                };
                (counts, counts)
            })
        });
        let bar = self.selection_controls(counts, available_rem, cx);
        Some(MotionOffset::new(
            bar.opacity(sample.opacity),
            sample.offset,
        ))
    }

    fn selection_controls(
        &self,
        counts: SelectionCounts,
        available_rem: f32,
        cx: &Context<'_, Self>,
    ) -> Div {
        let compact = available_rem < 70.;
        let generation = self.workspace_generation;
        let SelectionCounts { visible, count, .. } = counts;
        let can_clear = !self.busy && !self.selection.selected.is_empty();
        let off_page = count > visible;
        let selected_label = if off_page {
            message(
                "{} selected ({} off this page)",
                &[&count, &(count - visible)],
            )
        } else {
            message("{} selected", &[&count])
        };
        let clear = Button::new("photos-clear")
            .small()
            .ghost()
            .accessibility_label(tr("Clear selection"))
            .icon_tooltip(tr("Clear selection"))
            .debug_selector(|| "photos-clear".to_owned())
            .disabled(!can_clear)
            .when(can_clear, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx) || this.busy {
                        return;
                    }
                    this.selection.clear();
                    this.focus.focus(window, cx);
                    cx.notify();
                }))
            })
            .hover_icon(IconName::Close);
        h_flex()
            .debug_selector(|| "photos-selection-bar".to_owned())
            .flex_none()
            .gap_1()
            .child(clear)
            .child(
                div()
                    .id("photos-selection-count")
                    .role(Role::Status)
                    .aria_label(selected_label.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_sm()
                    .whitespace_nowrap()
                    .mr_1()
                    .when_else(
                        compact,
                        |el| {
                            el.child(count.to_string()).tooltip({
                                let label = selected_label.clone();
                                move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(label.clone())
                                        .build(window, cx)
                                }
                            })
                        },
                        |el| el.child(selected_label.clone()),
                    ),
            )
            .child(self.selection_action_controls(counts, off_page, available_rem, cx))
            .when(self.busy, |el| {
                el.child(
                    div()
                        .id("photos-working")
                        .role(Role::Status)
                        .aria_label(tr("Working…"))
                        .child(gpui_component::spinner::Spinner::new().small()),
                )
            })
    }

    fn selection_action_controls(
        &self,
        counts: SelectionCounts,
        off_page: bool,
        available_rem: f32,
        cx: &Context<'_, Self>,
    ) -> Div {
        use PhotoActionKind::{Archive, Restore, Trash, Unarchive};
        let compact = available_rem < 70.;
        let generation = self.workspace_generation;
        let mut controls = h_flex()
            .flex_none()
            .gap_1()
            .debug_selector(|| "photos-selection-actions".to_owned())
            .when(off_page && !compact, |el| {
                el.child(hint(tr("This page"), cx).mr_1())
            });
        let mut show_scope = off_page && !compact;
        for kind in [Trash, Archive, Unarchive, Restore] {
            let page_only = matches!(kind, Archive | Trash);
            let eligible = match kind {
                Archive | Trash => counts.uploaded,
                Unarchive => counts.unarchive,
                Restore => counts.restore,
            };
            if !page_only && eligible == 0 {
                continue;
            }
            if !page_only && show_scope {
                controls = controls.child(
                    hint(tr("All pages"), cx)
                        .ml_2()
                        .debug_selector(|| "photos-all-pages".to_owned()),
                );
                show_scope = false;
            }
            let enabled = !self.busy
                && !self.selection.selected.is_empty()
                && !self.loading
                && eligible > 0
                && (!page_only || !self.results_loading(cx));
            let text = tr(kind.display_label());
            let label = if page_only && !off_page {
                text.to_owned()
            } else {
                format!("{text} ({eligible})")
            };
            let scope = if page_only {
                message("{} for selected photos on this page", &[&label])
            } else {
                format!("{label} · {}", tr("All pages"))
            };
            controls = controls.child(
                Button::new(kind.as_str())
                    .small()
                    .compact()
                    .when(kind == Trash, |button| button.danger().outline())
                    .accessibility_label(scope.clone())
                    .icon_tooltip(if eligible == 0 {
                        tr("Select an uploaded photo on this page.").to_owned()
                    } else if page_only {
                        format!(
                            "{scope}. {}",
                            tr("This changes the Google Photos library item, not just its album.")
                        )
                    } else {
                        scope
                    })
                    .disabled(!enabled)
                    .debug_selector(move || text.to_owned())
                    .when(enabled, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            if this.accepts_rendered_action(generation, window, cx) {
                                this.request_action(kind, window, cx);
                            }
                        }))
                    })
                    .map(|button| {
                        if (available_rem < 40. || (compact && !page_only))
                            && let Some(icon) = action_icon(kind)
                        {
                            button.hover_icon(icon)
                        } else {
                            button.label(label).into_any_element()
                        }
                    }),
            );
        }
        controls
    }
}
