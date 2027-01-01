use super::{FocusedCovers, ThumbnailSource};
use crate::{AlbumsPane, Confirmation, Stage, matches_query};
use gpui::prelude::*;
use gpui::{Context, Window};
use std::collections::HashSet;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::ReadOnlyDb;
use w2g_db::records::CoverSlotKey;
use w2g_desktop::types::JobStartReq;
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::thumbnails::load_thumbnail;
use w2g_sync::maint::cover_picker::{PickerCell, albums_payload};
use w2g_sync::maint::set_covers::ExactCoverScope;

impl AlbumsPane {
    pub(super) fn cover_page_changed(&mut self) {
        self.cover_page_epoch = self.cover_page_epoch.wrapping_add(1);
        self.hovered_cover = None;
        self.cover_pick_pulse = None;
    }

    fn pulse_cover(&mut self, pid: String) {
        let generation = self
            .cover_pick_pulse
            .as_ref()
            .map_or(1, |(_, generation)| generation.wrapping_add(1));
        self.cover_pick_pulse = Some((pid, generation));
    }

    pub(crate) fn cover_stage_changed(&mut self, cx: &mut Context<'_, Self>) {
        if self.stage == Stage::Profile {
            // Keep the binding and page position, not a whole album of ranked photos.
            self.covers.focused.picker = Default::default();
            self.queue_thumbnails(cx);
            if !self.covers.loading && self.covers.focus_error.is_none() {
                self.check_visible_destination(cx);
                return;
            }
        } else {
            // Profile's primary binding is not a loaded gallery or a year-slot binding.
            self.covers.focused = FocusedCovers::default();
        }
        self.load_covers(cx);
    }

