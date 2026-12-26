//! Offline Studio palettes registered with GPUI Kit's native theme schema.

use gpui_component::ThemeMode::{Dark, Light};
use gpui_component::{ThemeMode, ThemeRegistry};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum PaletteId {
    Aurora,
    Ayu,
    Catppuccin,
    Solarized,
}

/// Stable device-local identity, independent of the display label and system mode.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Choice {
    #[default]
    Default,
    AuroraLight,
    AyuLight,
    AyuDark,
    CatppuccinLatte,
    CatppuccinMocha,
    CatppuccinFrappe,
    CatppuccinMacchiato,
    SolarizedLight,
    SolarizedDark,
}

impl Choice {
    pub(super) fn variants() -> impl Iterator<Item = &'static Variant> {
        PALETTES.iter().flat_map(|family| family.variants)
    }

    /// Keep the exact saved variant when its mode matches; otherwise select
    /// its family's partner. A missing partner uses GPUI Kit's Default theme,
    /// not the wrong mode.
    pub(super) fn resolve(self, mode: ThemeMode) -> Option<Variant> {
        PALETTES.iter().find_map(|family| {
            let saved = family.variants.iter().find(|item| item.id == self)?;
            if saved.mode == mode {
                Some(*saved)
            } else {
                family.default_variant(mode)
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Variant {
    pub(super) id: Choice,
    pub(super) name: &'static str,
    pub(super) mode: ThemeMode,
}

impl Variant {
    const fn new(id: Choice, name: &'static str, mode: ThemeMode) -> Self {
        Self { id, name, mode }
    }
}

pub(super) struct Palette {
    pub(super) id: PaletteId,
    pub(super) variants: &'static [Variant],
    json: &'static str,
}

impl Palette {
    /// The first variant in each mode is the default. If absent, keep the app's
    /// standard palette for that mode rather than switching light/dark.
    pub(super) fn default_variant(&self, mode: ThemeMode) -> Option<Variant> {
        self.variants
            .iter()
            .copied()
            .find(|variant| variant.mode == mode)
    }
}

pub(super) const PALETTES: &[Palette] = &[
    Palette {
        id: PaletteId::Aurora,
        variants: &[Variant::new(Choice::AuroraLight, "Aurora Light", Light)],
        json: include_str!("../../../assets/themes/aurora.json"),
    },
    Palette {
        id: PaletteId::Ayu,
        variants: &[
            Variant::new(Choice::AyuLight, "Ayu Light", Light),
            Variant::new(Choice::AyuDark, "Ayu Dark", Dark),
        ],
        json: include_str!("../../../assets/themes/ayu.json"),
    },
    Palette {
        id: PaletteId::Catppuccin,
        variants: &[
            Variant::new(Choice::CatppuccinLatte, "Catppuccin Latte", Light),
            Variant::new(Choice::CatppuccinMocha, "Catppuccin Mocha", Dark),
            Variant::new(Choice::CatppuccinFrappe, "Catppuccin Frappe", Dark),
            Variant::new(Choice::CatppuccinMacchiato, "Catppuccin Macchiato", Dark),
        ],
        json: include_str!("../../../assets/themes/catppuccin.json"),
    },
    Palette {
        id: PaletteId::Solarized,
        variants: &[
            Variant::new(Choice::SolarizedLight, "Solarized Light", Light),
            Variant::new(Choice::SolarizedDark, "Solarized Dark", Dark),
        ],
        json: include_str!("../../../assets/themes/solarized.json"),
    },
];

/// Build a private registry. An imported theme with the same display name
/// cannot replace a bundled palette in this registry.
pub(super) fn load_registry() -> Result<ThemeRegistry, String> {
    let mut registry = ThemeRegistry::default();
    for palette in PALETTES {
        registry
            .load_themes_from_str(palette.json)
            .map_err(|error| format!("{:?}: {error}", palette.id))?;
    }
    Ok(registry)
}

struct BundledRegistry(ThemeRegistry);
impl gpui::Global for BundledRegistry {}

pub(super) fn config(
    choice: Choice,
    mode: ThemeMode,
    cx: &mut gpui::App,
) -> Option<std::rc::Rc<gpui_component::ThemeConfig>> {
    let variant = choice.resolve(mode)?;
    if !cx.has_global::<BundledRegistry>() {
        let registry = load_registry()
            .inspect_err(|error| {
                w2g_core::logging::log_error(
                    "desktop.window",
                    Some("studio_bundled_theme_failed"),
                    &[],
                    error,
                );
            })
            .ok()?;
        cx.set_global(BundledRegistry(registry));
    }
    cx.global::<BundledRegistry>()
        .0
        .themes()
        .get(variant.name)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::{Theme, try_parse_color};
    use std::collections::HashSet;

    #[test]
    fn saved_variant_stays_selected_across_scheme_changes() {
        let saved = Choice::CatppuccinFrappe;
        assert_eq!(
            saved.resolve(Light).map(|v| v.id),
            Some(Choice::CatppuccinLatte)
        );
        assert_eq!(saved.resolve(Dark).map(|v| v.id), Some(saved));
        assert_eq!(Choice::AuroraLight.resolve(Dark), None);
        assert_eq!(Choice::Default.resolve(Light), None);
    }

    #[test]
    fn native_registry_loads_each_declared_variant_without_changing_fonts() {
        let registry = load_registry().expect("parse bundled palettes through GPUI Kit");
        let variants = PALETTES.iter().flat_map(|palette| palette.variants.iter());
        let mut ids = Vec::new();
        let mut names = HashSet::new();
        for variant in variants {
            assert!(!ids.contains(&variant.id));
            ids.push(variant.id);
            assert!(names.insert(variant.name));
            let config = &registry.themes()[variant.name];
            assert_eq!(config.mode, variant.mode);
            assert!(registry.theme_path(variant.name).is_none());
            let background = config
                .colors
                .background
                .as_deref()
                .expect("defined background");
            assert!(config.font_family.is_none());
            assert!(config.font_size.is_none());
            assert!(config.mono_font_family.is_none());
            assert!(config.mono_font_size.is_none());

            let mut theme = Theme::default();
            theme.apply_config(config);
            assert_eq!(theme.theme_name(), &config.name);
            assert_eq!(
                theme.background,
                try_parse_color(background).expect("valid background")
            );
        }
        assert_eq!(names.len(), registry.themes().len());
    }

    #[test]
    fn family_ids_and_mode_defaults_are_stable() {
        let expected = [
            (PaletteId::Aurora, "aurora", "Aurora Light", None),
            (PaletteId::Ayu, "ayu", "Ayu Light", Some("Ayu Dark")),
            (
                PaletteId::Catppuccin,
                "catppuccin",
                "Catppuccin Latte",
                Some("Catppuccin Mocha"),
            ),
            (
                PaletteId::Solarized,
                "solarized",
                "Solarized Light",
                Some("Solarized Dark"),
            ),
        ];
        assert_eq!(PALETTES.len(), expected.len());
        for (palette, (id, code, light, dark)) in PALETTES.iter().zip(expected) {
            assert_eq!(palette.id, id);
            assert_eq!(serde_json::to_value(id).expect("serializable ID"), code);
            assert_eq!(
                serde_json::from_value::<PaletteId>(serde_json::Value::from(code))
                    .expect("known ID"),
                id
            );
            assert_eq!(
                palette.default_variant(Light).map(|variant| variant.name),
                Some(light)
            );
            assert_eq!(
                palette.default_variant(Dark).map(|variant| variant.name),
                dark
            );
        }
    }
}
