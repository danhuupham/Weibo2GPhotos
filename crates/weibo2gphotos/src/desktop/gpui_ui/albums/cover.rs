//! Cover Sheet and binding handoff. Local picks never apply a remote cover.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use crate::desktop::gpui_ui::theme::{Tone, card, eyebrow, tone};
use gpui::{ClipboardItem, Context, Div, ObjectFit, RenderImage, Role, div, img, prelude::*, px};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::ReadOnlyDb;
use w2g_db::records::CoverSlotKey;
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerAlbumsPayload, PickerCell};
use w2g_sync::maint::set_covers::ExactCoverScope;

use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::types::JobStartReq;

use super::super::thumbnails::{cdn_fetcher, load_thumbnail};
use super::{AlbumsPane, Confirmation, RailFilter, button, matches_query, primary_button};

#[derive(Default)]
struct FocusedCovers {
    album_num: Option<u32>,
    binding_saved: bool,
    picker: PickerAlbumsPayload,
}

impl FocusedCovers {
    fn targets(&self) -> impl Iterator<Item = &PickerAlbum> {
        self.picker
            .albums
            .iter()
            .filter(|album| Some(album.album_num) == self.album_num)
    }
}

pub(super) struct CoverSheet {
    pub(super) roster: PickerAlbumsPayload,
    dashboard: DashboardState,
    focused: FocusedCovers,
    focus_name: Option<String>,
    focus_error: Option<String>,
    generation: u64,
    target: Option<i32>,
    tile_generation: u64,
    thumbnails_running: usize,
    thumbnail_queue: Vec<PickerCell>,
    thumbnails: HashMap<String, Option<Arc<RenderImage>>>,
    loading: bool,
    picking: bool,
    applying: bool,
    all_albums: bool,
    force: bool,
}

impl CoverSheet {
    pub(super) fn new(database: &Path) -> Self {
        Self {
            roster: PickerAlbumsPayload::default(),
            dashboard: DashboardState::new(database.to_path_buf(), cdn_fetcher()),
            focused: FocusedCovers::default(),
            focus_name: None,
            focus_error: None,
            generation: 0,
            target: None,
            tile_generation: 0,
            thumbnails_running: 0,
            thumbnail_queue: Vec::new(),
            thumbnails: HashMap::new(),
            loading: false,
            picking: false,
            applying: false,
            all_albums: false,
            force: false,
        }
    }

    pub(super) fn picked_album_titles(&self) -> HashSet<&str> {
        let incomplete = self
            .roster
            .albums
            .iter()
            .filter(|album| !album.picked)
            .map(|album| album.album_num)
            .collect::<HashSet<_>>();
        self.roster
            .albums
            .iter()
            .filter(|album| album.start_year == i32::MIN && !incomplete.contains(&album.album_num))
            .map(|album| album.album_name.as_str())
            .collect()
    }

    pub(super) fn needs_cover(&self, name: &str) -> bool {
        // The roster has primary rows, so exact title-to-number lookup avoids
        // interpreting a distinct logical album whose name ends in a year.
        let Some(primary) = self
            .roster
            .albums
            .iter()
            .find(|album| album.start_year == i32::MIN && album.album_name == name)
        else {
            return true;
        };
        self.roster
            .albums
            .iter()
            .any(|candidate| candidate.album_num == primary.album_num && !candidate.picked)
    }

    fn current(&self) -> Option<&PickerAlbum> {
        self.focused
            .targets()
            .find(|album| Some(album.start_year) == self.target)
    }
}

