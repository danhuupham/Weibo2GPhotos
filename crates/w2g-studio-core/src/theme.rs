//! Studio's GPUI Kit theme, typography, and appearance preference wiring.

use crate::locale::tr;
use crate::motion::ThemeTransitionState;
use crate::preferences::{Language, Style};
use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    Anchor, App, Div, Font, FontFeatures, Global, Pixels, SharedString, WindowAppearance, div,
    font, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Colorize as _, Icon, IconName, Theme, ThemeConfig, ThemeMode, ThemeRegistry,
    button::Button,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle},
    h_flex,
    kbd::Kbd,
    tooltip::Tooltip,
};

/// Initialize Studio's GPUI Component theme and locale overrides once per `App`.
pub fn init_kit(cx: &mut App) {
    crate::locale::extend_component_locales();
    if !cx.has_global::<Theme>() {
        gpui_component::init(cx);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Preference {
    #[default]
    Dark,
    Light,
    System,
}

/// Toggle the visible mode even when the saved or previewed scheme follows System.
#[must_use]
pub fn toggle_target(cx: &App) -> Preference {
    match cx.theme().mode {
        ThemeMode::Dark => Preference::Light,
        ThemeMode::Light => Preference::Dark,
    }
}

#[must_use]
pub fn toggle_action(cx: &App) -> (IconName, &'static str) {
    if toggle_target(cx) == Preference::Light {
        (IconName::Sun, tr("Switch to light mode"))
    } else {
        (IconName::Moon, tr("Switch to dark mode"))
    }
}

impl Preference {
    const fn mode(self, appearance: WindowAppearance) -> ThemeMode {
        match self {
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
            Self::System => match appearance {
                WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PaintState {
    language: Language,
    mode: ThemeMode,
}

impl Global for PaintState {}
struct MotionDefault(bool);
impl Global for MotionDefault {}
struct NumericFont(Font);
impl Global for NumericFont {}

pub fn numeric_font_in<E: Styled>(element: E, cx: &App) -> E {
    match cx.try_global::<NumericFont>() {
        Some(numeric) => element.font(numeric.0.clone()),
        None => element,
    }
}

#[cfg(feature = "studio-demo")]
#[must_use]
pub fn native_data_faces(cx: &App) -> (SharedString, Font) {
    (
        Theme::global(cx).font_family.clone(),
        cx.global::<NumericFont>().0.clone(),
    )
}

fn equal_digit_widths(cx: &App, face: &Font, size: Pixels) -> bool {
    let text = cx.text_system();
    let id = text.resolve_font(face);
    let zero = f32::from(text.layout_width(id, size, '0'));
    zero > 0.
        && ('0'..='9').all(|digit| {
            text.advance(id, size, digit).is_ok()
                && (f32::from(text.layout_width(id, size, digit)) - zero).abs() <= 0.01
        })
}

fn numeric_font(cx: &App, data_family: SharedString, size: Pixels) -> Font {
    // Retain the active font family if its tabular digits have equal advances.
    let mut preferred = font(data_family);
    preferred.features = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
    if equal_digit_widths(cx, &preferred, size) {
        return preferred;
    }
    // Fall back to the bundled monospace face, then GPUI Kit's mono family.
    [
        font("Space Mono"),
        font(Theme::global(cx).mono_font_family.clone()),
    ]
    .into_iter()
    .find(|face| equal_digit_widths(cx, face, size))
    .unwrap_or(preferred)
}

fn default_config(mode: ThemeMode, cx: &App) -> Rc<ThemeConfig> {
    let registry = ThemeRegistry::global(cx);
    let (base, primary, hover, pressed, tint) = match mode {
        ThemeMode::Light => (
            registry.default_light_theme(),
            "blue-700",
            "blue-600",
            "blue-800",
            "blue-100",
        ),
        ThemeMode::Dark => (
            registry.default_dark_theme(),
            "blue-400",
            "blue-300",
            "blue-500",
            "blue-950",
        ),
    };
    // Configure a private copy so Kit resolves button tokens and mode reloads from the same roles.
    let mut config = base.as_ref().clone();
    let colors = &mut config.colors;
    colors.primary = Some(primary.into());
    colors.primary_foreground = colors.background.clone();
    colors.primary_hover = Some(hover.into());
    colors.primary_active = Some(pressed.into());
    colors.ring = colors.primary.clone();
    colors.sidebar_accent = Some(tint.into());
    colors.sidebar_accent_foreground = colors.primary.clone();
    // Drop Kit's explicit neutral fills so these controls inherit the primary pair.
    colors.sidebar_primary = None;
    colors.sidebar_primary_foreground = None;
    colors.progress_bar = None;
    colors.slider_bar = None;
    Rc::new(config)
}

pub fn update(cx: &mut App, style: Style, appearance: WindowAppearance) {
    let mode = style.color_scheme.mode(appearance);
    let state = PaintState {
        language: style.language,
        mode,
    };
    let same_style = cx.try_global::<Style>() == Some(&style);
    let font_family = style.font.effective(cx);
    if !cx.has_global::<MotionDefault>() {
        cx.set_global(MotionDefault(cx.reduce_motion()));
    }
    cx.set_reduce_motion(style.reduce_motion || cx.global::<MotionDefault>().0);
    if cx.reduce_motion() {
        ThemeTransitionState::cancel(cx);
    }
    if same_style
        && Theme::global(cx).mode == mode
        && Theme::global(cx).font_family == font_family
        && Theme::global(cx).font_size == px(f32::from(style.size))
        && cx.try_global::<PaintState>().copied() == Some(state)
    {
        return;
    }

    let config = crate::appearance::config(style.light_theme, style.dark_theme, mode, cx)
        .unwrap_or_else(|| default_config(mode, cx));
    let previous = (cx.has_global::<PaintState>() && !cx.reduce_motion()).then(|| {
        let theme = cx.theme();
        (
            theme.background,
            rail_surface(cx),
            theme.mode,
            theme.theme_name().clone(),
        )
    });
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        // Studio sheets cover the workspace toolbar as well as the active pane.
        theme.sheet.margin_top = px(0.);
        theme.font_family = font_family.clone();
        theme.font_size = px(f32::from(style.size));
        theme.notification.placement = Anchor::TopRight;
        theme.notification.width = theme.font_size * 24.;
        theme.notification.margins.right = theme.font_size;
        // Kit 1.2 has a fixed 96px corner slide. Even reduced motion
        // settles an auto-hide exit at that offset with an occluding hitbox
        // until Kit completes the lifecycle. Keep its full path clear of
        // both toolbar rows without disabling or forking Kit's animation.
        theme.notification.margins.top = theme.font_size * 6. + px(96.);
        // The message viewport also protects the footer and the Photos
        // floating controls (including the 44px Back to top button).
        theme.notification.margins.bottom =
            (theme.font_size * 5.5).max(theme.font_size * 2. + px(56.));
    });
    if let Some((background, rail, mode, name)) = previous
        && (cx.theme().background != background
            || rail_surface(cx) != rail
            || cx.theme().mode != mode
            || cx.theme().theme_name() != &name)
    {
        ThemeTransitionState::start(cx, background, rail);
    }
    let numeric = numeric_font(cx, font_family, px(f32::from(style.size) * 0.875));
    cx.set_global(NumericFont(numeric));
    cx.set_global(state);
    cx.set_global(style);
    PAINT_LANGUAGE.set(state.language);
    crate::locale::apply_component_locale(state.language);
}

thread_local! {
    // Keep short-lived locale helpers independent of the view's concrete Context.
    static PAINT_LANGUAGE: Cell<Language> = const { Cell::new(Language::System) };
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[must_use]
pub fn active_palette(cx: &App) -> &str {
    Theme::global(cx).theme_name().as_ref()
}

#[must_use]
pub fn language() -> Language {
    PAINT_LANGUAGE.get().resolved()
}

#[derive(Debug)]
pub struct PaintScope(Language);

#[must_use]
pub fn paint_scope(cx: &App) -> PaintScope {
    let active = cx
        .try_global::<PaintState>()
        .map_or(Language::System, |state| state.language);
    PaintScope(PAINT_LANGUAGE.replace(active))
}

impl Drop for PaintScope {
    fn drop(&mut self) {
        PAINT_LANGUAGE.set(self.0);
    }
}

// Kit's named and literal colors can resolve to the same pixel via different HSL values.
fn same_pixel(a: gpui::Hsla, b: gpui::Hsla) -> bool {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    [(a.r, b.r), (a.g, b.g), (a.b, b.b), (a.a, b.a)]
        .into_iter()
        .all(|(x, y)| (x - y).abs() < 1. / 255.)
}

/// Keep the palette's sidebar unless it is indistinguishable from the canvas.
#[must_use]
pub fn rail_surface(cx: &App) -> gpui::Hsla {
    let theme = cx.theme();
    if same_pixel(theme.sidebar, theme.background) {
        theme.background.blend(theme.foreground.opacity(0.03))
    } else {
        theme.sidebar
    }
}

/// Elevate groups locally without replacing the selected Kit palette.
#[must_use]
pub fn card_surface(cx: &App) -> gpui::Hsla {
    let theme = cx.theme();
    if same_pixel(theme.group_box, theme.background) {
        theme.background.blend(theme.secondary.opacity(0.45))
    } else {
        theme.group_box
    }
}

/// Hover feedback for interactive cards, distinct from a persistent selection.
#[must_use]
pub fn card_hover_surface(cx: &App) -> gpui::Hsla {
    card_surface(cx).blend(cx.theme().foreground.opacity(0.055))
}

/// Translucent album captions sit over uncontrolled image pixels; use contrasting
/// opaque ink rather than a theme's potentially muted foreground text.
#[must_use]
pub fn photo_caption_colors(theme: &Theme) -> (gpui::Hsla, gpui::Hsla) {
    (
        theme.background.opacity(0.82),
        gpui::rgb(if theme.is_dark() { 0xffffff } else { 0x000000 }).into(),
    )
}

/// Categorical photo-status ink shared by the chart, its legend and tooltips.
/// These are data roles, not control accents: community themes may reuse an
/// accent or semantic token for several otherwise unrelated statuses.
#[must_use]
pub fn photo_status_color(status: &str, theme: &Theme) -> gpui::Hsla {
    // Keep the same hue family by status across modes; shade the light palette
    // darker and the dark palette lighter for contrast on their canvases.
    let (light, dark) = match status {
        "uploaded" => (0x2563eb, 0x60a5fa),      // blue
        "pending" => (0xc2410c, 0xfb923c),       // orange
        "failed" => (0x991b1b, 0xf87171),        // red
        "duplicate" => (0x6d28d9, 0xa78bfa),     // violet
        "gif" => (0x166534, 0x4ade80),           // green
        "no_face" => (0x0e7490, 0x22d3ee),       // cyan
        "multi_face" => (0xa21caf, 0xf472d0),    // magenta
        "invalid_ratio" => (0x82710b, 0xfacc15), // gold
        "trashed" => (0x374151, 0xa1a1aa),       // neutral
        _ => return theme.muted_foreground,
    };
    gpui::rgb(if theme.is_dark() { dark } else { light }).into()
}

/// Shared visual mark for selected photos and cover candidates, independent of the hit area.
#[must_use]
pub fn media_selection_mark(selected: bool, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .size_5()
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .shadow_sm()
        .when_else(
            selected,
            |mark| {
                mark.bg(theme.primary)
                    .text_color(theme.primary_foreground)
                    .child(Icon::new(IconName::Check).size_3p5())
            },
            |mark| {
                mark.border_2()
                    .border_color(theme.primary.opacity(0.9))
                    .bg(theme.primary_foreground.opacity(0.48))
            },
        )
}

/// A neutral surround for media and empty plots, not the brighter muted fill.
#[must_use]
pub fn recessed_well_surface(cx: &App) -> gpui::Hsla {
    let theme = cx.theme();
    if theme.is_dark() {
        theme.background.darken(0.35)
    } else {
        theme.background.blend(theme.foreground.opacity(0.045))
    }
}

/// Shared inset behind a set of mutually exclusive options.
#[must_use]
pub fn segmented_track_surface(cx: &App) -> gpui::Hsla {
    cx.theme()
        .background
        .blend(cx.theme().foreground.opacity(0.06))
}

/// Selected segment fill paired with the ordinary foreground, not button text.
#[must_use]
pub fn segmented_active_surface(cx: &App) -> gpui::Hsla {
    segmented_track_surface(cx).blend(cx.theme().primary.opacity(0.32))
}

/// Keep secondary labels legible on the tinted sidebar and dashboard panels.
#[must_use]
pub fn muted_on_tint(cx: &App) -> gpui::Hsla {
    cx.theme()
        .muted_foreground
        .blend(cx.theme().foreground.opacity(0.16))
}

/// Keep the keycap and its localized action together when a footer wraps.
#[must_use]
pub fn shortcut_hint(key: impl Into<SharedString>, label: &'static str) -> Div {
    h_flex()
        .flex_none()
        .gap_1()
        .child(Kbd::label(key).outline())
        .child(label)
}

/// Kit's built-in tooltip key binding deliberately omits the keycap frame.
#[must_use]
pub fn shortcut_tooltip(mut button: Button, key: &'static str, label: &'static str) -> Button {
    button.interactivity().tooltip(move |window, cx| {
        Tooltip::element(move |_, _| shortcut_hint(key, label)).build(window, cx)
    });
    button
}

/// Only attach to actions handled by the workspace save binding.
#[must_use]
pub fn save_shortcut(button: Button) -> Button {
    let key = if cfg!(target_os = "macos") {
        "Cmd+S"
    } else {
        "Ctrl+S"
    };
    shortcut_tooltip(button, key, tr("Save changes"))
}

#[must_use]
pub fn section_title(label: &'static str) -> Div {
    div()
        .text_lg()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(label)
}

pub fn empty_state(icon: IconName, title: &'static str, detail: &'static str, cx: &App) -> Empty {
    // Kit's Empty defaults to `flex_1()`, which can collapse and clip its header
    // inside content-sized containers such as GroupBox. Pin intrinsic sizing.
    Empty::new().flex_none().py_6().header(
        EmptyHeader::new()
            .media(
                EmptyMedia::new()
                    .size_12()
                    .rounded_lg()
                    .bg(cx.theme().secondary)
                    .text_color(cx.theme().primary)
                    .child(Icon::new(icon).size_6()),
            )
            .title(EmptyTitle::new().child(title))
            .description(EmptyDescription::new().child(detail)),
    )
}

pub fn eyebrow(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_dark_light_and_system_appearance_for_studio_and_settings() {
        assert_eq!(
            Preference::Dark.mode(WindowAppearance::Light),
            ThemeMode::Dark
        );
        assert_eq!(
            Preference::Light.mode(WindowAppearance::Dark),
            ThemeMode::Light
        );
        assert_eq!(
            Preference::System.mode(WindowAppearance::Light),
            ThemeMode::Light
        );
        assert_eq!(
            Preference::System.mode(WindowAppearance::VibrantDark),
            ThemeMode::Dark
        );
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn theme_toggle_icon_describes_the_target_mode(cx: &mut gpui::TestAppContext) {
        use gpui_component::IconNamed as _;

        cx.update(|cx| {
            gpui_component::init(cx);
            for (appearance, expected_path, expected_label) in [
                (
                    WindowAppearance::Light,
                    "icons/moon.svg",
                    "Switch to dark mode",
                ),
                (
                    WindowAppearance::Dark,
                    "icons/sun.svg",
                    "Switch to light mode",
                ),
            ] {
                let mut style = Style::default();
                style.color_scheme = Preference::System;
                update(cx, style, appearance);
                let (icon, label) = toggle_action(cx);
                assert_eq!(icon.path().as_ref(), expected_path);
                assert_eq!(label, tr(expected_label));
            }
        });
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn default_themes_keep_kit_surfaces_and_share_the_studio_accent(cx: &mut gpui::TestAppContext) {
        use crate::appearance::{DarkTheme, LightTheme};

        cx.update(|cx| {
            gpui_component::init(cx);
            for (preference, appearance, expected_name) in [
                (Preference::Dark, WindowAppearance::Dark, "Default Dark"),
                (Preference::Light, WindowAppearance::Light, "Default Light"),
            ] {
                let mut style = Style::default();
                style.color_scheme = preference;
                style.light_theme = LightTheme::Default;
                style.dark_theme = DarkTheme::Default;
                update(cx, style, appearance);
                let mut expected = Theme::default();
                let config = match preference.mode(appearance) {
                    ThemeMode::Light => ThemeRegistry::global(cx).default_light_theme(),
                    ThemeMode::Dark => ThemeRegistry::global(cx).default_dark_theme(),
                };
                expected.apply_config(config);
                let actual = Theme::global(cx);
                assert_eq!(active_palette(cx), expected_name);
                assert_eq!(actual.background, expected.background);
                assert_eq!(actual.foreground, expected.foreground);
                assert_ne!(actual.primary, expected.primary);
                assert_eq!(actual.tokens.primary.color, actual.primary);
                assert_eq!(actual.tokens.button_primary, actual.tokens.primary);
                assert_eq!(actual.button_primary_foreground, actual.primary_foreground);
                assert_eq!(
                    actual.tokens.button_primary_hover,
                    actual.tokens.primary_hover
                );
                assert_eq!(
                    actual.tokens.button_primary_active,
                    actual.tokens.primary_active
                );
                assert_eq!(actual.sidebar_accent_foreground, actual.primary);
                assert_eq!(actual.ring, actual.primary);
                assert_eq!(actual.group_box, expected.group_box);
                assert_eq!(actual.border, expected.border);
                assert!(!same_pixel(rail_surface(cx), actual.background));
                assert!(!same_pixel(card_surface(cx), actual.background));
                assert_ne!(card_hover_surface(cx), card_surface(cx));
                assert_ne!(recessed_well_surface(cx), card_surface(cx));
                assert_ne!(segmented_active_surface(cx), segmented_track_surface(cx));
                if !same_pixel(expected.sidebar, expected.background) {
                    assert_eq!(rail_surface(cx), expected.sidebar);
                }
            }
        });
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn switching_between_independent_light_and_dark_themes_keeps_each_choice_and_typography(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            appearance::{DarkTheme, LightTheme},
            preferences::Typeface,
        };

        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::default();
            style.color_scheme = Preference::Light;
            style.dark_theme = DarkTheme::CatppuccinFrappe;
            style.font = Typeface::Serif;
            style.size = 18;
            update(cx, style.clone(), WindowAppearance::Light);
            let default_light = cx.theme().tokens;

            style.light_theme = LightTheme::AuroraLight;
            let aurora = crate::appearance::config(
                style.light_theme,
                style.dark_theme,
                ThemeMode::Light,
                cx,
            )
            .unwrap();
            let mut expected = Theme::default();
            expected.apply_config(&aurora);
            update(cx, style.clone(), WindowAppearance::Light);
            assert_eq!(active_palette(cx), "Aurora Light");
            assert_eq!(
                cx.theme().tokens,
                expected.tokens,
                "preserve community gradients"
            );

            // Switching to Dark uses the independent Dark theme choice without losing Aurora Light.
            style.color_scheme = Preference::Dark;
            update(cx, style.clone(), WindowAppearance::Dark);
            assert_eq!(active_palette(cx), "Catppuccin Frappe");
            assert_eq!(Theme::global(cx).font_family, Typeface::Serif.family());
            assert_eq!(Theme::global(cx).font_size, px(18.));

            // Switching back to Light restores Aurora Light.
            style.color_scheme = Preference::Light;
            update(cx, style.clone(), WindowAppearance::Light);
            assert_eq!(active_palette(cx), "Aurora Light");

            // Resetting Light restores Studio's accent without changing the Dark choice.
            style.light_theme = LightTheme::Default;
            update(cx, style.clone(), WindowAppearance::Light);
            let actual = Theme::global(cx);
            assert_eq!(active_palette(cx), "Default Light");
            assert_eq!(actual.tokens, default_light);
            assert_eq!(actual.font_family, Typeface::Serif.family());
            assert_eq!(actual.font_size, px(18.));

            // System scheme follows WindowAppearance using the respective configured theme.
            style.color_scheme = Preference::System;
            update(cx, style.clone(), WindowAppearance::Dark);
            assert_eq!(active_palette(cx), "Catppuccin Frappe");
            assert_eq!(toggle_target(cx), Preference::Light);
            update(cx, style, WindowAppearance::Light);
            assert_eq!(active_palette(cx), "Default Light");
            assert_eq!(toggle_target(cx), Preference::Dark);
            assert_eq!(Theme::global(cx).font_family, Typeface::Serif.family());
            assert_eq!(Theme::global(cx).font_size, px(18.));
        });
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn theme_update_early_returns_for_unchanged_community_palette(cx: &mut gpui::TestAppContext) {
        use crate::appearance::DarkTheme;

        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::default();
            style.dark_theme = DarkTheme::AyuDark;
            update(cx, style.clone(), WindowAppearance::Dark);
            assert_eq!(active_palette(cx), "Ayu Dark");
            Theme::global_mut(cx).radius = px(99.);
            update(cx, style, WindowAppearance::Dark);
            assert_eq!(
                Theme::global(cx).radius,
                px(99.),
                "unchanged community palette must hit the early-return guard"
            );
        });
    }
}
