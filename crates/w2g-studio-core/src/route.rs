//! Typed cross-workspace navigation routes shared across Studio crates.

use gpui::{App, KeyBinding, actions};
use gpui_component::IconName;
use w2g_desktop::config_service::ConfigGroup;

use crate::locale::{Language, tr};

actions!(
    studio_root,
    [
        DashboardTab,
        IssuesTab,
        HistoryTab,
        PhotosTab,
        AlbumsTab,
        SettingsTab,
        RefreshStudio,
        FocusNext,
        FocusPrev,
        SaveWorkspace,
        ToggleLauncher,
        ToggleActivity
    ]
);

/// Top-level Studio workspace tab or sub-tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Workspace {
    #[default]
    Dashboard,
    Issues,
    History,
    Photos,
    Albums,
    AlbumStatus,
    Settings,
}

impl Workspace {
    /// Primary workspaces shown in the Studio navigation rail.
    pub const MAIN: [Self; 6] = [
        Self::Dashboard,
        Self::Photos,
        Self::Albums,
        Self::Issues,
        Self::History,
        Self::Settings,
    ];

    /// Top-level navigation rail tab owning this workspace.
    #[must_use]
    pub const fn tab(self) -> Self {
        if matches!(self, Self::AlbumStatus) {
            Self::Albums
        } else {
            self
        }
    }

    /// Icon shown in the navigation rail and quick launcher.
    #[must_use]
    pub const fn icon(self) -> IconName {
        match self {
            Self::Dashboard => IconName::LayoutDashboard,
            Self::Issues => IconName::CircleAlert,
            Self::History => IconName::FileText,
            Self::Photos => IconName::GalleryVerticalEnd,
            Self::Albums | Self::AlbumStatus => IconName::FolderOpen,
            Self::Settings => IconName::Settings,
        }
    }

    /// English catalog key for the workspace title.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Issues => "Issues",
            Self::History => "History",
            Self::Photos => "Photos",
            Self::Albums => "Albums",
            Self::AlbumStatus => "Album Status",
            Self::Settings => "Settings",
        }
    }
}

/// Bind the rail's numbered shortcuts in a caller-owned focus context.
/// The displayed order is also the shortcut order, including album reviews.
pub fn bind_workspace_keys(cx: &mut App, scope: &str) {
    // GPUI resolves bound actions before a control receives its raw keydown.
    // Segmented clocks and the open Select list have their own contexts, not
    // Input. Closed Select triggers must still permit workspace navigation.
    // Alt+number remains explicit navigation, including during editing.
    let plain = format!(
        "{scope} && !(Input || NumberInput || TimeField || DatePicker || (Select > List) || PopupMenu)"
    );
    let numbers = ["1", "2", "3", "4", "5", "6"];
    let chords = ["alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6"];
    for (index, workspace) in Workspace::MAIN.into_iter().enumerate() {
        let binding = |key, context| match workspace {
            Workspace::Dashboard => KeyBinding::new(key, DashboardTab, context),
            Workspace::Photos => KeyBinding::new(key, PhotosTab, context),
            Workspace::Albums | Workspace::AlbumStatus => KeyBinding::new(key, AlbumsTab, context),
            Workspace::Issues => KeyBinding::new(key, IssuesTab, context),
            Workspace::History => KeyBinding::new(key, HistoryTab, context),
            Workspace::Settings => KeyBinding::new(key, SettingsTab, context),
        };
        cx.bind_keys([
            binding(numbers[index], Some(plain.as_str())),
            binding(chords[index], Some(scope)),
        ]);
    }
}

/// Sub-tabs shown inside the Albums workspace shell header.
pub const ALBUM_TABS: [(Workspace, &str, &str); 2] = [
    (Workspace::Albums, "Library", "albums-library-tab"),
    (Workspace::AlbumStatus, "Album Status", "albums-status-tab"),
];

/// Filterable photo status `(query_id, English label)` pairs shared by Photos and Dashboard.
pub const PHOTO_STATUSES: &[(&str, &str)] = &[
    ("", "All statuses"),
    ("uploaded", "Uploaded"),
    ("pending", "Pending"),
    ("failed", "Failed"),
    ("duplicate", "Duplicate"),
    ("gif", "GIF"),
    ("no_face", "No face"),
    ("multi_face", "Multiple faces"),
    ("invalid_ratio", "Invalid ratio"),
    ("trashed", "Trashed"),
];

/// Top-level sections inside the Settings workspace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsSection {
    General,
    Appearance,
    Connections,
    Schedule,
    Library(ConfigGroup),
    Storage,
}

impl SettingsSection {
    /// All settings sections in display order.
    pub const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Connections,
        Self::Schedule,
        Self::Library(ConfigGroup::Photos),
        Self::Library(ConfigGroup::Duplicates),
        Self::Library(ConfigGroup::Search),
        Self::Library(ConfigGroup::Performance),
        Self::Storage,
    ];

    /// English catalog key for this settings section.
    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Connections => "Accounts",
            Self::Appearance => "Appearance & language",
            Self::Schedule => "Sync & schedules",
            Self::Library(ConfigGroup::Photos) => "Photo defaults",
            Self::Library(ConfigGroup::Duplicates) => "Duplicates",
            Self::Library(ConfigGroup::Search) => "Cleanup",
            Self::Library(ConfigGroup::Performance) => "Performance",
            Self::Storage => "Files & diagnostics",
        }
    }

    /// Shared category for adjacent pages that keep independent drafts.
    #[must_use]
    pub const fn category(self) -> Option<&'static str> {
        match self {
            Self::Library(ConfigGroup::Photos | ConfigGroup::Duplicates) => Some("Photo rules"),
            Self::Library(ConfigGroup::Performance) | Self::Storage => Some("System"),
            _ => None,
        }
    }

    /// Label in Settings navigation, including its category where useful.
    #[must_use]
    pub fn navigation_label(self) -> String {
        self.navigation_label_in(crate::theme::language())
    }

    /// The same destination title in a specific language for bilingual search.
    #[must_use]
    pub fn navigation_label_in(self, language: Language) -> String {
        let Some(category) = self.category() else {
            return language.translate(self.label_key()).to_owned();
        };
        let leaf = match self {
            Self::Library(ConfigGroup::Photos) => "Defaults",
            _ => self.label_key(),
        };
        format!(
            "{} · {}",
            language.translate(category),
            language.translate(leaf)
        )
    }

    /// Localized display label for this settings section.
    #[must_use]
    pub fn label(self) -> &'static str {
        tr(self.label_key())
    }
}

/// Global sync job action offered by the quick launcher and dashboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherJob {
    FullSync,
    StopSync { job_id: u64 },
}

impl LauncherJob {
    /// English catalog key for the command label.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::FullSync => "Run full sync",
            Self::StopSync { .. } => "Stop sync gracefully",
        }
    }
}

/// Typed navigation target emitted by workspaces and overlays to `StudioRoot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StudioRoute {
    Workspace(Workspace),
    Settings(SettingsSection),
    PhotosAlbum(String),
    PhotosStatus(String),
    OpenPhoto { uid: String, pid: String },
    SelectAlbum(String),
}

impl StudioRoute {
    /// Destination workspace for this route.
    #[must_use]
    pub const fn workspace(&self) -> Workspace {
        match self {
            Self::Workspace(workspace) => *workspace,
            Self::PhotosAlbum(_) | Self::PhotosStatus(_) | Self::OpenPhoto { .. } => {
                Workspace::Photos
            }
            Self::SelectAlbum(_) => Workspace::Albums,
            Self::Settings(_) => Workspace::Settings,
        }
    }
}
