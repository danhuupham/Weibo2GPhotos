//! GPUI Albums: browse profiles, edit local sources, and curate covers.

use crate::desktop::gpui_ui::locale::{message, tr};
use std::cell::Cell;
use std::sync::Arc;

use crate::desktop::gpui_ui::theme::{paint_scope, section_title};
use gpui::{
    AnyWindowHandle, Context, Div, EventEmitter, Focusable, Render, Role, SharedString, Stateful,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants},
    dialog::{DialogEntrance, DialogFooter, DialogId},
    group_box::{GroupBox, GroupBoxVariants as _},
    input::{InputEvent, InputState},
    label::Label,
    list::{List, ListState},
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use w2g_core::shutdown::StopEvent;
use w2g_core::text::vietnamese_fold;
use w2g_sync::maint::set_covers::ExactCoverScope;

use crate::desktop::runtime::{AlbumPreview, DesktopRuntime};
use crate::desktop::types::{
    AlbumConfigDto, AlbumDeleteReq, BackendError, BackendErrorKind, ConfigViewDto, SyncStartReq,
};

use super::{
    COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, StudioRoute, content_viewport, number, studio_input,
};

mod cover;
mod draft;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod keyboard_sync_test;
mod roster;
#[cfg(all(test, feature = "gpui-ui-test"))]
mod test_window;

use cover::CoverSheet;
use draft::{AlbumDraft, AlbumProblem, TriBool};
use roster::AlbumRoster;

