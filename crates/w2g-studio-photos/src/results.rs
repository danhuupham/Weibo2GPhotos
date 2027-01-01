use crate::loupe::{Loupe, LoupeDetailsScroll};
use crate::view::gallery_metrics_for;
use crate::{Filters, PhotoPickers, PhotosPane, PickerChoices, Selection};
use gpui::{AppContext as _, Context, Entity, Focusable as _, ScrollHandle, Window};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyPool;
use w2g_db::queries::PhotoItem;
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::locale::tr;
use w2g_studio_core::theme::init_kit;
use w2g_studio_core::thumbnails::cdn_fetcher;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionSummary};

impl PhotosPane {
    /// Place Studio receipts below the gallery filters, including in fullscreen.
    #[must_use]
    pub fn with_notices(
        mut self,
        notices: gpui::Entity<w2g_studio_core::notices::Notices>,
    ) -> Self {
        self.notices = Some(notices);
        self
    }

    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        init_kit(cx);
        let note = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find by note…")));
        let mut subscriptions = vec![cx.subscribe_in(
            &note,
            window,
            |this, field, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.note_changed(field, window, cx),
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => this.submit_note(field, window, cx),
                _ => {}
            },
        )];
        let pickers = PhotoPickers::new(window, cx, &mut subscriptions);
        subscriptions.push(cx.observe_window_activation(window, |pane, window, cx| {
            if !window.is_window_active() && pane.marquee.cancel() {
                cx.notify();
            }
        }));
        subscriptions.push(cx.observe_window_bounds(window, |pane, window, cx| {
            pane.settle_gallery_fullscreen(window, cx);
            if pane.marquee.cancel() {
                cx.notify();
            }
        }));
        let data = Arc::new(DashboardState::new(
            runtime.db_path().to_path_buf(),
            cdn_fetcher(&runtime),
        ));
        let loupe_reader = ReadOnlyPool::with_actor(runtime.db_path(), "studio-loupe");
        let loupe_details_scroll = LoupeDetailsScroll::new(window, cx, &mut subscriptions);
        // The route owns the initial query. Seed its page size before either a
        // scoped route or the first frame can submit work for the wrong page.
        let viewport = content_viewport(window);
        let (columns, rows, _, _) = gallery_metrics_for(
            f32::from(viewport.width),
            f32::from(viewport.height),
            f32::from(window.rem_size()),
            window.is_fullscreen(),
        );
        Self {
            notices: None,
            runtime,
            data,
            loupe_reader,
            loupe_reads: Default::default(),
            cover_in_flight: false,
            filters: Filters {
                per_page: columns * rows,
                ..Filters::default()
            },
            page: None,
            loading: false,
            retaining_refresh: false,
            retained_loupe_refresh: false,
            error: None,
            query_id: 0,
            search_id: 0,
            page_epoch: 0,
            loaded_filters: None,
            fullscreen_request: None,
            fullscreen_epoch: 0,
            fullscreen_focus: cx.focus_handle(),
            hovered_photo: None,
            hovered_select: None,
            visible_columns: 0,
            thumbnail_width: 690,
            thumbnail_widths: HashMap::new(),
            limited_viewport: None,
            #[cfg(test)]
            thumbnail_gate: None,
            prefetched_query: None,
            albums: Vec::new(),
            users: Vec::new(),
            picker_choices: PickerChoices::Loading,
            note,
            pickers,
            picker_choices_revision: 0,
            selection: Selection::default(),
            workspace_active: true,
            workspace_generation: 0,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            action_gate: None,
            #[cfg(test)]
            page_gate: None,
            #[cfg(test)]
            cover_gate: None,
            busy: false,
            loupe: Loupe::default(),
            previews: Default::default(),
            focus: cx.focus_handle(),
            loupe_focus: cx.focus_handle(),
            gallery_scroll: ScrollHandle::new(),
            marquee: Default::default(),
            cleanup_dialog: None,
            layout: Default::default(),
            tile_focus: Vec::new(),
            pending_arrow: None,
            viewport_anchor: None,
            extending: None,
            edge_lock: None,
            extension_failure: None,
            loupe_details_scroll,
            loupe_opener: None,
            loupe_surface: None,
            thumbnails: HashMap::new(),
            queue: VecDeque::new(),
            fetching: HashSet::new(),
            stop: Arc::new(StopEvent::new()),
            _subscriptions: subscriptions,
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.loading {
            self.reload_current(window, cx);
        }
    }

    pub(super) fn reload_current(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Receipts must invalidate even an in-flight read, but never capture old
        // rows as the anchor for a new filter, page jump, or Loupe navigation.
        let retain = self.page.is_some()
            && (!self.results_loading(cx) || self.retaining_refresh_results(cx));
        if retain {
            self.remember_viewport();
        }
        self.load(true, window, cx);
        self.retaining_refresh = retain;
        if retain && self.loupe.target.is_some() {
            self.retained_loupe_refresh = true;
            self.loupe.detail_refreshing = self.loupe.detail.is_some();
        }
    }

    pub fn show_album(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset(window, cx);
        self.filters.album = name;
        self.load(true, window, cx);
    }

    pub fn show_status(&mut self, status: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset(window, cx);
        self.filters.status = status;
        self.load(true, window, cx);
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.dismiss_cleanup(window, cx);
        self.dismiss_loupe(window, cx);
        self.retire_retained_loupe_refresh(cx);
        self.filters = Filters {
            per_page: self.filters.per_page,
            ..Filters::default()
        };
        self.note
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search_id = self.search_id.wrapping_add(1);
        self.selection.clear();
        self.reset_scroll();
    }

    fn reset_scroll(&mut self) {
        self.marquee.cancel();
        self.pending_arrow = None;
        self.viewport_anchor = None;
        self.gallery_scroll.set_offset(gpui::Point::default());
    }

    pub(super) fn show_back_to_top(&self) -> bool {
        self.page.as_ref().is_some_and(|page| {
            page.page > 1
                || -self.gallery_scroll.offset().y
                    >= (self.gallery_scroll.bounds().size.height * 0.5).max(gpui::px(48.))
        })
    }

    pub(super) fn back_to_top(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(page) = &self.page else { return };
        if !self.workspace_active
            || self.busy
            || self.results_loading(cx)
            || self.dialog_is_open()
            || w2g_studio_core::input::modal_open(window, cx)
            || page.items.is_empty()
        {
            return;
        }
        let evicted = page.page > 1;
        self.filters.page = 1;
        self.filters.resize_anchor = 0;
        self.reset_scroll();
        self.focus.focus(window, cx);
        if evicted {
            // One bounded read of the current query, not a series of prepends.
            // load advances query_id, so an older neighbor cannot replace this jump.
            self.page = None;
            self.layout = Default::default();
            self.load(false, window, cx);
        } else {
            cx.notify();
        }
    }

    fn note_pending(&self, cx: &Context<'_, Self>) -> bool {
        self.note.read(cx).value().trim() != self.filters.note.trim()
    }

    pub(super) fn results_loading(&self, cx: &Context<'_, Self>) -> bool {
        self.loading || self.note_pending(cx)
    }

    pub(super) fn retaining_refresh_results(&self, cx: &Context<'_, Self>) -> bool {
        self.retaining_refresh && !self.note_pending(cx)
    }

    fn note_changed(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.marquee.cancel();
        self.search_id = self.search_id.wrapping_add(1);
        let id = self.search_id;
        let text = field.read(cx).value().trim().to_owned();
        cx.notify();
        if self.filters.note.trim() == text.as_str() {
            return;
        }
        let timer = cx.background_executor().timer(Duration::from_millis(250));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.search_id == id && this.filters.note.trim() != text.as_str() {
                    this.filters.note = text;
                    this.change_filter(window, cx);
                }
            });
        })
        .detach();
    }

    fn submit_note(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.search_id = self.search_id.wrapping_add(1);
        let text = field.read(cx).value().trim().to_owned();
        if self.filters.note.trim() == text.as_str() {
            cx.notify();
        } else {
            self.filters.note = text;
            self.change_filter(window, cx);
        }
    }

    fn retire_retained_loupe_refresh(&mut self, cx: &mut Context<'_, Self>) {
        // An actual scope/page change no longer owns the old retained batch.
        // Settle any still-open inspector through its own exact detail reader.
        if std::mem::take(&mut self.retained_loupe_refresh) {
            self.refresh_loupe_detail(cx);
        }
    }

    pub(super) fn change_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.retire_retained_loupe_refresh(cx);
        self.loupe.pending_offset = None;
        self.loupe.turn_origin = None;
        self.filters.page = 1;
        self.filters.resize_anchor = 0;
        self.reset_scroll();
        self.load(false, window, cx);
    }

    pub(super) fn load(
        &mut self,
        refresh_choices: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A resize can supersede the first page query before it returns. Carry
        // unresolved choices into its replacement; a successful empty list is ready.
        self.marquee.cancel();
        let refresh_choices = refresh_choices || self.picker_choices != PickerChoices::Ready;
        if refresh_choices {
            self.picker_choices = PickerChoices::Loading;
        }
        self.extending = None;
        self.pending_arrow = None;
        self.edge_lock = None;
        self.extension_failure = None;
        self.previews.next_row.clear();
        self.previews.deferred.clear();
        self.query_id = self.query_id.wrapping_add(1);
        let query_id = self.query_id;
        let refresh_generation = self.workspace_active.then_some(self.workspace_generation);
        self.loading = true;
        self.retaining_refresh = false;
        self.error = None;
        let data = Arc::clone(&self.data);
        let mut filters = self.filters.clone();
        let range = self.viewport_anchor.as_ref().map(|anchor| {
            filters.page = anchor.page(filters.per_page);
            anchor.range(filters.per_page)
        });
        #[cfg(test)]
        let gate = self.page_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate
                && gate.recv().await.is_err()
            {
                return (Err("Fixture page read failed".to_owned()), None);
            }
            let result = crate::feed::read_window(&data, &filters, range);
            let choices = refresh_choices.then(|| {
                (
                    data.albums_blocking(false).ok().map(|v| v.as_ref().clone()),
                    data.photo_accounts_blocking().ok(),
                )
            });
            (result, choices)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, choices) = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                if this.query_id != query_id {
                    return;
                }
                if let Some(choices) = choices {
                    this.picker_choices = if let (Some(albums), Some(users)) = choices {
                        this.albums = albums;
                        this.users = users;
                        this.picker_choices_revision = this.picker_choices_revision.wrapping_add(1);
                        PickerChoices::Ready
                    } else {
                        PickerChoices::Unavailable
                    };
                }
                if this.retaining_refresh
                    && this.workspace_active
                    && refresh_generation == Some(this.workspace_generation)
                {
                    // The user may have scrolled since this refresh started. Its
                    // bounded read covers those retained rows, so the latest view wins.
                    this.viewport_anchor = None;
                    this.remember_viewport();
                }
                // Only the winning gallery read consumes its retention intent;
                // in-batch photo changes and superseding resizes do not.
                let refresh_detail = std::mem::take(&mut this.retained_loupe_refresh);
                this.loading = false;
                this.retaining_refresh = false;
                let loupe_offset = this.loupe.pending_offset.take();
                if let (Some(offset), Some(origin)) = (loupe_offset, this.loupe.turn_origin.take())
                {
                    let found = result.as_ref().ok().is_some_and(|page| {
                        let start = (page.page - 1).saturating_mul(page.per_page);
                        usize::try_from(offset - start)
                            .ok()
                            .is_some_and(|index| index < page.items.len())
                    });
                    if !found {
                        // A failed or shortened page must not orphan the open
                        // photo. Retry uses the coherent previous gallery.
                        this.filters = origin;
                        this.loupe.turn_failed = true;
                        this.prefetched_query = None;
                        this.prepare_thumbnails(cx);
                        if refresh_detail {
                            this.refresh_loupe_detail(cx);
                        }
                        this.queue_nearby_previews(cx);
                        cx.notify();
                        return;
                    }
                    this.reset_scroll();
                }
                match result {
                    Ok(page) => {
                        let page_start = (page.page - 1).saturating_mul(page.per_page);
                        this.filters.page = page.page;
                        // A keyboard jump opens this batch, not the preceding one. Wheel or
                        // Page Up at the upper edge explicitly releases this guard.
                        this.edge_lock = Some((page.page - 1, gpui::px(0.)));
                        // A refresh of the same query must not replay the gallery entrance.
                        if this.loaded_filters.as_ref() != Some(&this.filters) {
                            this.loaded_filters = Some(this.filters.clone());
                            if !page.items.is_empty() && this.viewport_anchor.is_none() {
                                this.page_epoch = this.page_epoch.wrapping_add(1);
                            }
                            this.hovered_photo = None;
                            this.hovered_select = None;
                        }
                        // Reuse masonry columns when an unchanged refresh re-reads the
                        // retained window, including its history-dependent prepend layout.
                        if this.page.as_ref().is_none_or(|old| {
                            old.items.len() != page.items.len()
                                || !old.items.iter().zip(&page.items).all(|(a, b)| {
                                    a.uid == b.uid
                                        && a.pid == b.pid
                                        && a.width == b.width
                                        && a.height == b.height
                                })
                        }) {
                            this.layout = Default::default();
                            this.limited_viewport = None;
                        }
                        this.selection.update_statuses(&page.items);
                        this.page = Some(page);
                        this.prepare_thumbnails(cx);
                        if let Some(offset) = loupe_offset
                            && let Ok(index) = usize::try_from(offset - page_start)
                            && let Some(photo) = this.page_items().get(index)
                        {
                            this.load_loupe_photo(photo.uid.clone(), photo.pid.clone(), cx);
                        }
                    }
                    Err(_) if refresh_detail && this.page.is_some() => {
                        // A failed (possibly superseded by resize) refresh must
                        // not destroy navigation while Loupe displays old rows.
                        // Existing feed Retry remains available after dismissal.
                        this.viewport_anchor = None;
                        this.extension_failure = Some(crate::feed::FeedFailure::Refresh);
                        this.prefetched_query = None;
                        this.prepare_thumbnails(cx);
                    }
                    Err(error) => {
                        this.viewport_anchor = None;
                        this.layout = Default::default();
                        this.page = None;
                        this.loaded_filters = None;
                        this.hovered_photo = None;
                        this.hovered_select = None;
                        this.error = Some(error);
                    }
                }
                // A failed turn leaves the old photo open. Its preview may have
                // finished while the pending offset paused preview delivery.
                if refresh_detail && loupe_offset.is_none() {
                    this.refresh_loupe_detail(cx);
                }
                this.queue_nearby_previews(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn page_items(&self) -> &[PhotoItem] {
        self.page.as_ref().map_or(&[], |page| page.items.as_slice())
    }

    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) fn page_items(&self) -> &[PhotoItem] {
        self.page.as_ref().map_or(&[], |page| page.items.as_slice())
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn focus_search_for_test(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.focus_search(window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn run_action_for_test(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(DesktopRuntime, &StopEvent) -> Result<PhotoActionSummary, String>
        + Send
        + 'static,
    ) {
        self.run_action(kind, window, cx, work);
    }

    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.note.read(cx).focus_handle(cx).focus(window, cx);
    }
}

impl PhotosPane {
    pub fn enter_workspace(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active {
            self.workspace_active = true;
            self.load_next_thumbnails(cx);
            self.prefetch_first_row(cx);
        }
    }

    pub(super) fn accepts_rendered_action(
        &self,
        generation: u64,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        // Shell overlays keep this route active. Invalidate each transition
        // as well as checking active layers: a native surface may open and
        // close before a previous frame's held pointer is released.
        self.workspace_active
            && self.workspace_generation == generation
            && !window.has_active_dialog(cx)
            && !window.has_active_sheet(cx)
    }

    pub fn invalidate_workspace_actions(&mut self, cx: &mut Context<'_, Self>) {
        self.marquee.cancel();
        self.pending_arrow = None;
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        cx.notify();
    }

    pub fn leave_workspace(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Pointer dispatch can still use the previous frame after navigation.
        // Re-entering before a paint must not revive one of those listeners.
        if !self.loading {
            self.remember_viewport();
        }
        self.workspace_active = false;
        self.request_gallery_fullscreen(false, window, cx);
        self.hovered_photo = None;
        self.hovered_select = None;
        self.invalidate_workspace_actions(cx);
        self.dismiss_cleanup(window, cx);
        self.dismiss_loupe(window, cx);
    }
}
