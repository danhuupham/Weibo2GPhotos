//! Album Status roster and saved destination details.

mod data;

use super::StudioRoute;

use std::sync::Arc;

use crate::desktop::gpui_ui::theme::{paint_scope, rgb};
use gpui::{
    App, Context, FocusHandle, KeyBinding, Render, Role, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, actions, div, prelude::*, px, uniform_list,
};

use crate::desktop::runtime::DesktopRuntime;
use data::{AlbumStatus, SavedDestination, Snapshot, StatusReader};

actions!(
    studio_album_status,
    [Previous, Next, OpenDetails, CloseDetails, Refresh]
);

const COLUMNS: [(&str, f32); 11] = [
    ("Album", 112.),
    ("Han", 55.),
    ("Accounts", 88.),
    ("Uploaded", 70.),
    ("Pending", 64.),
    ("Posts", 52.),
    ("Discovery", 110.),
    ("Cursor", 78.),
    ("Last full sync", 116.),
    ("Covers", 68.),
    ("Overrides", 70.),
];
const ROW_H: f32 = 36.;

#[derive(Debug, Default, PartialEq, Eq)]
enum Detail {
    #[default]
    Closed,
    Loading,
    Ready(SavedDestination),
    Error(String),
}

pub(super) struct AlbumStatusPane {
    reader: Arc<dyn StatusReader>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    value: Snapshot,
    loading: bool,
    error: Option<String>,
    selected: usize,
    detail: Detail,
    pending_status: Option<Task<()>>,
    pending_details: Option<Task<()>>,
}

impl AlbumStatusPane {
    pub(super) fn new(
        runtime: DesktopRuntime,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::bind_keys(cx);
        let mut root = Self::with_reader(Arc::new(runtime), cx);
        root.refresh(cx);
        root
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("up", Previous, Some("StudioAlbumStatus")),
            KeyBinding::new("down", Next, Some("StudioAlbumStatus")),
            KeyBinding::new("enter", OpenDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("escape", CloseDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("f5", Refresh, Some("StudioAlbumStatus")),
        ]);
    }

    fn with_reader(reader: Arc<dyn StatusReader>, cx: &mut Context<'_, Self>) -> Self {
        Self {
            reader,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            value: Snapshot::default(),
            loading: false,
            error: None,
            selected: 0,
            detail: Detail::Closed,
            pending_status: None,
            pending_details: None,
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        let reader = Arc::clone(&self.reader);
        let work = cx
            .background_executor()
            .spawn(async move { reader.status() });
        self.pending_status = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |screen, cx| {
                screen.loading = false;
                match result {
                    Ok(next) => screen.replace_status(next),
                    Err(error) => screen.error = Some(error),
                }
                cx.notify();
            });
        }));
    }

    fn replace_status(&mut self, snapshot: Snapshot) {
        let previous = self
            .value
            .rows
            .get(self.selected)
            .map(|row| row.name.as_str());
        let retained =
            previous.and_then(|name| snapshot.rows.iter().position(|row| row.name == name));
        if retained.is_none() {
            self.close_details();
        }
        self.selected = retained.unwrap_or_default();
        self.value = snapshot;
        if !self.value.rows.is_empty() {
            self.scroll
                .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
        let ix = ix.min(self.value.rows.len().saturating_sub(1));
        if self.selected != ix {
            self.selected = ix;
            self.close_details();
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn close_details(&mut self) {
        self.pending_details = None;
        self.detail = Detail::Closed;
    }

    fn open_details(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self.value.rows.get(self.selected) else {
            return;
        };
        if self.detail == Detail::Loading {
            return;
        }
        self.detail = Detail::Loading;
        cx.notify();
        let album = row.name.clone();
        let name = album.clone();
        let reader = Arc::clone(&self.reader);
        let work = cx
            .background_executor()
            .spawn(async move { reader.destination(&album) });
        self.pending_details = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |screen, cx| {
                if screen
                    .value
                    .rows
                    .get(screen.selected)
                    .is_some_and(|row| row.name == name)
                {
                    screen.detail = match result {
                        Ok(details) => Detail::Ready(details),
                        Err(err) => Detail::Error(err),
                    };
                    cx.notify();
                }
            });
        }));
    }
}