const ROSTER_WIDTH: f32 = 236.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RailFilter {
    #[default]
    All,
    NeedsCover,
    Overrides,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Covers,
    Profile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Destination {
    Existing(String),
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirmation {
    Preview {
        id: u64,
        name: String,
        sources: Vec<String>,
    },
    Bind {
        id: u64,
        name: String,
        album_num: u32,
        destination: String,
    },
    Discard {
        id: u64,
        dest: Destination,
    },
    Remove {
        id: u64,
        name: String,
    },
    ApplyCovers {
        id: u64,
        scope: Option<ExactCoverScope>,
        force: bool,
    },
}

impl Confirmation {
    fn review_id(&self) -> u64 {
        match self {
            Self::ApplyCovers { id, .. }
            | Self::Preview { id, .. }
            | Self::Bind { id, .. }
            | Self::Remove { id, .. }
            | Self::Discard { id, .. } => *id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Han,
    Uids,
    Face,
    Ratio,
    Multi,
    Favorite,
    Aspects,
}

impl Field {
    const ALL: [Self; 8] = [
        Self::Name,
        Self::Han,
        Self::Uids,
        Self::Face,
        Self::Ratio,
        Self::Multi,
        Self::Favorite,
        Self::Aspects,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Name => "Album name",
            Self::Han => "Han name (optional)",
            Self::Uids => "Weibo UIDs (comma-separated, primary first)",
            Self::Face => "Face confidence (0–1)",
            Self::Ratio => "Minimum face ratio (0–1)",
            Self::Multi => "Multi-face confidence (0–1)",
            Self::Favorite => "Favorite minimum score (0–100)",
            Self::Aspects => "Aspect ratios (e.g. 2:3, 3:4)",
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            Self::Name => "Event Archive",
            Self::Han => "Optional original name",
            Self::Uids => "One or more Weibo UIDs",
            _ => "Inherit global settings",
        }
    }

    fn value(self, draft: &mut AlbumDraft) -> &mut String {
        match self {
            Self::Name => &mut draft.name,
            Self::Han => &mut draft.han,
            Self::Uids => &mut draft.uids_text,
            Self::Face => &mut draft.face_confidence,
            Self::Ratio => &mut draft.min_face_ratio,
            Self::Multi => &mut draft.multi_face_confidence,
            Self::Favorite => &mut draft.favorite_min_score,
            Self::Aspects => &mut draft.aspect_ratios,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AlbumReceipt {
    Label(&'static str),
    Preview { name: String, report: AlbumPreview },
}

impl AlbumReceipt {
    fn text(&self) -> String {
        match self {
            Self::Label(key) => tr(key).to_owned(),
            Self::Preview { name, report } => preview_summary(name, *report),
        }
    }
}

type StartScopedSync =
    Arc<dyn Fn(SyncStartReq, &[String]) -> Result<(), BackendError> + Send + Sync>;

type PreviewResult = Result<AlbumPreview, BackendError>;
type PreviewAlbum = Arc<
    dyn Fn(
            String,
            Vec<String>,
            StopEvent,
            &mut Context<'_, AlbumsPane>,
        ) -> gpui::Task<PreviewResult>
        + Send
        + Sync,
>;

// Save invalidates profile edits and their draft-dependent actions, not the
// whole Albums pane. Track the actual groups without adding new Tab stops.
struct AlbumReviewDialog {
    review_id: u64,
    dialog_id: DialogId,
    window: AnyWindowHandle,
    scope: Option<gpui::FocusHandle>,
}

struct SaveFocusTargets {
    new_profile: gpui::FocusHandle,
    roster_rows: gpui::FocusHandle,
    profile_fields: gpui::FocusHandle,
    profile_actions: gpui::FocusHandle,
    sync_album: gpui::FocusHandle,
    sino_result: gpui::FocusHandle,
    uid_result: gpui::FocusHandle,
    review: gpui::FocusHandle,
}

impl SaveFocusTargets {
    fn new(cx: &gpui::App) -> Self {
        Self {
            new_profile: cx.focus_handle().tab_stop(true),
            roster_rows: cx.focus_handle(),
            profile_fields: cx.focus_handle(),
            profile_actions: cx.focus_handle(),
            sync_album: cx.focus_handle().tab_stop(true),
            sino_result: cx.focus_handle(),
            uid_result: cx.focus_handle(),
            review: cx.focus_handle(),
        }
    }

    fn contains_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        [
            &self.new_profile,
            &self.roster_rows,
            &self.profile_fields,
            &self.profile_actions,
            &self.sync_album,
            &self.sino_result,
            &self.uid_result,
            &self.review,
        ]
        .into_iter()
        .any(|scope| scope.contains_focused(window, cx))
    }
}

pub(crate) struct AlbumsPane {
    runtime: DesktopRuntime,
    start_sync: StartScopedSync,
    sync_starting: bool,
    preview: PreviewAlbum,
    preview_cancel: Option<StopEvent>,
    albums: Vec<AlbumConfigDto>,
    roster: gpui::Entity<ListState<AlbumRoster>>,
    workspace_active: bool,
    workspace_generation: u64,
    filter: RailFilter,
    stage: Stage,
    stage_scroll: gpui::ScrollHandle,
    selected: Option<String>,
    creating: bool,
    loading: bool,
    writing: bool,
    confirmation: Option<Confirmation>,
    review_dialog: Option<AlbumReviewDialog>,
    review_id: u64,
    cancel_focus: gpui::FocusHandle,
    preview_focus: gpui::FocusHandle,
    bind_focus: gpui::FocusHandle,
    remove_focus: gpui::FocusHandle,
    apply_cover_focus: gpui::FocusHandle,
    retry_cover_focus: gpui::FocusHandle,
    pane_focus: gpui::FocusHandle,
    save_focus: SaveFocusTargets,
    destination: gpui::Entity<InputState>,
    notice: Option<Result<AlbumReceipt, AlbumProblem>>,
    config_error: Option<String>,
    search: gpui::Entity<InputState>,
    fields: [gpui::Entity<InputState>; 8],
    baseline: AlbumDraft,
    draft: AlbumDraft,
    screening_open: bool,
    covers: CoverSheet,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StudioRoute> for AlbumsPane {}

impl Drop for AlbumsPane {
    fn drop(&mut self) {
        self.cancel_preview();
    }
}

impl AlbumsPane {
    pub(crate) fn new(
        runtime: DesktopRuntime,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let sync_runtime = runtime.clone();
        Self::with_sync_starter(
            runtime,
            Arc::new(move |req, sources| sync_runtime.start_album_sync(&req, sources).map(|_| ())),
            window,
            cx,
        )
    }

    fn with_sync_starter(
        runtime: DesktopRuntime,
        start_sync: StartScopedSync,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        super::StudioRoot::init_kit(cx);
        register_review_routes(cx);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Search titles, Han or Weibo UID"))
        });
        let mut subscriptions = vec![cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })];
        let fields = Field::ALL.map(|kind| {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder(tr(kind.hint())));
            subscriptions.push(
                cx.subscribe(&field, move |pane, field, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        field
                            .read(cx)
                            .value()
                            .as_ref()
                            .clone_into(kind.value(&mut pane.draft));
                        cx.notify();
                    }
                }),
            );
            field
        });
        let pane = cx.weak_entity();
        let roster = cx.new(|cx| ListState::new(AlbumRoster::new(pane), window, cx));
        // Kit List defaults to embedded-popup focus; a standalone roster is a Tab stop.
        drop(roster.read(cx).focus_handle(cx).tab_stop(true));
        let covers = CoverSheet::new(&runtime);
        let destination =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Google Photos album ID")));
        subscriptions.push(
            cx.subscribe(&destination, |pane, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    if matches!(pane.confirmation, Some(Confirmation::Bind { .. })) {
                        pane.dismiss_review(cx);
                    }
                    cx.notify();
                }
            }),
        );
        let preview_runtime = runtime.clone();
        let mut this = Self {
            runtime,
            start_sync,
            sync_starting: false,
            preview: Arc::new(move |name, sources, stop, cx| {
                let runtime = preview_runtime.clone();
                cx.background_spawn(async move { runtime.preview_album(&name, &sources, &stop) })
            }),
            preview_cancel: None,
            albums: Vec::new(),
            roster,
            workspace_active: true,
            workspace_generation: 0,
            filter: RailFilter::All,
            stage: Stage::Covers,
            stage_scroll: gpui::ScrollHandle::new(),
            selected: None,
            creating: false,
            loading: false,
            writing: false,
            confirmation: None,
            review_dialog: None,
            review_id: 0,
            cancel_focus: cx.focus_handle().tab_stop(true),
            preview_focus: cx.focus_handle().tab_stop(true),
            bind_focus: cx.focus_handle().tab_stop(true),
            remove_focus: cx.focus_handle().tab_stop(true),
            apply_cover_focus: cx.focus_handle().tab_stop(true),
            retry_cover_focus: cx.focus_handle().tab_stop(true),
            pane_focus: cx.focus_handle(),
            save_focus: SaveFocusTargets::new(cx),
            destination,
            notice: None,
            config_error: None,
            search,
            fields,
            baseline: AlbumDraft::default(),
            draft: AlbumDraft::default(),
            screening_open: false,
            covers,
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    pub(super) fn enter_workspace(&mut self) {
        self.workspace_active = true;
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
    }

    pub(super) fn invalidate_workspace_actions(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        cx.notify();
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn test_name_input(&self) -> gpui::Entity<InputState> {
        self.fields[Field::Name as usize].clone()
    }

    pub(super) fn leave_workspace(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_active = false;
        self.invalidate_workspace_actions(cx);
        self.dismiss_review(cx);
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.draft != self.baseline
    }

    pub(crate) fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.draft = self.baseline.clone();
        self.screening_open = self.draft.has_screening_overrides();
        self.sync_fields(window, cx);
        self.dismiss_review(cx);
        cx.notify();
    }

    pub(crate) fn show_album(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.selected.as_ref() == Some(&name) && !self.creating {
            return;
        }
        self.request_destination(Destination::Existing(name), window, cx);
    }

    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.resume_cover_thumbnails(cx);
        if self.loading || self.writing {
            return;
        }
        self.loading = true;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            let view = runtime.get_config_sync();
            let covers = runtime
                .picker()
                .albums_blocking(None)
                .map_err(|err| err.to_string());
            (view, covers)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (view, covers) = task.await;
            let _result = this.update_in(cx, |pane, window, cx| {
                pane.loading = false;
                if pane.writing {
                    return;
                }
                pane.set_roster(view, None, window, cx);
                match covers {
                    Ok(covers) => pane.covers.roster = covers,
                    Err(err) => pane.notice = Some(Err(AlbumProblem::Verbatim(err))),
                }
                pane.load_covers(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_roster(
        &mut self,
        view: ConfigViewDto,
        preferred: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.confirmation.is_some()
            && (self.albums != view.albums || self.config_error != view.error)
        {
            self.dismiss_review(cx);
        }
        self.config_error = view.error;
        self.albums = view.albums;
        let passive_refresh = preferred.is_none();
        if (self.creating && passive_refresh) || self.is_dirty() {
            return;
        }
        let selected = preferred
            .or_else(|| self.selected.clone())
            .filter(|name| self.albums.iter().any(|album| album.name == *name))
            .or_else(|| self.albums.first().map(|album| album.name.clone()));
        // An unchanged background snapshot does not replace an active draft.
        // Preserve the existing refresh behavior for open confirmations.
        let same_draft = passive_refresh
            && self.confirmation.is_none()
            && selected == self.selected
            && selected
                .as_deref()
                .and_then(|name| self.albums.iter().find(|album| album.name == name))
                .is_some_and(|album| self.baseline == AlbumDraft::from_album(Some(album)));
        if !same_draft {
            self.select(selected, window, cx);
        }
    }

    fn select(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.selected != name || self.creating {
            self.clear_cover_notice();
            self.cancel_preview();
            self.destination
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.stage_scroll.set_offset(gpui::Point::default());
        }
        self.selected = name;
        self.creating = false;
        let current = self
            .selected
            .as_deref()
            .and_then(|name| self.albums.iter().find(|album| album.name == name));
        self.baseline = AlbumDraft::from_album(current);
        self.revert(window, cx);
    }

    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        for (kind, field) in Field::ALL.into_iter().zip(&self.fields) {
            let value = kind.value(&mut self.draft).clone();
            field.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    fn set_field(
        &mut self,
        kind: Field,
        value: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        value.clone_into(kind.value(&mut self.draft));
        let next = value.to_owned();
        self.fields[kind as usize].update(cx, |field, cx| field.set_value(next, window, cx));
        cx.notify();
    }

    fn request_destination(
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
                self.creating = true;
                self.stage_scroll.set_offset(gpui::Point::default());
                self.stage = Stage::Profile;
                self.baseline = AlbumDraft::default();
                self.revert(window, cx);
            }
        }
        self.load_covers(cx);
    }

    pub(super) fn save_from_shortcut(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.writing || self.config_error.is_some() || (!self.is_dirty() && !self.creating) {
            return;
        }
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
                        pane.notice = Some(Ok(AlbumReceipt::Label("Saved local album profile.")));
                        pane.refresh(window, cx);
                    }
                    Err(err) => pane.notice = Some(Err(AlbumProblem::Verbatim(err.message))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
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
                        pane.notice = Some(Ok(AlbumReceipt::Label(
                            "Removed local profile. Google Photos was not changed.",
                        )));
                        pane.refresh(window, cx);
                    }
                    Err(err) => pane.notice = Some(Err(AlbumProblem::Verbatim(err.message))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_writing(&mut self, writing: bool, cx: &mut Context<'_, Self>) {
        self.writing = writing;
        self.destination
            .update(cx, |input, cx| input.set_disabled(writing, cx));
        for field in &self.fields {
            field.update(cx, |field, cx| field.set_disabled(writing, cx));
        }
        cx.notify();
    }

    pub(super) fn dismiss_review(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.take().is_none() {
            return;
        }
        self.invalidate_workspace_actions(cx);
        // Route/refresh notifications can arrive without an active Window
        // borrow. Invalidate the domain review now, then remove only its
        // owned Kit dialog, without reclaiming focus from a new route.
        if let Some(review) = &self.review_dialog {
            let dialog_id = review.dialog_id;
            let owner = review.window;
            let pane = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |_, window, cx| {
                    let _ = pane.update(cx, |pane, cx| {
                        if pane.confirmation.is_some() {
                            return;
                        }
                        let Some(review) = pane
                            .review_dialog
                            .take_if(|review| review.dialog_id == dialog_id)
                        else {
                            return;
                        };
                        let previous = window.focused(cx);
                        let owned_focus = review.scope.as_ref().is_some_and(|scope| {
                            scope.is_focused(window) || scope.contains_focused(window, cx)
                        });
                        window.close_dialog_by_id(dialog_id, cx);
                        if owned_focus
                            && !window.has_active_dialog(cx)
                            && !window.has_active_sheet(cx)
                            && pane.pane_focus.is_rendered(window)
                        {
                            pane.pane_focus.focus(window, cx);
                        } else if !owned_focus
                            && let Some(focus) = previous.filter(|focus| focus.is_rendered(window))
                        {
                            focus.focus(window, cx);
                        }
                    });
                });
            });
        }
        cx.notify();
    }

    fn cancel_return_focus(&self) -> ReviewReturnFocus {
        match self.confirmation {
            Some(Confirmation::Preview { .. }) => ReviewReturnFocus::PreviewSync,
            Some(Confirmation::Bind { .. }) => ReviewReturnFocus::BindDestination,
            Some(Confirmation::Remove { .. }) => ReviewReturnFocus::RemoveProfile,
            Some(Confirmation::ApplyCovers { .. }) => ReviewReturnFocus::ApplyCovers,
            _ => ReviewReturnFocus::Pane,
        }
    }

    fn restore_review_focus(
        &self,
        target: ReviewReturnFocus,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let focus = match target {
            ReviewReturnFocus::PreviewSync if self.can_review_preview() => &self.preview_focus,
            ReviewReturnFocus::BindDestination if self.can_review_binding(cx) => &self.bind_focus,
            ReviewReturnFocus::RemoveProfile if self.can_remove_profile() => &self.remove_focus,
            ReviewReturnFocus::ApplyCovers
                if self.stage == Stage::Covers && self.cover_scope_ready() =>
            {
                &self.apply_cover_focus
            }
            _ => &self.pane_focus,
        };
        focus.focus(window, cx);
    }

    fn owns_rendered_review(&self, review_id: u64, window: &Window, cx: &gpui::App) -> bool {
        self.workspace_active
            && self.confirmation.as_ref().map(Confirmation::review_id) == Some(review_id)
            && self.review_dialog.as_ref().is_some_and(|review| {
                review.review_id == review_id
                    && review.window == window.window_handle()
                    && review.scope.as_ref().is_some_and(|scope| {
                        scope.is_focused(window) || scope.contains_focused(window, cx)
                    })
            })
    }

    fn answer_rendered(
        &mut self,
        review_id: u64,
        accepted: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // An unchanged domain review can be buried beneath a newer modal.
        // Only the rendered review that currently owns focus may answer.
        if self.owns_rendered_review(review_id, window, cx) {
            self.answer(accepted, window, cx);
        }
    }

    pub(super) fn cancel_review_for_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.review_dialog.is_none() {
            return false;
        }
        self.answer(false, window, cx);
        true
    }

    fn answer(&mut self, accepted: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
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
                Some(Confirmation::Preview { name, sources, .. }) => {
                    if self.selected.as_ref() == Some(&name)
                        && self
                            .albums
                            .iter()
                            .any(|a| a.name == name && a.uids == sources)
                    {
                        self.preview_saved_album(name, sources, cx);
                    }
                }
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

    fn can_start_selected_sync(&self) -> bool {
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

    fn can_review_preview(&self) -> bool {
        self.can_start_selected_sync() && self.confirmation.is_none()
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
                if result.is_ok() {
                    pane.destination
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    pane.load_covers(cx);
                }
                pane.notice = Some(
                    result
                        .map(|()| {
                            AlbumReceipt::Label(
                                "Primary destination saved. Preview before uploading.",
                            )
                        })
                        .map_err(AlbumProblem::Verbatim),
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn review_preview(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_review_preview() {
            return;
        }
        let Some(name) = self.selected.as_ref() else {
            return;
        };
        let Some(album) = self.albums.iter().find(|a| a.name == *name) else {
            return;
        };
        if let Err(error) = scoped_sync_request(name) {
            self.notice = Some(Err(AlbumProblem::Label(error)));
        } else {
            self.review_id = self.review_id.wrapping_add(1);
            self.confirmation = Some(Confirmation::Preview {
                id: self.review_id,
                name: name.clone(),
                sources: album.uids.clone(),
            });
        }
        cx.notify();
    }

    fn cancel_preview(&mut self) {
        if let Some(stop) = self.preview_cancel.take() {
            stop.set();
        }
    }

    fn preview_saved_album(
        &mut self,
        name: String,
        sources: Vec<String>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.can_start_selected_sync() {
            return;
        }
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
                            .map(|report| AlbumReceipt::Preview { name, report })
                            .map_err(album_command_error),
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_selected_sync(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.is_some() || !self.can_start_selected_sync() {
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
        self.sync_starting = true;
        let start = Arc::clone(&self.start_sync);
        let task = cx.background_spawn(async move { start(request, &sources) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _result = this.update(cx, |pane, cx| {
                pane.sync_starting = false;
                pane.notice = Some(
                    result
                        .map(|()| AlbumReceipt::Label("Sync started"))
                        .map_err(album_command_error),
                );
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn relay_photos(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(name) = self.selected.clone() {
            cx.emit(StudioRoute::PhotosAlbum(name));
        }
    }

    fn visible_albums(
        &self,
        cx: &Context<'_, Self>,
    ) -> impl Iterator<Item = (usize, Option<bool>)> {
        let q = vietnamese_fold(self.search.read(cx).value().trim());
        let picked =
            (!self.covers.roster.albums.is_empty()).then(|| self.covers.picked_album_titles());
        self.albums
            .iter()
            .enumerate()
            .filter(move |(_, album)| matches_query(album, &q))
            .filter_map(move |(index, album)| {
                let needs_cover = picked
                    .as_ref()
                    .map(|titles| !titles.contains(album.name.as_str()));
                let visible = match self.filter {
                    RailFilter::All => true,
                    RailFilter::NeedsCover => needs_cover != Some(false),
                    RailFilter::Overrides => album.overrides.has_overrides(),
                };
                visible.then_some((index, needs_cover))
            })
    }

    fn render_roster(
        &self,
        visible: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let initial_load = self.loading && self.albums.is_empty() && self.config_error.is_none();
        let search_input = studio_input(
            &self.search,
            "Search titles, Han or Weibo UID",
            "Search titles, Han or Weibo UID",
            false,
            window,
            cx,
        );
        let list = div()
            .track_focus(&self.save_focus.roster_rows)
            // Capture the actual release before Kit's row click handler.
            // Its last-input keyboard flag does not change on mouse-up.
            .capture_any_mouse_up(cx.listener(|pane, event: &gpui::MouseUpEvent, _, cx| {
                if event.button == gpui::MouseButton::Left {
                    let roster = pane.roster.downgrade();
                    pane.roster.update(cx, |state, _| {
                        state.delegate_mut().begin_pointer_release();
                    });
                    cx.defer(move |cx| {
                        let _ = roster.update(cx, |state, _| {
                            state.delegate_mut().clear_pointer_press();
                        });
                    });
                }
            }))
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|pane, _, _, cx| {
                    pane.roster.update(cx, |state, _| {
                        state.delegate_mut().clear_pointer_press();
                    });
                }),
            )
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .child(List::new(&self.roster).size_full());
        div()
            .w(px(ROSTER_WIDTH))
            .h_full()
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2p5()
            .p_2p5()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_title(tr("Album library")))
                    .child(
                        button(
                            "add-album",
                            tr("New"),
                            !self.writing,
                            false,
                            cx,
                            |pane, window, cx| {
                                pane.request_destination(Destination::New, window, cx);
                            },
                        )
                        .outline()
                        .icon(IconName::Plus)
                        .when(!self.writing, |button| {
                            button.track_focus(&self.save_focus.new_profile)
                        })
                        .debug_selector(|| "add-album".into()),
                    ),
            )
            .child(search_input)
            .child(self.roster_filters(cx))
            .when_else(
                initial_load,
                |roster| roster.child(roster_placeholder(cx)),
                |roster| {
                    roster
                        .when(visible == 0, |roster| {
                            let message = if self.albums.is_empty() {
                                tr("No albums yet. Select New to add your first local profile.")
                            } else {
                                tr("No matching albums. Try a different search or filter.")
                            };
                            roster.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(message),
                            )
                        })
                        .child(list)
                },
            )
            .child(self.roster_footer(visible, initial_load, cx))
    }

    fn roster_footer(&self, visible: usize, initial_load: bool, cx: &gpui::App) -> Div {
        let footer = div()
            .debug_selector(|| "album-roster-footer".into())
            .flex()
            .flex_col()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        if initial_load {
            return footer.children([68., 96.].into_iter().map(|width| {
                div().h(px(16.)).flex().items_center().child(
                    div()
                        .w(px(width))
                        .h_2()
                        .rounded_sm()
                        .bg(cx.theme().skeleton),
                )
            }));
        }
        footer
            .child(message(
                if self.albums.len() == 1 {
                    "{} of {} album"
                } else {
                    "{} of {} albums"
                },
                &[
                    &number(i64::try_from(visible).unwrap_or_default()),
                    &number(i64::try_from(self.albums.len()).unwrap_or_default()),
                ],
            ))
            .child(message(
                if self.covers.roster.total == 1 {
                    "{} of {} cover picked"
                } else {
                    "{} of {} covers picked"
                },
                &[
                    &number(i64::try_from(self.covers.roster.picked).unwrap_or_default()),
                    &number(i64::try_from(self.covers.roster.total).unwrap_or_default()),
                ],
            ))
    }

    fn roster_filters(&self, cx: &mut Context<'_, Self>) -> Div {
        div().flex().flex_wrap().gap_1().children(
            [
                (RailFilter::All, tr("All")),
                (RailFilter::NeedsCover, tr("Needs cover")),
                (RailFilter::Overrides, tr("Overrides")),
            ]
            .into_iter()
            .enumerate()
            .map(|(idx, (filter, label))| {
                button(
                    ("album-filter", idx),
                    label,
                    true,
                    self.filter == filter,
                    cx,
                    move |pane, _, cx| {
                        pane.filter = filter;
                        cx.notify();
                    },
                )
                .text_xs()
                .px_2()
                .rounded_full()
                .toggled(self.filter == filter)
            }),
        )
    }

    fn render_profile(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let fields = |items: &[Field], window: &mut Window, cx: &mut Context<'_, Self>| {
            div().flex().flex_wrap().gap_3().children(
                items
                    .iter()
                    .map(|&kind| self.field(kind, window, cx).flex_1().min_w(px(224.))),
            )
        };
        let can_edit = self.creating || self.draft.original_name.is_some();
        let name_han = fields(&[Field::Name, Field::Han], window, cx);
        let uids = self.field(Field::Uids, window, cx);
        let binding =
            (self.selected.is_some() && !self.creating).then(|| self.render_binding(window, cx));
        let screening_open = self.screening_open;
        let has_overrides = self.draft.has_screening_overrides();
        let screening_toggle = div()
            .flex()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_3()
            .child(
                Button::new("profile-toggle-screening")
                    .ghost()
                    .small()
                    .icon(if screening_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(if !screening_open && has_overrides {
                        tr("Screening and favorites · Custom")
                    } else {
                        tr("Screening and favorites")
                    })
                    .aria_expanded(screening_open)
                    .debug_selector(|| "profile-toggle-screening".into())
                    .on_click(cx.listener(|pane, _, _, cx| {
                        pane.screening_open = !pane.screening_open;
                        cx.notify();
                    })),
            );
        let content = div()
            .track_focus(&self.save_focus.profile_fields)
            .flex()
            .flex_col()
            .gap_3()
            .child(section_title(if self.creating {
                tr("Create local profile")
            } else {
                tr("Edit local profile")
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.creating {
                        tr("Choose an unused title. Creating this profile does not change Google Photos.")
                    } else {
                        tr("Saving edits only the local profile. The UID list replaces all current Weibo sources; verify every UID before saving.")
                    }),
            )
            .child(name_han)
            .child(uids)
            .children(binding)
            .child(screening_toggle)
            .when(screening_open, |form| {
                let screening = fields(&[Field::Face, Field::Ratio, Field::Multi], window, cx);
                let favorites = fields(&[Field::Favorite, Field::Aspects], window, cx);
                form.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .child(self.render_choice(
                            "solo",
                            tr("Solo portraits only"),
                            self.draft.solo_only,
                            |draft, value| draft.solo_only = value,
                            cx,
                        ))
                        .child(self.render_choice(
                            "favorite",
                            tr("Favorite best photos"),
                            self.draft.favorite_best_photos,
                            |draft, value| draft.favorite_best_photos = value,
                            cx,
                        )),
                )
                .child(screening)
                .child(favorites)
            });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(can_edit, |this| this.child(content))
            .when(!can_edit, |this| {
                if self.is_settled_empty_library() {
                    this.child(self.render_empty_library_cta(cx))
                } else if self.loading && self.albums.is_empty() {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Checking Studio status…")),
                    )
                } else {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Select an album, or choose New.")),
                    )
                }
            })
    }

    pub(super) fn is_settled_empty_library(&self) -> bool {
        self.albums.is_empty() && !self.creating && !self.loading && self.config_error.is_none()
    }

    pub(super) fn render_empty_library_cta(&self, cx: &mut Context<'_, Self>) -> Div {
        div().child(
            super::theme::empty_state(
                IconName::FolderOpen,
                tr("No albums yet"),
                tr("Create a local album profile with a title and Weibo UIDs to get started."),
                cx,
            )
            .child(
                primary_button(
                    "empty-create-album",
                    tr("Create your first album"),
                    !self.writing,
                    cx,
                    |pane, window, cx| {
                        pane.request_destination(Destination::New, window, cx);
                    },
                )
                .icon(IconName::Plus),
            ),
        )
    }

    fn field(&self, kind: Field, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let input = studio_input(
            &self.fields[kind as usize],
            kind.label(),
            kind.hint(),
            self.writing,
            window,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .child(tr(kind.label()))
            .child(input)
    }

    fn render_choice(
        &self,
        id: &'static str,
        label: &'static str,
        current: TriBool,
        update: fn(&mut AlbumDraft, TriBool),
        cx: &mut Context<'_, Self>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_sm()
            .flex_1()
            .min_w(px(310.))
            .child(div().mr_2().child(label))
            .children(
                [TriBool::Inherit, TriBool::True, TriBool::False]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, value)| {
                        button(
                            (id, idx),
                            value.label(),
                            !self.writing,
                            current == value,
                            cx,
                            move |pane, _, cx| {
                                update(&mut pane.draft, value);
                                cx.notify();
                            },
                        )
                    }),
            )
    }

    fn can_remove_profile(&self) -> bool {
        self.stage == Stage::Profile
            && self.draft.original_name.is_some()
            && self.draft.original_name == self.selected
            && !self.writing
            && self.confirmation.is_none()
    }

    fn profile_buttons(&self, cx: &mut Context<'_, Self>) -> Div {
        let save = primary_button(
            "save-profile",
            tr("Save profile"),
            !self.writing && self.config_error.is_none() && (self.is_dirty() || self.creating),
            cx,
            Self::save,
        );
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let save = save.debug_selector(|| "save-profile".into());
        div()
            .track_focus(&self.save_focus.profile_actions)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(save)
            .child(button(
                "revert-profile",
                if self.creating {
                    tr("Cancel new profile")
                } else {
                    tr("Revert")
                },
                !self.writing && (self.is_dirty() || self.creating),
                false,
                cx,
                |pane, window, cx| {
                    if pane.creating {
                        pane.select(pane.selected.clone(), window, cx);
                        pane.load_covers(cx);
                    } else {
                        pane.revert(window, cx);
                    }
                },
            ))
            .when_some(self.draft.original_name.clone(), |this, name| {
                this.child(div().flex_1()).child(
                    button(
                        "remove-profile",
                        tr("Remove local profile…"),
                        self.can_remove_profile(),
                        false,
                        cx,
                        move |pane, _, cx| {
                            if pane.can_remove_profile()
                                && pane.draft.original_name.as_ref() == Some(&name)
                            {
                                pane.review_id = pane.review_id.wrapping_add(1);
                                pane.confirmation = Some(Confirmation::Remove {
                                    id: pane.review_id,
                                    name: name.clone(),
                                });
                                cx.notify();
                            }
                        },
                    )
                    .when(self.can_remove_profile(), |remove| {
                        remove
                            .track_focus(&self.remove_focus)
                            .text_color(cx.theme().danger)
                    })
                    .debug_selector(|| "remove-profile".into()),
                )
            })
    }

    fn render_header(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let title = if self.creating {
            tr("New album profile")
        } else {
            self.selected.as_deref().unwrap_or(tr("Choose an album"))
        };
        let title = SharedString::from(title.to_owned());
        let title_tooltip = title.clone();
        let source_detail = self
            .selected
            .as_ref()
            .filter(|_| !self.creating)
            .and_then(|name| self.albums.iter().find(|album| &album.name == name))
            .map(|album| source_count(album.uids.len()));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(compact, Styled::gap_1)
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x_2()
                            .gap_y_0p5()
                            .child(
                                div()
                                    .id("selected-album-heading")
                                    .role(Role::Heading)
                                    .aria_label(title.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(title_tooltip.clone())
                                            .max_w(px(400.))
                                            .build(window, cx)
                                    })
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(title),
                            )
                            .children(source_detail.map(|text| {
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .whitespace_nowrap()
                                    .child(text)
                            })),
                    )
                    .child(self.render_album_tools(cx)),
            )
            .child(self.render_stage_tabs(cx))
            .when(self.is_dirty(), |this| {
                this.child(div().text_sm().text_color(cx.theme().warning).child(tr(
                    "Unsaved profile changes. Sync Album uses the saved profile.",
                )))
            })
    }

    fn render_album_tools(&self, cx: &mut Context<'_, Self>) -> Div {
        let has_selection = self.selected.is_some() && !self.creating;
        let preview_enabled = self.can_review_preview();
        let sync_enabled = self.can_start_selected_sync() && self.confirmation.is_none();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(if self.preview_cancel.is_some() {
                button(
                    "cancel-album-preview",
                    tr("Cancel preview"),
                    true,
                    false,
                    cx,
                    |pane, _, cx| {
                        pane.cancel_preview();
                        pane.notice = Some(Ok(AlbumReceipt::Label("Preview cancelled.")));
                        cx.notify();
                    },
                )
                .debug_selector(|| "cancel-album-preview".into())
            } else {
                button(
                    "preview-selected-album",
                    tr("Preview sync…"),
                    preview_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.review_preview(cx),
                )
                .when(preview_enabled, |button| {
                    button.track_focus(&self.preview_focus)
                })
                .debug_selector(|| "preview-selected-album".into())
            })
            .child(
                button(
                    "sync-selected-album",
                    tr("Sync Album"),
                    sync_enabled,
                    false,
                    cx,
                    |pane, _, cx| pane.start_selected_sync(cx),
                )
                .when(sync_enabled, |button| {
                    button.track_focus(&self.save_focus.sync_album)
                })
                .debug_selector(|| "sync-selected-album".into()),
            )
            .child(
                button(
                    "inspect-album-plan",
                    tr("Inspect plan"),
                    preview_enabled,
                    false,
                    cx,
                    |pane, window, cx| {
                        if let Some(name) = pane.selected.as_deref()
                            && let Some(album) = pane.albums.iter().find(|album| album.name == name)
                        {
                            match scoped_sync_request(name) {
                                Ok(_) => {
                                    let weak = cx.weak_entity();
                                    if super::sync_plan::open(
                                        pane.runtime.clone(),
                                        Some((album.name.clone(), album.uids.clone())),
                                        move |cx| {
                                            let _ = weak.update(cx, |pane, cx| {
                                                pane.invalidate_workspace_actions(cx);
                                            });
                                        },
                                        window,
                                        cx,
                                    ) {
                                        pane.invalidate_workspace_actions(cx);
                                    }
                                }
                                Err(error) => {
                                    pane.notice = Some(Err(AlbumProblem::Label(error)));
                                    cx.notify();
                                }
                            }
                        }
                    },
                )
                .debug_selector(|| "inspect-album-plan".into()),
            )
            .child(button(
                "view-album-photos",
                tr("View Photos"),
                has_selection,
                false,
                cx,
                |pane, _, cx| pane.relay_photos(cx),
            ))
    }

    fn change_stage(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<'_, Self>) {
        let reviewing = self.confirmation.is_some();
        if self.stage != stage {
            self.stage_scroll.set_offset(gpui::Point::default());
            self.stage = stage;
            self.dismiss_review(cx);
        }
        if reviewing && self.confirmation.is_none() {
            self.restore_review_focus(ReviewReturnFocus::Pane, window, cx);
        }
        self.resume_cover_thumbnails(cx);
        cx.notify();
    }

    fn render_stage_tabs(&self, cx: &mut Context<'_, Self>) -> Div {
        const STAGES: [(Stage, &str); 2] = [(Stage::Covers, "Cover"), (Stage::Profile, "Profile")];
        let focus_foreground = cx.theme().foreground;
        let selected = STAGES
            .iter()
            .position(|(stage, _)| *stage == self.stage)
            .unwrap_or_default();
        let tabs = TabBar::new("album-stage-navigation")
            .segmented()
            .small()
            .selected_index(selected)
            .children(STAGES.into_iter().enumerate().map(|(idx, (_, label))| {
                Tab::new()
                    .label(tr(label))
                    .focus(|style| {
                        style
                            .text_decoration_2()
                            .text_decoration_color(focus_foreground)
                    })
                    .debug_selector(move || format!("album-stage-{idx}"))
            }))
            .on_click(cx.listener(|pane, index: &usize, window, cx| {
                let Some((stage, _)) = STAGES.get(*index).copied() else {
                    return;
                };
                pane.change_stage(stage, window, cx);
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(tabs)
    }

    fn review_detail(&self, confirmation: &Confirmation) -> String {
        match confirmation {
            Confirmation::Preview { name, sources, .. } => message(
                "Preview “{}” · Weibo UID {} · {}. Read the first wall page for each saved source. No library changes, uploads or Google Photos access checks.",
                &[&name, &sources.join(", "), &self.preview_destination()],
            ),
            Confirmation::Bind {
                name, destination, ..
            } => message(
                "Check access to Google Photos album “{}” and save it as the primary destination for “{}”? This will not upload photos.",
                &[&destination, &name],
            ),
            Confirmation::Discard { .. } => tr("Discard unsaved profile changes?").to_owned(),
            Confirmation::Remove { name, .. } => message(
                "Remove local profile “{}”? Uploaded history and Google Photos items stay unchanged.",
                &[&name],
            ),
            Confirmation::ApplyCovers { scope, force, .. } => {
                let destination = scope.as_ref().map_or_else(
                    || tr("across all saved Google Photos destinations").to_owned(),
                    |scope| message("to saved Google Photos destinations for “{}”, including its year collections", &[&scope.name()]),
                );
                let force_note = if *force {
                    tr(" This includes picks that were already applied.")
                } else {
                    ""
                };
                message(
                    "Apply queued cover picks {}?{}",
                    &[&destination, &force_note],
                )
            }
        }
    }

    fn present_confirmation(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let _palette = paint_scope(cx);
        let Some(confirmation) = self.confirmation.clone() else {
            return;
        };
        let review_id = confirmation.review_id();
        if self
            .review_dialog
            .as_ref()
            .is_some_and(|review| review.review_id == review_id)
        {
            return;
        }
        self.invalidate_workspace_actions(cx);
        if let Some(old) = self.review_dialog.take() {
            window.close_dialog_by_id(old.dialog_id, cx);
        }
        if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
            self.confirmation = None;
            cx.notify();
            return;
        }
        let opener = match self.cancel_return_focus() {
            ReviewReturnFocus::PreviewSync => &self.preview_focus,
            ReviewReturnFocus::BindDestination => &self.bind_focus,
            ReviewReturnFocus::RemoveProfile => &self.remove_focus,
            ReviewReturnFocus::ApplyCovers => &self.apply_cover_focus,
            ReviewReturnFocus::Pane => &self.pane_focus,
        };
        opener.focus(window, cx);
        let commit_label = match &confirmation {
            Confirmation::ApplyCovers { .. } => tr("Apply Covers"),
            Confirmation::Remove { .. } => tr("Remove local profile"),
            _ => tr("Confirm"),
        };
        let title = match confirmation {
            Confirmation::Preview { .. } => tr("Preview sync…"),
            Confirmation::Bind { .. } => tr("Review destination…"),
            Confirmation::Discard { .. } => tr("Discard unsaved changes?"),
            Confirmation::Remove { .. } => tr("Remove local profile"),
            Confirmation::ApplyCovers { .. } => tr("Apply covers…"),
        };
        let detail = self.review_detail(&confirmation);
        let destructive = matches!(
            confirmation,
            Confirmation::Remove { .. } | Confirmation::Discard { .. }
        );
        let emphasize_commit = matches!(confirmation, Confirmation::ApplyCovers { .. });
        let initial_focus = Cell::new(true);
        let cancel_focus = self.cancel_focus.clone();
        let review_scope = self.save_focus.review.clone();
        let pane = cx.weak_entity();
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let _palette = paint_scope(cx);
            // Kit first focuses the modal shell. Choose Cancel on this
            // opening only; repainting must never steal Tab focus.
            if initial_focus.replace(false) {
                cancel_focus.focus(window, cx);
            }
            let action = |accepted| {
                let pane = pane.clone();
                move |window: &mut Window, cx: &mut gpui::App| {
                    let _ = pane.update(cx, |pane, cx| {
                        pane.answer_rendered(review_id, accepted, window, cx);
                    });
                }
            };
            let cancel = action(false);
            let escape = cancel.clone();
            let confirm = action(true);
            dialog
                .title(title)
                // Kit only scrolls the body, not its header. Long source
                // lists must not hide the reviewed destination or operation.
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .debug_selector(|| "album-review-detail".into())
                        .child(Label::new(detail.clone()).id("album-review-detail")),
                )
                .centered()
                .width(px(520.))
                .close_button(false)
                .overlay_closable(false)
                .entrance(DialogEntrance::None)
                // A bare Enter on the dialog shell is not an approval.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    escape(window, cx);
                    false
                })
                .footer(
                    DialogFooter::new().child(
                        review_routes(&pane, review_id)
                            .track_focus(&review_scope)
                            .flex()
                            .gap_2()
                            .child(
                                Button::new(("album-confirm-cancel", review_id))
                                    .label(tr("Cancel"))
                                    .track_focus(&cancel_focus)
                                    .debug_selector(|| "album-confirm-cancel".into())
                                    .on_click(move |_, window, cx| cancel(window, cx)),
                            )
                            .child(
                                Button::new(("album-confirm", review_id))
                                    .label(commit_label)
                                    .when(destructive, ButtonVariants::danger)
                                    .when(emphasize_commit, ButtonVariants::primary)
                                    .debug_selector(|| "album-confirm".into())
                                    .on_click(move |_, window, cx| confirm(window, cx)),
                            ),
                    ),
                )
        });
        self.review_dialog = Some(AlbumReviewDialog {
            review_id,
            dialog_id,
            window: window.window_handle(),
            scope: window.focused(cx),
        });
        cx.notify();
    }
}

