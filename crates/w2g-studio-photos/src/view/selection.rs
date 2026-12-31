use crate::PhotosPane;
use gpui::prelude::*;
use gpui::{Context, Div, FontWeight, Role, Window, div, point, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};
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
    uploaded: usize,
    unarchive: usize,
    restore: usize,
}

impl SelectionCounts {
    fn from_pane(pane: &PhotosPane) -> Self {
        Self {
            count: pane.selection.selected.len(),
            uploaded: pane.selection.targets(PhotoActionKind::Archive).count(),
            unarchive: pane.selection.targets(PhotoActionKind::Unarchive).count(),
            restore: pane.selection.targets(PhotoActionKind::Restore).count(),
        }
    }
}

impl PhotosPane {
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
        let bar = self.selection_controls(counts, available_rem, window, cx);
        Some(MotionOffset::new(
            bar.opacity(sample.opacity),
            sample.offset,
        ))
    }

    fn selection_controls(
        &self,
        counts: SelectionCounts,
        available_rem: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let generation = self.workspace_generation;
        let count = counts.count;
        let can_clear =
            !self.busy && !self.marquee.tracking() && !self.selection.selected.is_empty();
        let selected_label = message("{} selected", &[&count]);
        let clear = Button::new("photos-clear")
            .small()
            .ghost()
            .accessibility_label(tr("Clear selection"))
            .label(if available_rem < 40. {
                tr("Clear")
            } else {
                tr("Clear selection")
            })
            .debug_selector(|| "photos-clear".to_owned())
            .disabled(!can_clear)
            .when(can_clear, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx)
                        || this.busy
                        || this.marquee.tracking()
                    {
                        return;
                    }
                    this.selection.clear();
                    this.focus.focus(window, cx);
                    cx.notify();
                }))
            });
        h_flex()
            .debug_selector(|| "photos-selection-bar".to_owned())
            .occlude()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_sm()
            .px_2()
            .py_1()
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
                        available_rem < 30.,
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
            .child(self.selection_action_controls(counts, available_rem, window, cx))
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
        available_rem: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        use PhotoActionKind::{Archive, Restore, Trash, Unarchive};
        let compact = available_rem < 70.;
        let generation = self.workspace_generation;
        let query = self.query_id;
        let selection_revision = self.selection.revision;
        let mut controls = h_flex()
            .flex_none()
            .gap_1()
            .debug_selector(|| "photos-selection-actions".to_owned());
        for kind in [Trash, Archive, Unarchive, Restore] {
            let cleanup = matches!(kind, Archive | Trash);
            let eligible = match kind {
                Archive | Trash => counts.uploaded,
                Unarchive => counts.unarchive,
                Restore => counts.restore,
            };
            if !cleanup && eligible == 0 {
                continue;
            }
            let enabled = self.selection_action_ready(cx) && eligible > 0;
            let text = tr(kind.display_label());
            let label = format!("{text} ({eligible})");
            let opener = window
                .use_keyed_state(
                    (gpui::ElementId::from(kind.as_str()), "opener"),
                    cx,
                    |_, cx| cx.focus_handle(),
                )
                .read(cx)
                .clone()
                .tab_stop(enabled);
            controls = controls.child(
                Button::new(kind.as_str())
                    .small()
                    .compact()
                    .when(kind == Trash, |button| button.danger().outline())
                    .track_focus(&opener)
                    .accessibility_label(label.clone())
                    .icon_tooltip(if eligible == 0 {
                        tr("Select an uploaded photo.").to_owned()
                    } else if cleanup {
                        format!(
                            "{label}. {}",
                            tr("This changes the Google Photos library item, not just its album.")
                        )
                    } else {
                        label.clone()
                    })
                    .disabled(!enabled)
                    .debug_selector(move || text.to_owned())
                    .when(enabled, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            if this.accepts_rendered_action(generation, window, cx)
                                && this.query_id == query
                                && this.selection.revision == selection_revision
                                && this.selection_action_ready(cx)
                            {
                                opener.focus(window, cx);
                                this.request_action(kind, window, cx);
                            }
                        }))
                    })
                    .map(|button| {
                        if (available_rem < 40. || (compact && !cleanup))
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
