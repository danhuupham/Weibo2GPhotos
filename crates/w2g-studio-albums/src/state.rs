use crate::view::review_dialog::{preview_summary, register_review_routes};
use crate::{
    AlbumDraft, AlbumProblem, AlbumRoster, AlbumsPane, CoverSheet, SaveFocusTargets,
    StartScopedSync,
};
use gpui::prelude::*;
use gpui::{Context, Focusable, Window};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::list::ListState;
use std::sync::Arc;
use w2g_core::text::vietnamese_fold;
use w2g_desktop::runtime::{AlbumPreview, DesktopRuntime};
use w2g_desktop::types::{AlbumConfigDto, ConfigViewDto};
use w2g_studio_core::locale::tr;
use w2g_studio_core::notices::{NoticeEvent, NoticeSource};
use w2g_studio_core::theme::init_kit;
use w2g_sync::maint::set_covers::ExactCoverScope;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RailFilter {
    #[default]
    All,
    NeedsCover,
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

    pub(super) const fn label(self) -> &'static str {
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

    pub(super) const fn hint(self) -> &'static str {
        match self {
            Self::Name => "Aster Vale",
            Self::Han => "Optional original name",
            Self::Uids => "One or more Weibo UIDs",
            _ => "Inherit global settings",
        }
    }

    pub(super) fn value(self, draft: &mut AlbumDraft) -> &mut String {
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
pub struct AlbumPreviewReceipt {
    pub name: String,
    pub report: AlbumPreview,
}

impl AlbumPreviewReceipt {
    #[must_use]
    pub fn text(&self) -> String {
        preview_summary(&self.name, self.report)
    }
}

impl AlbumsPane {
    /// Clip action receipts below the active album controls, not the shell toolbar.
    #[must_use]
    pub fn with_notices(
        mut self,
        notices: gpui::Entity<w2g_studio_core::notices::Notices>,
    ) -> Self {
        self.notices = Some(notices);
        self
    }

    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let sync_runtime = runtime.clone();
        Self::with_sync_starter(
            runtime,
            Arc::new(move |req, sources| sync_runtime.start_album_sync(&req, sources).map(|_| ())),
            window,
            cx,
        )
    }

    pub(super) fn with_sync_starter(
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
            notices: None,
            start_sync,
            sync_starting: false,
            sync_start_blocked: true,
            sync_admission_refreshing: false,
            sync_admission_pending: false,
            preview: Arc::new(move |name, sources, stop, cx| {
                let runtime = preview_runtime.clone();
                cx.background_spawn(async move { runtime.preview_album(&name, &sources, &stop) })
            }),
            preview_cancel: None,
            albums: Vec::new(),
            roster,
            workspace_active: true,
            workspace_generation: 0,
            workspace_epoch: 0,
            selection_epoch: 0,
            roster_epoch: 0,
            stage_epoch: 0,
            stage_direction: 0,
            cover_target_epoch: 0,
            cover_page_epoch: 0,
            cover_pick_pulse: None,
            hovered_cover: None,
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
            profile_pickers: None,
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
        self.workspace_epoch = self.workspace_epoch.wrapping_add(1);
        for source in [NoticeSource::Albums, NoticeSource::Cover] {
            cx.emit(NoticeEvent::ClearSuccess(source));
        }
        self.profile_pickers = None;
        self.hovered_cover = None;
        self.cover_pick_pulse = None;
        self.invalidate_workspace_actions(cx);
        self.dismiss_review(cx);
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.draft != self.baseline
    }

    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.profile_pickers = None;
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

    fn refresh_sync_admission(&mut self, cx: &mut Context<'_, Self>) {
        if self.sync_admission_refreshing {
            self.sync_admission_pending = true;
            return;
        }
        self.sync_admission_refreshing = true;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.sync_start_blocked() });
        cx.spawn(async move |this, cx| {
            let blocked = task.await;
            let _ = this.update(cx, |pane, cx| pane.finish_sync_admission(blocked, cx));
        })
        .detach();
    }

    pub(super) fn finish_sync_admission(&mut self, blocked: bool, cx: &mut Context<'_, Self>) {
        self.sync_admission_refreshing = false;
        if std::mem::take(&mut self.sync_admission_pending) {
            // A transition arrived while the sample was in flight. Discard it
            // and take one trailing sample before presenting admission state.
            self.refresh_sync_admission(cx);
        } else if self.sync_start_blocked != blocked {
            self.sync_start_blocked = blocked;
            cx.notify();
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Admission refresh is independent of slow roster reads and writes.
        self.refresh_sync_admission(cx);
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

    pub(super) fn set_roster(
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
        if self.roster_epoch == 0 && self.config_error.is_none() {
            self.roster_epoch = self.roster_epoch.wrapping_add(1);
        }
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

    pub(super) fn set_stage(&mut self, stage: Stage) {
        if self.stage != stage {
            self.stage_epoch = self.stage_epoch.wrapping_add(1);
            self.stage_direction = match stage {
                Stage::Covers => -1,
                Stage::Profile => 1,
            };
            self.hovered_cover = None;
            self.cover_pick_pulse = None;
            self.profile_pickers = None;
            self.stage = stage;
        }
    }

    pub(super) fn select(
        &mut self,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.selected != name || self.creating {
            self.selection_epoch = self.selection_epoch.wrapping_add(1);
            Self::clear_action_receipts(cx);
            self.invalidate_workspace_actions(cx);
            self.covers
                .feedback_scroll
                .set_offset(gpui::Point::default());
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
    pub(super) fn set_field(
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

    pub(super) fn visible_albums(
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
                };
                visible.then_some((index, needs_cover))
            })
    }
}

pub(super) fn matches_query(album: &AlbumConfigDto, folded_query: &str) -> bool {
    folded_query.is_empty()
        || vietnamese_fold(&album.name).contains(folded_query)
        || album
            .han
            .as_ref()
            .is_some_and(|han| vietnamese_fold(han).contains(folded_query))
        || album.uids.iter().any(|uid| uid.contains(folded_query))
}