impl Render for AlbumsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let viewport = content_viewport(window);
        let compact = viewport.height < px(810.) || viewport.width < px(1160.);
        let rail = if viewport.width < px(COMPACT_RAIL_BREAKPOINT) {
            f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
        } else {
            STUDIO_RAIL_WIDTH
        };
        let outer_x = if compact { 16. } else { 32. };
        let cover_width =
            (f32::from(viewport.width) - rail - ROSTER_WIDTH - outer_x - 4.).max(200.);
        // Keep the grid budget independent of notices and confirmation.
        let cover_height =
            (f32::from(viewport.height) - if compact { 340. } else { 344. }).max(140.);
        self.covers.sync_tile_focus(self.stage == Stage::Covers, cx);
        let content = match self.stage {
            Stage::Covers => self
                .render_covers((cover_width, cover_height), cx)
                .into_any_element(),
            Stage::Profile => GroupBox::new()
                .id("album-profile-group")
                .outline()
                .child(self.render_profile(window, cx))
                .into_any_element(),
        };
        let snapshot = self.roster_snapshot(cx);
        if self.roster.read(cx).delegate().snapshot != snapshot {
            cx.defer_in(window, Self::sync_roster);
        }
        let roster = self.render_roster(snapshot.visible_count(), window, cx);
        div()
            .size_full()
            .flex()
            .min_h_0()
            .track_focus(&self.pane_focus)
            .child(roster)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .when(compact, |pane| pane.gap_1p5().p_2())
                    .child(self.render_header(compact, cx))
                    .when_some(self.config_error.clone(), |this, err| {
                        this.child(div().text_color(cx.theme().danger).child(err))
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("album-stage-content")
                                    .debug_selector(|| "album-stage-content".into())
                                    .size_full()
                                    .track_scroll(&self.stage_scroll)
                                    .overflow_y_scroll()
                                    .child(content),
                            )
                            .vertical_scrollbar(&self.stage_scroll),
                    )
                    .when_some(
                        self.notice
                            .as_ref()
                            .filter(|_| self.stage == Stage::Profile),
                        |workspace, notice| {
                            let (color, label) = album_notice_label(notice, cx);
                            workspace.child(
                                div()
                                    .id("album-profile-notice")
                                    .debug_selector(|| "album-profile-notice".into())
                                    .role(Role::Status)
                                    .aria_label(label.clone())
                                    .flex_none()
                                    .text_sm()
                                    .text_color(color)
                                    .child(label),
                            )
                        },
                    )
                    .when(
                        self.stage == Stage::Profile
                            && (self.creating || self.draft.original_name.is_some()),
                        |workspace| {
                            workspace.child(
                                self.profile_buttons(cx)
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(cx.theme().border),
                            )
                        },
                    )
                    .when(
                        self.stage == Stage::Covers
                            && (!self.albums.is_empty()
                                || self.loading
                                || self.covers.has_notice()
                                || self.notice.is_some()),
                        |workspace| workspace.child(self.render_cover_feedback(cx)),
                    )
                    .when(
                        self.stage == Stage::Covers && (!self.albums.is_empty() || self.loading),
                        |workspace| workspace.child(self.render_cover_actions(compact, window, cx)),
                    ),
            )
    }
}

fn album_read_status(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Status)
        .aria_label(label)
}

fn roster_placeholder(cx: &gpui::App) -> Stateful<Div> {
    let color = cx.theme().skeleton;
    album_read_status("album-roster-loading", tr("Loading albums…"))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .children(
            [112., 84., 100.]
                .into_iter()
                .enumerate()
                .map(|(row, width)| {
                    div()
                        .h(px(58.))
                        .flex_none()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(29.)).rounded_md().bg(color))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(width))
                                        .h_3()
                                        .rounded_sm()
                                        .overflow_hidden()
                                        .when_else(
                                            row == 0,
                                            |line| line.child(Skeleton::new().size_full()),
                                            |line| line.bg(color),
                                        ),
                                )
                                .child(div().w(px(56.)).h_2().rounded_sm().bg(color)),
                        )
                }),
        )
}

