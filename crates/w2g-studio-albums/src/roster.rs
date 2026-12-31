//! Kit list delegate for saved album profiles; keyboard movement is not a draft switch.

use gpui::{App, Context, MouseButton, SharedString, WeakEntity, Window, div, prelude::*};
use gpui_component::{
    ActiveTheme as _, IndexPath, WindowExt as _,
    list::{ListDelegate, ListItem, ListState},
    tooltip::Tooltip,
};

use super::{AlbumsPane, ROSTER_ROW_REM, source_count};
use std::time::{Duration, Instant};
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion;
use w2g_studio_core::theme::muted_on_tint;

const ROSTER_STEP: Duration = Duration::from_millis(18);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RosterEntry {
    name: String,
    detail: String,
    pub(crate) cover_needs: Option<bool>,
    /// Kept only for deterministic existing synthetic UI test selectors.
    source_index: usize,
}

#[derive(Default, PartialEq, Eq)]
pub(crate) struct RosterSnapshot {
    pub(crate) rows: Vec<RosterEntry>,
    active: Option<String>,
    workspace_active: bool,
    workspace_generation: u64,
    roster_epoch: u64,
    disabled: bool,
}

impl RosterSnapshot {
    pub(super) fn visible_count(&self) -> usize {
        self.rows.len()
    }
}

pub struct AlbumRoster {
    pane: WeakEntity<AlbumsPane>,
    pub(super) snapshot: RosterSnapshot,
    cursor: Option<String>,
    hovered: Option<String>,
    enter_until: Option<Instant>,
    pressed_title: Option<(String, u64)>,
    pointer_release: bool,
}

impl std::fmt::Debug for AlbumRoster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlbumRoster")
            .field("rows", &self.snapshot.rows.len())
            .finish_non_exhaustive()
    }
}

impl AlbumRoster {
    pub(super) fn new(pane: WeakEntity<AlbumsPane>) -> Self {
        Self {
            pane,
            snapshot: RosterSnapshot::default(),
            cursor: None,
            hovered: None,
            enter_until: None,
            pressed_title: None,
            pointer_release: false,
        }
    }

    pub(super) fn begin_pointer_release(&mut self) {
        self.pointer_release = true;
    }

    pub(super) fn clear_pointer_press(&mut self) {
        self.pressed_title = None;
        self.pointer_release = false;
    }

    fn entry(&self, ix: IndexPath) -> Option<&RosterEntry> {
        if ix.section == 0 {
            self.snapshot.rows.get(ix.row)
        } else {
            None
        }
    }

    fn label(entry: &RosterEntry) -> SharedString {
        if entry.cover_needs == Some(true) {
            format!("{} · {} · {}", entry.name, entry.detail, tr("Needs cover")).into()
        } else {
            format!("{} · {}", entry.name, entry.detail).into()
        }
    }
}

impl ListDelegate for AlbumRoster {
    type Item = ListItem;

    fn items_count(&self, section: usize, _: &App) -> usize {
        if section == 0 {
            self.snapshot.rows.len()
        } else {
            0
        }
    }

    fn item_accessibility_label(&self, ix: IndexPath, cx: &App) -> Option<SharedString> {
        let _palette = super::paint_scope(cx);
        self.entry(ix).map(Self::label)
    }