impl AlbumsPane {
    pub(super) fn load_covers(&mut self, cx: &mut Context<'_, Self>) {
        self.covers.generation = self.covers.generation.wrapping_add(1);
        let generation = self.covers.generation;
        let previous = self.covers.focus_name.as_ref();
        let name = (!self.creating).then(|| self.selected.clone()).flatten();
        if previous != name.as_ref() {
            self.covers.target = None;
            self.covers.focused = FocusedCovers::default();
            self.queue_thumbnails(cx);
        }
        self.covers.focus_name.clone_from(&name);
        self.covers.focus_error = None;
        self.covers.loading = name.is_some();
        let Some(name) = name else { return };
        let picker = self.runtime.picker();
        let task = cx.background_spawn(async move {
            let focused = if picker.db_path.is_file() {
                read_focused(&picker, &name)
            } else {
                Ok(FocusedCovers::default())
            };
            focused.map_err(|err| err.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                if pane.covers.generation != generation {
                    return;
                }
                pane.covers.loading = false;
                match result {
                    Ok(focus) => pane.set_cover_focus(focus, cx),
                    Err(error) => pane.covers.focus_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_cover_focus(&mut self, focus: FocusedCovers, cx: &mut Context<'_, Self>) {
        let previous_target = self.covers.target;
        let target = focus
            .targets()
            .find(|album| Some(album.start_year) == previous_target)
            .or_else(|| focus.targets().find(|album| !album.cells.is_empty()))
            .or_else(|| focus.targets().next())
            .map(|album| album.start_year);
        let previous_cells = self.covers.current().map(|album| &album.cells);
        let current_cells = focus
            .targets()
            .find(|album| Some(album.start_year) == target)
            .map(|album| &album.cells);
        let changed = previous_cells != current_cells;
        self.covers.focused = focus;
        self.covers.target = target;
        if target != previous_target || changed {
            self.queue_thumbnails(cx);
        }
    }

    fn queue_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.covers.tile_generation = self.covers.tile_generation.wrapping_add(1);
        for image in self
            .covers
            .thumbnails
            .drain()
            .filter_map(|(_, image)| image)
        {
            cx.drop_image(image, None);
        }
        self.covers.thumbnail_queue = self.covers.current().map_or_else(Vec::new, |album| {
            album.cells.iter().rev().cloned().collect()
        });
        self.next_thumbnail(cx);
    }

    fn next_thumbnail(&mut self, cx: &mut Context<'_, Self>) {
        if self.stage != super::Stage::Covers {
            return;
        }
        while self.covers.thumbnails_running < 4 {
            let Some(cell) = self.covers.thumbnail_queue.pop() else {
                break;
            };
            self.fetch_thumbnail(cell, cx);
        }
    }

    fn fetch_thumbnail(&mut self, cell: PickerCell, cx: &mut Context<'_, Self>) {
        self.covers.thumbnails_running += 1;
        let generation = self.covers.tile_generation;
        let dashboard = self.covers.dashboard.clone();
        let task = cx.background_spawn(async move {
            let result = load_thumbnail(&dashboard, &cell.pid, Some(&cell.ext), ThumbSize::Small);
            (cell.pid, result)
        });
        cx.spawn(async move |this, cx| {
            let (pid, result) = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.covers.thumbnails_running -= 1;
                if pane.covers.tile_generation == generation
                    && let Some(Some(old)) = pane.covers.thumbnails.insert(pid, result.ok())
                {
                    cx.drop_image(old, None);
                }
                pane.next_thumbnail(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_cover(
        &mut self,
        cell: PickerCell,
        expected_slot: CoverSlotKey,
        cx: &mut Context<'_, Self>,
    ) {
        if self.covers.picking || self.covers.loading || self.covers.applying {
            return;
        }
        self.covers.picking = true;
        let focus_at_pick = self.covers.focus_name.clone();
        let target_at_pick = self.covers.target;
        let picker = self.runtime.picker();
        let task = cx.background_spawn(async move {
            picker.pick_cover_target_if_current_blocking(&cell.uid, &cell.pid, expected_slot)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.covers.picking = false;
                match result {
                    Ok((target, roster)) => {
                        pane.covers.roster = roster;
                        if pane.covers.focus_name == focus_at_pick
                            && pane.covers.target == target_at_pick
                        {
                            pane.advance_cover(cx);
                        }
                        pane.notice =
                            Some(Ok(format!("Picked a cover locally for {}.", target.title)));
                        pane.load_covers(cx);
                    }
                    Err(error) => pane.notice = Some(Err(error.to_string())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn advance_cover(&mut self, cx: &mut Context<'_, Self>) {
        let Some(target) = self.covers.target else {
            return;
        };
        let siblings = || {
            self.covers.focused.targets().filter(|album| {
                album.start_year != target && !album.picked && !album.cells.is_empty()
            })
        };
        let next = siblings()
            .find(|album| album.start_year > target)
            .or_else(|| siblings().next());
        if let Some(next) = next {
            self.covers.target = Some(next.start_year);
            self.queue_thumbnails(cx);
            return;
        }
        if self.is_dirty() {
            return;
        }
        let q = w2g_core::text::vietnamese_fold(self.search.read(cx).text().trim());
        let next = self
            .albums
            .iter()
            .filter(|album| matches_query(album, &q))
            .skip_while(|album| Some(&album.name) != self.selected.as_ref())
            .skip(1)
            .find(|album| {
                (self.filter != RailFilter::Overrides || album.overrides.has_overrides())
                    && self.covers.needs_cover(&album.name)
            });
        if let Some(next) = next {
            self.select(Some(next.name.clone()), cx);
        }
    }

    fn plan_cover_job(&mut self, dry_run: bool, cx: &mut Context<'_, Self>) {
        if self.covers.applying || self.covers.picking || self.creating {
            return;
        }
        let scope = if self.covers.all_albums {
            None
        } else {
            let (Some(name), Some(album_num)) =
                (self.selected.clone(), self.covers.focused.album_num)
            else {
                self.notice = Some(Err(
                    "Select a loaded album before applying its covers.".to_owned()
                ));
                cx.notify();
                return;
            };
            if self.covers.focus_name.as_ref() != Some(&name) || self.covers.loading {
                return;
            }
            Some(ExactCoverScope::LogicalAlbum { name, album_num })
        };
        if dry_run {
            self.start_cover_job(scope, true, self.covers.force, cx);
        } else {
            self.confirmation = Some(Confirmation::ApplyCovers {
                scope,
                force: self.covers.force,
            });
            cx.notify();
        }
    }

    pub(super) fn start_cover_job(
        &mut self,
        scope: Option<ExactCoverScope>,
        dry_run: bool,
        force: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.covers.applying || self.covers.picking {
            return;
        }
        let runtime = self.runtime.clone();
        self.covers.applying = true;
        let task = cx.background_spawn(async move {
            let result = match scope {
                Some(scope) => runtime.start_exact_cover_job(scope, dry_run, force),
                None => runtime.start_job_sync(JobStartReq::SetCovers {
                    album: None,
                    dry_run,
                    force,
                }),
            };
            result.map(|resp| resp.message).map_err(|err| err.message)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.covers.applying = false;
                pane.notice = Some(result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn resume_cover_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.next_thumbnail(cx);
    }

    pub(super) fn render_binding(&self, cx: &mut Context<'_, Self>) -> Div {
        let label = if self.covers.loading {
            "Checking local binding…"
        } else if self.covers.focus_error.is_some() {
            "Local binding status unavailable."
        } else if self.covers.focused.binding_saved {
            "Saved binding (not checked online)."
        } else {
            "No saved primary Google Photos binding."
        };
        div().mt_3().p_3().rounded_md().border_1().border_color(tone(Tone::Border))
            .flex().flex_col().gap_2().text_sm().child(label)
            .child("Changing the album title or sources here does not select a new Google Photos destination.")
            .child("To inspect or bind, run weibo2gphotos album bind --name <exact saved title> --json.")
            .child("Verify the chosen ID using --id and --json without --apply first. Apply only the verified ID, or deliberately choose --create with --apply. Changing an existing ID also requires --replace.")
            .when_some(self.selected.clone(), |this, name| this.child(
                button("copy-cover-album-name", "Copy exact saved title", true, false, cx, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                })))
    }

    pub(super) fn render_covers(
        &self,
        compact: bool,
        columns: u16,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let binding = if self.covers.loading {
            "Checking saved destination…"
        } else if self.covers.focus_error.is_some() || self.selected.is_none() {
            "Destination not available"
        } else if self.covers.focused.binding_saved {
            "Main binding saved · not checked online"
        } else {
            "No main binding saved · year slots are separate"
        };
        let gallery = self
            .covers
            .current()
            .filter(|album| !album.cells.is_empty());
        card()
            .when(compact, |sheet| sheet.gap_2().p_3())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_lg()
                            .child("Album cover"),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(tone(Tone::Inset))
                            .child(eyebrow(binding)),
                    ),
            )
            .child(
                div().text_sm().text_color(tone(Tone::Muted)).child(if compact {
                    "Picking a cover saves it locally."
                } else {
                    "Choose an uploaded photo as a local cover. Updating Google Photos is a separate action."
                }),
            )
            .child(self.render_cover_targets(cx))
            .when_some(self.covers.focus_error.as_ref().filter(|_| gallery.is_some()), |sheet, error| {
                sheet.child(
                    div().text_sm().text_color(tone(Tone::Danger)).child(format!(
                        "Could not refresh cover candidates. Showing the last loaded set. {error}"
                    )),
                )
            })
            .child(gallery.map_or_else(
                || self.render_cover_empty(),
                |album| self.render_cover_grid(album, compact, columns, cx),
            ))
    }

    fn render_cover_targets(&self, cx: &mut Context<'_, Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(
                self.covers
                    .focused
                    .targets()
                    .enumerate()
                    .map(|(idx, entry)| {
                        let year = entry.start_year;
                        let label = if year == i32::MIN {
                            "Main".to_owned()
                        } else if year == entry.end_year {
                            year.to_string()
                        } else {
                            format!("{year}–{}", entry.end_year)
                        };
                        let label = if entry.picked {
                            format!("{label} · local pick")
                        } else {
                            label
                        };
                        let active = self.covers.target == Some(year);
                        button(
                            ("cover-target", idx),
                            label,
                            !self.covers.picking,
                            active,
                            cx,
                            move |pane, cx| {
                                pane.covers.target = Some(year);
                                pane.queue_thumbnails(cx);
                                cx.notify();
                            },
                        )
                        .aria_toggled(active.into())
                    }),
            )
    }

    fn render_cover_empty(&self) -> Div {
        let (title, detail, color) = if self.creating || self.selected.is_none() {
            (
                "No album selected",
                "Choose a saved album from the library to view its cover candidates.",
                Tone::Muted,
            )
        } else if self.covers.loading {
            (
                "Loading cover candidates…",
                "Reading uploaded photos for the selected destination.",
                Tone::Muted,
            )
        } else if let Some(error) = &self.covers.focus_error {
            (
                "Cover candidates could not be read",
                error.as_str(),
                Tone::Danger,
            )
        } else {
            (
                "No uploaded cover candidates",
                "Uploaded photos with a saved media key can be picked here. You can check this album in Photos.",
                Tone::Muted,
            )
        };
        div().child(
            div()
                .id("album-cover-status")
                .role(Role::Status)
                .min_h(px(148.))
                .p_4()
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .gap_2()
                .rounded_lg()
                .border_1()
                .border_color(tone(Tone::Border))
                .bg(tone(Tone::Inset))
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(
                    div()
                        .text_sm()
                        .text_color(tone(color))
                        .child(detail.to_owned()),
                ),
        )
    }

    pub(super) fn render_cover_actions(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let scope_ready = (self.covers.all_albums
            || (self.covers.focused.album_num.is_some() && !self.covers.loading))
            && !self.creating
            && !self.covers.applying
            && !self.covers.picking;
        card()
            .flex_none()
            .gap_2()
            .p_3()
            .when(compact, |row| row.p_2().gap_1())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(eyebrow("CHANGE SCOPE"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(tone(Tone::Muted))
                            .child(if compact {
                                "Preview is read-only · Apply asks first"
                            } else {
                                "Preview makes no changes. Apply asks for confirmation."
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(self.render_cover_scope(compact, cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                primary_button(
                                    "preview-covers",
                                    if compact {
                                        "Preview"
                                    } else {
                                        "Preview cover changes"
                                    },
                                    scope_ready,
                                    cx,
                                    |pane, cx| pane.plan_cover_job(true, cx),
                                )
                                .aria_label("Preview cover changes"),
                            )
                            .child(button(
                                "apply-covers",
                                "Apply covers…",
                                scope_ready,
                                false,
                                cx,
                                |pane, cx| pane.plan_cover_job(false, cx),
                            )),
                    ),
            )
    }

    fn render_cover_scope(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                button(
                    "cover-this-album",
                    if compact {
                        "Selected album"
                    } else {
                        "Selected album only"
                    },
                    true,
                    !self.covers.all_albums,
                    cx,
                    |pane, cx| {
                        pane.covers.all_albums = false;
                        cx.notify();
                    },
                )
                .aria_label("Selected album only")
                .aria_toggled((!self.covers.all_albums).into()),
            )
            .child(
                button(
                    "cover-all-albums",
                    "All albums",
                    true,
                    self.covers.all_albums,
                    cx,
                    |pane, cx| {
                        pane.covers.all_albums = true;
                        cx.notify();
                    },
                )
                .aria_toggled(self.covers.all_albums.into()),
            )
            .child(
                button(
                    "cover-force",
                    "Force re-apply",
                    true,
                    self.covers.force,
                    cx,
                    |pane, cx| {
                        pane.covers.force = !pane.covers.force;
                        cx.notify();
                    },
                )
                .aria_toggled(self.covers.force.into()),
            )
    }

    fn render_cover_grid(
        &self,
        album: &PickerAlbum,
        compact: bool,
        columns: u16,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let expected_slot = CoverSlotKey {
            album_num: album.album_num,
            start_year: album.start_year,
        };
        div()
            .w_full()
            .grid()
            .grid_cols(columns)
            .gap_3()
            .children(album.cells.iter().map(|cell| {
                let picked = album.cover.is_some() && cell.media_key == album.cover;
                let can_pick = !self.covers.picking
                    && !self.covers.applying
                    && !self.covers.loading
                    && cell.media_key.as_ref().is_some_and(|key| !key.is_empty());
                let label = if picked { "Local pick" } else { "Pick locally" };
                let item = cell.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .p_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(tone(if picked { Tone::Accent } else { Tone::Border }))
                    .bg(tone(Tone::Inset))
                    .child(cover_candidate_preview(
                        self.covers.thumbnails.get(&cell.pid),
                        compact,
                    ))
                    .child(
                        button(
                            ("cover-candidate", cell.cell),
                            label,
                            can_pick,
                            picked,
                            cx,
                            move |pane, cx| pane.pick_cover(item.clone(), expected_slot, cx),
                        )
                        .aria_label(format!("Cover candidate {}: {label}", cell.cell))
                        .aria_toggled(picked.into()),
                    )
            }))
    }
}

const COVER_PREVIEW_IMAGE_SELECTOR: &str = "cover-preview-image";

fn cover_candidate_preview(thumbnail: Option<&Option<Arc<RenderImage>>>, compact: bool) -> Div {
    let content = match thumbnail {
        Some(Some(image)) => div().child(
            img(Arc::clone(image))
                .size_full()
                // Keep GPUI from laying out the child at the intrinsic aspect ratio
                // before it applies the centered Cover crop.
                .aspect_square()
                .object_fit(ObjectFit::Cover)
                .debug_selector(|| COVER_PREVIEW_IMAGE_SELECTOR.to_owned()),
        ),
        fallback => div()
            .flex()
            .items_center()
            .justify_center()
            .child(if fallback.is_some() {
                "Image unavailable"
            } else {
                "Loading…"
            }),
    };
    content
        .w_full()
        .max_w(px(if compact { 100. } else { 128. }))
        .aspect_square()
        .self_center()
        .flex_none()
        .overflow_hidden()
        .rounded_md()
        .text_center()
        .text_xs()
        .text_color(tone(Tone::Muted))
        .bg(tone(Tone::Hover))
}

fn read_focused(
    picker: &w2g_sync::maint::cover_picker::PickerState,
    name: &str,
) -> Result<FocusedCovers, w2g_sync::maint::cover_picker::CoverError> {
    let db = ReadOnlyDb::open_for(&picker.db_path, "studio-cover-binding")?;
    let album_num = db.album_num_for_name(name)?;
    let binding_saved = db
        .get_album_id(name)?
        .is_some_and(|id| !id.trim().is_empty());
    let picker = picker.albums_blocking(Some(name))?;
    Ok(FocusedCovers {
        album_num,
        binding_saved,
        picker,
    })
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests {
    use gpui::{Render, TestAppContext, Window, size};
    use image::{Frame, Rgba, RgbaImage};

    use super::*;

    const PREVIEW_SELECTORS: [&str; 3] = [
        "cover-preview-ready",
        "cover-preview-unavailable",
        "cover-preview-loading",
    ];

    struct CandidatePreviews {
        compact: bool,
        width: f32,
        image_width: u32,
        image_height: u32,
    }

    fn border_fixture(width: u32, height: u32) -> Arc<RenderImage> {
        let image = RgbaImage::from_fn(width, height, |x, y| {
            // BGRA: distinct vertical and horizontal borders let a native
            // fixture distinguish a centered crop from a stretched image.
            Rgba(if x < width / 6 || x >= width - width / 6 {
                [16, 16, 240, 255]
            } else if y < height / 6 || y >= height - height / 6 {
                [240, 16, 16, 255]
            } else {
                [56, 145, 70, 255]
            })
        });
        Arc::new(RenderImage::new([Frame::new(image)]))
    }

    impl Render for CandidatePreviews {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let thumbnails = [
                Some(Some(border_fixture(self.image_width, self.image_height))),
                Some(None),
                None,
            ];
            div()
                .debug_selector(|| "cover-tile-fixture".to_owned())
                .w(px(self.width))
                .flex()
                .flex_col()
                .children(PREVIEW_SELECTORS.into_iter().zip(thumbnails).map(
                    |(selector, thumbnail)| {
                        cover_candidate_preview(thumbnail.as_ref(), self.compact)
                            .debug_selector(|| selector.to_owned())
                    },
                ))
        }
    }

    #[gpui::test]
    fn cover_preview_wells_stay_centered_and_square_in_narrow_tracks(cx: &mut TestAppContext) {
        for (compact, width, edge) in [
            (true, 240., 100.),
            (false, 240., 128.),
            (true, 76., 76.),
            (false, 92., 92.),
        ] {
            for (image_width, image_height) in [(24, 48), (48, 24)] {
                let (_, cx) = cx.add_window_view(move |_, _| CandidatePreviews {
                    compact,
                    width,
                    image_width,
                    image_height,
                });
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let tile = cx
                    .debug_bounds("cover-tile-fixture")
                    .expect("paint the real preview fixture container");
                for selector in PREVIEW_SELECTORS {
                    let preview = cx
                        .debug_bounds(selector)
                        .expect("paint the candidate preview");
                    assert_eq!(
                        preview.size,
                        size(px(edge), px(edge)),
                        "tile width {width}, {selector}"
                    );
                    assert_eq!(
                        preview.center().x,
                        tile.center().x,
                        "tile width {width}, {selector}"
                    );
                }
                let well = cx
                    .debug_bounds(PREVIEW_SELECTORS[0])
                    .expect("paint the ready preview well");
                let img = cx
                    .debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR)
                    .expect("paint the ready preview image");
                assert_eq!(
                    img, well,
                    "{image_width}×{image_height} image in a {width}px track must crop inside the well"
                );
            }
        }
    }
}
