//! Device-local Studio choices. Never include library, account or job data here.
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::{App, Global, Pixels, SharedString, Size, px};
use serde::{Deserialize, Serialize};
use w2g_core::lock_mutex;
use w2g_core::paths::write_json_atomic;

pub use crate::locale::Language;
use crate::{
    appearance::{DarkTheme, LightTheme},
    theme::Preference,
};

const MAX_BYTES: u64 = 4096;
const MAX_FONT_FAMILY_BYTES: usize = 160;
const SYSTEM_FONT_FAMILY: &str = ".SystemUIFont";
const PLEX_SANS: &str = "IBM Plex Sans";
// Keep the saved "serif" shortcut, using a face still shipped with Studio.
const SERIF_FAMILY: &str = "Crimson Pro";
const STYLE_VERSION: u8 = 7;

static SYSTEM_LANGUAGE: std::sync::OnceLock<Language> = std::sync::OnceLock::new();

impl Language {
    #[must_use]
    pub fn resolved(self) -> Self {
        match self {
            Self::System => SYSTEM_LANGUAGE.get().copied().unwrap_or(Self::En),
            explicit => explicit,
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
#[serde(transparent)]
pub struct FontName(SharedString);

impl FontName {
    fn new(value: SharedString) -> Option<Self> {
        let name = value.as_str();
        (!name.is_empty()
            && name.len() <= MAX_FONT_FAMILY_BYTES
            && name.trim() == name
            && !name.eq_ignore_ascii_case(SYSTEM_FONT_FAMILY)
            && !name.chars().any(char::is_control))
        .then_some(Self(value))
    }
}

impl<'de> Deserialize<'de> for FontName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(SharedString::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("invalid font family"))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Typeface {
    #[default]
    System,
    Sans,
    Serif,
    Family(FontName),
}

impl Typeface {
    fn canonical(self) -> Self {
        match self {
            Self::Family(name) if name.0 == PLEX_SANS => Self::Sans,
            Self::Family(name) if name.0 == SERIF_FAMILY => Self::Serif,
            font => font,
        }
    }

    #[must_use]
    pub fn family(&self) -> SharedString {
        match self {
            Self::System => SYSTEM_FONT_FAMILY.into(),
            Self::Sans => PLEX_SANS.into(),
            Self::Serif => SERIF_FAMILY.into(),
            Self::Family(name) => name.0.clone(),
        }
    }

    #[must_use]
    pub fn unavailable(&self, catalog: &FontCatalog) -> bool {
        matches!(self, Self::Family(name) if catalog.find(name).is_none())
    }

    pub fn effective(&self, cx: &mut App) -> SharedString {
        match self {
            Self::Family(name) => FontCatalog::get(cx)
                .find(name)
                .map_or_else(|| Self::System.family(), |name| name.0.clone()),
            _ => self.family(),
        }
    }
}

// Per-App runtime state only. Never serialize or log the system's font list.
#[derive(Debug)]
pub struct FontCatalog(Vec<FontName>);

impl Global for FontCatalog {}

impl FontCatalog {
    pub fn get(cx: &mut App) -> &Self {
        Self::get_or_load(cx, |cx| cx.text_system().all_font_names())
    }

    pub fn get_or_load(cx: &mut App, load: impl FnOnce(&App) -> Vec<String>) -> &Self {
        if !cx.has_global::<Self>() {
            let catalog = Self::from_names(load(cx));
            cx.set_global(catalog);
        }
        cx.global::<Self>()
    }

    fn from_names(names: Vec<String>) -> Self {
        // Some native backends only enumerate installed fonts, not registered app fonts.
        // Prefer the shipped spelling when both lists describe the same family.
        let mut names = crate::assets::BUNDLED_FONTS
            .iter()
            .map(|&(name, _)| FontName(name.into()))
            .chain(
                names
                    .into_iter()
                    .filter_map(|name| FontName::new(name.into())),
            )
            .collect::<Vec<_>>();
        names.sort_by_cached_key(|name| Self::folded(&name.0).collect::<String>());
        names.dedup_by(|a, b| Self::folded(&a.0).eq(Self::folded(&b.0)));
        Self(names)
    }

    fn folded(name: &str) -> impl Iterator<Item = char> {
        name.chars().flat_map(char::to_lowercase)
    }

    fn find(&self, name: &FontName) -> Option<&FontName> {
        self.0
            .binary_search_by(|family| Self::folded(&family.0).cmp(Self::folded(&name.0)))
            .ok()
            .map(|i| &self.0[i])
    }

    /// Match a persisted name to the actual picker row without rewriting the preference.
    pub fn selected(&self, value: &Typeface) -> Typeface {
        match value {
            Typeface::Family(name) => self
                .find(name)
                .cloned()
                .map(Typeface::Family)
                .map_or_else(|| value.clone(), Typeface::canonical),
            _ => value.clone(),
        }
    }

    pub fn choices(&self) -> impl Iterator<Item = Typeface> + '_ {
        std::iter::once(Typeface::System).chain(
            self.0
                .iter()
                .cloned()
                .map(|name| Typeface::Family(name).canonical()),
        )
    }
}

/// User-selected client size in logical pixels, independent of DPI and text size.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WindowSizePreset {
    #[serde(alias = "compact")]
    Standard,
    #[default]
    Large,
    ExtraLarge,
}

impl WindowSizePreset {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Large, Self::ExtraLarge];