#[derive(Clone, Copy)]
enum ButtonLook {
    Normal,
    Selected,
    Primary,
}

impl ButtonLook {
    const fn from_selected(selected: bool) -> Self {
        if selected {
            Self::Selected
        } else {
            Self::Normal
        }
    }
}

#[derive(Clone, Copy)]
enum ReviewReturnFocus {
    Pane,
    PreviewSync,
    BindDestination,
    RemoveProfile,
    ApplyCovers,
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    labeled_control(
        id,
        label,
        enabled,
        ButtonLook::from_selected(active),
        ReviewReturnFocus::Pane,
        cx,
        action,
    )
}

fn primary_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    labeled_control(
        id,
        label,
        enabled,
        ButtonLook::Primary,
        ReviewReturnFocus::Pane,
        cx,
        action,
    )
}

fn labeled_control(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    look: ButtonLook,
    return_focus: ReviewReturnFocus,
    cx: &mut Context<'_, AlbumsPane>,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> Button {
    let mut item = Button::new(id)
        .small()
        .h(px(29.))
        .label(label)
        .disabled(!enabled);
    item = match look {
        ButtonLook::Primary => item.primary(),
        ButtonLook::Selected => item.selected(true),
        ButtonLook::Normal => item,
    };
    if enabled {
        item = item.on_click(cx.listener(album_action_handler(return_focus, action)));
    }
    item
}

