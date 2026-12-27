//! Kit list delegate for saved album profiles; keyboard movement is not a draft switch.

use gpui::{App, Context, MouseButton, SharedString, WeakEntity, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, IndexPath, WindowExt as _,
    list::{ListDelegate, ListItem, ListState},
    tooltip::Tooltip,
};

use super::{AlbumsPane, source_count};
use w2g_studio_core::locale::tr;

#[derive(Clone, Debug, PartialEq, Eq)]
struct RosterEntry {
    name: String,
    detail: String,
    cover_needs: Option<bool>,
    /// Kept only for deterministic existing synthetic UI test selectors.
    source_index: usize,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct RosterSnapshot {
    rows: Vec<RosterEntry>,
    active: Option<String>,
    workspace_active: bool,
    workspace_generation: u64,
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
        _: &mut Window,
        cx: &mut Context<'_, ListState<Self>>,
    ) -> Option<Self::Item> {
        let _palette = super::paint_scope(cx);
        let entry = self.entry(ix)?.clone();
        let active = self.snapshot.active.as_ref() == Some(&entry.name);
        let title = entry.name.clone();
        let generation = self.snapshot.workspace_generation;
        let label = Self::label(&entry);
        let tooltip = label.clone();
        let index = entry.source_index;
        let monogram = entry
            .name
            .chars()
            .find(|ch| ch.is_alphanumeric())
            .map_or_else(
                || "·".to_owned(),
                |ch| ch.to_uppercase().collect::<String>(),
            );
        Some(
            ListItem::new((gpui::ElementId::from("saved-album"), entry.name.clone()))
                .h(px(58.))
                .w_full()
                .min_w_0()
                .rounded_md()
                .px_2()
                .confirmed(active)
                .check_icon(Icon::new(IconName::Check))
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
                        .flex()
                        .items_center()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .relative()
                                .size(px(29.))
                                .flex_none()
                                .rounded_md()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(cx.theme().muted)
                                .text_color(cx.theme().muted_foreground)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(monogram)
                                .when_some(entry.cover_needs, |badge, needs_cover| {
                                    badge.child(
                                        div()
                                            .absolute()
                                            .bottom(px(-2.))
                                            .right(px(-2.))
                                            .size_2()
                                            .rounded_full()
                                            .border_1()
                                            .border_color(cx.theme().sidebar)
                                            .bg(if needs_cover {
                                                cx.theme().warning
                                            } else {
                                                cx.theme().success
                                            }),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(entry.name),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(entry.detail),
                                ),
                        ),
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

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn roster_cover_badges_and_filter_agree_across_year_shards(cx: &mut gpui::TestAppContext) {
    use super::{
        AlbumConfigDto, RailFilter, test_window::add_album_view, ui_tests::preview_test_runtime,
    };
    use w2g_desktop::types::AlbumOverrides;
    use w2g_sync::maint::cover_picker::PickerAlbum;

    cx.update(gpui_component::init);
    let (_home, runtime) = preview_test_runtime(&[]).unwrap();
    let (pane, cx) = add_album_view(cx, |window, cx| AlbumsPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        pane.albums = (1..=1_000)
            .map(|n| AlbumConfigDto {
                name: format!("Fixture {n}"),
                han: None,
                uids: vec![n.to_string()],
                overrides: AlbumOverrides::default(),
            })
            .collect();
        pane.albums[1].name = "Fixture 1 2024".into();
        assert!(
            pane.roster_snapshot(cx)
                .rows
                .iter()
                .all(|row| row.cover_needs.is_none())
        );

        let targets = &mut pane.covers.roster.albums;
        for (album_num, album) in (1..=999).zip(&pane.albums) {
            targets.push(PickerAlbum {
                album_num,
                album_name: album.name.clone(),
                start_year: i32::MIN,
                end_year: i32::MAX,
                cells: vec![],
                cover: None,
                cover_cell: None,
                picked: true,
            });
        }
        targets.push(PickerAlbum {
            album_name: pane.albums[1].name.clone(),
            start_year: 2024,
            picked: false,
            ..targets[0].clone()
        });
        let rows = pane.roster_snapshot(cx).rows;
        assert_eq!(rows.len(), 1_000);
        assert_eq!(rows[0].cover_needs, Some(true));
        assert!(
            rows[1..999]
                .iter()
                .all(|row| row.cover_needs == Some(false))
        );
        assert_eq!(rows[999].cover_needs, Some(true));
        pane.filter = RailFilter::NeedsCover;
        assert_eq!(
            pane.roster_snapshot(cx).rows,
            [rows[0].clone(), rows[999].clone()]
        );
    });
}
