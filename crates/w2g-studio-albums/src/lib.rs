//! GPUI Albums: browse profiles, edit local sources, and curate covers.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod actions;
mod cover;
mod draft;
mod roster;
mod state;
mod view;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use crate::state::RailFilter;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub use actions::scoped_sync_request;
#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
use actions::scoped_sync_request;
use gpui::{AnyWindowHandle, Context, EventEmitter, Subscription, Window};
use gpui_component::dialog::DialogId;
use gpui_component::input::InputState;
use gpui_component::list::ListState;
use state::matches_query;
use std::sync::Arc;
use view::{album_notice_label, album_read_status, button, source_count};
use w2g_core::shutdown::StopEvent;
use w2g_desktop::runtime::{AlbumPreview, DesktopRuntime};
use w2g_desktop::types::{AlbumConfigDto, BackendError, SyncStartReq};
use w2g_studio_core::route::StudioRoute;
use w2g_studio_core::theme::paint_scope;

pub use state::{AlbumPreviewReceipt, Confirmation, Destination, Field, Stage};

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod test_support {
    pub use super::{
        AlbumDraft, AlbumPreviewReceipt, AlbumProblem, Confirmation, Destination, Field, Stage,
        StartScopedSync, scoped_sync_request,
    };
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod cover_test_support {
    pub use super::cover::ThumbnailStub;
    pub use super::{Confirmation, Stage};
    use gpui_base::test_support::{self, ElementSnapshot};

    pub fn cover_page_button(
        cx: &mut gpui::VisualTestContext,
        id: impl Into<gpui::ElementId>,
    ) -> ElementSnapshot {
        cx.update(|window, _| {
            let scope = test_support::scope(window, &[], &"cover-pages".into());
            test_support::find(window, &scope, &id.into()).expect("visible Kit page button")
        })
    }

    pub fn cover_scope_button(
        cx: &mut gpui::VisualTestContext,
        id: impl Into<gpui::ElementId>,
    ) -> ElementSnapshot {
        cx.update(|window, _| {
            let scope = test_support::scope(window, &[], &"cover-scope".into());
            test_support::find(window, &scope, &id.into()).expect("visible Cover scope button")
        })
    }

    pub fn click_cover_page(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) {
        let button = cover_page_button(cx, id);
        cx.simulate_click(button.bounds().center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }
}

#[doc(hidden)]
pub use cover::{CoverSheet, FocusedCovers};
#[doc(hidden)]
pub use draft::{AlbumDraft, AlbumProblem, TriBool};
#[doc(hidden)]
pub use roster::AlbumRoster;

const ROSTER_WIDTH: f32 = 216.;
const ROSTER_ROW_REM: f32 = 3.5;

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
    notices: Option<gpui::Entity<w2g_studio_core::notices::Notices>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub start_sync: StartScopedSync,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    start_sync: StartScopedSync,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub sync_starting: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    sync_starting: bool,
    sync_start_blocked: bool,
    sync_admission_refreshing: bool,
    sync_admission_pending: bool,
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
    // Modal open/close invalidates input actions, not completed operation receipts.
    workspace_epoch: u64,
    selection_epoch: u64,
    roster_epoch: u64,
    stage_epoch: u64,
    stage_direction: i8,
    cover_target_epoch: u64,
    cover_page_epoch: u64,
    cover_pick_pulse: Option<(String, u64)>,
    hovered_cover: Option<gpui::ElementId>,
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
    pub notice: Option<Result<AlbumPreviewReceipt, AlbumProblem>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    notice: Option<Result<AlbumPreviewReceipt, AlbumProblem>>,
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
    profile_pickers: Option<view::OverridePickers>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub covers: CoverSheet,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    covers: CoverSheet,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StudioRoute> for AlbumsPane {}
impl EventEmitter<w2g_studio_core::notices::NoticeEvent> for AlbumsPane {}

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

#[derive(Clone, Copy)]
enum ReviewReturnFocus {
    Pane,
    BindDestination,
    RemoveProfile,
    ApplyCovers,
}

#[cfg(test)]
mod tests;
