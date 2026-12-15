//! Pure UI state models, form drafts, validation, dirty-state guards, and navigation intents.

use crate::desktop::types::{
    AlbumConfigDto, AlbumOverrides, AlbumUpsertReq, ScheduleDto, ScheduleUpdateReq,
};
use egui::ThemePreference;
use w2g_core::config_profiles::{
    DEFAULT_WATCH_INTERVAL_MINUTES, normalize_aspect_ratio_list, parse_aspect_ratio_item,
    parse_uid_list_str, validate_float,
};
use w2g_db::queries::PhotoSortOrder;
use w2g_sync::maint::photo_actions::PhotoActionKind;

use crate::desktop::config_service::validate_schedule_req;
use crate::desktop::ui::formatters::split_comma_tokens;

/// Top-level Studio workspaces bound to hotkeys `1`..`5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceTab {
    #[default]
    Dashboard,
    Issues,
    Photos,
    Albums,
    Settings,
}

impl WorkspaceTab {
    pub const ALL: [Self; 5] = [
        Self::Dashboard,
        Self::Issues,
        Self::Photos,
        Self::Albums,
        Self::Settings,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Issues => "Issues",
            Self::Photos => "Photos",
            Self::Albums => "Albums",
            Self::Settings => "Settings",
        }
    }

    #[must_use]
    pub const fn hotkey_label(self) -> &'static str {
        match self {
            Self::Dashboard => "1",
            Self::Issues => "2",
            Self::Photos => "3",
            Self::Albums => "4",
            Self::Settings => "5",
        }
    }
}

/// Side-effect emitted from the Dashboard or Issues workspace back to `StudioUiApp`.
#[derive(Debug)]
pub enum WorkspaceEvent {
    ChangeRange,
    Navigate(PendingNavAction),
    OpenLoupe { uid: String, pid: String },
}

/// Appearance theme preference cycled from the Command Bar or Quick Launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeChoice {
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::System => "System",
        }
    }

    #[must_use]
    pub const fn to_egui(self) -> ThemePreference {
        match self {
            Self::Dark => ThemePreference::Dark,
            Self::Light => ThemePreference::Light,
            Self::System => ThemePreference::System,
        }
    }
}

/// Throughput chart trailing window selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChartRange {
    H12,
    H24,
    #[default]
    D3,
    D6,
    D12,
    D24,
    D72,
}

impl ChartRange {
    pub const ALL: [Self; 7] = [
        Self::H12,
        Self::H24,
        Self::D3,
        Self::D6,
        Self::D12,
        Self::D24,
        Self::D72,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::H12 => "12H",
            Self::H24 => "24H",
            Self::D3 => "3D",
            Self::D6 => "6D",
            Self::D12 => "12D",
            Self::D24 => "24D",
            Self::D72 => "72D",
        }
    }

    #[must_use]
    pub const fn query_window(self) -> (i64, Option<i64>) {
        match self {
            Self::H12 => (1, Some(12)),
            Self::H24 => (1, Some(24)),
            Self::D3 => (3, None),
            Self::D6 => (6, None),
            Self::D12 => (12, None),
            Self::D24 => (24, None),
            Self::D72 => (72, None),
        }
    }
}

/// Photos workspace sort selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContactSort {
    #[default]
    Newest,
    Uploads,
    Oldest,
    Score,
}

impl ContactSort {
    pub const ALL: [Self; 4] = [Self::Newest, Self::Uploads, Self::Oldest, Self::Score];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest Taken",
            Self::Uploads => "Latest Uploaded",
            Self::Oldest => "Oldest Taken",
            Self::Score => "Highest Score",
        }
    }

    #[must_use]
    pub const fn db_order(self) -> PhotoSortOrder {
        match self {
            Self::Newest => PhotoSortOrder::Newest,
            Self::Oldest => PhotoSortOrder::Oldest,
            Self::Uploads => PhotoSortOrder::Uploads,
            Self::Score => PhotoSortOrder::Score,
        }
    }
}

/// Photos workspace filter & pagination state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactFilters {
    pub album: String,
    pub uid: String,
    pub status: String,
    pub q: String,
    pub sort: ContactSort,
    pub page: i64,
    pub per_page: i64,
}

impl Default for ContactFilters {
    fn default() -> Self {
        Self {
            album: String::new(),
            uid: String::new(),
            status: String::new(),
            q: String::new(),
            sort: ContactSort::Newest,
            page: 1,
            per_page: 7 * 3,
        }
    }
}

impl ContactFilters {
    #[must_use]
    pub fn has_active_filters(&self) -> bool {
        !self.album.is_empty()
            || !self.uid.is_empty()
            || !self.status.is_empty()
            || !self.q.trim().is_empty()
            || self.sort != ContactSort::Newest
    }