    pub(crate) fn load_covers(&mut self, cx: &mut Context<'_, Self>) {
        self.covers.generation = self.covers.generation.wrapping_add(1);
        let generation = self.covers.generation;
        let previous = self.covers.focus_name.as_ref();
        let name = (!self.creating).then(|| self.selected.clone()).flatten();
        if previous != name.as_ref() {
            self.covers.target = None;
            self.covers.page = 0;
            self.covers.focused = FocusedCovers::default();
            self.queue_thumbnails(cx);
        }
        self.covers.focus_name.clone_from(&name);
        self.covers.focus_error = None;
        self.covers.loading = name.is_some();
        let Some(name) = name else { return };
        let picker = self.runtime.picker();
        let stage = self.stage;
        let task = cx.background_spawn(async move {
            let focused = if picker.db_path.is_file() {
                read_focused(&picker, &name, stage)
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
                    Err(error) => {
                        pane.covers
                            .feedback_scroll
                            .set_offset(gpui::Point::default());
                        pane.covers.focus_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_cover_focus(&mut self, focus: FocusedCovers, cx: &mut Context<'_, Self>) {
        if self.stage == Stage::Profile {
            self.covers.focused = focus;
            self.check_visible_destination(cx);
            return;
        }
        let previous_target = self.covers.target;
        let previous_page = self.covers.page;
        let previous_album = self.covers.focused.album_num;
        let target = focus
            .targets()
            .find(|album| Some(album.start_year) == previous_target)
            .or_else(|| focus.targets().find(|album| !album.cells.is_empty()))
            .or_else(|| focus.targets().next())
            .map(|album| album.start_year);
        let previous_state = self
            .covers
            .current()
            .map(|album| self.covers.thumbnail_window(album));
        let current_state = focus
            .targets()
            .find(|album| Some(album.start_year) == target)
            .map(|album| self.covers.thumbnail_window(album));
        let changed = previous_state != current_state;
        self.covers.focused = focus;
        self.covers.target = target;
        if target != previous_target {
            self.covers.page = 0;
        } else {
            self.covers.page = self.covers.page.min(self.covers.max_page());
        }
        let slot_changed = target != previous_target
            || (previous_album.is_some() && previous_album != self.covers.focused.album_num);
        if slot_changed {
            self.cover_target_epoch = self.cover_target_epoch.wrapping_add(1);
        }
        if slot_changed || self.covers.page != previous_page {
            self.cover_page_changed();
        }
        self.check_visible_destination(cx);
        if slot_changed || changed {
            self.queue_thumbnails(cx);
        }
    }

    pub(super) fn cover_review_open(&self) -> bool {
        matches!(self.confirmation, Some(Confirmation::ApplyCovers { .. }))
    }

    pub(crate) fn set_cover_target(&mut self, year: i32, cx: &mut Context<'_, Self>) {
        if self.cover_review_open() || self.covers.target == Some(year) {
            return;
        }
        self.covers.target = Some(year);
        self.cover_target_epoch = self.cover_target_epoch.wrapping_add(1);
        self.cover_page_changed();
        self.check_visible_destination(cx);
        self.covers.page = 0;
        self.stage_scroll.set_offset(gpui::Point::default());
        self.queue_thumbnails(cx);
        cx.notify();
    }

    pub(crate) fn set_cover_page(&mut self, page: usize, cx: &mut Context<'_, Self>) {
        if self.cover_review_open() {
            return;
        }
        let clamped = page.min(self.covers.max_page());
        if self.covers.page != clamped {
            self.covers.page = clamped;
            self.cover_page_changed();
            self.stage_scroll.set_offset(gpui::Point::default());
            self.queue_thumbnails(cx);
            cx.notify();
        }
    }

    pub(crate) fn queue_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.covers.tile_generation = self.covers.tile_generation.wrapping_add(1);
        let mut wanted = HashSet::new();
        self.covers.thumbnail_queue = self
            .covers
            .current()
            .into_iter()
            .flat_map(|album| {
                let (saved, cells) = self.covers.thumbnail_window(album);
                saved.into_iter().chain(cells)
            })
            .map(|cell| ThumbnailSource::new(&cell.pid, &cell.ext))
            .filter(|source| wanted.insert(source.clone()))
            .filter(|source| !matches!(self.covers.thumbnails.get(source), Some(Some(_))))
            .filter(|source| !self.covers.thumbnails_running.contains_key(source))
            .collect();
        // Pop the saved cover and visible tiles before the next page.
        self.covers.thumbnail_queue.reverse();
        for (source, generation) in &mut self.covers.thumbnails_running {
            if wanted.contains(source) {
                *generation = self.covers.tile_generation;
            }
        }
        for (_, image) in self
            .covers
            .thumbnails
            .extract_if(|source, image| image.is_none() || !wanted.contains(source))
        {
            if let Some(image) = image {
                cx.drop_image(image, None);
            }
        }
        self.next_thumbnail(cx);
    }

    pub(crate) fn next_thumbnail(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.stage != Stage::Covers {
            return;
        }
        while self.covers.thumbnails_running.len() < 4 {
            let Some(source) = self.covers.thumbnail_queue.pop() else {
                break;
            };
            self.fetch_thumbnail(source, cx);
        }
    }

    fn fetch_thumbnail(&mut self, source: ThumbnailSource, cx: &mut Context<'_, Self>) {
        self.covers
            .thumbnails_running
            .insert(source.clone(), self.covers.tile_generation);
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let stub = self.covers.thumbnail_stub.clone();
        let dashboard = self.covers.dashboard.clone();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(stub) = stub {
                let result = stub(&source.pid).ok_or_else(|| "offline thumbnail stub".to_owned());
                return (source, result);
            }
            let result =
                load_thumbnail(&dashboard, &source.pid, Some(&source.ext), ThumbSize::Small);
            (source, result)
        });
        cx.spawn(async move |this, cx| {
            let (source, result) = task.await;
            let _result = this.update(cx, |pane, cx| {
                let generation = pane.covers.thumbnails_running.remove(&source);
                if generation == Some(pane.covers.tile_generation)
                    && let Some(Some(old)) = pane.covers.thumbnails.insert(source, result.ok())
                {
                    cx.drop_image(old, None);
                }
                pane.next_thumbnail(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn pick_cover(
        &mut self,
        cell: PickerCell,
        expected_slot: CoverSlotKey,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.cover_review_open()
            || self.covers.picking
            || self.covers.loading
            || self.covers.applying
        {
            return;
        }
        self.dismiss_review(cx);
        cx.emit(NoticeEvent::Clear(NoticeSource::Cover));
        self.covers.picking = true;
        let generation_at_pick = self.covers.generation;
        let workspace_at_pick = self.workspace_epoch;
        let selection_at_pick = self.selection_epoch;
        let stage_at_pick = self.stage_epoch;
        let target_epoch_at_pick = self.cover_target_epoch;
        let action_generation = self.workspace_generation;
        let focus_at_pick = self.covers.focus_name.clone();
        let target_at_pick = self.covers.target;
        let picker = self.runtime.picker();
        let task = cx.background_spawn(async move {
            picker.pick_cover_target_if_current_blocking(&cell.uid, &cell.pid, expected_slot)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _result = this.update_in(cx, |pane, window, cx| {
                pane.covers.picking = false;
                let current = pane.workspace_active
                    && pane.workspace_epoch == workspace_at_pick
                    && pane.selection_epoch == selection_at_pick
                    && pane.stage == Stage::Covers
                    && pane.stage_epoch == stage_at_pick
                    && pane.covers.focus_name == focus_at_pick
                    && pane.cover_target_epoch == target_epoch_at_pick
                    && pane.covers.target == target_at_pick;
                match result {
                    Ok((target, roster)) => {
                        pane.covers.roster = roster;
                        if current {
                            // A refresh of this same slot may replace the gallery; the
                            // saved receipt is still true but automatic navigation is not.
                            if pane.workspace_generation == action_generation
                                && pane.covers.generation == generation_at_pick
                            {
                                pane.pulse_cover(target.record.pid);
                                pane.advance_cover(window, cx);
                            }
                            cx.emit(NoticeEvent::Show(
                                NoticeSource::Cover,
                                NoticeLevel::Success,
                                NoticeText::CoverPicked(target.title),
                            ));
                        }
                        pane.load_covers(cx);
                    }
                    Err(error) if current => cx.emit(NoticeEvent::Show(
                        NoticeSource::Cover,
                        NoticeLevel::Error,
                        error.to_string().into(),
                    )),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn advance_cover(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
            self.cover_target_epoch = self.cover_target_epoch.wrapping_add(1);
            self.cover_page_changed();
            self.check_visible_destination(cx);
            self.covers.page = 0;
            self.queue_thumbnails(cx);
            return;
        }
        if self.is_dirty() {
            return;
        }
        let q = w2g_core::text::vietnamese_fold(self.search.read(cx).value().trim());
        let picked = self.covers.picked_album_titles();
        let next = self
            .albums
            .iter()
            .filter(|album| matches_query(album, &q))
            .skip_while(|album| Some(&album.name) != self.selected.as_ref())
            .skip(1)
            .find(|album| !picked.contains(album.name.as_str()));
        if let Some(next) = next {
            self.select(Some(next.name.clone()), window, cx);
        }
    }

    pub(crate) fn plan_cover_job(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.is_some()
            || self.covers.applying
            || self.covers.picking
            || self.creating
        {
            return;
        }
        let scope = if self.covers.all_albums {
            None
        } else {
            let (Some(name), Some(album_num)) =
                (self.selected.clone(), self.covers.focused.album_num)
            else {
                self.notice = Some(Err(crate::AlbumProblem::Label(
                    "Select a loaded album before applying its covers.",
                )));
                cx.notify();
                return;
            };
            if self.covers.focus_name.as_ref() != Some(&name) || self.covers.loading {
                return;
            }
            Some(ExactCoverScope::LogicalAlbum { name, album_num })
        };
        self.review_id = self.review_id.wrapping_add(1);
        self.confirmation = Some(Confirmation::ApplyCovers {
            id: self.review_id,
            scope,
            force: self.covers.force,
        });
        cx.notify();
    }

    pub(crate) fn start_cover_job(
        &mut self,
        scope: Option<ExactCoverScope>,
        force: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.covers.applying || self.covers.picking {
            return;
        }
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        if let Some(trace) = &mut self.covers.job_trace {
            trace.push((scope, force));
            return;
        }
        let runtime = self.runtime.clone();
        let workspace_at_start = self.workspace_epoch;
        let selection_at_start = self.selection_epoch;
        let stage_at_start = self.stage_epoch;
        let action_generation = self.workspace_generation;
        let selected_at_start = self.selected.clone();
        let page_at_start = self.cover_page_epoch;
        let scoped = scope.is_some();
        let album_num_at_start = self.covers.focused.album_num;
        cx.emit(NoticeEvent::Clear(NoticeSource::Cover));
        self.covers.applying = true;
        #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
        let job_result = self.covers.job_result.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            if let Some(result) = job_result {
                return result
                    .recv()
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()));
            }
            let result = match scope {
                Some(scope) => runtime.start_exact_cover_job(scope, false, force),
                None => runtime.start_job_sync(JobStartReq::SetCovers {
                    album: None,
                    dry_run: false,
                    force,
                }),
            };
            result.map(|resp| resp.message).map_err(|err| err.message)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.covers.applying = false;
                if pane.workspace_active
                    && pane.workspace_epoch == workspace_at_start
                    && pane.stage_epoch == stage_at_start
                    && (!scoped
                        || (pane.selection_epoch == selection_at_start
                            && selected_at_start == pane.selected
                            && album_num_at_start == pane.covers.focused.album_num))
                {
                    // Acceptance starts the job; it does not mean a remote cover changed.
                    let (level, text) = match result {
                        Ok(_) => {
                            if pane.workspace_generation == action_generation
                                && pane.stage == Stage::Covers
                                && selected_at_start == pane.selected
                                && page_at_start == pane.cover_page_epoch
                                && let Some(saved) = pane
                                    .covers
                                    .current()
                                    .and_then(|album| album.cover_cell.as_ref())
                            {
                                pane.pulse_cover(saved.pid.clone());
                            }
                            (
                                NoticeLevel::Success,
                                NoticeText::Label("Google Photos cover update started."),
                            )
                        }
                        Err(detail) => (NoticeLevel::Error, detail.into()),
                    };
                    cx.emit(NoticeEvent::Show(NoticeSource::Cover, level, text));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn resume_cover_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.next_thumbnail(cx);
    }
}

fn read_focused(
    picker: &w2g_sync::maint::cover_picker::PickerState,
    name: &str,
    stage: Stage,
) -> Result<FocusedCovers, w2g_sync::maint::cover_picker::CoverError> {
    let db = ReadOnlyDb::open_for(&picker.db_path, "studio-cover-binding")?;
    let mut focus = FocusedCovers {
        album_num: db.album_num_for_name(name)?,
        primary_id: db.get_album_id(name)?.filter(|id| !id.trim().is_empty()),
        ..Default::default()
    };
    let Some(num) = focus.album_num else {
        return Ok(focus);
    };
    let covers = match stage {
        Stage::Profile => db.query_album_cover(num, i32::MIN)?.into_iter().collect(),
        Stage::Covers => {
            focus.shard_ids = db
                .get_album_shards(name)?
                .into_iter()
                .filter(|s| !s.album_id.trim().is_empty())
                .map(|s| (s.start_year, s.album_id))
                .collect();
            focus.picker = albums_payload(&db, Some(name), 0)?;
            db.query_album_covers(Some(num))?
        }
    };
    focus.applied_covers = covers
        .into_iter()
        .filter_map(|r| {
            let (album, cover) = r.confirmed_cover_receipt()?;
            Some((r.start_year, (album.to_owned(), cover.to_owned())))
        })
        .collect();
    Ok(focus)
}
