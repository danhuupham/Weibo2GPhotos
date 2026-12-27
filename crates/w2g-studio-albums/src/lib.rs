//! GPUI Albums: browse profiles, edit local sources, and curate covers.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

use std::cell::Cell;
use std::sync::Arc;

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
use w2g_desktop::runtime::{AlbumPreview, DesktopRuntime};
use w2g_desktop::types::{
    AlbumConfigDto, AlbumDeleteReq, BackendError, ConfigViewDto, SyncStartReq,
};
use w2g_studio_core::{
    input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport, number, studio_input},
    locale::{message, tr},
    route::{
        AlbumsTab, DashboardTab, HistoryTab, IssuesTab, PhotosTab, SettingsTab, StudioRoute,
        Workspace,
    },
    sync_plan,
    theme::{empty_state, init_kit, paint_scope, section_title},
};
use w2g_sync::maint::set_covers::ExactCoverScope;

mod cover;
mod draft;
mod roster;
#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod test_window;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod test_support {
    pub use super::{
        AlbumDraft, AlbumProblem, AlbumReceipt, Confirmation, Destination, Field, Stage,
        StartScopedSync, scoped_sync_request,
    };
}
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod cover_test_support {
    pub const COVER_PAGE_SIZE: usize = super::cover::COVER_PAGE_SIZE;
    pub use super::cover::ThumbnailStub;
    pub use super::{Confirmation, Stage};
}
#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

#[doc(hidden)]
pub use cover::{CoverSheet, FocusedCovers};
#[doc(hidden)]
pub use draft::{AlbumDraft, AlbumProblem, TriBool};
#[doc(hidden)]
pub use roster::AlbumRoster;

const ROSTER_WIDTH: f32 = 236.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RailFilter {
    #[default]
    All,
    NeedsCover,
    Overrides,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum Stage {
    #[default]
    Covers,
    Profile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Destination {
    Existing(String),
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Confirmation {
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
    #[must_use]
    pub const fn review_id(&self) -> u64 {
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
#[doc(hidden)]
pub enum Field {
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
#[doc(hidden)]
pub enum AlbumReceipt {
    Label(&'static str),
    Preview { name: String, report: AlbumPreview },
}

impl AlbumReceipt {
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Label(key) => tr(key).to_owned(),
            Self::Preview { name, report } => preview_summary(name, *report),
        }
    }
}

#[doc(hidden)]
pub type StartScopedSync =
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

pub struct AlbumsPane {
    runtime: DesktopRuntime,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub start_sync: StartScopedSync,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    start_sync: StartScopedSync,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub sync_starting: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    sync_starting: bool,
    preview: PreviewAlbum,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub preview_cancel: Option<StopEvent>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    preview_cancel: Option<StopEvent>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub albums: Vec<AlbumConfigDto>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    albums: Vec<AlbumConfigDto>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub roster: gpui::Entity<ListState<AlbumRoster>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    roster: gpui::Entity<ListState<AlbumRoster>>,
    workspace_active: bool,
    workspace_generation: u64,
    filter: RailFilter,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub stage: Stage,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    stage: Stage,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub stage_scroll: gpui::ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    stage_scroll: gpui::ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub selected: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    selected: Option<String>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub creating: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    creating: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loading: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loading: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub writing: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    writing: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub confirmation: Option<Confirmation>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    confirmation: Option<Confirmation>,
    review_dialog: Option<AlbumReviewDialog>,
    review_id: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cancel_focus: gpui::FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cancel_focus: gpui::FocusHandle,
    preview_focus: gpui::FocusHandle,
    bind_focus: gpui::FocusHandle,
    remove_focus: gpui::FocusHandle,
    apply_cover_focus: gpui::FocusHandle,
    retry_cover_focus: gpui::FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub pane_focus: gpui::FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pane_focus: gpui::FocusHandle,
    save_focus: SaveFocusTargets,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub destination: gpui::Entity<InputState>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    destination: gpui::Entity<InputState>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub notice: Option<Result<AlbumReceipt, AlbumProblem>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    notice: Option<Result<AlbumReceipt, AlbumProblem>>,
    config_error: Option<String>,
    search: gpui::Entity<InputState>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fields: [gpui::Entity<InputState>; 8],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    fields: [gpui::Entity<InputState>; 8],
    baseline: AlbumDraft,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub draft: AlbumDraft,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    draft: AlbumDraft,
    screening_open: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub covers: CoverSheet,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    covers: CoverSheet,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StudioRoute> for AlbumsPane {}

impl Drop for AlbumsPane {
    fn drop(&mut self) {
        self.cancel_preview();
    }
}

impl std::fmt::Debug for AlbumsPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlbumsPane")
            .field("creating", &self.creating)
            .field("writing", &self.writing)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl AlbumsPane {
    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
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
        init_kit(cx);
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

    pub fn enter_workspace(&mut self) {
        self.workspace_active = true;
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
    }

    pub fn invalidate_workspace_actions(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        cx.notify();
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_name_input(&self) -> gpui::Entity<InputState> {
        self.fields[Field::Name as usize].clone()
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn sync_roster_for_test(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.sync_roster(window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn change_stage_for_test(
        &mut self,
        stage: Stage,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.change_stage(stage, window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn present_confirmation_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.present_confirmation(window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn change_cover_force_for_test(&mut self, force: bool, cx: &mut Context<'_, Self>) {
        self.change_cover_force(force, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn change_cover_scope_for_test(&mut self, all_albums: bool, cx: &mut Context<'_, Self>) {
        self.change_cover_scope(all_albums, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn plan_cover_job_for_test(&mut self, cx: &mut Context<'_, Self>) {
        self.plan_cover_job(cx);
    }

    pub fn leave_workspace(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_active = false;
        self.invalidate_workspace_actions(cx);
        self.dismiss_review(cx);
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.draft != self.baseline
    }

    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.draft = self.baseline.clone();
        self.screening_open = self.draft.has_screening_overrides();
        self.sync_fields(window, cx);
        self.dismiss_review(cx);
        cx.notify();
    }

    pub fn show_album(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.selected.as_ref() == Some(&name) && !self.creating {
            return;
        }
        self.request_destination(Destination::Existing(name), window, cx);
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    pub fn dismiss_review(&mut self, cx: &mut Context<'_, Self>) {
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

    pub fn cancel_review_for_close(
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

    #[must_use]
    pub const fn is_settled_empty_library(&self) -> bool {
        self.albums.is_empty() && !self.creating && !self.loading && self.config_error.is_none()
    }

    pub fn render_empty_library_cta(&self, cx: &mut Context<'_, Self>) -> Div {
        div().child(
            empty_state(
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
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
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
                                    if sync_plan::open(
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
    match sync_plan::album_command_error_key(&error) {
        Some(key) => AlbumProblem::Label(key),
        None => AlbumProblem::Verbatim(error.message),
    }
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
    use w2g_desktop::types::{AlbumConfigDto, AlbumOverrides};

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
