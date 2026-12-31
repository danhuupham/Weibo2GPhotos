//! Offline Studio themes registered with GPUI Kit's native theme schema.

use gpui_component::ThemeMode::{Dark, Light};
use gpui_component::{ThemeMode, ThemeRegistry};
use serde::{Deserialize, Serialize};

/// Stable device-local Light theme choice.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LightTheme {
    #[default]
    Default,
    AuroraLight,
    AyuLight,
    CatppuccinLatte,
    EverforestLight,
    FlexokiLight,
    MellifluousLight,
    SolarizedLight,
}

impl LightTheme {
    pub const VARIANTS: &'static [ThemeVariant<Self>] = &[
        ThemeVariant::new(Self::AuroraLight, "Aurora Light"),
        ThemeVariant::new(Self::AyuLight, "Ayu Light"),
        ThemeVariant::new(Self::CatppuccinLatte, "Catppuccin Latte"),
        ThemeVariant::new(Self::EverforestLight, "Everforest Light"),
        ThemeVariant::new(Self::FlexokiLight, "Flexoki Light"),
        ThemeVariant::new(Self::MellifluousLight, "Mellifluous Light"),
        ThemeVariant::new(Self::SolarizedLight, "Solarized Light"),
    ];

    #[must_use]
    pub fn theme_name(self) -> Option<&'static str> {
        Self::VARIANTS
            .iter()
            .find(|variant| variant.id == self)
            .map(|variant| variant.name)
    }
}

/// Stable device-local Dark theme choice.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DarkTheme {
    #[default]
    Default,
    AyuDark,
    CatppuccinFrappe,
    CatppuccinMacchiato,
    CatppuccinMocha,
    EverforestDark,
    FlexokiDark,
    MellifluousDark,
    SolarizedDark,
    TokyoMoon,
    TokyoNight,
    TokyoStorm,
}

impl DarkTheme {
    pub const VARIANTS: &'static [ThemeVariant<Self>] = &[
        ThemeVariant::new(Self::AyuDark, "Ayu Dark"),
        ThemeVariant::new(Self::CatppuccinFrappe, "Catppuccin Frappe"),
        ThemeVariant::new(Self::CatppuccinMacchiato, "Catppuccin Macchiato"),
        ThemeVariant::new(Self::CatppuccinMocha, "Catppuccin Mocha"),
        ThemeVariant::new(Self::EverforestDark, "Everforest Dark"),
        ThemeVariant::new(Self::FlexokiDark, "Flexoki Dark"),
        ThemeVariant::new(Self::MellifluousDark, "Mellifluous Dark"),
        ThemeVariant::new(Self::SolarizedDark, "Solarized Dark"),
        ThemeVariant::new(Self::TokyoMoon, "Tokyo Moon"),
        ThemeVariant::new(Self::TokyoNight, "Tokyo Night"),
        ThemeVariant::new(Self::TokyoStorm, "Tokyo Storm"),
    ];

    #[must_use]
    pub fn theme_name(self) -> Option<&'static str> {
        Self::VARIANTS
            .iter()
            .find(|variant| variant.id == self)
            .map(|variant| variant.name)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThemeVariant<T> {
    pub id: T,
    pub name: &'static str,
}

impl<T> ThemeVariant<T> {
    const fn new(id: T, name: &'static str) -> Self {
        Self { id, name }
    }
}

const PALETTE_PACKS: &[(&str, &str)] = &[
    ("aurora", include_str!("../assets/themes/aurora.json")),
    ("ayu", include_str!("../assets/themes/ayu.json")),
    (
        "catppuccin",
        include_str!("../assets/themes/catppuccin.json"),
    ),
    (
        "everforest",
        include_str!("../assets/themes/everforest.json"),
    ),
    ("flexoki", include_str!("../assets/themes/flexoki.json")),
    (
        "mellifluous",
        include_str!("../assets/themes/mellifluous.json"),
    ),
    ("solarized", include_str!("../assets/themes/solarized.json")),
    (
        "tokyonight",
        include_str!("../assets/themes/tokyonight.json"),
    ),
];

pub fn all_variant_names() -> impl Iterator<Item = &'static str> {
    LightTheme::VARIANTS
        .iter()
        .map(|variant| variant.name)
        .chain(DarkTheme::VARIANTS.iter().map(|variant| variant.name))
}

/// Build a private registry. An imported theme with the same display name
/// cannot replace a bundled palette in this registry.
fn load_registry() -> Result<ThemeRegistry, String> {
    let mut registry = ThemeRegistry::default();
    for (id, json) in PALETTE_PACKS {
        registry
            .load_themes_from_str(json)
            .map_err(|error| format!("{id}: {error}"))?;
    }
    Ok(registry)
}

struct BundledRegistry(ThemeRegistry);
impl gpui::Global for BundledRegistry {}

