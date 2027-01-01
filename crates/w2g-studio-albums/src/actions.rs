use crate::state::{AlbumPreviewReceipt, Confirmation, Destination, Stage};
use crate::{AlbumDraft, AlbumProblem, AlbumsPane};
use gpui::prelude::*;
use gpui::{Context, Focusable, Window};
use gpui_component::WindowExt as _;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::types::{AlbumDeleteReq, BackendError, SyncStartReq};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::route::StudioRoute;
use w2g_studio_core::sync_plan;

impl AlbumsPane {
    pub(super) fn album_receipt(
        &self,
        level: NoticeLevel,
        text: NoticeText,
        cx: &mut Context<'_, Self>,
    ) {
        if self.workspace_active {
            cx.emit(NoticeEvent::Show(NoticeSource::Albums, level, text));
        }
    }

    pub(super) fn clear_action_receipts(cx: &mut Context<'_, Self>) {
        cx.emit(NoticeEvent::Clear(NoticeSource::Albums));
        cx.emit(NoticeEvent::Clear(NoticeSource::Cover));
    }

    pub(super) fn request_destination(
        &mut self,
        dest: Destination,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.writing {
            return;
        }
        if self.is_dirty() {
            self.review_id = self.review_id.wrapping_add(1);
            self.confirmation = Some(Confirmation::Discard {
                id: self.review_id,
                dest,
            });
            self.present_confirmation(window, cx);
        } else {
            self.go(dest, window, cx);
        }
        cx.notify();
    }

    fn go(&mut self, dest: Destination, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.notice = None;
        self.dismiss_review(cx);
        match dest {
            Destination::Existing(name) => self.select(Some(name), window, cx),
            Destination::New => {
                self.cancel_preview();
                Self::clear_action_receipts(cx);
                self.selection_epoch = self.selection_epoch.wrapping_add(1);
                self.invalidate_workspace_actions(cx);
                self.creating = true;
                self.stage_scroll.set_offset(gpui::Point::default());
                self.set_stage(Stage::Profile);
                self.baseline = AlbumDraft::default();
                self.revert(window, cx);
            }
        }
        self.load_covers(cx);
    }