    fn is_item_disabled(&self, _: IndexPath, _: &App) -> bool {
        self.snapshot.disabled
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<'_, ListState<Self>>,
    ) -> impl IntoElement {
        // The surrounding pane already distinguishes initial load, first
        // profile and no matching filter results.
        div()
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<'_, ListState<Self>>,
    ) {
        self.cursor = ix
            .and_then(|ix| self.entry(ix))
            .map(|entry| entry.name.clone());
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<'_, ListState<Self>>) {
        let Some(name) = self.cursor.clone() else {
            return;
        };
        let pressed = self.pressed_title.take();
        if self.snapshot.disabled || !self.snapshot.workspace_active {
            return;
        }
        let generation = self.snapshot.workspace_generation;
        // A release while the roster was unmounted can leave an old press.
        // A genuine keyboard confirm consumes it without losing the key.
        // Mouse-up alone does not change GPUI's keyboard modality, so a
        // captured pointer release still requires the exact pressed row.
        if (self.pointer_release || !window.last_input_was_keyboard())
            && !pressed.is_some_and(|(title, pressed_generation)| {
                title == name && pressed_generation == generation
            })
        {
            return;
        }
        let pane = self.pane.clone();
        // Do not mutate the pane while the retained list is being updated.
        cx.defer_in(window, move |_, window, cx| {
            let _ = pane.update(cx, |pane, cx| {
                if pane.workspace_active
                    && pane.workspace_generation == generation
                    && !pane.writing
                    && pane.confirmation.is_none()
                    && !window.has_active_dialog(cx)
                    && !window.has_active_sheet(cx)
                    && pane
                        .visible_albums(cx)
                        .any(|(index, _)| pane.albums[index].name == name)
                {
                    pane.show_album(name, window, cx);
                }
            });
        });
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        window: &mut Window,
        cx: &mut Context<'_, ListState<Self>>,
    ) -> Option<Self::Item> {
        let _palette = super::paint_scope(cx);
        let entry = self.entry(ix)?.clone();
        let active = self.snapshot.active.as_ref() == Some(&entry.name);
        let height = window.pixel_snap(window.rem_size() * ROSTER_ROW_REM);
        let title = entry.name.clone();
        let generation = self.snapshot.workspace_generation;
        let label = Self::label(&entry);
        let tooltip = label.clone();
        let index = entry.source_index;
        let animate = ix.row < motion::STAGGER_CAP_LIST && !cx.reduce_motion();
        let enter = if animate
            && self
                .enter_until
                .is_some_and(|end| cx.background_executor().now() < end)
        {
            motion::stagger_enter(
                (
                    gpui::ElementId::from(("album-roster-enter", self.snapshot.roster_epoch)),
                    entry.name.clone(),
                ),
                ix.row,
                motion::STAGGER_CAP_LIST,
                ROSTER_STEP,
                gpui::point(gpui::px(0.), window.rem_size() * 0.2),
                motion::fast_enter_transition(cx),
                window,
                cx,
            )
        } else {
            motion::SlideFadeSample::default()
        };
        Some(
            ListItem::new((gpui::ElementId::from("saved-album"), entry.name.clone()))
                .when(!enter.settled, |row| row.opacity(enter.opacity))
                .when(animate && !self.snapshot.disabled, |row| {
                    let hover_name = entry.name.clone();
                    let hovered = self.hovered.as_ref() == Some(&hover_name);
                    let alpha = motion::transition(
                        ("album-roster-hover", hover_name.clone()),
                        if hovered { 1_f32 } else { 0. },
                        motion::fast_enter_transition(cx),
                        window,
                        cx,
                    );
                    row.bg(cx.theme().list_hover.opacity(alpha))
                        .on_hover(cx.listener(move |list, inside: &bool, _, cx| {
                            let row = list.delegate_mut();
                            if *inside || row.hovered.as_ref() == Some(&hover_name) {
                                row.hovered = inside.then(|| hover_name.clone());
                                cx.notify();
                            }
                        }))
                })
                .h(height)
                .w_full()
                .min_w_0()
                .rounded(cx.theme().radius)
                .p_0()
                // With no check icon, confirmed only suppresses Kit's instant hover fill.
                // Kit still owns keyboard highlighting and the actual selected index.
                .confirmed(active || animate)
                .disabled(self.snapshot.disabled)
                .accessibility_label(label)
                .debug_selector(move || format!("album-roster-row-{index}"))
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |state, _, _, _| {
                        state.delegate_mut().pressed_title = Some((title.clone(), generation));
                    }),
                )
                .child(
                    div()
                        .debug_selector(move || format!("album-roster-content-{index}"))
                        .flex()
                        .flex_1()
                        .items_center()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .debug_selector(move || {
                                            format!("album-roster-title-{index}")
                                        })
                                        .w_full()
                                        .truncate()
                                        .font_weight(if active {
                                            gpui::FontWeight::SEMIBOLD
                                        } else {
                                            gpui::FontWeight::MEDIUM
                                        })
                                        .child(entry.name),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || {
                                            format!("album-roster-detail-{index}")
                                        })
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(if active {
                                            muted_on_tint(cx)
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .when_some(entry.cover_needs, |line, needs_cover| {
                                            line.child(
                                                div()
                                                    .debug_selector(move || {
                                                        format!("album-roster-status-{index}")
                                                    })
                                                    .size_1p5()
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(if needs_cover {
                                                        cx.theme().warning
                                                    } else {
                                                        cx.theme().success
                                                    }),
                                            )
                                        })
                                        .child(div().min_w_0().truncate().child(entry.detail)),
                                ),
                        )
                        .map(|body| {
                            // Kit paints the keyboard cursor on ListItem, independently of the open album.
                            div()
                                .flex()
                                .items_center()
                                .h(height)
                                .px_2()
                                .when(active, |row| {
                                    row.rounded(cx.theme().radius)
                                        .bg(cx.theme().sidebar_accent)
                                        .text_color(cx.theme().sidebar_accent_foreground)
                                })
                                .child(motion::MotionOffset::new(body, enter.offset))
                        }),
                ),
        )
    }
}

