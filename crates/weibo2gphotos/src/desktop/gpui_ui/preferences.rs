//! Device-local Studio choices. Never include library, account or job data here.
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::{App, AppContext as _, Context, Global, Window};
use serde::{Deserialize, Serialize};
use w2g_core::lock_mutex;
use w2g_core::paths::write_json_atomic;

pub(super) use super::locale::Language;
use super::{
    StudioRoot,
    appearance::Choice,
    theme::{self, Preference},
};

const MAX_BYTES: u64 = 4096;

static SYSTEM_LANGUAGE: std::sync::OnceLock<Language> = std::sync::OnceLock::new();

impl Language {
    pub(super) fn resolved(self) -> Self {
        match self {
            Self::System => SYSTEM_LANGUAGE.get().copied().unwrap_or(Self::En),
            explicit => explicit,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Typeface {
    #[default]
    System,
    Sans,
    Serif,
}

impl Typeface {
    pub(super) const fn family(self) -> &'static str {
        match self {
            Self::System => ".SystemUIFont",
            Self::Sans => "IBM Plex Sans",
            Self::Serif => "IBM Plex Serif",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Style {
    version: u8,
    pub(super) theme: Preference,
    pub(super) palette: Choice,
    pub(super) language: Language,
    pub(super) font: Typeface,
    pub(super) size: u8,
    pub(super) compact: bool,
    pub(super) contrast: bool,
    pub(super) reduce_motion: bool,
    pub(super) accent: Option<[u32; 2]>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            version: 2,
            palette: Choice::Classic,
            theme: Preference::Dark,
            language: Language::System,
            font: Typeface::System,
            size: 16,
            compact: false,
            contrast: false,
            reduce_motion: false,
            accent: None,
        }
    }
}

impl Global for Style {}

// Parse the old schema directly: unknown and duplicate fields remain errors.
// In particular a v1 document cannot smuggle in a v2 palette field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyStyle {
    version: u8,
    theme: Preference,
    language: Language,
    font: Typeface,
    size: u8,
    compact: bool,
    contrast: bool,
    reduce_motion: bool,
    accent: Option<[u32; 2]>,
}

impl LegacyStyle {
    fn migrate(self) -> Option<Style> {
        (self.version == 1).then_some(Style {
            version: 2,
            theme: self.theme,
            palette: Choice::Classic,
            language: self.language,
            font: self.font,
            size: self.size,
            compact: self.compact,
            contrast: self.contrast,
            reduce_motion: self.reduce_motion,
            accent: self.accent,
        })
    }
}

impl Style {
    pub(super) fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub(super) fn parse(data: &[u8]) -> Option<Self> {
        if data.len() > MAX_BYTES as usize {
            return None;
        }
        let style = match serde_json::from_slice::<Self>(data) {
            Ok(style) => style,
            Err(_) => serde_json::from_slice::<LegacyStyle>(data)
                .ok()?
                .migrate()?,
        };
        if style.version != 2 || !matches!(style.size, 14 | 16 | 18) {
            return None;
        }
        if let Some([dark, light]) = style.accent
            && (dark > 0xff_ffff
                || light > 0xff_ffff
                || luminance(dark) < 0.40
                || luminance(light) > 0.13)
        {
            return None;
        }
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

fn luminance(rgb: u32) -> f32 {
    let channel = |shift: u32| {
        let c = ((rgb >> shift) & 255) as f32 / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Preview(Style),
    Apply,
}

pub(super) struct PreferenceWrites {
    path: PathBuf,
    pending: Mutex<Option<Style>>,
    writer: Mutex<()>,
}

impl PreferenceWrites {
    pub(super) fn install(path: PathBuf, app: &App) -> Arc<Self> {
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

    fn flush(&self) -> io::Result<()> {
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

impl StudioRoot {
    // Called before the native event loop starts.
    pub(crate) fn load_preferences(
        runtime: &crate::desktop::runtime::DesktopRuntime,
    ) -> impl FnOnce(&mut App) + use<> {
        SYSTEM_LANGUAGE
            .get_or_init(|| Language::from_locale(&sys_locale::get_locale().unwrap_or_default()));
        let style = Style::read(&runtime.preferences_path());
        move |cx| match style {
            Ok(value) => cx.set_global(value),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => w2g_core::logging::log_error(
                "desktop.window",
                Some("studio_preferences_failed"),
                &[],
                &e.to_string(),
            ),
        }
    }

    pub(super) fn change_style(
        &mut self,
        style: Style,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.theme = style.theme;
        theme::update(cx, style, window.appearance());
        cx.refresh_windows();
    }

    pub(super) fn save_style(&mut self, cx: &mut Context<'_, Self>) {
        let writes = Arc::clone(&self.preferences);
        *lock_mutex(&writes.pending) = Some(Style::current(cx));
        let previous = self.style_write.take();
        self.style_write = Some(cx.spawn(async move |root, cx| {
            if let Some(task) = previous {
                task.await;
            }
            let result = cx.background_spawn(async move { writes.flush() }).await;
            let _ = root.update(cx, |root, cx| {
                root.style_failed = result.is_err();
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_colors_and_font_survive_migration_without_accepting_mixed_schemas() {
        let old = r#"{"version":1,"theme":"system","language":"vi","font":"serif","size":18,"compact":true,"contrast":false,"reduce_motion":true,"accent":[7399375,24915]}"#;
        let migrated = Style::parse(old.as_bytes()).unwrap();
        assert_eq!(migrated.palette, Choice::Classic);
        assert_eq!(migrated.accent, Some([0x70_e7cf, 0x00_6153]));
        assert_eq!(migrated.font, Typeface::Serif);
        assert_eq!(migrated.theme, Preference::System);
        let next = Style {
            palette: Choice::SolarizedDark,
            ..migrated
        };
        let bytes = serde_json::to_vec(&next).unwrap();
        assert_eq!(Style::parse(&bytes), Some(next));
        for bad in [
            old.replace("1,", "2,"),
            old.replace("1,", "1,\"palette\":\"classic\","),
            old.replace("1,", "1,\"version\":1,"),
            String::from_utf8(bytes)
                .unwrap()
                .replace("solarized-dark", "untrusted-custom"),
        ] {
            assert!(Style::parse(bad.as_bytes()).is_none(), "{bad}");
        }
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
    fn local_theme_import_is_bounded_and_cannot_carry_private_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("studio-preferences.json");
        let mut style = Style {
            size: 18,
            language: Language::Vi,
            accent: Some([0x70_e7cf, 0x00_6153]),
            ..Style::default()
        };
        write_json_atomic(&path, &style).unwrap();
        assert_eq!(Style::read(&path).unwrap(), style);
        let mut value = serde_json::to_value(style).unwrap();
        value["config_path"] = "private".into();
        assert!(Style::parse(&serde_json::to_vec(&value).unwrap()).is_none());
        assert!(Style::parse(&vec![b' '; 4097]).is_none());
        for (size, accent) in [
            (0, None),
            (20, None),
            (16, Some([0, 0xff_ffff])),
            (16, Some([0x100_0000, 0])),
        ] {
            style.size = size;
            style.accent = accent;
            assert!(Style::parse(&serde_json::to_vec(&style).unwrap()).is_none());
        }
    }
}