    #[must_use]
    pub const fn dimensions(self) -> (u16, u16) {
        match self {
            Self::Standard => (1280, 720),
            Self::Large => (1600, 900),
            Self::ExtraLarge => (1920, 1080),
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard (1280 × 720)",
            Self::Large => "Large (1600 × 900)",
            Self::ExtraLarge => "Extra Large (1920 × 1080)",
        }
    }
}

/// Screen-local availability, not a saved choice. The shell publishes this
/// from its actual client budget (work area minus native frame, at active DPI).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowSizeAvailability {
    #[default]
    Unknown,
    BelowStandard,
    Fits(WindowSizePreset),
}

impl Global for WindowSizeAvailability {}

impl WindowSizeAvailability {
    #[must_use]
    pub fn from_client_budget(budget: Option<Size<Pixels>>) -> Self {
        let Some(budget) = budget else {
            return Self::Unknown;
        };
        WindowSizePreset::ALL
            .into_iter()
            .rev()
            .find(|preset| {
                let (width, height) = preset.dimensions();
                px(f32::from(width)) <= budget.width && px(f32::from(height)) <= budget.height
            })
            .map_or(Self::BelowStandard, Self::Fits)
    }

    #[must_use]
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    #[must_use]
    pub fn fits(self, preset: WindowSizePreset) -> bool {
        let Self::Fits(largest) = self else {
            return false;
        };
        let (width, height) = preset.dimensions();
        let (maximum_width, maximum_height) = largest.dimensions();
        width <= maximum_width && height <= maximum_height
    }

    /// On an unmeasured display, keep the ordinary Standard/Large choices as
    /// preferences, not fit claims. Extra Large requires a verified budget.
    /// Standard remains selectable even on a display too small for any preset.
    #[must_use]
    pub fn offers(self, preset: WindowSizePreset) -> bool {
        preset == WindowSizePreset::Standard
            || (self == Self::Unknown && preset == WindowSizePreset::Large)
            || self.fits(preset)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Style {
    version: u8,
    pub color_scheme: Preference,
    pub light_theme: LightTheme,
    pub dark_theme: DarkTheme,
    pub language: Language,
    pub font: Typeface,
    pub size: u8,
    pub reduce_motion: bool,
    #[serde(default)]
    pub window_size: WindowSizePreset,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            version: STYLE_VERSION,
            color_scheme: Preference::Dark,
            light_theme: LightTheme::Default,
            dark_theme: DarkTheme::Default,
            language: Language::System,
            font: Typeface::System,
            size: 16,
            reduce_motion: false,
            window_size: WindowSizePreset::default(),
        }
    }
}

