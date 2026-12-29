use super::{COVER_PAGE_SIZE, CoverNotice, FocusedCovers};
use crate::{AlbumsPane, Confirmation, RailFilter, Stage, matches_query};
use gpui::prelude::*;
use gpui::{Context, Window};
use std::collections::HashSet;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::ReadOnlyDb;
use w2g_db::records::CoverSlotKey;
use w2g_desktop::types::JobStartReq;
use w2g_studio_core::thumbnails::load_thumbnail;
use w2g_sync::maint::cover_picker::PickerCell;
use w2g_sync::maint::set_covers::ExactCoverScope;

impl AlbumsPane {
    pub(crate) fn clear_cover_notice(&mut self) {
        self.covers.notice = None;
        self.covers
            .feedback_scroll
            .set_offset(gpui::Point::default());
    }

    fn set_cover_notice(&mut self, result: CoverNotice) {
        self.clear_cover_notice();
        self.covers.notice = Some(result);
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
        let previous_target = self.covers.target;
        let target = focus
            .targets()
            .find(|album| Some(album.start_year) == previous_target)
            .or_else(|| focus.targets().find(|album| !album.cells.is_empty()))
            .or_else(|| focus.targets().next())
            .map(|album| album.start_year);
        let previous_state = self
            .covers
            .current()
            .map(|album| (&album.cells, &album.cover_cell));
        let current_state = focus
            .targets()
            .find(|album| Some(album.start_year) == target)
            .map(|album| (&album.cells, &album.cover_cell));
        let changed = previous_state != current_state;
        self.covers.focused = focus;
        self.covers.target = target;
        if target != previous_target {
            self.covers.page = 0;
        } else if let Some(album) = self.covers.current() {
            let max_page = album
                .cells
                .len()
                .div_ceil(COVER_PAGE_SIZE)
                .saturating_sub(1);
            self.covers.page = self.covers.page.min(max_page);
        } else {
            self.covers.page = 0;
        }
        self.check_visible_destination(cx);
        if target != previous_target || changed {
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
        let max_page = self.covers.current().map_or(0, |album| {
            album
                .cells
                .len()
                .div_ceil(COVER_PAGE_SIZE)
                .saturating_sub(1)
        });
        let clamped = page.min(max_page);
        if self.covers.page != clamped {
            self.covers.page = clamped;
            self.stage_scroll.set_offset(gpui::Point::default());
            self.queue_thumbnails(cx);
            cx.notify();
        }
    }

    pub(crate) fn queue_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.covers.tile_generation = self.covers.tile_generation.wrapping_add(1);
        let target = self.covers.target;
        let wanted: HashSet<&str> = self
            .covers
            .focused
            .targets()
            .find(|album| Some(album.start_year) == target)
            .map_or_default(|album| {
                album
                    .cells
                    .iter()
                    .map(|cell| cell.pid.as_str())
                    .chain(album.cover_cell.as_ref().map(|cell| cell.pid.as_str()))
                    .collect()
            });
        for (_, image) in self
            .covers
            .thumbnails
            .extract_if(|pid, image| image.is_none() || !wanted.contains(pid.as_str()))
        {
            if let Some(image) = image {
                cx.drop_image(image, None);
            }
        }
        self.covers.thumbnail_queue = self.covers.current().map_or_else(Vec::new, |album| {
            let (_, _, visible) = self.covers.page_slice(album);
            let mut queued_pids = HashSet::new();
            let mut queue: Vec<_> = visible
                .iter()
                .rev()
                .filter(|cell| {
                    !self.covers.thumbnails.contains_key(&cell.pid)
                        && queued_pids.insert(cell.pid.as_str())
                })
                .cloned()
                .collect();
            if let Some(saved) = &album.cover_cell
                && !self.covers.thumbnails.contains_key(&saved.pid)
                && queued_pids.insert(saved.pid.as_str())
            {
                // Push last so `pop()` loads an off-grid saved cover first.
                queue.push(saved.clone());
            }
            queue
        });
        self.next_thumbnail(cx);
    }

    pub(crate) fn next_thumbnail(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.stage != Stage::Covers {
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
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let stub = self.covers.thumbnail_stub.clone();
        let dashboard = self.covers.dashboard.clone();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(stub) = stub {
                let result = stub(&cell.pid).ok_or_else(|| "offline thumbnail stub".to_owned());
                return (cell.pid, result);
            }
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
        self.clear_cover_notice();
        self.covers.picking = true;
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
                match result {
                    Ok((target, roster)) => {
                        pane.covers.roster = roster;
                        if pane.covers.focus_name == focus_at_pick
                            && pane.covers.target == target_at_pick
                        {
                            pane.advance_cover(window, cx);
                        }
                        pane.set_cover_notice(CoverNotice::Picked(target.title));
                        pane.load_covers(cx);
                    }
                    Err(error) => pane.set_cover_notice(CoverNotice::Failure(error.to_string())),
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
            .find(|album| {
                (self.filter != RailFilter::Overrides || album.overrides.has_overrides())
                    && !picked.contains(album.name.as_str())
            });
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
                self.set_cover_notice(CoverNotice::AlbumRequired);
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
        let selected_at_start = self.selected.clone();
        let scoped = scope.is_some();
        self.clear_cover_notice();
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
                if !scoped || selected_at_start == pane.selected {
                    // Acceptance starts the job; it does not mean a remote cover changed.
                    pane.set_cover_notice(match result {
                        Ok(_) => CoverNotice::UpdateStarted,
                        Err(detail) => CoverNotice::Failure(detail),
                    });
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
) -> Result<FocusedCovers, w2g_sync::maint::cover_picker::CoverError> {
    let db = ReadOnlyDb::open_for(&picker.db_path, "studio-cover-binding")?;
    let album_num = db.album_num_for_name(name)?;
    let primary_id = db.get_album_id(name)?.filter(|id| !id.trim().is_empty());
    let shard_ids = db
        .get_album_shards(name)?
        .into_iter()
        .filter(|s| !s.album_id.trim().is_empty())
        .map(|s| (s.start_year, s.album_id))
        .collect();
    let applied_covers = album_num
        .map(|num| db.query_album_covers(Some(num)))
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| {
            let (album, cover) = r.confirmed_cover_receipt()?;
            Some((r.start_year, (album.to_owned(), cover.to_owned())))
        })
        .collect();
    let picker = picker.albums_blocking(Some(name))?;
    Ok(FocusedCovers {
        album_num,
        primary_id,
        shard_ids,
        applied_covers,
        picker,
    })
}