impl AlbumStatusPane {
    fn render_table(&self, width: gpui::Pixels, cx: &Context<'_, Self>) -> impl IntoElement {
        div()
            .id("status-scroll-x")
            .role(Role::Table)
            .aria_label("Album status table")
            .overflow_x_scroll()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h_full()
                    .min_w(width)
                    .child(
                        div()
                            .id("column-header")
                            .role(Role::Row)
                            .flex()
                            .h(px(ROW_H))
                            .bg(rgb(0x26_3746))
                            .children(COLUMNS.into_iter().map(|(title, width)| {
                                cell(title, title, width, Role::ColumnHeader)
                            })),
                    )
                    .child(
                        uniform_list(
                            "status-rows",
                            self.value.rows.len(),
                            cx.processor(|view, range: std::ops::Range<usize>, _, cx| {
                                let _palette = paint_scope(cx);
                                range.map(|ix| view.render_row(ix, cx)).collect()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .flex_1()
                        .min_h_0(),
                    ),
            )
    }

    fn render_row(&self, ix: usize, cx: &Context<'_, Self>) -> gpui::Stateful<gpui::Div> {
        let row = &self.value.rows[ix];
        let selected = self.selected == ix;
        let background = if selected {
            0x34_577f
        } else if ix.is_multiple_of(2) {
            0x1f_2a36
        } else {
            0x16_1f29
        };
        div()
            .id(SharedString::from(row.name.clone()))
            .role(Role::Row)
            .aria_selected(selected)
            .aria_label(row.name.clone())
            .flex()
            .h(px(ROW_H))
            .bg(rgb(background))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                view.select(ix, cx);
                view.open_details(cx);
            }))
            .children(
                row_values(row)
                    .into_iter()
                    .zip(COLUMNS)
                    .map(|(value, (title, width))| cell(value, title, width, Role::Cell)),
            )
            .when(selected, StatefulInteractiveElement::aria_active_descendant)
    }
}

impl gpui::EventEmitter<StudioRoute> for AlbumStatusPane {}

impl Render for AlbumStatusPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let table_width = px(COLUMNS.iter().map(|(_, width)| width).sum::<f32>());
        let scroll_hint = window.viewport_size().width < table_width + px(24.);
        let message = if self.loading {
            Some("Reading the local library…")
        } else if self.error.is_some() {
            Some("Could not read the local library. Try Refresh.")
        } else if self.value.rows.is_empty() {
            Some("No album profiles yet. Create a profile before choosing its Google Photos album.")
        } else {
            None
        };

        let details = self.value.rows.get(self.selected).and_then(|row| {
            let message = match &self.detail {
                Detail::Closed => return None,
                Detail::Loading => "Reading the saved destination…".to_owned(),
                Detail::Ready(SavedDestination::Unbound) => "No Google Photos destination selected. Choose a destination before uploading.".to_owned(),
                Detail::Ready(SavedDestination::Saved { shard_count }) => format!("Destination saved locally ({shard_count} year partitions). Google Photos access is checked before a live sync."),
                Detail::Error(err) => format!("Could not read the destination: {err}"),
            };
            let name = row.name.clone();
            Some(div().id("saved-destination").role(Role::Group).aria_label("Saved destination")
                .px_3().py_2().bg(rgb(0x26_3746)).child(name.clone()).child(message)
                .child(div().id("open-album").role(Role::Button).focusable().tab_stop(true)
                    .cursor_pointer().child("Open album")
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(StudioRoute::SelectAlbum(name.clone()))))))
        });

        div()
            .id("album-status")
            .key_context("StudioAlbumStatus")
            .track_focus(&self.focus)
            .size_full()
            .p_3()
            .gap_3()
            .flex()
            .flex_col()
            .bg(rgb(0x16_1f29))
            .text_color(rgb(0xe9_eef5))
            .on_action(cx.listener(|view, _: &Previous, _, cx| {
                view.select(view.selected.saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|view, _: &Next, _, cx| {
                view.select(view.selected.saturating_add(1), cx);
            }))
            .on_action(cx.listener(|view, _: &OpenDetails, _, cx| view.open_details(cx)))
            .on_action(cx.listener(|view, _: &CloseDetails, _, cx| {
                view.close_details();
                cx.notify();
            }))
            .on_action(cx.listener(|view, _: &Refresh, _, cx| view.refresh(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_xl().child("Album Status"))
                    .child(
                        div()
                            .id("refresh-status")
                            .role(Role::Button)
                            .focusable()
                            .tab_stop(true)
                            .aria_keyshortcuts("F5")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x2a_4056))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
                            .child("Refresh"),
                    )
                    .child(
                        div()
                            .id("album-details")
                            .role(Role::Button)
                            .focusable()
                            .tab_stop(true)
                            .aria_keyshortcuts("Enter")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x2a_4056))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.open_details(cx)))
                            .child("Destination details"),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .child("↑/↓ Select album · Enter Destination details · F5 Refresh"),
            )
            .children(message.map(|message| div().child(message)))
            .children(self.error.as_ref().map(|err| div().child(err.clone())))
            .children(
                self.value
                    .config_warning
                    .as_ref()
                    .map(|warn| div().child(format!("Configuration: {warn}"))),
            )
            .when(!self.value.rows.is_empty(), |ui| {
                ui.child(self.render_table(table_width, cx))
            })
            .when(scroll_hint && !self.value.rows.is_empty(), |ui| {
                ui.child(
                    div()
                        .text_sm()
                        .child("Scroll sideways to see more columns."),
                )
            })
            .children(details)
    }
}