impl Global for Style {}

impl Style {
    #[must_use]
    pub const fn with_language(mut self, language: Language) -> Self {
        self.language = language;
        self
    }

    #[must_use]
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    #[must_use]
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() > MAX_BYTES as usize {
            return None;
        }
        let mut style = serde_json::from_slice::<Self>(data).ok()?;
        if style.version != STYLE_VERSION || !matches!(style.size, 14 | 16 | 18) {
            return None;
        }
        style.font = style.font.canonical();
        Some(style)
    }

    fn read(path: &Path) -> io::Result<Self> {
        let mut buf = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut buf)?;
        Self::parse(&buf).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
    }
}

#[derive(Clone, Debug)]
pub enum Edit {
    Preview(Style),
    Apply(Style),
}

#[derive(Debug)]
pub struct PreferenceWrites {
    path: PathBuf,
    pending: Mutex<Option<Style>>,
    writer: Mutex<()>,
}

impl PreferenceWrites {
    #[must_use]
    pub fn install(path: PathBuf, app: &App) -> Arc<Self> {
        let writes = Arc::new(Self {
            path,
            pending: Mutex::new(None),
            writer: Mutex::new(()),
        });
        // The last window can disappear before its queued tasks run.
        let on_exit = Arc::clone(&writes);
        app.on_app_quit(move |_| {
            if let Err(error) = on_exit.flush() {
                w2g_core::logging::log_error(
                    "desktop.window",
                    Some("studio_preferences_failed"),
                    &[],
                    &error.to_string(),
                );
            }
            std::future::ready(())
        })
        .detach();
        writes
    }

    /// Stage the latest saved preference snapshot for background persistence.
    pub fn stage(&self, style: Style) {
        *lock_mutex(&self.pending) = Some(style);
    }

    /// Flush the most recently staged preference snapshot atomically to disk.
    pub fn flush(&self) -> io::Result<()> {
        // Wait for earlier disk I/O without making Apply wait for it.
        let _writer = lock_mutex(&self.writer);
        let Some(style) = lock_mutex(&self.pending).take() else {
            return Ok(());
        };
        if let Err(error) = write_json_atomic(&self.path, &style) {
            lock_mutex(&self.pending).get_or_insert(style);
            return Err(error);
        }
        Ok(())
    }
}