    pub fn reset(&mut self) {
        self.album.clear();
        self.uid.clear();
        self.status.clear();
        self.q.clear();
        self.sort = ContactSort::Newest;
        self.page = 1;
    }
}

/// Three-state selector for optional boolean album overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriBool {
    #[default]
    Inherit,
    True,
    False,
}

impl TriBool {
    #[must_use]
    pub const fn from_opt(opt: Option<bool>) -> Self {
        match opt {
            None => Self::Inherit,
            Some(true) => Self::True,
            Some(false) => Self::False,
        }
    }

    #[must_use]
    pub const fn to_opt(self) -> Option<bool> {
        match self {
            Self::Inherit => None,
            Self::True => Some(true),
            Self::False => Some(false),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit global",
            Self::True => "Enabled (true)",
            Self::False => "Disabled (false)",
        }
    }
}

/// Editable draft for `Albums -> Album Studio`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlbumDraft {
    pub original_name: Option<String>,
    pub name: String,
    pub han: String,
    pub uids_text: String,
    pub solo_only: TriBool,
    pub favorite_best_photos: TriBool,
    pub face_confidence: String,
    pub min_face_ratio: String,
    pub multi_face_confidence: String,
    pub favorite_min_score: String,
    pub aspect_ratios: String,
}

fn parse_opt_float_field(raw: &str, key: &str, ctx: &str) -> Result<Option<f64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: f64 = trimmed
        .parse()
        .map_err(|err| format!("'{key}' must be a valid number: {err}"))?;
    validate_float(key, val, ctx).map_err(|e| e.to_string())?;
    Ok(Some(val))
}

impl AlbumDraft {
    #[must_use]
    pub fn from_album(album: Option<&AlbumConfigDto>) -> Self {
        let Some(alb) = album else {
            return Self::default();
        };
        let ov = &alb.overrides;
        Self {
            original_name: Some(alb.name.clone()),
            name: alb.name.clone(),
            han: alb.han.clone().unwrap_or_default(),
            uids_text: alb.uids.join(", "),
            solo_only: TriBool::from_opt(ov.solo_only),
            favorite_best_photos: TriBool::from_opt(ov.favorite_best_photos),
            face_confidence: ov
                .face_confidence_threshold
                .map_or_else(String::new, |v| v.to_string()),
            min_face_ratio: ov
                .min_face_ratio
                .map_or_else(String::new, |v| v.to_string()),
            multi_face_confidence: ov
                .multi_face_confidence_threshold
                .map_or_else(String::new, |v| v.to_string()),
            favorite_min_score: ov
                .favorite_min_score
                .map_or_else(String::new, |v| v.to_string()),
            aspect_ratios: ov
                .aspect_ratios
                .as_ref()
                .map_or_else(String::new, |r| r.join(", ")),
        }
    }

    pub fn append_uid(&mut self, uid: &str) {
        let trimmed = uid.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut list = split_comma_tokens(&self.uids_text);
        if !list.iter().any(|u| u == trimmed) {
            list.push(trimmed.to_owned());
            self.uids_text = list.join(", ");
        }
    }

    pub fn to_upsert_req(&self) -> Result<AlbumUpsertReq, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Album name must not be empty.".to_owned());
        }
        let uids = parse_uid_list_str(&self.uids_text).map_err(|e| e.to_string())?;
        if uids.is_empty() {
            return Err("At least one Weibo UID is required.".to_owned());
        }
        let ctx = format!("for album '{name}'");
        let fc = parse_opt_float_field(&self.face_confidence, "face_confidence_threshold", &ctx)?;
        let fr = parse_opt_float_field(&self.min_face_ratio, "min_face_ratio", &ctx)?;
        let mfc = parse_opt_float_field(
            &self.multi_face_confidence,
            "multi_face_confidence_threshold",
            &ctx,
        )?;
        let fscore = parse_opt_float_field(&self.favorite_min_score, "favorite_min_score", &ctx)?;
        let ratios_trimmed = self.aspect_ratios.trim();
        let aspect_ratios = if ratios_trimmed.is_empty() {
            None
        } else {
            let parsed = normalize_aspect_ratio_list(&[ratios_trimmed.to_owned()]);
            if parsed.is_empty() {
                return Err("Aspect ratios override yielded no valid entries.".to_owned());
            }
            for item in &parsed {
                parse_aspect_ratio_item(item).map_err(|reason| {
                    format!("Invalid aspect ratio '{item}' for album '{name}': {reason}.")
                })?;
            }
            Some(parsed)
        };
        let han = (!self.han.trim().is_empty()).then(|| self.han.trim().to_owned());
        Ok(AlbumUpsertReq {
            original_name: self.original_name.clone(),
            name: name.to_owned(),
            han,
            uids,
            overrides: AlbumOverrides {
                solo_only: self.solo_only.to_opt(),
                face_confidence_threshold: fc,
                min_face_ratio: fr,
                multi_face_confidence_threshold: mfc,
                aspect_ratios,
                favorite_min_score: fscore,
                favorite_best_photos: self.favorite_best_photos.to_opt(),
            },
        })
    }
}