struct CellTooltip(SharedString);

impl Render for CellTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        div()
            .max_w(px(480.))
            .p_2()
            .rounded_md()
            .bg(rgb(0x26_3746))
            .text_color(rgb(0xe9_eef5))
            .child(self.0.clone())
    }
}

fn cell(
    text: impl Into<SharedString>,
    key: &'static str,
    width: f32,
    role: Role,
) -> impl IntoElement {
    let text = text.into();
    let full = text.clone();
    div()
        .id(key)
        .role(role)
        .aria_label(text.clone())
        .flex_none()
        .w(px(width))
        .px_2()
        .self_center()
        .truncate()
        .tooltip(move |_, cx| cx.new(|_| CellTooltip(full.clone())).into())
        .child(text)
}

fn row_values(row: &AlbumStatus) -> [String; COLUMNS.len()] {
    let (picked, targets) = row.covers;
    [
        row.name.clone(),
        row.han.clone().unwrap_or_default(),
        row.accounts.join(", "),
        row.uploaded.to_string(),
        row.pending.to_string(),
        row.posts.to_string(),
        row.discovery.label().to_owned(),
        row.cursor.clone(),
        row.last_full_sync
            .as_deref()
            .map_or_else(String::new, |raw| {
                w2g_core::datetime::parse_stored_datetime(raw).map_or_else(
                    || raw.to_owned(),
                    |stamp| {
                        stamp
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    },
                )
            }),
        format!("{picked}/{targets}"),
        if row.overrides {
            "Yes".to_owned()
        } else {
            "—".to_owned()
        },
    ]
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use data::Discovery;

    #[derive(Default)]
    struct Fixture(AtomicUsize);

    impl StatusReader for Fixture {
        fn status(&self) -> Result<Snapshot, String> {
            Ok(Snapshot {
                rows: (0..560)
                    .map(|ix| AlbumStatus {
                        name: format!("Ảnh Đà Lạt {ix}"),
                        han: None,
                        accounts: vec![format!("100000000{ix}")],
                        uploaded: 0,
                        pending: 0,
                        posts: 0,
                        discovery: Discovery::NotStarted,
                        cursor: String::new(),
                        last_full_sync: None,
                        covers: (0, 1),
                        overrides: false,
                    })
                    .collect(),
                config_warning: None,
            })
        }

        fn destination(&self, album: &str) -> Result<SavedDestination, String> {
            if album == "Ảnh Đà Lạt 2" && self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                Err("temporary local fixture error".to_owned())
            } else {
                Ok(SavedDestination::Saved { shard_count: 1 })
            }
        }
    }

    #[gpui::test]
    async fn keys_select_inspect_retry_and_close_in_virtualized_status(cx: &mut TestAppContext) {
        let window = cx
            .update(|cx| {
                AlbumStatusPane::bind_keys(cx);
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    let focus =
                        cx.new(|cx| AlbumStatusPane::with_reader(Arc::new(Fixture::default()), cx));
                    focus.update(cx, |screen, cx| {
                        screen.focus.focus(window, cx);
                        screen.refresh(cx);
                    });
                    focus
                })
            })
            .await
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&mut cx).unwrap();
        assert_eq!(
            view.read_with(&cx, |screen, _| screen.value.rows.len()),
            560
        );
        cx.simulate_keystrokes("down down enter");
        assert!(view.read_with(&cx, |screen, _| {
            screen.selected == 2 && matches!(&screen.detail, Detail::Error(message) if message == "temporary local fixture error")
        }));
        cx.simulate_keystrokes("enter");
        assert!(view.read_with(&cx, |screen, _| {
            screen.detail == Detail::Ready(SavedDestination::Saved { shard_count: 1 })
        }));
        cx.simulate_keystrokes("escape up");
        assert!(view.read_with(&cx, |screen, _| screen.selected == 1
            && screen.detail == Detail::Closed));
    }
}