impl AlbumsPane {
    pub(super) fn roster_snapshot(&self, cx: &Context<'_, Self>) -> RosterSnapshot {
        let _palette = super::paint_scope(cx);
        let rows = self
            .visible_albums(cx)
            .map(|(source_index, cover_needs)| {
                let album = &self.albums[source_index];
                let sources = source_count(album.uids.len());
                RosterEntry {
                    name: album.name.clone(),
                    detail: album
                        .han
                        .as_ref()
                        .map_or_else(|| sources.clone(), |han| format!("{han} · {sources}")),
                    cover_needs,
                    source_index,
                }
            })
            .collect();
        RosterSnapshot {
            rows,
            active: if self.creating {
                None
            } else {
                self.selected.clone()
            },
            workspace_active: self.workspace_active,
            workspace_generation: self.workspace_generation,
            roster_epoch: self.roster_epoch,
            disabled: self.writing || !self.workspace_active,
        }
    }

    pub(super) fn sync_roster(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let snapshot = self.roster_snapshot(cx);
        self.roster.update(cx, |state, cx| {
            let delegate = state.delegate_mut();
            if delegate.snapshot == snapshot {
                return;
            }
            let active_changed = delegate.snapshot.active != snapshot.active;
            // A virtualized row scrolling back into view must not replay the initial load.
            if delegate.snapshot.roster_epoch != snapshot.roster_epoch
                && !snapshot.rows.is_empty()
                && !cx.reduce_motion()
            {
                let delay = ROSTER_STEP * (motion::STAGGER_CAP_LIST as u32 - 1);
                delegate.enter_until = Some(
                    cx.background_executor().now()
                        + delay
                        + cx.theme().motion_tokens().duration_fast,
                );
            }
            if snapshot.disabled || delegate.snapshot.rows != snapshot.rows {
                delegate.hovered = None;
            }
            // Keep a held press across generation changes as a stale
            // identity until its release or attempted confirmation.
            // Single-select ListState indexes are positional. Remap the
            // highlighted name through the new exact-title snapshot.
            let cursor = if active_changed {
                snapshot.active.as_ref()
            } else {
                delegate.cursor.as_ref().or(snapshot.active.as_ref())
            };
            let selected = cursor
                .and_then(|name| snapshot.rows.iter().position(|row| &row.name == name))
                .map(IndexPath::new);
            delegate.snapshot = snapshot;
            state.set_selected_index(selected, window, cx);
            cx.notify();
        });
    }
}