/// Editable draft for Workspace 5 (`Settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleDraft {
    pub auto_sync_enabled: bool,
    pub sync_times_text: String,
    pub auto_sync_interval_hours: u32,
    pub auto_trash_enabled: bool,
    pub trash_times_text: String,
    pub auto_trash_interval_hours: u32,
    pub live_watch_enabled: bool,
    pub live_watch_interval_minutes: u32,
    pub run_at_login: bool,
    pub close_to_tray: bool,
}

impl Default for ScheduleDraft {
    fn default() -> Self {
        Self {
            auto_sync_enabled: false,
            sync_times_text: String::new(),
            auto_sync_interval_hours: 0,
            auto_trash_enabled: false,
            trash_times_text: String::new(),
            auto_trash_interval_hours: 0,
            live_watch_enabled: false,
            live_watch_interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            run_at_login: false,
            close_to_tray: false,
        }
    }
}

impl ScheduleDraft {
    #[must_use]
    pub fn from_dto(dto: &ScheduleDto) -> Self {
        Self {
            auto_sync_enabled: dto.auto_sync_enabled,
            sync_times_text: dto.auto_sync_times.join(", "),
            auto_sync_interval_hours: dto.auto_sync_interval_hours,
            auto_trash_enabled: dto.auto_trash_enabled,
            trash_times_text: dto.auto_trash_times.join(", "),
            auto_trash_interval_hours: dto.auto_trash_interval_hours,
            live_watch_enabled: dto.live_watch_enabled,
            live_watch_interval_minutes: dto.live_watch_interval_minutes,
            run_at_login: dto.run_at_login,
            close_to_tray: dto.close_to_tray,
        }
    }

    pub fn to_update_req(&self) -> Result<ScheduleUpdateReq, String> {
        let raw = ScheduleUpdateReq {
            auto_sync_enabled: self.auto_sync_enabled,
            auto_sync_times: split_comma_tokens(&self.sync_times_text),
            auto_sync_interval_hours: self.auto_sync_interval_hours,
            auto_trash_enabled: self.auto_trash_enabled,
            auto_trash_times: split_comma_tokens(&self.trash_times_text),
            auto_trash_interval_hours: self.auto_trash_interval_hours,
            live_watch_enabled: self.live_watch_enabled,
            live_watch_interval_minutes: self.live_watch_interval_minutes,
            run_at_login: self.run_at_login,
            close_to_tray: self.close_to_tray,
        };
        validate_schedule_req(&raw).map(|(_, normalized)| normalized)
    }
}

/// Navigation action deferred until the user confirms discarding unsaved form edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingNavAction {
    SwitchWorkspace(WorkspaceTab),
    OpenPhotosStatus(String),
    OpenPhotosUid(String),
    OpenPhotosAlbum(String),
    SelectAlbum(String),
    StartNewAlbum,
}

/// Destructive or live remote action awaiting explicit modal confirmation.
#[derive(Debug, Clone)]
pub enum ConfirmAction {
    RunJob(crate::desktop::types::JobStartReq),
    StopJob(crate::desktop::types::SyncStopReq),
    DeleteAlbum(String),
    PhotoAction {
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
    },
}

/// Modal confirmation dialog payload.
#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    pub title: String,
    pub description: String,
    pub confirm_label: String,
    pub destructive: bool,
    pub action: ConfirmAction,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft_with_ratios(ratios: &str) -> AlbumDraft {
        AlbumDraft {
            name: "Test Album".to_owned(),
            uids_text: "12345".to_owned(),
            aspect_ratios: ratios.to_owned(),
            ..AlbumDraft::default()
        }
    }

    #[test]
    fn album_draft_rejects_unparsable_aspect_ratio_entries() {
        for bad in ["3;4", "16:0", "1.5, nope", "0:9"] {
            let err = draft_with_ratios(bad)
                .to_upsert_req()
                .expect_err("invalid aspect ratio must be rejected");
            assert!(
                err.contains("Invalid aspect ratio"),
                "unexpected form error for '{bad}': {err}"
            );
        }
    }

    #[test]
    fn album_draft_accepts_valid_aspect_ratios_and_empty_override() {
        let req = draft_with_ratios("16:9, 4/3")
            .to_upsert_req()
            .expect("valid ratios must pass");
        assert_eq!(
            req.overrides.aspect_ratios,
            Some(vec!["16:9".to_owned(), "4/3".to_owned()])
        );
        let empty = draft_with_ratios("  ")
            .to_upsert_req()
            .expect("empty override");
        assert_eq!(empty.overrides.aspect_ratios, None);
    }
}