pub fn config(
    light: LightTheme,
    dark: DarkTheme,
    mode: ThemeMode,
    cx: &mut gpui::App,
) -> Option<std::rc::Rc<gpui_component::ThemeConfig>> {
    let name = match mode {
        Light => light.theme_name(),
        Dark => dark.theme_name(),
    }?;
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
    cx.global::<BundledRegistry>().0.themes().get(name).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::{Theme, try_parse_color};
    use std::collections::HashSet;

    #[test]
    fn mode_scoped_choices_resolve_without_cross_mode_overrides() {
        assert_eq!(LightTheme::Default.theme_name(), None);
        assert_eq!(LightTheme::AuroraLight.theme_name(), Some("Aurora Light"));
        assert_eq!(
            LightTheme::CatppuccinLatte.theme_name(),
            Some("Catppuccin Latte")
        );
        assert_eq!(DarkTheme::Default.theme_name(), None);
        assert_eq!(
            DarkTheme::CatppuccinFrappe.theme_name(),
            Some("Catppuccin Frappe")
        );
        assert_eq!(
            DarkTheme::SolarizedDark.theme_name(),
            Some("Solarized Dark")
        );
    }

    #[test]
    fn native_registry_loads_each_declared_variant_with_matching_mode_and_no_font_overrides() {
        let registry = load_registry().expect("parse bundled palettes through GPUI Kit");
        assert!(LightTheme::VARIANTS.is_sorted_by_key(|v| v.name));
        assert!(DarkTheme::VARIANTS.is_sorted_by_key(|v| v.name));
        let mut names = HashSet::new();
        let expected = LightTheme::VARIANTS
            .iter()
            .map(|variant| (variant.name, Light))
            .chain(
                DarkTheme::VARIANTS
                    .iter()
                    .map(|variant| (variant.name, Dark)),
            );
        for (name, mode) in expected {
            assert!(names.insert(name));
            let config = &registry.themes()[name];
            assert_eq!(config.mode, mode);
            assert!(registry.theme_path(name).is_none());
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

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn default_blue_controls_and_sidebar_stay_readable_in_both_modes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{preferences::Style, theme};
        use gpui::WindowAppearance;

        let _locale = crate::locale::lock_component_locale_for_test();
        cx.update(|cx| {
            theme::init_kit(cx);
            let mut style = Style::default();
            style.color_scheme = theme::Preference::System;
            for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
                theme::update(cx, style.clone(), appearance);
                let theme = Theme::global(cx);
                let name = theme.theme_name();
                let rgb = theme.primary.to_rgb();
                assert!(
                    rgb.b > rgb.g && rgb.g > rgb.r,
                    "{name}: expected a blue primary"
                );
                for (state, fill) in [
                    ("primary", theme.button_primary),
                    ("hover", theme.button_primary_hover),
                    ("pressed", theme.button_primary_active),
                ] {
                    assert_contrast(name, state, theme.button_primary_foreground, fill, 4.5);
                }
                assert_contrast(
                    name,
                    "selected row",
                    theme.sidebar_accent_foreground,
                    theme.sidebar_accent,
                    4.5,
                );
                assert_contrast(name, "focus", theme.ring, theme.background, 3.0);
                assert_photo_status_palette(theme);
                assert_photo_caption_contrast(theme);
            }
        });
    }

    #[test]
    fn additional_palettes_keep_text_status_and_keyboard_focus_readable() {
        let registry = load_registry().unwrap();
        for name in [
            "Everforest Light",
            "Everforest Dark",
            "Flexoki Light",
            "Flexoki Dark",
            "Mellifluous Light",
            "Mellifluous Dark",
            "Tokyo Moon",
            "Tokyo Night",
            "Tokyo Storm",
        ] {
            let mut theme = Theme::default();
            theme.apply_config(&registry.themes()[name]);
            let canvas = theme.background;
            let muted_surface = canvas.blend(theme.muted);
            // Albums and Dashboard override Kit's default segmented track.
            let studio_track = canvas.blend(theme.foreground.opacity(0.06));
            let studio_active = studio_track.blend(theme.primary.opacity(0.32));
            // History uses a transparent Ghost filter. Kit halves only the dark hover fill.
            let ghost_hover = if theme.mode.is_dark() {
                theme.accent.opacity(0.5)
            } else {
                theme.accent
            };
            for (role, ink, surface, minimum) in [
                ("resting Ghost", theme.secondary_foreground, canvas, 4.5),
                (
                    "hovered Ghost",
                    theme.accent_foreground,
                    canvas.blend(ghost_hover),
                    4.5,
                ),
                (
                    "selected Ghost",
                    theme.secondary_foreground,
                    canvas.blend(theme.secondary_active),
                    4.5,
                ),
                (
                    "pressed Ghost",
                    theme.secondary_foreground,
                    canvas.blend(theme.button_active),
                    4.5,
                ),
                ("text", theme.foreground, canvas, 4.5),
                ("muted text", theme.muted_foreground, muted_surface, 4.5),
                (
                    "Kit segment",
                    theme.tab_foreground,
                    theme.tab_bar_segmented,
                    4.5,
                ),
                ("Studio segment", theme.tab_foreground, studio_track, 4.5),
                (
                    "Studio selected range",
                    theme.foreground,
                    studio_active,
                    4.5,
                ),
                (
                    "hovered Kit segment",
                    theme.tab_active_foreground,
                    theme.tab_bar_segmented,
                    4.5,
                ),
                ("focus", theme.ring, canvas, 3.0),
                ("primary", theme.primary_foreground, theme.primary, 4.5),
                ("danger", theme.danger_foreground, theme.danger, 4.5),
                ("success", theme.success_foreground, theme.success, 4.5),
                ("warning", theme.warning_foreground, theme.warning, 4.5),
                ("info", theme.info_foreground, theme.info, 4.5),
            ] {
                assert_contrast(name, role, ink, surface, minimum);
            }
            // Kit Link paints base ink at reduced opacity; link-style Buttons use named tokens.
            for surface in [canvas, theme.popover, theme.secondary] {
                for (role, ink) in [
                    ("link", theme.link),
                    ("hovered Link", theme.link.opacity(0.8)),
                    ("pressed Link", theme.link.opacity(0.6)),
                    ("hovered link Button", theme.link_hover),
                    ("pressed link Button", theme.link_active),
                ] {
                    assert_contrast(name, role, ink, surface, 4.5);
                }
            }
        }
    }

    #[test]
    fn photo_status_palette_keeps_nine_separated_colors_on_every_canvas() {
        let registry = load_registry().unwrap();
        for config in registry.themes().values() {
            let mut theme = Theme::default();
            theme.apply_config(config);
            assert_photo_status_palette(&theme);
        }
    }

    #[test]
    fn translucent_photo_captions_remain_readable_over_dark_and_bright_images() {
        let registry = load_registry().unwrap();
        for config in registry.themes().values() {
            let mut theme = Theme::default();
            theme.apply_config(config);
            assert_photo_caption_contrast(&theme);
        }
    }

    fn assert_photo_caption_contrast(theme: &Theme) {
        let (surface, ink) = crate::theme::photo_caption_colors(theme);
        for pixel in [0x000000, 0xffffff] {
            let base: gpui::Hsla = gpui::rgb(pixel).into();
            assert_contrast(
                theme.theme_name(),
                "photo caption",
                ink,
                base.blend(surface),
                4.5,
            );
        }
    }

    fn assert_photo_status_palette(theme: &Theme) {
        use crate::{route::PHOTO_STATUSES, theme::photo_status_color};

        let name = theme.theme_name();
        let colors = PHOTO_STATUSES[1..]
            .iter()
            .map(|(status, _)| (*status, photo_status_color(status, theme)))
            .collect::<Vec<_>>();
        assert_eq!(colors.len(), 9);
        for (i, (status, ink)) in colors.iter().enumerate() {
            assert_contrast(name, status, *ink, theme.background, 3.0);
            let a = ink.to_rgb();
            for (other, color) in &colors[..i] {
                let b = color.to_rgb();
                // A small channel change must not pass as a different swatch.
                let distance_squared =
                    (a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2);
                assert!(
                    distance_squared > 0.04,
                    "{name}: {status} and {other} are too close"
                );
            }
        }
        assert_eq!(photo_status_color("unknown", theme), theme.muted_foreground);
    }

    fn assert_contrast(name: &str, role: &str, ink: gpui::Hsla, surface: gpui::Hsla, minimum: f32) {
        let a = luminance(surface.blend(ink));
        let b = luminance(surface);
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(ratio >= minimum, "{name}: {role} contrast {ratio:.2}");
    }

    fn luminance(color: gpui::Hsla) -> f32 {
        fn linear(channel: f32) -> f32 {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }
        let rgb = color.to_rgb();
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }

    #[test]
    fn theme_ids_round_trip_in_kebab_case() {
        for (choice, code) in [
            (LightTheme::Default, "default"),
            (LightTheme::AuroraLight, "aurora-light"),
            (LightTheme::AyuLight, "ayu-light"),
            (LightTheme::CatppuccinLatte, "catppuccin-latte"),
            (LightTheme::SolarizedLight, "solarized-light"),
        ] {
            assert_eq!(serde_json::to_value(choice).unwrap(), code);
            assert_eq!(
                serde_json::from_value::<LightTheme>(serde_json::Value::from(code)).unwrap(),
                choice
            );
        }
        for (choice, code) in [
            (DarkTheme::Default, "default"),
            (DarkTheme::AyuDark, "ayu-dark"),
            (DarkTheme::CatppuccinMocha, "catppuccin-mocha"),
            (DarkTheme::CatppuccinFrappe, "catppuccin-frappe"),
            (DarkTheme::CatppuccinMacchiato, "catppuccin-macchiato"),
            (DarkTheme::SolarizedDark, "solarized-dark"),
        ] {
            assert_eq!(serde_json::to_value(choice).unwrap(), code);
            assert_eq!(
                serde_json::from_value::<DarkTheme>(serde_json::Value::from(code)).unwrap(),
                choice
            );
        }
    }
}
