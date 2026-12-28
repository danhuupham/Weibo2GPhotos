//! Studio's GPUI Kit theme, typography, and appearance preference wiring.

use crate::locale::tr;
use crate::preferences::{Language, Style};
use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    App, Div, Font, FontFeatures, Global, Pixels, SharedString, WindowAppearance, div, font,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Theme, ThemeMode, ThemeRegistry,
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

impl Preference {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => tr("Color scheme: Dark"),
            Self::Light => tr("Color scheme: Light"),
            Self::System => tr("Color scheme: System"),
        }
    }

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
        font("IBM Plex Mono"),
        font(Theme::global(cx).mono_font_family.clone()),
    ]
    .into_iter()
    .find(|face| equal_digit_widths(cx, face, size))
    .unwrap_or(preferred)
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
    if same_style
        && Theme::global(cx).mode == mode
        && Theme::global(cx).font_family == font_family
        && Theme::global(cx).font_size == px(f32::from(style.size))
        && cx.try_global::<PaintState>().copied() == Some(state)
    {
        return;
    }

    let config = crate::appearance::config(style.light_theme, style.dark_theme, mode, cx)
        .unwrap_or_else(|| match mode {
            ThemeMode::Light => Rc::clone(ThemeRegistry::global(cx).default_light_theme()),
            ThemeMode::Dark => Rc::clone(ThemeRegistry::global(cx).default_dark_theme()),
        });
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        // Studio's native title bar is already outside the client area.
        theme.sheet.margin_top = px(0.);
        theme.font_family = font_family.clone();
        theme.font_size = px(f32::from(style.size));
    });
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

/// Keep secondary labels legible on the tinted sidebar and dashboard panels.
#[must_use]
pub fn muted_on_tint(cx: &App) -> gpui::Hsla {
    cx.theme()
        .muted_foreground
        .blend(cx.theme().foreground.opacity(0.16))
}

/// Keep the keycap and its localized action together when a footer wraps.
#[must_use]
pub fn shortcut_hint(key: &'static str, label: &'static str) -> Div {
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
        assert_eq!(Preference::Dark.next(), Preference::Light);
        assert_eq!(Preference::Light.next(), Preference::System);
        assert_eq!(Preference::System.next(), Preference::Dark);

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
    fn default_theme_uses_unmodified_gpui_kit_default_light_and_dark(
        cx: &mut gpui::TestAppContext,
    ) {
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
                assert_eq!(actual.primary, expected.primary);
                assert_eq!(actual.button_primary, expected.button_primary);
                assert_eq!(actual.group_box, expected.group_box);
                assert_eq!(actual.border, expected.border);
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
            style.light_theme = LightTheme::AuroraLight;
            style.dark_theme = DarkTheme::CatppuccinFrappe;
            style.font = Typeface::Serif;
            style.size = 18;
            update(cx, style.clone(), WindowAppearance::Light);
            assert_eq!(active_palette(cx), "Aurora Light");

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

            // Resetting Light theme to Default restores unmodified GPUI Kit Default Light.
            style.light_theme = LightTheme::Default;
            update(cx, style.clone(), WindowAppearance::Light);
            let mut expected = Theme::default();
            expected.apply_config(ThemeRegistry::global(cx).default_light_theme());
            let actual = Theme::global(cx);
            assert_eq!(active_palette(cx), "Default Light");
            assert_eq!(actual.tokens, expected.tokens);
            assert_eq!(actual.font_family, Typeface::Serif.family());
            assert_eq!(actual.font_size, px(18.));

            // System scheme follows WindowAppearance using the respective configured theme.
            style.color_scheme = Preference::System;
            update(cx, style.clone(), WindowAppearance::Dark);
            assert_eq!(active_palette(cx), "Catppuccin Frappe");
            update(cx, style, WindowAppearance::Light);
            assert_eq!(active_palette(cx), "Default Light");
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