/// Read saved Studio preferences before starting the native event loop and return
/// a closure that installs them into the GPUI `App`.
pub fn load_into_app(
    runtime: &w2g_desktop::runtime::DesktopRuntime,
) -> impl FnOnce(&mut App) + use<> {
    SYSTEM_LANGUAGE
        .get_or_init(|| Language::from_locale(&sys_locale::get_locale().unwrap_or_default()));
    let style = Style::read(&runtime.preferences_path());
    move |cx| {
        match style {
            Ok(value) => cx.set_global(value),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => w2g_core::logging::log_error(
                "desktop.window",
                Some("studio_preferences_failed"),
                &[],
                &e.to_string(),
            ),
        }
        crate::locale::apply_component_locale(Style::current(cx).language);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_round_trips_native_fields_and_rejects_legacy_or_unknown_schemas() {
        let style = Style {
            color_scheme: Preference::System,
            light_theme: LightTheme::AuroraLight,
            dark_theme: DarkTheme::SolarizedDark,
            language: Language::Vi,
            font: Typeface::Serif,
            size: 18,
            reduce_motion: true,
            ..Style::default()
        };
        let bytes = serde_json::to_vec(&style).unwrap();
        assert_eq!(Style::parse(&bytes), Some(style.clone()));

        let mut value = serde_json::to_value(&style).unwrap();
        assert_eq!(value["version"], STYLE_VERSION);
        value["font"] = serde_json::json!({"family": "Ứng dụng 字体"});
        assert_eq!(
            Style::parse(&serde_json::to_vec(&value).unwrap())
                .unwrap()
                .font
                .family(),
            "Ứng dụng 字体"
        );
        for bad_font in ["", " Bad", "Bad ", "Bad\u{0}", "Bad\n", SYSTEM_FONT_FAMILY] {
            value["font"]["family"] = bad_font.into();
            assert!(Style::parse(&serde_json::to_vec(&value).unwrap()).is_none());
        }
        value["font"]["family"] = "x".repeat(MAX_FONT_FAMILY_BYTES + 1).into();
        assert!(Style::parse(&serde_json::to_vec(&value).unwrap()).is_none());

        for legacy_or_invalid in [
            r#"{"version":5,"theme":"dark","palette":"solarized-dark","language":"en","font":"system","size":16,"reduce_motion":false}"#,
            r#"{"version":4,"theme":"dark","palette":"classic","language":"en","font":"system","size":16,"compact":false,"contrast":false,"reduce_motion":false}"#,
            r#"{"version":1,"theme":"system","language":"vi","font":"serif","size":18,"compact":true,"contrast":false,"reduce_motion":true,"accent":[7399375,24915]}"#,
            &String::from_utf8(bytes.clone())
                .unwrap()
                .replace("solarized-dark", "aurora-light"),
            &String::from_utf8(bytes)
                .unwrap()
                .replace("aurora-light", "untrusted-custom"),
        ] {
            assert!(
                Style::parse(legacy_or_invalid.as_bytes()).is_none(),
                "{legacy_or_invalid}"
            );
        }
    }

    #[test]
    fn version_six_is_rejected_without_rewriting_saved_file() {
        let previous = br#"{"version":6,"color_scheme":"dark","light_theme":"default","dark_theme":"solarized-dark","language":"vi","font":"serif","size":18,"reduce_motion":true}"#;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("preferences.json");
        std::fs::write(&path, previous).unwrap();
        assert_eq!(
            Style::read(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&path).unwrap(), previous);

        // Even a valid named preset must not make a v6 file a v7 file.
        let mut value: serde_json::Value = serde_json::from_slice(previous).unwrap();
        value["window_size"] = serde_json::json!("large");
        assert!(Style::parse(&serde_json::to_vec(&value).unwrap()).is_none());
    }

    #[test]
    fn large_is_the_default_for_a_fresh_style_or_missing_size_key() {
        let expected = Style::default();
        assert_eq!(expected.window_size, WindowSizePreset::Large);
        let mut without_size = serde_json::to_value(&expected).unwrap();
        without_size.as_object_mut().unwrap().remove("window_size");
        assert_eq!(
            Style::parse(&serde_json::to_vec(&without_size).unwrap()),
            Some(expected)
        );
    }

    #[test]
    fn measured_client_budget_offers_only_sizes_that_fit_both_axes() {
        use WindowSizePreset::{ExtraLarge, Large, Standard};
        use gpui::size;

        for (budget, expected) in [
            (None, WindowSizeAvailability::Unknown),
            (
                Some(size(px(960.), px(560.))),
                WindowSizeAvailability::BelowStandard,
            ),
            (
                Some(size(px(1280.), px(720.))),
                WindowSizeAvailability::Fits(Standard),
            ),
            (
                Some(size(px(1904.), px(992.))),
                WindowSizeAvailability::Fits(Large),
            ),
            (
                Some(size(px(1919.), px(1080.))),
                WindowSizeAvailability::Fits(Large),
            ),
            (
                Some(size(px(1920.), px(1079.))),
                WindowSizeAvailability::Fits(Large),
            ),
            (
                Some(size(px(1920.), px(1080.))),
                WindowSizeAvailability::Fits(ExtraLarge),
            ),
            (
                Some(size(px(2544.), px(1352.))),
                WindowSizeAvailability::Fits(ExtraLarge),
            ),
        ] {
            let availability = WindowSizeAvailability::from_client_budget(budget);
            assert_eq!(availability, expected);
            assert!(availability.offers(Standard));
            assert_eq!(
                availability.offers(Large),
                matches!(
                    expected,
                    WindowSizeAvailability::Unknown
                        | WindowSizeAvailability::Fits(Large | ExtraLarge)
                )
            );
            assert_eq!(
                availability.offers(ExtraLarge),
                expected == WindowSizeAvailability::Fits(ExtraLarge)
            );
        }
    }

    #[test]
    fn legacy_compact_preference_reads_as_standard_without_rewriting_the_file() {
        let expected = Style {
            language: Language::Vi,
            size: 18,
            reduce_motion: true,
            window_size: WindowSizePreset::Standard,
            ..Style::default()
        };
        let mut previous = serde_json::to_value(&expected).unwrap();
        previous["window_size"] = serde_json::json!("compact");
        let bytes = serde_json::to_vec(&previous).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("preferences.json");
        std::fs::write(&path, &bytes).unwrap();
        let parsed = Style::read(&path).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            serde_json::to_value(parsed).unwrap()["window_size"],
            "standard"
        );
    }

    #[test]
    fn version_seven_keeps_settings_and_only_a_named_preset_round_trips() {
        let current = br#"{"version":7,"color_scheme":"dark","light_theme":"default","dark_theme":"solarized-dark","language":"vi","font":"serif","size":18,"reduce_motion":true,"window_size":"standard"}"#;
        let style = Style::parse(current).expect("current v7 style");
        assert_eq!(style.window_size, WindowSizePreset::Standard);
        assert_eq!(style.language, Language::Vi);
        assert_eq!(style.dark_theme, DarkTheme::SolarizedDark);
        assert_eq!(style.font, Typeface::Serif);
        assert_eq!(style.size, 18);
        assert!(style.reduce_motion);
        for preset in WindowSizePreset::ALL {
            let mut changed = style.clone();
            changed.window_size = preset;
            let value = serde_json::to_value(&changed).unwrap();
            assert_eq!(value["version"], STYLE_VERSION);
            assert_eq!(
                Style::parse(&serde_json::to_vec(&value).unwrap()),
                Some(changed)
            );
        }
        let mut invalid = serde_json::to_value(style).unwrap();
        invalid["window_size"] = serde_json::json!({"width": 1600, "height": 900});
        assert!(Style::parse(&serde_json::to_vec(&invalid).unwrap()).is_none());
    }

    #[test]
    fn only_plex_sans_is_bundled_and_old_named_plex_choices_remain_device_local() {
        let offline = FontCatalog::from_names(vec![]);
        assert_eq!(
            offline
                .choices()
                .map(|font| font.family().to_string())
                .filter(|family| family.starts_with("IBM Plex"))
                .collect::<Vec<_>>(),
            [PLEX_SANS]
        );
        assert_eq!(Typeface::Serif.family(), "Crimson Pro");
        // Explicit names differ from the saved "serif" shortcut. Never rewrite
        // these to a different family; an OS-installed face is still usable.
        for old in ["IBM Plex Serif", "IBM Plex Mono"] {
            let mut json =
                serde_json::to_value(Style::default().with_language(Language::Vi)).unwrap();
            json["font"] = serde_json::json!({"family": old});
            let saved = Style::parse(&serde_json::to_vec(&json).unwrap()).unwrap();
            assert_eq!(saved.language, Language::Vi);
            assert!(saved.font.unavailable(&offline));
            assert_eq!(serde_json::to_value(&saved).unwrap(), json);
            let installed = FontCatalog::from_names(vec![old.into()]);
            assert!(!saved.font.unavailable(&installed));
            assert_eq!(installed.selected(&saved.font).family(), old);
            assert!(installed.choices().any(|f| f == saved.font));
        }
    }

    #[test]
    fn system_is_pinned_above_one_sorted_list_of_bundled_and_installed_families() {
        let saved_alias: Typeface =
            serde_json::from_value(serde_json::json!({"family":"LEXEND"})).unwrap();
        let catalog = FontCatalog::from_names(
            [
                "zulu",
                "Alpha",
                "beta",
                "aLPHa",
                "LEXEND",
                PLEX_SANS,
                "ibm plex serif",
                "",
                SYSTEM_FONT_FAMILY,
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        let choices: Vec<_> = catalog.choices().collect();
        assert_eq!(choices[0], Typeface::System);
        assert_eq!(
            choices
                .iter()
                .skip(1)
                .map(|f| f.family().to_string())
                .collect::<Vec<_>>(),
            [
                "Alpha",
                "Be Vietnam Pro",
                "beta",
                "Crimson Pro",
                PLEX_SANS,
                "ibm plex serif",
                "Lexend",
                "Lora",
                "Space Mono",
                "zulu"
            ]
        );
        assert!(choices.contains(&Typeface::Sans) && choices.contains(&Typeface::Serif));
        assert!(!saved_alias.unavailable(&catalog));
        assert_eq!(catalog.selected(&saved_alias).family(), "Lexend");
        assert_eq!(
            serde_json::to_value(saved_alias).unwrap(),
            serde_json::json!({"family":"LEXEND"})
        );
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn cached_catalog_keeps_unavailable_preferences_and_never_serializes_unselected_names(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let catalog = FontCatalog::get_or_load(cx, |_| {
                ["Unused fixture font", PLEX_SANS, "", "Unused fixture font"]
                    .map(str::to_owned)
                    .to_vec()
            });
            assert_eq!(
                catalog.choices().count(),
                crate::assets::BUNDLED_FONTS.len() + 2
            );
            let font = Typeface::Family(FontName::new("Not installed Ảnh".into()).unwrap());
            assert!(font.unavailable(catalog));
            FontCatalog::get_or_load(cx, |_| panic!("must reuse the first catalog"));
            assert_eq!(font.effective(cx), SYSTEM_FONT_FAMILY);
            let style = Style {
                font,
                ..Style::default()
            };
            let exported = serde_json::to_string(&style).unwrap();
            assert!(!exported.contains("Unused fixture font"));
            assert_eq!(Style::parse(exported.as_bytes()), Some(style));
        });
    }

    #[test]
    fn language_follows_the_primary_subtag_and_defaults_to_english() {
        for locale in ["vi", "VI-VN", "vi_VN.UTF-8", "vi.UTF-8", "vi@latin"] {
            assert_eq!(Language::from_locale(locale), Language::Vi);
        }
        for locale in ["", "en-GB", "C", "POSIX", "video"] {
            assert_eq!(Language::from_locale(locale), Language::En);
        }
    }

    #[test]
    fn every_language_choice_round_trips_its_saved_id() {
        for &(language, _) in Language::CHOICES {
            let style = Style {
                language,
                ..Style::default()
            };
            let json = serde_json::to_vec(&style).unwrap();
            assert_eq!(Style::parse(&json), Some(style));
            if language != Language::System {
                let id = serde_json::to_value(language).unwrap();
                assert_eq!(Language::from_locale(id.as_str().unwrap()), language);
            }
        }
    }

    #[test]
    fn local_preferences_file_is_bounded_and_rejects_private_or_invalid_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("studio-preferences.json");
        let mut style = Style {
            size: 18,
            language: Language::Vi,
            ..Style::default()
        };
        write_json_atomic(&path, &style).unwrap();
        assert_eq!(Style::read(&path).unwrap(), style);
        let mut value = serde_json::to_value(&style).unwrap();
        value["config_path"] = "private".into();
        assert!(Style::parse(&serde_json::to_vec(&value).unwrap()).is_none());
        assert!(Style::parse(&vec![b' '; 4097]).is_none());
        for size in [0, 20] {
            style.size = size;
            assert!(Style::parse(&serde_json::to_vec(&style).unwrap()).is_none());
        }
    }
}