fn album_action_handler(
    return_focus: ReviewReturnFocus,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> impl Fn(&mut AlbumsPane, &gpui::ClickEvent, &mut Window, &mut Context<'_, AlbumsPane>) + 'static
{
    move |pane, _, window, cx| {
        let reviewing = pane.confirmation.is_some();
        let writing = pane.writing;
        let sync_starting = pane.sync_starting;
        action(pane, window, cx);
        if pane.confirmation.is_some() {
            pane.present_confirmation(window, cx);
        } else if reviewing && pane.confirmation.is_none() {
            pane.restore_review_focus(return_focus, window, cx);
        } else if (!writing && pane.writing) || (!sync_starting && pane.sync_starting) {
            // The dispatched control becomes disabled while the request is
            // pending. Keep a mounted keyboard scope before its focus is
            // lost, rather than reclaiming focus when the worker completes.
            pane.pane_focus.focus(window, cx);
        }
    }
}

// Existing Studio navigation commands remain available while a review owns
// focus. Bind them only in this dialog's context so Kit owns Tab and Escape.
fn register_review_routes(cx: &mut gpui::App) {
    use super::{AlbumsTab, DashboardTab, HistoryTab, IssuesTab, PhotosTab, SettingsTab};
    use gpui::KeyBinding;
    let context = Some("StudioAlbumReview");
    cx.bind_keys([
        KeyBinding::new("1", DashboardTab, context),
        KeyBinding::new("2", IssuesTab, context),
        KeyBinding::new("3", HistoryTab, context),
        KeyBinding::new("4", PhotosTab, context),
        KeyBinding::new("5", AlbumsTab, context),
        KeyBinding::new("6", SettingsTab, context),
        KeyBinding::new("alt-1", DashboardTab, context),
        KeyBinding::new("alt-2", IssuesTab, context),
        KeyBinding::new("alt-3", HistoryTab, context),
        KeyBinding::new("alt-4", PhotosTab, context),
        KeyBinding::new("alt-5", AlbumsTab, context),
        KeyBinding::new("alt-6", SettingsTab, context),
    ]);
}

fn review_routes(pane: &gpui::WeakEntity<AlbumsPane>, review_id: u64) -> Stateful<Div> {
    use super::{
        AlbumsTab, DashboardTab, HistoryTab, IssuesTab, PhotosTab, SettingsTab, Workspace,
    };
    let route = |workspace| {
        let pane = pane.clone();
        move |window: &mut Window, cx: &mut gpui::App| {
            let _ = pane.update(cx, |pane, cx| {
                if pane.owns_rendered_review(review_id, window, cx) {
                    pane.answer(false, window, cx);
                    cx.emit(StudioRoute::Workspace(workspace));
                }
            });
        }
    };
    let dashboard = route(Workspace::Dashboard);
    let issues = route(Workspace::Issues);
    let history = route(Workspace::History);
    let photos = route(Workspace::Photos);
    let albums = route(Workspace::Albums);
    let settings = route(Workspace::Settings);
    div()
        .id("album-review-actions")
        .key_context("StudioAlbumReview")
        .on_action(move |_: &DashboardTab, window, cx| dashboard(window, cx))
        .on_action(move |_: &IssuesTab, window, cx| issues(window, cx))
        .on_action(move |_: &HistoryTab, window, cx| history(window, cx))
        .on_action(move |_: &PhotosTab, window, cx| photos(window, cx))
        .on_action(move |_: &AlbumsTab, window, cx| albums(window, cx))
        .on_action(move |_: &SettingsTab, window, cx| settings(window, cx))
}

fn source_count(total: usize) -> String {
    message(
        if total == 1 {
            "{} Weibo source"
        } else {
            "{} Weibo sources"
        },
        &[&total],
    )
}

fn preview_summary(name: &str, report: AlbumPreview) -> String {
    if report == AlbumPreview::default() {
        return message(
            "“{}” · No readable entries on the first wall page for any saved source.",
            &[&name],
        );
    }
    message(
        "“{}” · Untracked: {} · Tracked for this source: {} · Tracked for another source: {} · Entries without a photo ID: {}. Counts are per source, before screening.",
        &[
            &name,
            &report.new_ids,
            &report.tracked_here,
            &report.tracked_elsewhere,
            &report.unknown,
        ],
    )
}

fn scoped_sync_request(saved_name: &str) -> Result<SyncStartReq, &'static str> {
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

/// Only these typed Preview/Sync outcomes are Studio-owned messages. Do not
/// translate raw diagnostics (including ones whose text happens to be a catalog key).
fn album_command_error(error: BackendError) -> AlbumProblem {
    match album_command_error_key(&error) {
        Some(key) => AlbumProblem::Label(key),
        None => AlbumProblem::Verbatim(error.message),
    }
}

pub(super) fn album_command_error_key(error: &BackendError) -> Option<&'static str> {
    use BackendErrorKind::{Conflict, Unavailable};
    const LABELS: &[(BackendErrorKind, &str)] = &[
        (
            Conflict,
            "The saved sources changed. Refresh the album and review it again.",
        ),
        (Conflict, "Preview cancelled."),
        (Unavailable, "Preview cancelled."),
        (Unavailable, "Unavailable in the offline Studio demo."),
        (
            Unavailable,
            "Check your Weibo connection and try the preview again.",
        ),
        (
            Unavailable,
            "Could not read the Weibo wall. No preview results are available.",
        ),
    ];
    LABELS
        .iter()
        .find(|(kind, key)| *kind == error.kind && *key == error.message)
        .map(|(_, key)| *key)
}

fn album_notice_label(
    notice: &Result<AlbumReceipt, AlbumProblem>,
    cx: &gpui::App,
) -> (gpui::Hsla, String) {
    match notice {
        Ok(receipt) => (cx.theme().success, receipt.text()),
        Err(problem) => (cx.theme().danger, problem.text()),
    }
}

fn matches_query(album: &AlbumConfigDto, folded_query: &str) -> bool {
    folded_query.is_empty()
        || vietnamese_fold(&album.name).contains(folded_query)
        || album
            .han
            .as_ref()
            .is_some_and(|han| vietnamese_fold(han).contains(folded_query))
        || album.uids.iter().any(|uid| uid.contains(folded_query))
}

#[cfg(test)]
mod tests {
    use super::{
        AlbumPreview, matches_query, message, preview_summary, scoped_sync_request, vietnamese_fold,
    };
    use crate::desktop::types::{AlbumConfigDto, AlbumOverrides};

    #[test]
    fn selected_request_resolves_one_exact_album_but_a_global_request_does_not() {
        let configured = vec![
            ("Ảnh".to_owned(), vec!["123456".to_owned()]),
            ("Archive".to_owned(), vec!["123457".to_owned()]),
            ("Ảnh,Archive".to_owned(), vec!["123458".to_owned()]),
        ];
        for invalid in ["Ảnh,Archive", "", " Ảnh"] {
            assert!(scoped_sync_request(invalid).is_err());
        }
        let request = scoped_sync_request("Ảnh").expect("select one exact configured album");
        assert_eq!(request.album.as_deref(), Some("Ảnh"));
        assert_eq!(
            w2g_core::config::resolve_albums(
                &configured,
                request.album.as_deref(),
                request.uids.as_deref()
            )
            .expect("resolve exactly one album"),
            vec![("Ảnh".to_owned(), vec!["123456".to_owned()])],
        );
        assert_eq!(
            w2g_core::config::resolve_albums(&configured, None, None)
                .expect("resolve all configured albums"),
            configured
        );
    }

    #[test]
    fn preview_distinguishes_no_parsed_entries_from_entries_missing_a_photo_id() {
        let name = "Fixture";
        let no_entries = message(
            "“{}” · No readable entries on the first wall page for any saved source.",
            &[&name],
        );
        assert_eq!(preview_summary(name, AlbumPreview::default()), no_entries);
        let unknown = preview_summary(
            name,
            AlbumPreview {
                unknown: 1,
                ..AlbumPreview::default()
            },
        );
        assert_ne!(unknown, no_entries);
        assert!(unknown.contains('1'));
    }

    #[test]
    fn roster_matches_accented_title_han_and_uid_without_changing_name() {
        let album = AlbumConfigDto {
            name: "Ảnh sự kiện".to_owned(),
            han: Some("示例".to_owned()),
            uids: vec!["123456".to_owned()],
            overrides: AlbumOverrides::default(),
        };
        for input in ["ANH SU KIEN", "sự kiện", "示例", "3456"] {
            assert!(matches_query(&album, &vietnamese_fold(input)));
        }
        assert!(!matches_query(&album, "absent"));
        assert_eq!(album.name, "Ảnh sự kiện");
    }
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod gpui_tests {
    use std::sync::Arc;

    use super::test_window::{TestAlbumWindow, add_album_view, mount_album};
    use gpui::{Entity, Focusable, KeyDownEvent, TestAppContext, VisualTestContext};
    use w2g_core::config::save_config_doc;
    use w2g_core::config_profiles::ConfigDocument;
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    #[cfg(debug_assertions)]
    use crate::desktop::gpui_ui::first_profile_fixture::FirstProfileFixture;
    use crate::desktop::gpui_ui::{ALBUM_TABS, StudioRoot, Workspace};

    #[gpui::test]
    fn album_workspace_tabs_activate_only_on_commit_and_keep_the_dirty_route_guard(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().expect("isolated Studio home");
        let config = temp.path().join("config.toml");
        let db = temp.path().join("state.sqlite3");
        save_config_doc(&config, &ConfigDocument::default()).expect("seed empty config");
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            config,
            db,
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let initial = AlbumDraft {
            name: "Ảnh sự kiện".to_owned(),
            uids_text: "123456".to_owned(),
            ..AlbumDraft::default()
        };
        runtime
            .upsert_album_sync(initial.to_upsert_req().expect("valid synthetic profile"))
            .expect("persist the baseline");
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.run_until_parked();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("stock Kit Root contains Studio");
        cx.simulate_keystrokes("5");
        cx.run_until_parked();
        let albums = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
        cx.update(|window, app| {
            albums.update(app, |pane, cx| {
                pane.stage = Stage::Profile;
                pane.fields[Field::Name as usize]
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("end");
        cx.simulate_input(" draft");
        assert_dirty_library(cx, &studio, &albums, None);
        assert_dirty_review_route(cx, &studio, &albums);
        assert!(!cx.simulate_close());
        assert!(studio.read_with(cx, |studio, _| studio.close_review.is_some()));
        cx.run_until_parked();
        assert_keep_editing_focus(cx, &studio);
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |studio, _| studio.close_review.is_none()));
        assert_dirty_library(cx, &studio, &albums, None);

        let library = focus_library_without_activation(cx)
            .expect("focus the Library tab without activating it");
        cx.simulate_keystrokes("right");
        let status = cx.update(|window, app| window.focused(app).expect("focus Album Status"));
        assert_ne!(status, library);
        assert_dirty_library(cx, &studio, &albums, None);
        for (key, target) in [
            ("home", &library),
            ("end", &status),
            ("left", &library),
            ("left", &status),
        ] {
            cx.simulate_keystrokes(key);
            cx.update(|window, _| assert!(target.is_focused(window)));
            assert_dirty_library(cx, &studio, &albums, None);
        }

        activate_album_tab(
            cx,
            gpui::Keystroke::parse("enter").expect("valid activation key"),
            &studio,
            &albums,
        );
        press_album_key(cx, "enter").expect("valid enter activation");
        assert_dirty_library(cx, &studio, &albums, None);
        let launcher = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        };
        cx.simulate_keystrokes(launcher);
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_none()));
        assert_dirty_library(cx, &studio, &albums, None);

        focus_library_without_activation(cx).expect("focus the Library tab without activating it");
        cx.simulate_keystrokes("end");
        activate_album_tab(
            cx,
            gpui::Keystroke::parse("space").expect("valid activation key"),
            &studio,
            &albums,
        );
        cx.simulate_keystrokes("escape");
        assert_dirty_library(cx, &studio, &albums, None);

        let status_tab = cx
            .debug_bounds(ALBUM_TABS[1].2)
            .expect("visible Album Status tab");
        cx.simulate_click(status_tab.center(), gpui::Modifiers::none());
        assert_dirty_library(cx, &studio, &albums, Some(Workspace::AlbumStatus));
        assert_keep_editing_focus(cx, &studio);
        cx.simulate_keystrokes("tab");
        assert_dirty_library(cx, &studio, &albums, Some(Workspace::AlbumStatus));
        press_album_key(cx, "enter").expect("valid enter activation");
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::AlbumStatus);
            assert!(studio.pending_route.is_none());
        });
        albums.read_with(cx, |pane, _| {
            assert!(!pane.is_dirty());
            assert_eq!(pane.draft.name, "Ảnh sự kiện");
        });
    }

    fn assert_dirty_review_route(
        cx: &mut VisualTestContext,
        studio: &Entity<StudioRoot>,
        albums: &Entity<AlbumsPane>,
    ) {
        assert!(
            click_album_action(cx, "add-album").is_ok(),
            "review a dirty transition to New"
        );
        assert!(albums.read_with(cx, |pane, _| matches!(
            pane.confirmation,
            Some(Confirmation::Discard { .. })
        )));

        // A newer unrelated overlay must survive closing the exact Albums
        // dialog beneath it, with neither dirty mutation nor a competing prompt.
        let unrelated = cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| {
                dialog
                    .title("Unrelated synthetic decision")
                    .entrance(DialogEntrance::None)
            })
        });
        cx.run_until_parked();
        let unrelated_focus = cx.update(|window, app| window.focused(app));
        assert!(unrelated_focus.is_some());
        assert!(!cx.simulate_close());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.close_review.is_none()));
        assert!(albums.read_with(cx, |pane, _| pane.confirmation.is_none()));
        assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            unrelated_focus
        );
        cx.update(|window, app| window.close_dialog_by_id(unrelated, app));
        cx.run_until_parked();
        assert!(cx.update(|window, app| !window.has_active_dialog(app)));
        assert_dirty_library(cx, studio, albums, None);
        assert!(click_album_action(cx, "add-album").is_ok());

        // A real window-manager Close must not leave the independent Kit
        // confirmation above the shell's dirty-close prompt.
        assert!(!cx.simulate_close());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.close_review.is_some()));
        assert!(
            albums.read_with(cx, |pane, _| pane.confirmation.is_none()),
            "window close must cancel the active album review before presenting the dirty-close prompt"
        );
        assert_keep_editing_focus(cx, studio);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_dirty_library(cx, studio, albums, None);

        assert!(
            click_album_action(cx, "add-album").is_ok(),
            "reopen a dirty transition review"
        );
        cx.simulate_keystrokes("alt-4");
        cx.run_until_parked();
        assert!(albums.read_with(cx, |pane, _| pane.confirmation.is_none()));
        assert_dirty_library(cx, studio, albums, Some(Workspace::Photos));
        assert_keep_editing_focus(cx, studio);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_dirty_library(cx, studio, albums, None);
    }

    fn assert_dirty_library(
        cx: &mut VisualTestContext,
        studio: &Entity<StudioRoot>,
        albums: &Entity<AlbumsPane>,
        pending: Option<Workspace>,
    ) {
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Albums);
            assert_eq!(studio.pending_route, pending.map(StudioRoute::Workspace));
        });
        albums.read_with(cx, |pane, _| {
            assert!(pane.is_dirty());
            assert_eq!(pane.draft.name, "Ảnh sự kiện draft");
        });
    }

    fn assert_keep_editing_focus(cx: &mut VisualTestContext, studio: &Entity<StudioRoot>) {
        cx.update(|window, app| {
            assert!(
                studio.read(app).discard_keep_focus.is_focused(window),
                "Keep editing must have initial focus in the discard dialog"
            );
        });
    }

    fn focus_library_without_activation(cx: &mut VisualTestContext) -> Option<gpui::FocusHandle> {
        let library = cx.debug_bounds(ALBUM_TABS[0].2)?;
        let modifiers = gpui::Modifiers::none();
        let outside = gpui::point(px(2.), px(2.));
        // Stock tabs take focus at pointer-down. Release away from the tab so
        // the following navigation starts with focus but without activation.
        cx.simulate_mouse_move(library.center(), None, modifiers);
        cx.simulate_mouse_down(library.center(), gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_move(outside, Some(gpui::MouseButton::Left), modifiers);
        cx.simulate_mouse_up(outside, gpui::MouseButton::Left, modifiers);
        cx.update(|window, app| window.focused(app))
    }

    fn activate_album_tab(
        cx: &mut VisualTestContext,
        keystroke: gpui::Keystroke,
        studio: &Entity<StudioRoot>,
        albums: &Entity<AlbumsPane>,
    ) {
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        assert_dirty_library(cx, studio, albums, None);
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        assert_dirty_library(cx, studio, albums, Some(Workspace::AlbumStatus));
        assert_keep_editing_focus(cx, studio);
    }

    #[gpui::test]
    async fn clicked_sync_album_uses_only_the_exact_saved_title(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let result = check_sync_album_action(cx).await;
        assert!(result.is_ok(), "{result:?}");
    }

    pub(super) fn preview_test_runtime(
        albums: &[(&str, &str)],
    ) -> Result<(tempfile::TempDir, DesktopRuntime), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path().join("config.toml");
        save_config_doc(&config, &ConfigDocument::default())?;
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_path_buf(),
            config,
            tmp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::new()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        for &(name, uid) in albums {
            let draft = AlbumDraft {
                name: name.to_owned(),
                uids_text: uid.to_owned(),
                ..AlbumDraft::default()
            };
            runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
        }
        Ok((tmp, runtime))
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn first_saved_profile_reviews_binding_and_preview_without_starting_sync(
        cx: &mut TestAppContext,
    ) {
        use crate::desktop::gpui_ui::first_profile_fixture::{
            DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, PEER_SOURCE, REFUSED, SOURCE,
        };
        use crate::desktop::gpui_ui::{locale, preferences::Language};
        use std::sync::atomic::{AtomicBool, Ordering};
        use w2g_db::SyncDatabase;

        let _locale = locale::lock_component_locale_for_test();
        let (_home, mut runtime) = preview_test_runtime(&[(PEER, PEER_SOURCE)]).expect("seed peer");
        // The credential store stays empty: no accidental live client can authenticate.
        // The real Confirm still acquires both locks, reads that store and runs the
        // actual collection verifier and guarded database write over this backend.
        let remote = Arc::new(FirstProfileFixture::new());
        runtime.fixture_gphotos = Some(Arc::<FirstProfileFixture>::clone(&remote));
        runtime.fixture_cdn = Some(Arc::<FirstProfileFixture>::clone(&remote));
        let preview_remote = Arc::<FirstProfileFixture>::clone(&remote);
        runtime.fixture_first_page = Some(Arc::new(move |uid| preview_remote.first_page(uid)));
        let db = SyncDatabase::open(runtime.db_path()).expect("open disposable library");
        db.albums
            .set_album_id(PEER, PEER_DESTINATION)
            .expect("seed peer binding");
        let observed = runtime.clone();
        let sync_started = Arc::new(AtomicBool::new(false));
        let record_sync = Arc::clone(&sync_started);
        let (pane, studio, cx) = open_first_profile_journey(
            cx,
            runtime,
            Arc::new(move |_, _| {
                record_sync.store(true, Ordering::Relaxed);
                Err(BackendError::internal("preview must not dispatch sync"))
            }),
        )
        .expect("open the real Studio Library");
        enter_new_profile(&pane, cx, FIRST, SOURCE).expect("type the new local profile");
        assert!(db.albums.album_num_for_name(FIRST).unwrap().is_none());
        click_album_action(cx, "save-profile").expect("save the new local profile");
        let first_num = db
            .albums
            .album_num_for_name(FIRST)
            .unwrap()
            .expect("new saved profile");
        check_album_receipt(cx, Language::En, "Saved local album profile.");
        let saved = w2g_db::db_version_token(&db.db_path);
        let profiles = [(FIRST, SOURCE), (PEER, PEER_SOURCE)].map(|(name, uid)| {
            w2g_core::config_profiles::AlbumEntry::new(name, vec![uid.to_owned()])
        });
        assert_eq!(db.albums.list_configured_albums().unwrap(), profiles);
        assert!(db.albums.get_album_id(FIRST).unwrap().is_none());
        review_and_cancel_profile_preview(
            &pane,
            cx,
            FIRST,
            SOURCE,
            "No main binding saved · year slots are separate",
        )
        .expect("review the unbound saved profile");
        review_first_binding(&pane, cx, FIRST, first_num, DESTINATION)
            .expect("review the exact first binding");
        click_album_action(cx, "album-confirm-cancel").expect("cancel first binding");
        assert!(!pane.read_with(cx, |pane, _| pane.confirmation.is_some() || pane.writing));
        remote.assert_reads(&[]);
        check_album_receipt(cx, Language::En, "Saved local album profile.");
        assert!(db.albums.get_album_id(FIRST).unwrap().is_none());
        assert_eq!(w2g_db::db_version_token(&db.db_path), saved);
        assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
        assert!(!sync_started.load(Ordering::Relaxed));
        remote.assert_preview_reads(&[]);

        assert_rejected_first_bindings(&pane, cx, &remote, &db, first_num, &saved, &profiles)
            .expect("rejected binding checks");
        let bound = assert_accepted_first_binding(&pane, cx, &remote, &db, first_num, &saved)
            .expect("accepted binding checks");
        assert!(!sync_started.load(Ordering::Relaxed));
        assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
        let first_destination = format!("Saved primary destination (unverified) · {DESTINATION}");
        review_and_cancel_profile_preview(&pane, cx, FIRST, SOURCE, &first_destination)
            .expect("review the newly bound destination");
        select_profile_roster_row(&pane, cx, PEER).expect("select distinct peer");
        review_and_cancel_profile_preview(
            &pane,
            cx,
            PEER,
            PEER_SOURCE,
            "Saved primary destination (unverified) · peer-fixture-destination",
        )
        .expect("review the peer destination");
        select_profile_roster_row(&pane, cx, FIRST).expect("reselect first profile");
        remote.assert_preview_reads(&[]);
        review_profile_preview(cx, FIRST, SOURCE, &first_destination)
            .expect("review the exact first destination again after switching profiles");
        click_album_action(cx, "album-confirm").expect("start only the read-only preview");
        remote.assert_preview_reads(&[SOURCE]);
        assert!(pane.read_with(cx, |pane, _| matches!(&pane.notice, Some(Ok(AlbumReceipt::Preview { name, report })) if name == FIRST && report.new_ids == 2 && report.unknown == 1 && report.tracked_here == 0 && report.tracked_elsewhere == 0)));
        check_album_receipt(
            cx,
            Language::En,
            "“First synthetic profile” · Untracked: 2 · Tracked for this source: 0 · Tracked for another source: 0 · Entries without a photo ID: 1. Counts are per source, before screening.",
        );
        assert!(!sync_started.load(Ordering::Relaxed));
        assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
        assert_bound_profile_snapshot(&db, &profiles).expect("exact local profile bindings");
        assert_eq!(w2g_db::db_version_token(&db.db_path), bound);
        remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);

        // The separate core first-sync test exercises upload orchestration. Seed
        // the corresponding post-sync entries here so this same window exercises
        // the actual reviewed cleanup and recovery controls without a live sync.
        crate::desktop::gpui_ui::photos::run_first_profile_cleanup(&studio, cx, &remote, &db)
            .expect("first profile cleanup and recovery journey");
        assert!(!sync_started.load(Ordering::Relaxed));
        let app = observed.app_state_sync();
        assert_eq!(app.activity_jobs().count(), 0);
        assert!(app.last_outcome.is_none());
        remote.assert_preview_reads(&[SOURCE]);
        remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);
        assert_bound_profile_snapshot(&db, &profiles).expect("exact local profile bindings");
    }

    #[cfg(debug_assertions)]
    fn assert_bound_profile_snapshot(
        db: &w2g_db::SyncDatabase,
        profiles: &[w2g_core::config_profiles::AlbumEntry],
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::desktop::gpui_ui::first_profile_fixture::{
            DESTINATION, FIRST, PEER, PEER_DESTINATION,
        };
        use crate::desktop::gpui_ui::photos::require_equal;

        require_equal(
            &db.albums.get_album_id(FIRST)?.as_deref(),
            &Some(DESTINATION),
        )?;
        require_equal(
            &db.albums.get_album_id(PEER)?.as_deref(),
            &Some(PEER_DESTINATION),
        )?;
        require_equal(db.albums.list_configured_albums()?.as_slice(), profiles)?;
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn assert_rejected_first_bindings(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        remote: &FirstProfileFixture,
        db: &w2g_db::SyncDatabase,
        first_num: u32,
        saved: &str,
        profiles: &[w2g_core::config_profiles::AlbumEntry],
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::desktop::gpui_ui::first_profile_fixture::{
            DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, REFUSED,
        };
        use crate::desktop::gpui_ui::photos::{require, require_equal};
        use crate::desktop::gpui_ui::preferences::Language;

        review_first_binding(pane, cx, FIRST, first_num, DESTINATION)?;
        let raw_tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .ok_or("capture Bind review a11y tree")?;
        let parsed_tree: serde_json::Value = serde_json::from_str(&raw_tree)?;
        let destination_exposes_a11y = parsed_tree["nodes"].as_object().is_some_and(|nodes| {
            nodes.values().any(|node| {
                node["aria"]["label"].as_str() == Some("Google Photos album ID")
                    || node["aria"]["on_action"].as_array().is_some_and(|actions| {
                        actions.iter().any(|item| item.as_str() == Some("SetValue"))
                    })
            })
        });
        require(
            !destination_exposes_a11y,
            "background destination input exposes no a11y node or SetValue while Bind modal is open",
        )?;
        cx.simulate_input(MALFORMED);
        cx.run_until_parked();
        require_equal(
            pane.read_with(cx, |pane, app| {
                pane.destination.read(app).value().to_string()
            })
            .as_str(),
            DESTINATION,
        )?;
        require(
            pane.read_with(cx, |pane, _| pane.confirmation.is_some()),
            "blocked background edit leaves the open review dialog intact",
        )?;
        click_album_action(cx, "album-confirm-cancel")?;
        require(
            pane.read_with(cx, |pane, _| pane.confirmation.is_none()),
            "cancelling the review closes the dialog",
        )?;
        require(
            cx.debug_bounds("album-confirm").is_none(),
            "cancelled review can no longer be confirmed",
        )?;
        remote.assert_reads(&[]);
        require_equal(w2g_db::db_version_token(&db.db_path).as_str(), saved)?;

        // Use the real review and Confirm for every negative control. A valid,
        // readable but already-owned destination must still be rejected locally.
        for (id, reason, reads) in [
            (
                "https://example.invalid/fixture",
                "Paste the album ID only, without the Google Photos URL.",
                &[][..],
            ),
            (REFUSED, "Fixture album is not readable", &[REFUSED][..]),
            (
                MALFORMED,
                "Google Photos did not return album data for this ID",
                &[REFUSED, MALFORMED][..],
            ),
            (
                PEER_DESTINATION,
                "Choose a distinct, unused Google Photos album ID.",
                &[REFUSED, MALFORMED, PEER_DESTINATION][..],
            ),
        ] {
            review_first_binding(pane, cx, FIRST, first_num, id)?;
            click_album_action(cx, "album-confirm")?;
            let problem = pane
                .read_with(cx, |pane, _| match &pane.notice {
                    Some(Err(AlbumProblem::Verbatim(error)))
                        if !pane.writing && pane.confirmation.is_none() =>
                    {
                        Some(error.clone())
                    }
                    _ => None,
                })
                .ok_or("rejected Confirm must settle with an error")?;
            require(
                problem.contains(reason),
                &format!("expected error for {id}: {reason}, got {problem}"),
            )?;
            check_album_receipt(cx, Language::En, &problem);
            remote.assert_reads(reads);
            require(
                db.albums.get_album_id(FIRST)?.is_none(),
                "rejected Confirm must leave profile unbound",
            )?;
            require_equal(
                &db.albums.get_album_id(PEER)?.as_deref(),
                &Some(PEER_DESTINATION),
            )?;
            require_equal(db.albums.list_configured_albums()?.as_slice(), profiles)?;
            require_equal(w2g_db::db_version_token(&db.db_path).as_str(), saved)?;
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn assert_accepted_first_binding(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        remote: &FirstProfileFixture,
        db: &w2g_db::SyncDatabase,
        first_num: u32,
        saved: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        use crate::desktop::gpui_ui::first_profile_fixture::{
            DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, REFUSED,
        };
        use crate::desktop::gpui_ui::photos::{require, require_equal};
        use crate::desktop::gpui_ui::preferences::Language;

        review_first_binding(pane, cx, FIRST, first_num, DESTINATION)?;
        click_album_action(cx, "album-confirm")?;
        remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);
        remote.assert_binding_exhausted();
        require(
            !pane.read_with(cx, |pane, _| pane.writing || pane.confirmation.is_some()),
            "accepted Confirm settled and review closed",
        )?;
        require(
            pane.read_with(cx, |pane, app| {
                pane.destination.read(app).value().is_empty()
            }),
            "accepted Confirm clears destination input",
        )?;
        require_equal(
            &db.albums.get_album_id(FIRST)?.as_deref(),
            &Some(DESTINATION),
        )?;
        require_equal(
            &db.albums.get_album_id(PEER)?.as_deref(),
            &Some(PEER_DESTINATION),
        )?;
        check_album_receipt(
            cx,
            Language::Vi,
            "Đã lưu đích chính. Xem trước khi tải lên.",
        );
        check_album_receipt(
            cx,
            Language::En,
            "Primary destination saved. Preview before uploading.",
        );
        let bound = w2g_db::db_version_token(&db.db_path);
        require(bound != saved, "Confirm must persist a real local binding")?;
        Ok(bound)
    }

    #[cfg(debug_assertions)]
    fn open_first_profile_journey(
        cx: &mut TestAppContext,
        runtime: DesktopRuntime,
        start_sync: StartScopedSync,
    ) -> Result<
        (
            Entity<AlbumsPane>,
            Entity<StudioRoot>,
            &mut VisualTestContext,
        ),
        String,
    > {
        use crate::desktop::gpui_ui::{
            preferences::{Language, Style},
            theme,
        };

        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(gpui::size(px(1440.), px(1200.)));
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .ok_or("Kit hosts Studio")?;
        cx.simulate_keystrokes("5");
        cx.run_until_parked();
        let pane = studio
            .read_with(cx, |studio, _| studio.albums.clone())
            .ok_or("open Library pane")?;
        pane.update(cx, |pane, _| pane.start_sync = start_sync);
        Ok((pane, studio, cx))
    }

    #[cfg(debug_assertions)]
    fn enter_new_profile(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        click_album_action(cx, "add-album")?;
        if !pane.read_with(cx, |pane, _| pane.creating) {
            return Err("New did not open a draft profile".to_owned());
        }
        for (field, value) in [(Field::Name, name), (Field::Uids, source)] {
            let focus = pane.read_with(cx, |pane, app| {
                pane.fields[field as usize].read(app).focus_handle(app)
            });
            cx.update(|window, app| focus.focus(window, app));
            cx.simulate_input(value);
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn type_binding_id(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        value: &str,
    ) -> Result<(), String> {
        let scroll = pane.read_with(cx, |pane, _| pane.stage_scroll.clone());
        scroll.set_offset(gpui::point(px(0.), -scroll.max_offset().y));
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
        });
        let focus = pane.read_with(cx, |pane, app| pane.destination.read(app).focus_handle(app));
        cx.update(|window, app| focus.focus(window, app));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input(value);
        cx.run_until_parked();
        if !pane.read_with(cx, |pane, app| pane.destination.read(app).value() == value) {
            return Err("destination input did not accept the typed ID".to_owned());
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn press_album_key(cx: &mut VisualTestContext, key: &'static str) -> Result<(), String> {
        let keystroke = gpui::Keystroke::parse(key).map_err(|err| err.to_string())?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn review_first_binding(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        name: &str,
        number: u32,
        value: &str,
    ) -> Result<(), String> {
        type_binding_id(pane, cx, value)?;
        // Follow the real destination field's next tab stop, as in the refresh regression.
        cx.simulate_keystrokes("tab");
        press_album_key(cx, "enter")?;
        let exact = pane.read_with(cx, |pane, _| {
            matches!(&pane.confirmation, Some(Confirmation::Bind { name: reviewed_name, album_num, destination, .. }) if reviewed_name == name && *album_num == number && destination == value)
        });
        let label = profile_dialog_label(cx)?;
        let expected = format!(
            "Check access to Google Photos album “{value}” and save it as the primary destination for “{name}”? This will not upload photos."
        );
        if !exact || label != expected {
            return Err(format!("expected {expected}, observed {label}"));
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn profile_dialog_label(cx: &mut VisualTestContext) -> Result<String, String> {
        fn detail<'a>(
            nodes: &'a serde_json::Map<String, serde_json::Value>,
            node: &serde_json::Value,
        ) -> Option<&'a str> {
            node["children"].as_array()?.iter().find_map(|id| {
                let child = nodes.get(id.as_str()?)?;
                if child["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("album-review-detail"))
                {
                    child["aria"]["value"].as_str()
                } else {
                    detail(nodes, child)
                }
            })
        }
        let text = cx
            .update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .ok_or("capture profile review")?;
        let tree: serde_json::Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
        let nodes = tree["nodes"]
            .as_object()
            .ok_or("no accessible review tree")?;
        let mut dialogs = nodes
            .values()
            .filter(|node| node["aria"]["role"] == "Dialog");
        let dialog = dialogs.next().ok_or("profile review missing")?;
        if dialogs.next().is_some() {
            return Err("ambiguous profile review".into());
        }
        detail(nodes, dialog)
            .map(str::to_owned)
            .ok_or_else(|| "exact scoped profile review detail missing".to_owned())
    }

    #[cfg(debug_assertions)]
    fn review_and_cancel_profile_preview(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        name: &str,
        source: &str,
        destination: &str,
    ) -> Result<(), String> {
        review_profile_preview(cx, name, source, destination)?;
        click_album_action(cx, "album-confirm-cancel")?;
        if pane.read_with(cx, |pane, _| {
            pane.confirmation.is_some() || pane.preview_cancel.is_some() || pane.writing
        }) {
            return Err("Cancel did not close the read-only review".to_owned());
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn review_profile_preview(
        cx: &mut VisualTestContext,
        name: &str,
        source: &str,
        destination: &str,
    ) -> Result<(), String> {
        click_album_action(cx, "preview-selected-album")?;
        let label = profile_dialog_label(cx)?;
        let expected = format!(
            "Preview “{name}” · Weibo UID {source} · {destination}. Read the first wall page for each saved source. No library changes, uploads or Google Photos access checks."
        );
        if label != expected {
            return Err(format!("expected {expected}, observed {label}"));
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn select_profile_roster_row(
        pane: &Entity<AlbumsPane>,
        cx: &mut VisualTestContext,
        name: &str,
    ) -> Result<(), String> {
        let index = pane
            .read_with(cx, |pane, _| {
                pane.albums.iter().position(|entry| entry.name == name)
            })
            .ok_or("profile missing from roster")?;
        let selector = match index {
            0 => "album-roster-row-0",
            1 => "album-roster-row-1",
            _ => return Err("expected exactly two fixture profiles".to_owned()),
        };
        click_album_action(cx, selector)?;
        if !pane.read_with(cx, |pane, _| pane.selected.as_deref() == Some(name)) {
            return Err(format!("profile {name} was not selected"));
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn profile_journey_has_no_photo_work(
        db: &w2g_db::SyncDatabase,
        runtime: &DesktopRuntime,
    ) -> Result<bool, w2g_db::DbError> {
        let page = w2g_db::ReadOnlyDb::open(&db.db_path)?
            .query_photos(&w2g_db::queries::PhotoFilterParams::default())?;
        let app = runtime.app_state_sync();
        Ok(page.total == 0
            && db.discovery.count_pending_photos(None)? == 0
            && db.runs.get_recent_runs(1)?.is_empty()
            && app.activity_jobs().count() == 0
            && app.last_outcome.is_none())
    }

    #[cfg(debug_assertions)]
    fn check_plan_source_label(
        cx: &mut VisualTestContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (tree, expected) = cx.update(|window, app| {
            let _palette = paint_scope(app);
            window.refresh();
            window.draw(app).clear(app);
            let expected = [
                message("Source UIDs: {}", &[&"123456"]),
                tr("No saved destination.").to_owned(),
                message("Excluded Weibo UIDs: {}", &[&"123457, 123458"]),
            ];
            (window.debug_a11y_tree_json(), expected)
        });
        let tree: serde_json::Value =
            serde_json::from_str(&tree.ok_or("inspector did not render its accessible labels")?)?;
        let nodes = tree["nodes"]
            .as_object()
            .ok_or("inspector has no accessible tree")?;
        let mut dialogs = nodes
            .values()
            .filter(|node| node["aria"]["role"] == "Dialog");
        let dialog = dialogs.next().ok_or("inspector dialog missing")?;
        if dialogs.next().is_some() {
            return Err("unexpected additional dialog".into());
        }
        let mut stack = vec![dialog];
        let mut labels = Vec::new();
        while let Some(node) = stack.pop() {
            if let Some(value) = node["aria"]["value"].as_str() {
                labels.push(value);
            }
            if let Some(children) = node["children"].as_array() {
                stack.extend(children.iter().filter_map(|id| nodes.get(id.as_str()?)));
            }
        }
        if expected
            .iter()
            .all(|value| labels.contains(&value.as_str()))
        {
            Ok(())
        } else {
            Err(format!("inspector expected {expected:?}; observed {labels:?}").into())
        }
    }

    async fn check_sync_album_action(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, runtime) = preview_test_runtime(&[
            ("Ảnh", "123456"),
            ("Archive", "123457"),
            ("Ảnh,Archive", "123458"),
        ])?;
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&received);
        let fake_runtime = runtime.clone();
        let fake: StartScopedSync = Arc::new(move |req, sources| {
            assert_eq!(sources, ["123456"]);
            let albums = fake_runtime
                .get_config_sync()
                .albums
                .into_iter()
                .map(|album| (album.name, album.uids))
                .collect::<Vec<_>>();
            let outcome = w2g_core::config::resolve_albums(
                &albums,
                req.album.as_deref(),
                req.uids.as_deref(),
            )
            .map_err(|error| BackendError::internal(error.to_string()))?;
            w2g_core::lock_mutex(&seen).push((req, outcome));
            Ok(())
        });
        let previews = Arc::new(std::sync::Mutex::new(Vec::new()));
        let reads = Arc::clone(&previews);
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            let mut pane = AlbumsPane::with_sync_starter(runtime, fake, window, cx);
                            pane.preview = Arc::new(move |name, sources, _, cx| {
                                w2g_core::lock_mutex(&reads).push((name, sources));
                                cx.background_spawn(async {
                                    Ok(AlbumPreview {
                                        new_ids: 3,
                                        ..AlbumPreview::default()
                                    })
                                })
                            });
                            pane
                        })
                    })
                })
            })
            .await?;
        let window = TestAlbumWindow(window);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        // GPUI builds the accessibility tree only after a client activates it.
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Ảnh,Archive".to_owned(), window, cx);
        })?;
        click_album_action(&mut cx, "inspect-album-plan")?;
        assert!(
            cx.debug_bounds("sync-plan-content").is_none(),
            "CSV title cannot widen a plan"
        );
        click_album_action(&mut cx, "preview-selected-album")?;
        click_album_action(&mut cx, "sync-selected-album")?;
        assert_eq!(
            w2g_core::lock_mutex(&received).as_slice(),
            &[],
            "an ambiguous title must not dispatch"
        );
        assert!(window.read_with(&cx, |pane, _| matches!(pane.notice, Some(Err(_))))?);

        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Ảnh".to_owned(), window, cx);
            pane.set_field(Field::Name, "Archive", window, cx);
        })?;
        click_album_action(&mut cx, "inspect-album-plan")?;
        assert!(cx.debug_bounds("sync-plan-content").is_some());
        #[cfg(debug_assertions)]
        check_plan_source_label(&mut cx)?;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("sync-plan-content").is_none());
        exercise_preview_review_cancel(window, &mut cx)?;
        assert!(w2g_core::lock_mutex(&received).is_empty());
        assert!(w2g_core::lock_mutex(&previews).is_empty());
        click_album_action(&mut cx, "preview-selected-album")?;
        click_album_action(&mut cx, "album-confirm")?;
        assert_eq!(
            w2g_core::lock_mutex(&previews).as_slice(),
            &[("Ảnh".to_owned(), vec!["123456".to_owned()])]
        );
        assert!(
            w2g_core::lock_mutex(&received).is_empty(),
            "preview must not dispatch sync"
        );
        assert!(window.read_with(&cx, |pane, _| matches!(&pane.notice, Some(Ok(AlbumReceipt::Preview { name, report })) if name == "Ảnh" && report.new_ids == 3))?);
        click_album_action(&mut cx, "sync-selected-album")?;
        let seen = w2g_core::lock_mutex(&received);
        assert_eq!(
            seen.as_slice(),
            &[(
                SyncStartReq {
                    album: Some("Ảnh".to_owned()),
                    dry_run: false,
                    uids: None,
                    wall_pages: None
                },
                vec![("Ảnh".to_owned(), vec!["123456".to_owned()])],
            )]
        );
        Ok(())
    }

    fn press_keyboard_key(
        cx: &mut VisualTestContext,
        key: &'static str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let keystroke = gpui::Keystroke::parse(key)?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        Ok(())
    }

    fn exercise_preview_review_cancel(
        window: TestAlbumWindow,
        cx: &mut VisualTestContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        cx.run_until_parked();
        window.update(cx, |pane, window, cx| {
            window.activate_window();
            pane.preview_focus.focus(window, cx);
        })?;
        cx.run_until_parked();
        for dismissal in ["escape", "enter"] {
            // The second Enter reopens the review using only the restored focus.
            press_keyboard_key(cx, "enter")?;
            let reviewing = window.update(cx, |pane, window, _| {
                matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
                    && pane.cancel_focus.is_focused(window)
            })?;
            if !reviewing {
                return Err("Preview review did not open with Cancel focused".into());
            }
            if dismissal == "escape" {
                cx.simulate_keystrokes(dismissal);
                cx.run_until_parked();
            } else {
                press_keyboard_key(cx, dismissal)?;
            }
            let restored = window.update(cx, |pane, window, _| {
                pane.confirmation.is_none() && pane.preview_focus.is_focused(window)
            })?;
            if !restored {
                return Err(format!("{dismissal} did not restore focus to Preview sync").into());
            }
        }

        // A configuration error can arrive while the review is open. The old
        // opener then becomes disabled and must not get focus.
        press_keyboard_key(cx, "enter")?;
        let reviewing = window.update(cx, |pane, window, cx| {
            let reviewing = matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
                && pane.cancel_focus.is_focused(window);
            pane.config_error = Some("Offline fixture configuration error".to_owned());
            cx.notify();
            reviewing
        })?;
        if !reviewing {
            return Err("Preview review did not open before the configuration changed".into());
        }
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let fell_back = window.update(cx, |pane, window, cx| {
            let fell_back = pane.confirmation.is_none()
                && pane.pane_focus.is_focused(window)
                && !pane.preview_focus.is_focused(window);
            pane.config_error = None;
            cx.notify();
            fell_back
        })?;
        if fell_back {
            Ok(())
        } else {
            Err("Cancel did not fall back to the Albums pane with disabled Preview sync".into())
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    async fn long_preview_scope_scrolls_without_hiding_confirmation(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        // Valid, disposable numeric UID list long enough to exceed even the
        // wide dialog. Never confirm this read-only provider review.
        let sources = (100_000..100_500)
            .map(|uid| uid.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let (_home, runtime) =
            preview_test_runtime(&[("Synthetic profile", &sources)]).expect("fixture profile");
        let (window, mut cx, _) = focus_remove_profile(runtime, cx).await.expect("mount");
        cx.simulate_accessibility_activation();
        for (width, height) in [(960., 560.), (1400., 900.)] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.run_until_parked();
            assert!(click_album_action(&mut cx, "preview-selected-album").is_ok());
            let expected = window
                .read_with(&cx, |pane, app| {
                    let _palette = paint_scope(app);
                    pane.review_detail(pane.confirmation.as_ref().expect("preview"))
                })
                .expect("read review");
            assert!(expected.contains(&sources));
            let actual = profile_dialog_label(&mut cx).expect("exact scoped review detail");
            assert!(
                actual == expected,
                "the complete accessible scope must match"
            );
            let detail = cx.debug_bounds("album-review-detail").expect("review body");
            let cancel = cx.debug_bounds("album-confirm-cancel").expect("Cancel");
            let confirm = cx.debug_bounds("album-confirm").expect("Confirm");
            assert!(detail.size.height > px(height) / 2.);
            assert!(cancel.origin.y >= px(0.) && cancel.bottom() <= px(height));
            assert!(confirm.origin.y >= px(0.) && confirm.bottom() <= px(height));
            // Wheel input on the visible top of the body must reveal later
            // scope text without moving either confirmation action.
            cx.simulate_event(gpui::ScrollEvent {
                position: gpui::point(detail.center().x, detail.origin.y + px(10.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-500.))),
                modifiers: gpui::Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            cx.run_until_parked();
            let scrolled = cx
                .debug_bounds("album-review-detail")
                .expect("scrolled body");
            assert!(
                scrolled.origin.y < detail.origin.y,
                "the full scope must scroll"
            );
            assert_eq!(cx.debug_bounds("album-confirm-cancel"), Some(cancel));
            assert_eq!(cx.debug_bounds("album-confirm"), Some(confirm));
            assert!(
                window
                    .update(&mut cx, |pane, window, _| pane
                        .cancel_focus
                        .is_focused(window))
                    .expect("Cancel focus")
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(
                window
                    .read_with(&cx, |pane, _| pane.confirmation.is_none())
                    .expect("dismissal")
            );
        }
    }

    #[gpui::test]
    async fn remove_profile_review_preserves_keyboard_focus_and_exact_scope(
        cx: &mut TestAppContext,
    ) {
        let result = check_remove_profile_review(cx).await;
        assert!(result.is_ok(), "{result:?}");
    }

    async fn check_remove_profile_review(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        cx.update(gpui_component::init);
        let (_tmp, runtime) = preview_test_runtime(&[
            ("Synthetic profile", "123456"),
            ("Synthetic replacement", "123457"),
        ])?;
        let before = runtime.get_config_sync();
        let observed = runtime.clone();
        let (window, mut cx, opener) = focus_remove_profile(runtime, cx).await?;
        assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_none())?);

        for dismissal in ["escape", "enter"] {
            // Reopen using only the focus restored by the first cancellation.
            press_keyboard_key(&mut cx, "enter")?;
            let (reviewing, cancel_focused) = window.update(&mut cx, |pane, window, _| {
                (
                    matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic profile"),
                    pane.cancel_focus.is_focused(window),
                )
            })?;
            assert!(reviewing, "Enter must review the exact selected profile");
            assert!(cancel_focused, "Remove profile review must focus Cancel");
            if dismissal == "escape" {
                cx.simulate_keystrokes(dismissal);
                cx.run_until_parked();
            } else {
                press_keyboard_key(&mut cx, dismissal)?;
            }
            assert!(
                window.update(&mut cx, |pane, window, _| {
                    pane.confirmation.is_none() && opener.is_focused(window)
                })?,
                "{dismissal} must return focus to Remove local profile"
            );
            assert_eq!(observed.get_config_sync(), before);
        }

        // An open preview review must not be replaced by the disabled Remove control.
        window.update(&mut cx, |pane, window, cx| {
            pane.preview_focus.focus(window, cx);
        })?;
        cx.run_until_parked();
        press_keyboard_key(&mut cx, "enter")?;
        assert!(window.update(&mut cx, |pane, window, _| {
            matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
                && pane.cancel_focus.is_focused(window)
                && !opener.is_rendered(window)
        })?);
        click_album_action(&mut cx, "remove-profile")?;
        assert!(window.read_with(&cx, |pane, _| {
            matches!(pane.confirmation, Some(Confirmation::Preview { .. }))
        })?);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(window.read_with(&cx, |pane, _| pane.confirmation.is_none())?);
        cx.update(|window, cx| opener.focus(window, cx));
        cx.run_until_parked();

        // An abandoned rendered confirmation must not resolve a replacement review.
        press_keyboard_key(&mut cx, "enter")?;
        let abandoned = window.read_with(&cx, |pane, _| {
            assert!(matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic profile"));
            pane.confirmation.as_ref().map(Confirmation::review_id)
        })?.ok_or("remove review has no identity")?;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Synthetic replacement".to_owned(), window, cx);
        })?;
        cx.run_until_parked();
        click_album_action(&mut cx, "remove-profile")?;
        window.update(&mut cx, |pane, window, cx| {
            assert!(matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic replacement"));
            assert!(pane.cancel_focus.is_focused(window));
            pane.answer_rendered(abandoned, true, window, cx);
        })?;
        cx.run_until_parked();
        assert_eq!(
            observed.get_config_sync(),
            before,
            "stale Confirm cannot remove either profile"
        );
        assert!(window.read_with(&cx, |pane, _| {
            matches!(&pane.confirmation, Some(Confirmation::Remove { name, .. }) if name == "Synthetic replacement")
        })?);

        // The modal blocks an underlying tab click. A genuine external
        // stage change must still invalidate the exact review.
        click_album_action(&mut cx, "album-stage-0")?;
        assert!(window.read_with(&cx, |pane, _| {
            pane.stage == Stage::Profile && pane.confirmation.is_some()
        })?);
        window.update(&mut cx, |pane, window, cx| {
            pane.change_stage(Stage::Covers, window, cx);
        })?;
        cx.run_until_parked();
        assert!(window.update(&mut cx, |pane, window, _| {
            pane.stage == Stage::Covers
                && pane.confirmation.is_none()
                && pane.pane_focus.is_focused(window)
        })?);
        click_album_action(&mut cx, "album-stage-1")?;
        click_album_action(&mut cx, "remove-profile")?;

        // When an asynchronous write disables the opener, Escape must not focus it.
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            assert!(pane.cancel_focus.is_focused(window));
            pane.set_writing(true, cx);
        })?;
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(window.update(&mut cx, |pane, window, _| {
            pane.confirmation.is_none()
                && pane.pane_focus.is_focused(window)
                && !opener.is_focused(window)
        })?);
        assert_eq!(observed.get_config_sync(), before);

        // A fresh, explicitly accepted review still removes only the named synthetic profile.
        window.update(&mut cx, |pane, _, cx| pane.set_writing(false, cx))?;
        click_album_action(&mut cx, "remove-profile")?;
        click_album_action(&mut cx, "album-confirm")?;
        let expected = before
            .albums
            .into_iter()
            .filter(|album| album.name == "Synthetic profile")
            .collect::<Vec<_>>();
        assert_eq!(observed.get_config_sync().albums, expected);
        Ok(())
    }

    async fn focus_remove_profile(
        runtime: DesktopRuntime,
        cx: &mut TestAppContext,
    ) -> Result<(TestAlbumWindow, VisualTestContext, gpui::FocusHandle), Box<dyn std::error::Error>>
    {
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            AlbumsPane::new(runtime, window, cx)
                        })
                    })
                })
            })
            .await?;
        let window = TestAlbumWindow(window);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Synthetic profile".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            window.activate_window();
            cx.notify();
        })?;
        cx.run_until_parked();

        // Reach the real footer control by keyboard focus; Kit buttons do not focus on mouse down.
        let _bounds = cx
            .debug_bounds("remove-profile")
            .ok_or("Remove local profile is not rendered")?;
        let opener = window.read_with(&cx, |pane, _| pane.remove_focus.clone())?;
        for _ in 0..48 {
            if cx.update(|window, _| opener.is_focused(window)) {
                break;
            }
            cx.update(Window::focus_next);
            cx.run_until_parked();
        }
        if !cx.update(|window, _| opener.is_focused(window)) {
            return Err("Remove local profile did not receive keyboard focus".into());
        }
        Ok((window, cx, opener))
    }

    #[gpui::test]
    async fn cancelling_pending_preview_discards_late_counts(cx: &mut TestAppContext) {
        let result = check_cancel_pending_preview(cx).await;
        assert!(result.is_ok(), "{result:?}");
    }

    async fn check_cancel_pending_preview(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicBool, Ordering};

        cx.update(gpui_component::init);
        let (_tmp, runtime) = preview_test_runtime(&[("Fixture", "123456")])?;
        let (release, wait) = async_channel::bounded(1);
        let (finished, completion) = async_channel::bounded(1);
        let sync_started = Arc::new(AtomicBool::new(false));
        let record_sync = Arc::clone(&sync_started);
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            let mut pane = AlbumsPane::with_sync_starter(
                                runtime,
                                Arc::new(move |_, _| {
                                    record_sync.store(true, Ordering::Relaxed);
                                    Err(BackendError::internal("preview must not dispatch sync"))
                                }),
                                window,
                                cx,
                            );
                            pane.preview = Arc::new(move |_, _, stop, cx| {
                                let wait = wait.clone();
                                let finished = finished.clone();
                                cx.background_spawn(async move {
                                    wait.recv().await.map_err(|e| {
                                        BackendError::internal(format!(
                                            "release synthetic first page: {e}"
                                        ))
                                    })?;
                                    finished.try_send(stop.is_set()).map_err(|e| {
                                        BackendError::internal(format!(
                                            "record preview cancellation: {e}"
                                        ))
                                    })?;
                                    Ok(AlbumPreview {
                                        new_ids: 3,
                                        ..AlbumPreview::default()
                                    })
                                })
                            });
                            pane
                        })
                    })
                })
            })
            .await?;
        let window = TestAlbumWindow(window);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Fixture".to_owned(), window, cx);
            pane.notice = Some(Ok(AlbumReceipt::Label("Saved local album profile.")));
        })?;
        click_album_action(&mut cx, "preview-selected-album")?;
        click_album_action(&mut cx, "album-confirm")?;
        assert!(window.read_with(&cx, |pane, _| pane.notice.is_none())?);
        assert!(completion.is_empty());
        click_album_action(&mut cx, "cancel-album-preview")?;
        release.try_send(())?;
        cx.run_until_parked();
        assert!(completion.try_recv()?);
        assert!(cx.debug_bounds("cancel-album-preview").is_none());
        assert_eq!(
            window.read_with(&cx, |pane, _| pane.notice.clone())?,
            Some(Ok(AlbumReceipt::Label("Preview cancelled."))),
        );
        assert!(cx.debug_bounds("preview-selected-album").is_some());
        assert!(
            !sync_started.load(Ordering::Relaxed),
            "preview must not dispatch sync"
        );
        Ok(())
    }

    fn click_album_action(
        cx: &mut VisualTestContext,
        selector: &'static str,
    ) -> Result<(), String> {
        cx.run_until_parked();
        let target = cx
            .debug_bounds(selector)
            .ok_or_else(|| format!("{selector} was not rendered"))?;
        cx.simulate_click(target.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn check_album_receipt(
        cx: &mut VisualTestContext,
        language: crate::desktop::gpui_ui::preferences::Language,
        expected: &str,
    ) {
        use crate::desktop::gpui_ui::{preferences::Style, theme};
        let rendered: Result<bool, &str> = cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
            window.refresh();
            window.draw(app).clear(app);
            let tree = window
                .debug_a11y_tree_json()
                .ok_or("profile was not rendered")?;
            let tree: serde_json::Value =
                serde_json::from_str(&tree).map_err(|_parse_error| "invalid tree")?;
            let nodes = tree["nodes"].as_object().ok_or("missing nodes")?;
            Ok(nodes
                .values()
                .any(|node| node["aria"]["role"] == "Status" && node["aria"]["label"] == expected))
        });
        assert_eq!(rendered, Ok(true), "missing rendered receipt: {expected}");
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn draft_validation_receipt_relabels_without_saving_again(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::preferences::{Language, Style};
        use crate::desktop::gpui_ui::theme;

        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("Existing", "123456")]).expect("offline fixture");
        let (albums, cx) = add_album_view(cx, |window, app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            theme::update(app, style, window.appearance());
            AlbumsPane::new(runtime, window, app)
        })
        .expect("mount Kit Albums fixture");
        cx.simulate_resize(gpui::size(px(1280.), px(1200.)));
        cx.simulate_accessibility_activation();
        click_album_action(cx, "add-album").expect("new profile");
        click_album_action(cx, "save-profile").expect("validate blank name");
        check_album_receipt(cx, Language::En, "Album name must not be empty.");
        check_album_receipt(cx, Language::Vi, "Tên album không được để trống.");

        albums.update_in(cx, |pane, window, cx| {
            pane.set_field(Field::Name, "Ảnh {} Mới", window, cx);
            pane.set_field(Field::Uids, "654321", window, cx);
            pane.set_field(Field::Aspects, "{}:x", window, cx);
        });
        click_album_action(cx, "save-profile").expect("validate invalid aspect ratio");
        let cause = w2g_core::config_profiles::parse_aspect_ratio_item("{}:x").unwrap_err();
        check_album_receipt(
            cx,
            Language::Vi,
            &format!("Tỷ lệ khung hình '{{}}:x' của album 'Ảnh {{}} Mới' không hợp lệ: {cause}."),
        );
        check_album_receipt(
            cx,
            Language::En,
            &format!("Invalid aspect ratio '{{}}:x' for album 'Ảnh {{}} Mới': {cause}."),
        );
        assert!(albums.read_with(cx, |pane, _| pane.creating && !pane.writing));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn saved_album_and_raw_command_failures_survive_language_changes(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::preferences::Language;

        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("Existing", "123456")]).expect("offline fixture");
        let (albums, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
            .expect("mount Kit Albums fixture");
        cx.simulate_resize(gpui::size(px(1280.), px(1200.)));
        cx.simulate_accessibility_activation();
        click_album_action(cx, "add-album").expect("new profile");
        albums.update_in(cx, |pane, window, cx| {
            pane.set_field(Field::Name, "Ảnh {} Mới", window, cx);
            pane.set_field(Field::Uids, "654321", window, cx);
        });
        click_album_action(cx, "save-profile").expect("save the valid local profile");
        check_album_receipt(cx, Language::En, "Saved local album profile.");
        check_album_receipt(cx, Language::Vi, "Đã lưu hồ sơ album trên máy.");

        albums.update(cx, |pane, _| {
            pane.preview = Arc::new(|_, _, _, cx| {
                cx.background_spawn(async {
                    Ok(AlbumPreview {
                        new_ids: 2,
                        unknown: 1,
                        ..AlbumPreview::default()
                    })
                })
            });
        });
        click_album_action(cx, "preview-selected-album").expect("review the saved profile");
        click_album_action(cx, "album-confirm").expect("inventory once");
        check_album_receipt(
            cx,
            Language::En,
            "“Ảnh {} Mới” · Untracked: 2 · Tracked for this source: 0 · Tracked for another source: 0 · Entries without a photo ID: 1. Counts are per source, before screening.",
        );
        check_album_receipt(
            cx,
            Language::Vi,
            "“Ảnh {} Mới” · Chưa ghi nhận: 2 · Đã ghi nhận ở nguồn này: 0 · Đã ghi nhận ở nguồn khác: 0 · Mục không có ID ảnh: 1. Số lượng được tính riêng theo nguồn, trước khi sàng lọc.",
        );

        albums.update(cx, |pane, _| {
            // A raw diagnostic could have exactly the same bytes as an app-owned receipt.
            pane.preview = Arc::new(|_, _, _, cx| {
                cx.background_spawn(async { Err(BackendError::internal("Preview cancelled.")) })
            });
            pane.start_sync =
                Arc::new(|_, _| Err(BackendError::unavailable("Saved local album profile.")));
        });
        click_album_action(cx, "preview-selected-album").expect("review saved profile");
        click_album_action(cx, "album-confirm").expect("preview starts once");
        check_album_receipt(cx, Language::Vi, "Preview cancelled.");
        check_album_receipt(cx, Language::En, "Preview cancelled.");
        click_album_action(cx, "sync-selected-album").expect("request scoped sync once");
        check_album_receipt(cx, Language::Vi, "Saved local album profile.");
        check_album_receipt(cx, Language::En, "Saved local album profile.");
    }

    #[gpui::test]
    async fn clicked_new_preserves_bound_profile_on_title_conflict(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let result = check_new_title_conflict(cx).await;
        assert!(result.is_ok(), "{result:?}");
    }

    async fn check_new_title_conflict(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let cfg = tmp.path().join("config.toml");
        let path = tmp.path().join("state.sqlite3");
        save_config_doc(&cfg, &ConfigDocument::default())?;
        let db = w2g_db::SyncDatabase::open(&path)?;
        let original =
            w2g_core::config_profiles::AlbumEntry::new("Fixture", vec!["1000000001".to_owned()]);
        db.albums.create_album_entry(&original)?;
        db.albums.set_album_id("Fixture", "fixture-binding")?;
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_path_buf(),
            cfg,
            path,
            Arc::new(MemoryCredentialStore::new()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        // Keep the footer inside this synthetic window without depending on a display or scroll offset.
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                gpui::Point::default(),
                gpui::size(px(1280.), px(1200.)),
            ))),
            ..Default::default()
        };
        let window = cx
            .update(|cx| {
                cx.open_window(options, |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            AlbumsPane::new(runtime, window, cx)
                        })
                    })
                })
            })
            .await?;
        let window = TestAlbumWindow(window);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let new_button = cx
            .debug_bounds("add-album")
            .ok_or("New button not rendered")?;
        cx.simulate_click(new_button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        window.update(&mut cx, |pane, window, cx| {
            assert!(pane.creating);
            pane.set_field(Field::Name, "Fixture", window, cx);
            pane.set_field(Field::Uids, "1000000002", window, cx);
        })?;
        cx.run_until_parked();
        let save_button = cx
            .debug_bounds("save-profile")
            .ok_or("Save profile button not rendered")?;
        cx.simulate_click(save_button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        window.read_with(&cx, |pane, _| {
            assert!(!pane.writing && pane.creating && pane.is_dirty());
            assert_eq!(pane.draft.uids_text, "1000000002");
            assert!(
                matches!(&pane.notice, Some(Err(AlbumProblem::Verbatim(message))) if message.contains("already exists"))
            );
        })?;
        assert_eq!(db.albums.list_configured_albums()?, vec![original]);
        assert_eq!(
            db.albums.get_album_id("Fixture")?.as_deref(),
            Some("fixture-binding")
        );
        Ok(())
    }

    #[gpui::test]
    fn roster_keyboard_highlight_and_confirmation_keep_the_dirty_profile(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
                .expect("offline fixture");
        let observed = runtime.clone();
        let before = observed.get_config_sync();
        let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
            .expect("mount Kit Albums fixture");
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("A synthetic".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            pane.set_field(Field::Name, "Unsaved title", window, cx);
            pane.sync_roster(window, cx);
            pane.roster.read(cx).focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
            == Some("A synthetic")
            && pane.is_dirty()));
        press_keyboard_key(cx, "enter").expect("review roster selection");
        assert!(pane.read_with(cx, |pane, _| matches!(
            pane.confirmation,
            Some(Confirmation::Discard { .. })
        )));
        let cancel = pane.read_with(cx, |pane, _| pane.cancel_focus.clone());
        assert!(cx.update(|window, _| cancel.is_focused(window)));
        press_keyboard_key(cx, "enter").expect("default Cancel");
        assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
            && pane.draft.name == "Unsaved title"));

        let pressed = cx
            .debug_bounds("album-roster-row-0")
            .expect("original roster row")
            .center();
        cx.simulate_event(gpui::MouseDownEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        pane.update_in(cx, |pane, window, cx| {
            pane.search
                .update(cx, |input, cx| input.set_value("987654", window, cx));
            pane.sync_roster(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("album-roster-row-0").is_none());
        assert!(cx.debug_bounds("album-roster-row-1").is_some());
        let replacement = cx
            .debug_bounds("album-roster-row-1")
            .expect("filtered replacement");
        assert!(
            replacement.contains(&pressed),
            "replacement occupies the pressed row"
        );
        cx.simulate_event(gpui::MouseUpEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
        });
        cx.run_until_parked();
        assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
            && pane.selected.as_deref() == Some("A synthetic")
            && pane.draft.name == "Unsaved title"));
        pane.update_in(cx, |pane, window, cx| {
            pane.roster.read(cx).focus_handle(cx).focus(window, cx);
        });
        cx.simulate_keystrokes("down");
        press_keyboard_key(cx, "enter").expect("review filtered UID match");
        click_album_action(cx, "album-confirm").expect("discard only after confirmation");
        assert!(pane.read_with(cx, |pane, _| pane.selected.as_deref()
            == Some("B synthetic")
            && !pane.is_dirty()));
        assert_eq!(observed.get_config_sync(), before);
    }

    fn assert_roster_draft_retained(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
        assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
            && pane.selected.as_deref() == Some("A synthetic")
            && pane.is_dirty()
            && pane.draft.name == "Unsaved title"));
    }

    fn focus_second_roster_row(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
        pane.update_in(cx, |pane, window, cx| {
            pane.sync_roster(window, cx);
            pane.roster.update(cx, |state, cx| {
                state.set_selected_index(Some(gpui_component::IndexPath::new(1)), window, cx);
                cx.notify();
            });
            pane.roster.read(cx).focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();
    }

    // Deliver the real List action without parking the app between the
    // keyboard event and a route/overlay transition.
    fn dispatch_roster_enter(window: &mut Window, app: &mut gpui::App) -> Option<()> {
        let keystroke = gpui::Keystroke::parse("enter").ok()?;
        let down = window.dispatch_event(
            gpui::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        );
        let up = window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            app,
        );
        assert!(
            !down.propagate || !up.propagate,
            "actual roster confirmation was dispatched"
        );
        Some(())
    }

    #[gpui::test]
    fn roster_held_and_deferred_actions_cannot_cross_workspace_or_modal_boundaries(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
                .expect("offline fixture");
        let observed = runtime.clone();
        let before = observed.get_config_sync();
        let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
            .expect("mount Kit Albums fixture");
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("A synthetic".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            pane.set_field(Field::Name, "Unsaved title", window, cx);
        });
        focus_second_roster_row(&pane, cx);

        // Even the same title at the same physical row belongs to a new
        // visit after leaving and entering the workspace.
        let pressed = cx.debug_bounds("album-roster-row-1").unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        cx.update(|window, app| {
            let keystroke = gpui::Keystroke::parse("alt-1").expect("valid route key");
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: keystroke.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                app,
            );
            window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                app,
            );
            assert!(window.last_input_was_keyboard());
            pane.update(app, |pane, cx| {
                pane.leave_workspace(cx);
                pane.enter_workspace();
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("album-roster-row-1")
                .unwrap()
                .contains(&pressed)
        );
        cx.simulate_event(gpui::MouseUpEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
        });
        assert_roster_draft_retained(&pane, cx);

        focus_second_roster_row(&pane, cx);
        cx.update(|window, app| {
            dispatch_roster_enter(window, app).expect("actual roster confirmation");
            assert!(
                pane.read(app).confirmation.is_none(),
                "activation is deferred"
            );
            pane.update(app, |pane, cx| {
                pane.leave_workspace(cx);
                pane.enter_workspace();
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_roster_draft_retained(&pane, cx);

        focus_second_roster_row(&pane, cx);
        let before_review = pane.read_with(cx, |pane, _| pane.review_id);
        let overlay = cx.update(|window, app| {
            dispatch_roster_enter(window, app).expect("actual roster confirmation");
            assert!(
                pane.read(app).confirmation.is_none(),
                "activation is deferred"
            );
            window.open_dialog(app, |dialog, _, _| {
                dialog
                    .title("Synthetic unrelated review")
                    .entrance(DialogEntrance::None)
            })
        });
        cx.run_until_parked();
        assert_roster_draft_retained(&pane, cx);
        assert_eq!(pane.read_with(cx, |pane, _| pane.review_id), before_review);
        assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
        cx.update(|window, app| window.close_dialog_by_id(overlay, app));
        cx.run_until_parked();

        // A new actual keyboard activation on this visit still works.
        focus_second_roster_row(&pane, cx);
        press_keyboard_key(cx, "enter").expect("fresh roster confirmation");
        assert!(pane.read_with(cx, |pane, _| matches!(
            pane.confirmation,
            Some(Confirmation::Discard { .. })
        )));
        press_keyboard_key(cx, "enter").expect("default Cancel");
        assert_roster_draft_retained(&pane, cx);
        assert_eq!(observed.get_config_sync(), before);
    }

    #[gpui::test]
    fn roster_first_enter_works_after_pointer_release_while_unmounted(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
                .expect("offline fixture");
        let observed = runtime.clone();
        let before = observed.get_config_sync();
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        cx.run_until_parked();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("stock Kit Root contains Studio");
        cx.simulate_keystrokes("alt-5");
        cx.run_until_parked();
        let pane = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("A synthetic".to_owned(), window, cx);
        });
        focus_second_roster_row(&pane, cx);

        let pressed = cx.debug_bounds("album-roster-row-1").unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        // Unlike a release over the retained list, a release in another
        // workspace cannot run the roster's pointer cleanup handlers.
        cx.simulate_keystrokes("alt-1");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
        assert!(cx.debug_bounds("album-roster-row-1").is_none());
        cx.simulate_event(gpui::MouseUpEvent {
            position: pressed,
            modifiers: gpui::Modifiers::none(),
            button: gpui::MouseButton::Left,
            click_count: 1,
        });
        cx.simulate_keystrokes("alt-5");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
        assert!(pane.read_with(cx, |pane, _| {
            pane.selected.as_deref() == Some("A synthetic") && !pane.is_dirty()
        }));
        focus_second_roster_row(&pane, cx);
        press_keyboard_key(cx, "enter").expect("first roster confirmation");
        assert!(pane.read_with(cx, |pane, _| {
            pane.selected.as_deref() == Some("B synthetic") && pane.confirmation.is_none()
        }));
        assert_eq!(observed.get_config_sync(), before);
    }

    #[gpui::test]
    fn buried_same_domain_review_cannot_answer_until_it_owns_focus(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_home, runtime) =
            preview_test_runtime(&[("Original profile", "123456"), ("Second profile", "987654")])
                .expect("offline fixture");
        let observed = runtime.clone();
        let before = observed.get_config_sync();
        let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
            .expect("mount Kit Albums fixture");
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("Original profile".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            pane.set_field(Field::Name, "Unsaved profile", window, cx);
            pane.show_album("Second profile".to_owned(), window, cx);
        });
        cx.run_until_parked();
        let review_id = pane.read_with(cx, |pane, _| {
            pane.confirmation.as_ref().unwrap().review_id()
        });
        let overlay = cx.update(|window, app| {
            window.open_dialog(app, |dialog, _, _| {
                dialog
                    .title("Synthetic unrelated decision")
                    .entrance(DialogEntrance::None)
            })
        });
        cx.run_until_parked();
        let overlay_focus = cx.update(|window, app| window.focused(app));
        assert!(overlay_focus.is_some());
        pane.update_in(cx, |pane, window, cx| {
            for accepted in [true, false] {
                pane.answer_rendered(review_id, accepted, window, cx);
                assert_eq!(
                    pane.confirmation.as_ref().map(Confirmation::review_id),
                    Some(review_id)
                );
                assert_eq!(pane.selected.as_deref(), Some("Original profile"));
                assert!(pane.is_dirty());
            }
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|window, app| window.focused(app)), overlay_focus);
        cx.update(|window, app| window.close_dialog_by_id(overlay, app));
        cx.run_until_parked();
        click_album_action(cx, "album-confirm").expect("active review confirmation");
        assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()
            && pane.selected.as_deref() == Some("Second profile")
            && !pane.is_dirty()));
        assert_eq!(observed.get_config_sync(), before);
    }

    #[gpui::test]
    fn stale_discard_review_cannot_confirm_a_replacement(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_home, runtime) = preview_test_runtime(&[
            ("Original profile", "123456"),
            ("Second profile", "123457"),
            ("Third profile", "123458"),
        ])
        .expect("offline fixture");
        let observed = runtime.clone();
        let before = observed.get_config_sync();
        let (pane, cx) = add_album_view(cx, |window, app| AlbumsPane::new(runtime, window, app))
            .expect("mount Kit Albums fixture");
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("Original profile".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            pane.set_field(Field::Name, "Unsaved profile", window, cx);
            pane.show_album("Second profile".to_owned(), window, cx);
            let old = pane
                .confirmation
                .as_ref()
                .map(Confirmation::review_id)
                .expect("discard review identity");
            pane.show_album("Third profile".to_owned(), window, cx);
            let replacement = pane
                .confirmation
                .as_ref()
                .map(Confirmation::review_id)
                .expect("discard review identity");

            assert_ne!(old, replacement);
            pane.answer_rendered(old, true, window, cx);
            assert_eq!(pane.selected.as_deref(), Some("Original profile"));
            assert_eq!(pane.draft.name, "Unsaved profile");
            assert!(pane.is_dirty());
            assert!(pane.confirmation.is_some());

            pane.answer_rendered(replacement, false, window, cx);
            assert!(pane.confirmation.is_none());
            assert!(pane.is_dirty());

            pane.show_album("Third profile".to_owned(), window, cx);
            let current = pane
                .confirmation
                .as_ref()
                .map(Confirmation::review_id)
                .expect("discard review identity");
            pane.answer_rendered(current, true, window, cx);
            assert_eq!(pane.selected.as_deref(), Some("Third profile"));
            assert!(!pane.is_dirty());
        });
        assert_eq!(observed.get_config_sync(), before);
    }

    #[gpui::test]
    async fn typed_album_edits_guard_navigation_and_preserve_original_values(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let result = check_edit_navigation(cx).await;
        assert!(result.is_ok(), "{result:?}");
    }

    async fn check_edit_navigation(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::TempDir::new()?;
        let cfg = tmp.path().join("config.toml");
        let db = tmp.path().join("state.sqlite3");
        save_config_doc(&cfg, &ConfigDocument::default())?;
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_path_buf(),
            cfg,
            db,
            Arc::new(MemoryCredentialStore::new()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        for (name, uid) in [("Ảnh sự kiện", "123456"), ("Ảnh du lịch", "987654")] {
            let draft = AlbumDraft {
                name: name.to_owned(),
                uids_text: uid.to_owned(),
                ..AlbumDraft::default()
            };
            runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
        }
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        mount_album(window, cx, |window, cx| {
                            AlbumsPane::new(runtime, window, cx)
                        })
                    })
                })
            })
            .await?;
        let window = TestAlbumWindow(window);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = window.root(&cx)?;
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Ảnh sự kiện".to_owned(), window, cx);
            pane.stage = Stage::Profile;
            pane.fields[Field::Name as usize]
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        })?;
        cx.run_until_parked();
        cx.simulate_keystrokes("end x");
        assert!(view.read_with(&cx, |pane, _| pane.is_dirty()));
        window.update(&mut cx, |pane, window, cx| {
            pane.show_album("Ảnh du lịch".to_owned(), window, cx);
            assert_eq!(pane.selected.as_deref(), Some("Ảnh sự kiện"));
            assert!(matches!(
                pane.confirmation,
                Some(Confirmation::Discard { .. })
            ));
            pane.answer(false, window, cx);
            assert!(pane.is_dirty());
            pane.show_album("Ảnh du lịch".to_owned(), window, cx);
            pane.answer(true, window, cx);
            assert_eq!(pane.selected.as_deref(), Some("Ảnh du lịch"));
            assert!(!pane.is_dirty());
            pane.show_album("Ảnh sự kiện".to_owned(), window, cx);
            assert_eq!(pane.draft.name, "Ảnh sự kiện");
        })?;
        Ok(())
    }
}