    pub fn save_from_shortcut(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let invalidates_focus = self.save_focus.contains_focused(window, cx)
            || self.preview_focus.is_focused(window)
            || self
                .destination
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
        let writing = self.writing;
        self.save(window, cx);
        if invalidates_focus && !writing && self.writing {
            // Only controls disabled by the write or removed with the old
            // draft need a replacement. Stable navigation stays focused.
            self.pane_focus.focus(window, cx);
        }
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.writing || self.config_error.is_some() || (!self.is_dirty() && !self.creating) {
            return;
        }
        cx.emit(NoticeEvent::Clear(NoticeSource::Albums));
        let req = match self.draft.to_upsert_req() {
            Ok(req) => req,
            Err(error) => {
                self.notice = Some(Err(error));
                cx.notify();
                return;
            }
        };
        let name = req.name.clone();
        let runtime = self.runtime.clone();
        self.set_writing(true, cx);
        let creating = self.creating;
        let task = cx.background_spawn(async move {
            if creating {
                runtime.create_album_sync(req)
            } else {
                runtime.upsert_album_sync(req)
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _result = this.update_in(cx, |pane, window, cx| {
                pane.set_writing(false, cx);
                match result {
                    Ok(view) => {
                        pane.revert(window, cx);
                        pane.set_roster(view, Some(name), window, cx);
                        pane.notice = None;
                        pane.album_receipt(
                            NoticeLevel::Success,
                            NoticeText::Label("Album profile saved."),
                            cx,
                        );
                        pane.refresh(window, cx);
                    }
                    Err(err) if err.kind == w2g_desktop::types::BackendErrorKind::BadRequest => {
                        pane.notice = Some(Err(AlbumProblem::Verbatim(err.message)));
                    }
                    Err(err) => pane.album_receipt(NoticeLevel::Error, err.message.into(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let runtime = self.runtime.clone();
        self.set_writing(true, cx);
        let task =
            cx.background_spawn(async move { runtime.delete_album_sync(&AlbumDeleteReq { name }) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _result = this.update_in(cx, |pane, window, cx| {
                pane.set_writing(false, cx);
                match result {
                    Ok(view) => {
                        pane.revert(window, cx);
                        pane.set_roster(view, None, window, cx);
                        pane.notice = None;
                        pane.album_receipt(
                            NoticeLevel::Success,
                            NoticeText::Label(
                                "Album profile removed. Google Photos was not changed.",
                            ),
                            cx,
                        );
                        pane.refresh(window, cx);
                    }
                    Err(err) => pane.album_receipt(NoticeLevel::Error, err.message.into(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_writing(&mut self, writing: bool, cx: &mut Context<'_, Self>) {
        self.writing = writing;
        self.destination
            .update(cx, |input, cx| input.set_disabled(writing, cx));
        for field in &self.fields {
            field.update(cx, |field, cx| field.set_disabled(writing, cx));
        }
        cx.notify();
    }

    pub(super) fn answer(
        &mut self,
        accepted: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let return_focus = self.cancel_return_focus();
        let confirmation = self.confirmation.take();
        if confirmation.is_some() || self.review_dialog.is_some() {
            self.invalidate_workspace_actions(cx);
        }
        // Closing through the exact Kit ID leaves unrelated modals alone.
        let had_dialog = if let Some(review) = self.review_dialog.take() {
            window.close_dialog_by_id(review.dialog_id, cx);
            true
        } else {
            false
        };
        if accepted && !self.writing {
            match confirmation {
                Some(Confirmation::Bind {
                    name,
                    album_num,
                    destination,
                    ..
                }) => {
                    if self.can_review_binding(cx)
                        && self.selected.as_ref() == Some(&name)
                        && self.unbound_binding_target() == Some(album_num)
                        && self.destination.read(cx).value().trim() == destination
                    {
                        self.bind_destination(name, album_num, destination, window, cx);
                    }
                }
                Some(Confirmation::Discard { dest, .. }) => {
                    if matches!(&dest, Destination::New)
                        || matches!(&dest, Destination::Existing(name) if self.albums.iter().any(|album| album.name == *name))
                    {
                        self.go(dest, window, cx);
                    }
                }
                Some(Confirmation::Remove { name, .. }) => {
                    if self.can_remove_profile() && self.draft.original_name.as_ref() == Some(&name)
                    {
                        self.remove(name, window, cx);
                    }
                }
                Some(Confirmation::ApplyCovers { scope, force, .. })
                    if self.is_current_cover_review(scope.as_ref(), force) =>
                {
                    self.start_cover_job(scope, force, cx);
                }
                Some(Confirmation::ApplyCovers { .. }) | None => {}
            }
        }
        if had_dialog && !window.has_active_dialog(cx) && !window.has_active_sheet(cx) {
            self.restore_review_focus(return_focus, window, cx);
        }
        cx.notify();
    }

    pub(super) fn can_start_selected_sync(&self) -> bool {
        !self.creating
            && !self.writing
            && !self.sync_starting
            && self.preview_cancel.is_none()
            && self.config_error.is_none()
            && self
                .selected
                .as_deref()
                .is_some_and(|name| self.albums.iter().any(|album| album.name == name))
    }

    pub(super) fn can_start_live_selected_sync(&self) -> bool {
        !self.sync_start_blocked && self.can_start_selected_sync()
    }

    fn bind_destination(
        &mut self,
        name: String,
        album_num: u32,
        destination: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.set_writing(true, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            runtime.bind_primary_sync(&name, album_num, &destination)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |pane, window, cx| {
                pane.set_writing(false, cx);
                match result {
                    Ok(()) => {
                        pane.destination
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        pane.load_covers(cx);
                        pane.notice = None;
                        pane.album_receipt(
                            NoticeLevel::Success,
                            NoticeText::Label("Primary destination saved."),
                            cx,
                        );
                    }
                    Err(detail) => pane.notice = Some(Err(AlbumProblem::Verbatim(detail))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_preview(&mut self) {
        if let Some(stop) = self.preview_cancel.take() {
            stop.set();
        }
    }

    pub(super) fn check_weibo_photos(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.is_some() || !self.can_start_selected_sync() {
            return;
        }
        let Some(name) = self.selected.clone() else {
            return;
        };
        let Some(album) = self.albums.iter().find(|a| a.name == name) else {
            return;
        };
        if let Err(error) = scoped_sync_request(&name) {
            self.notice = Some(Err(AlbumProblem::Label(error)));
            cx.notify();
            return;
        }
        let sources = album.uids.clone();
        let stop = StopEvent::new();
        self.preview_cancel = Some(stop.clone());
        self.notice = None;
        let task = (self.preview)(name.clone(), sources.clone(), stop.clone(), cx);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |pane, cx| {
                if stop.is_set() {
                    return;
                }
                pane.preview_cancel = None;
                if !pane.creating
                    && pane.selected.as_ref() == Some(&name)
                    && pane
                        .albums
                        .iter()
                        .any(|a| a.name == name && a.uids == sources)
                {
                    pane.notice = Some(
                        result
                            .map(|report| AlbumPreviewReceipt { name, report })
                            .map_err(album_command_error),
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_selected_sync(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.is_some() || !self.can_start_live_selected_sync() {
            return;
        }
        let Some(name) = self.selected.as_deref() else {
            return;
        };
        let request = match scoped_sync_request(name) {
            Ok(req) => req,
            Err(error) => {
                self.notice = Some(Err(AlbumProblem::Label(error)));
                cx.notify();
                return;
            }
        };
        let Some(album) = self.albums.iter().find(|a| a.name == name) else {
            return;
        };
        let sources = album.uids.clone();
        let saved_album = album.clone();
        let workspace = self.workspace_epoch;
        let selection = self.selection_epoch;
        let stage = self.stage_epoch;
        cx.emit(NoticeEvent::Clear(NoticeSource::Albums));
        self.sync_starting = true;
        let start = Arc::clone(&self.start_sync);
        // The production starter re-acquires the DB run lock in the background.
        // A stale enabled button cannot authorize a conflicting job.
        let task = cx.background_spawn(async move { start(request, &sources) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.sync_starting = false;
                if pane.workspace_active
                    && pane.workspace_epoch == workspace
                    && pane.selection_epoch == selection
                    && pane.stage_epoch == stage
                    && pane.selected.as_ref() == Some(&saved_album.name)
                    && pane.albums.contains(&saved_album)
                {
                    let (level, text) = match result {
                        Ok(()) => (NoticeLevel::Success, NoticeText::Label("Sync started")),
                        Err(error) => (
                            NoticeLevel::Error,
                            sync_plan::album_command_error_key(&error)
                                .map_or(NoticeText::Verbatim(error.message), NoticeText::Label),
                        ),
                    };
                    pane.album_receipt(level, text, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn relay_photos(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(name) = self.selected.clone() {
            cx.emit(StudioRoute::PhotosAlbum(name));
        }
    }
}

/// Only these typed Preview/Sync outcomes are Studio-owned messages. Do not
/// translate raw diagnostics (including ones whose text happens to be a catalog key).
fn album_command_error(error: BackendError) -> AlbumProblem {
    match sync_plan::album_command_error_key(&error) {
        Some(key) => AlbumProblem::Label(key),
        None => AlbumProblem::Verbatim(error.message),
    }
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub fn scoped_sync_request(saved_name: &str) -> Result<SyncStartReq, &'static str> {
    // The shared sync resolver treats its album input as a comma-separated
    // list. A literal comma (or discarded whitespace) cannot name this exact profile.
    if saved_name.is_empty() || saved_name.contains(',') || saved_name != saved_name.trim() {
        return Err(
            "This exact saved title cannot be used for a single-album sync. No sync was started.",
        );
    }
    Ok(SyncStartReq {
        album: Some(saved_name.to_owned()),
        ..SyncStartReq::default()
    })
}

#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
pub(super) fn scoped_sync_request(saved_name: &str) -> Result<SyncStartReq, &'static str> {
    // The shared sync resolver treats its album input as a comma-separated
    // list. A literal comma (or discarded whitespace) cannot name this exact profile.
    if saved_name.is_empty() || saved_name.contains(',') || saved_name != saved_name.trim() {
        return Err(
            "This exact saved title cannot be used for a single-album sync. No sync was started.",
        );
    }
    Ok(SyncStartReq {
        album: Some(saved_name.to_owned()),
        ..SyncStartReq::default()
    })
}
