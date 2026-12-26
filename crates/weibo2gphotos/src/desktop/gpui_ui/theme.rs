//! Studio's shared GPUI Kit colors, type and three-way appearance preference.

pub(super) use super::preferences::FontRole;
use super::preferences::{Language, Style};
use crate::desktop::gpui_ui::locale::tr;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, Div, Font, FontFeatures, Global, Hsla, Pixels, SharedString, WindowAppearance, div, font,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Theme, ThemeMode, ThemeRegistry,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Preference {
    #[default]
    Dark,
    Light,
    System,
}

impl Preference {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::System,
            Self::System => Self::Dark,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Dark => tr("Color scheme: Dark"),
            Self::Light => tr("Color scheme: Light"),
            Self::System => tr("Color scheme: System"),
        }
    }

    fn palette(self, appearance: WindowAppearance) -> Palette {
        Palette {
            light: match self {
                Self::Dark => false,
                Self::Light => true,
                Self::System => matches!(
                    appearance,
                    WindowAppearance::Light | WindowAppearance::VibrantLight
                ),
            },
            ..Palette::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Palette {
    classic: bool,
    light: bool,
    language: Language,
    compact: bool,
    contrast: bool,
    accent: Option<[u32; 2]>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            classic: true,
            light: false,
            language: Language::default(),
            compact: false,
            contrast: false,
            accent: None,
        }
    }
}
impl Global for Palette {}
struct MotionDefault(bool);
impl Global for MotionDefault {}

// Scope the cached typography the same way as the palette: virtual lists can
// also read it directly from their own App when their cells are mounted later.
struct RoleFamilies(Rc<[SharedString; 4]>, Font);
impl Global for RoleFamilies {}

pub(super) fn with_role_font<E: Styled>(element: E, role: FontRole) -> E {
    let family =
        PAINT_FONTS.with_borrow(|fonts| fonts.as_ref().map(|fonts| fonts[role.index()].clone()));
    apply_role_family(element, family)
}

pub(super) fn role_font_in<E: Styled>(element: E, role: FontRole, cx: &App) -> E {
    let family = cx
        .try_global::<RoleFamilies>()
        .map(|fonts| fonts.0[role.index()].clone());
    apply_role_family(element, family)
}

pub(super) fn numeric_font_in<E: Styled>(element: E, cx: &App) -> E {
    match cx.try_global::<RoleFamilies>() {
        Some(fonts) => element.font(fonts.1.clone()),
        None => element,
    }
}

#[cfg(feature = "studio-demo")]
pub(super) fn native_data_faces(cx: &App) -> (SharedString, Font) {
    let roles = cx.global::<RoleFamilies>();
    (roles.0[FontRole::Data.index()].clone(), roles.1.clone())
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
    // Retain the selected data family if its tabular digits are actually supported.
    let mut preferred = font(data_family);
    preferred.features = FontFeatures(Arc::new(vec![("tnum".into(), 1)]));
    if equal_digit_widths(cx, &preferred, size) {
        return preferred;
    }
    // The bundled face is loaded by the native window; Kit's installed mono
    // family is a second chance if that font could not be registered.
    [
        font("IBM Plex Mono"),
        font(Theme::global(cx).mono_font_family.clone()),
    ]
    .into_iter()
    .find(|face| equal_digit_widths(cx, face, size))
    .unwrap_or(preferred)
}

fn apply_role_family<E: Styled>(element: E, family: Option<SharedString>) -> E {
    match family {
        Some(family) => element.font_family(family),
        None => element,
    }
}

pub(super) fn update(cx: &mut App, style: Style, appearance: WindowAppearance) {
    let mut palette = style.theme.palette(appearance);
    palette.language = style.language;
    palette.compact = style.compact;
    palette.contrast = style.contrast;
    palette.accent = style.accent;
    let same_style = cx.try_global::<Style>() == Some(&style);
    let font_family = style.font.effective(cx);
    if !cx.has_global::<MotionDefault>() {
        cx.set_global(MotionDefault(cx.reduce_motion()));
    }
    cx.set_reduce_motion(style.reduce_motion || cx.global::<MotionDefault>().0);
    let mode = if palette.light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    let bundled = super::appearance::config(style.palette, mode, cx);
    let classic = bundled.is_none();
    palette.classic = classic;
    if same_style
        && Theme::global(cx).mode == mode
        && Theme::global(cx).font_family == font_family
        && cx.try_global::<Palette>().copied() == Some(palette)
    {
        return;
    }

    if Theme::global(cx).mode != mode {
        // Kit reloads a mode's registered config. Complete that transaction
        // before overriding Classic or applying the user's font and contrast.
        Theme::change(mode, None, cx);
    }
    let families = Rc::new(style.resolve_roles(&font_family, cx));
    let config = bundled.unwrap_or_else(|| match mode {
        ThemeMode::Light => Rc::clone(ThemeRegistry::global(cx).default_light_theme()),
        ThemeMode::Dark => Rc::clone(ThemeRegistry::global(cx).default_dark_theme()),
    });
    // Apply the full config before custom colors. Kit reconciles colors and
    // tokens after each edit; resetting tokens and restoring the same solid
    // color in one edit would let the reset token win on a same-mode switch.
    Theme::update(cx, |theme| theme.apply_config(&config));
    Theme::update(cx, |theme| {
        theme.font_family = font_family;
        theme.font_size = px(f32::from(style.size));
        theme.radius = px(7.);
        if classic {
            palette.apply(theme);
        } else if style.contrast {
            apply_contrast(theme, palette);
        }
    });
    let numeric = numeric_font(
        cx,
        families[FontRole::Data.index()].clone(),
        px(f32::from(style.size) * 0.875),
    );
    cx.set_global(RoleFamilies(families, numeric));
    cx.set_global(palette);
    cx.set_global(style);
    PAINT_PALETTE.set(palette);
    super::locale::apply_component_locale(palette.language);
}

fn apply_high_contrast_actions(theme: &mut Theme, palette: Palette) {
    let (primary, on_primary, primary_hover, danger, on_danger, danger_hover) = if palette.light {
        (
            0x0056_41bf,
            0x00ff_ffff,
            0x003f_2e96,
            0x009e_1936,
            0x00ff_ffff,
            0x007d_1028,
        )
    } else {
        (
            0x00b3_a6ff,
            0x0019_1536,
            0x00c9_bfff,
            0x00ff_899a,
            0x0019_1536,
            0x00ff_a3b0,
        )
    };
    let c = &mut theme.colors;
    c.primary = gpui::rgb(primary).into();
    c.primary_foreground = gpui::rgb(on_primary).into();
    c.ring = c.primary;
    c.sidebar_accent_foreground = c.primary;
    c.tab_active_foreground = c.primary;
    c.button_primary = c.primary;
    c.button_primary_foreground = c.primary_foreground;
    c.button_primary_hover = gpui::rgb(primary_hover).into();
    c.button_primary_active = c.button_primary_hover;
    c.button_danger = gpui::rgb(danger).into();
    c.button_danger_foreground = gpui::rgb(on_danger).into();
    c.button_danger_hover = gpui::rgb(danger_hover).into();
    c.button_danger_active = c.button_danger_hover;
}

fn apply_contrast(theme: &mut Theme, palette: Palette) {
    let fg: Hsla = gpui::rgb(if palette.light { 0 } else { 0xff_ffff }).into();
    let bg: Hsla = gpui::rgb(if palette.light { 0xff_ffff } else { 0 }).into();
    let hover: Hsla = gpui::rgb(palette.classic_rgb(ClassicColor::Hover)).into();
    let active: Hsla = gpui::rgb(palette.classic_rgb(ClassicColor::Selected)).into();
    let c = &mut theme.colors;
    c.background = bg;
    c.group_box = bg;
    c.sidebar = bg;
    c.popover = bg;
    c.foreground = fg;
    c.group_box_foreground = fg;
    c.sidebar_foreground = fg;
    c.popover_foreground = fg;
    c.muted_foreground = fg;
    c.border = fg;
    c.sidebar_border = fg;
    c.input = fg;
    c.button = bg;
    c.button_foreground = fg;
    c.button_hover = hover;
    c.button_active = active;
    c.tab_bar = bg;
    c.tab_foreground = fg;
    c.tab_active_foreground = fg;
    apply_high_contrast_actions(theme, palette);
    theme.tokens = gpui_component::ThemeTokens::from(&theme.colors);
}

thread_local! {
    // Keep short-lived language and role-font helpers independent of the view's concrete Context.
    static PAINT_PALETTE: Cell<Palette> = Cell::new(Palette::default());
    static PAINT_FONTS: RefCell<Option<Rc<[SharedString; 4]>>> = const { RefCell::new(None) };
}

pub(super) fn active_palette(cx: &App) -> &str {
    if cx
        .try_global::<Palette>()
        .is_some_and(|palette| !palette.classic)
    {
        Theme::global(cx).theme_name().as_ref()
    } else {
        tr("Classic")
    }
}

pub(super) fn language() -> Language {
    PAINT_PALETTE.get().language.resolved()
}

pub(super) struct PaintScope(Palette, Option<Rc<[SharedString; 4]>>);

pub(super) fn paint_scope(cx: &App) -> PaintScope {
    let fonts = cx
        .try_global::<RoleFamilies>()
        .map(|fonts| Rc::clone(&fonts.0));
    PaintScope(
        PAINT_PALETTE.replace(cx.try_global::<Palette>().copied().unwrap_or_default()),
        PAINT_FONTS.with(|paint| paint.replace(fonts)),
    )
}

impl Drop for PaintScope {
    fn drop(&mut self) {
        PAINT_PALETTE.set(self.0);
        PAINT_FONTS.with_borrow_mut(|paint| *paint = self.1.take());
    }
}

pub(super) fn card(cx: &App) -> Div {
    let compact = cx.try_global::<Palette>().is_some_and(|p| p.compact);
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .when(compact, |card| card.p_3().gap_2())
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
}

pub(super) fn section_title(label: &'static str) -> Div {
    with_role_font(div(), FontRole::Headings)
        .text_lg()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(label)
}

pub(super) fn empty_state(
    icon: IconName,
    title: &'static str,
    detail: &'static str,
    cx: &App,
) -> Empty {
    Empty::new().header(
        EmptyHeader::new()
            .media(
                EmptyMedia::new()
                    .size_12()
                    .rounded_lg()
                    .bg(cx.theme().list_active)
                    .text_color(cx.theme().primary)
                    .child(Icon::new(icon).size_6()),
            )
            .title(EmptyTitle::new().child(section_title(title)))
            .description(EmptyDescription::new().child(detail)),
    )
}

pub(super) fn eyebrow(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(label.into())
}

#[derive(Clone, Copy)]
enum ClassicColor {
    Canvas,
    Rail,
    Surface,
    Inset,
    Border,
    Hover,
    Text,
    Muted,
    Disabled,
    Accent,
    OnAccent,
    Selected,
    Success,
    ChartFiltered,
    Blue,
    Pink,
    Orange,
    Warning,
    Danger,
}

impl Palette {
    const fn classic_rgb(self, role: ClassicColor) -> u32 {
        if self.contrast {
            let foreground = if self.light { 0 } else { 0xff_ffff };
            match role {
                ClassicColor::Text | ClassicColor::Muted | ClassicColor::Border => {
                    return foreground;
                }
                ClassicColor::Canvas | ClassicColor::Surface | ClassicColor::Rail => {
                    return 0xff_ffff - foreground;
                }
                _ => {}
            }
        }
        if matches!(role, ClassicColor::Accent)
            && let Some([dark, light]) = self.accent
        {
            return if self.light { light } else { dark };
        }
        let (dark, light) = match role {
            ClassicColor::Canvas => (0x000f_131d, 0x00f3_f5fb),
            ClassicColor::Rail => (0x0016_1c29, 0x00ff_ffff),
            ClassicColor::Surface => (0x001a_2130, 0x00ff_ffff),
            ClassicColor::Inset => (0x0023_2c3e, 0x00ed_f0f8),
            ClassicColor::Border => (0x0032_3d52, 0x00d8_deed),
            ClassicColor::Hover => (0x0029_3349, 0x00e9_edf8),
            ClassicColor::Text => (0x00ef_f2ff, 0x001c_243b),
            ClassicColor::Muted => (0x00ae_bbd4, 0x0053_617e),
            ClassicColor::Disabled => (0x008b_9ab5, 0x0066_7189),
            ClassicColor::Accent => (0x00b3_a6ff, 0x0056_41bf),
            ClassicColor::OnAccent => (0x0019_1536, 0x00ff_ffff),
            ClassicColor::Selected => (0x0037_3358, 0x00ed_eaff),
            ClassicColor::Success => (0x0057_d9b8, 0x0000_735e),
            ClassicColor::ChartFiltered => (0x00ab_9efa, 0x0074_61d6),
            ClassicColor::Blue => (0x007e_bfff, 0x002e_74c6),
            ClassicColor::Pink => (0x00ed_9ad3, 0x00c6_428e),
            ClassicColor::Orange => (0x00fa_9870, 0x00b6_4f1c),
            ClassicColor::Warning => (0x00ff_c46d, 0x0091_5504),
            ClassicColor::Danger => (0x00ff_899a, 0x00ba_2948),
        };
        if self.light { light } else { dark }
    }

    fn apply(self, theme: &mut Theme) {
        let color = |role| Hsla::from(gpui::rgb(self.classic_rgb(role)));
        let c = &mut theme.colors;
        c.background = color(ClassicColor::Canvas);
        c.foreground = color(ClassicColor::Text);
        c.border = color(ClassicColor::Border);
        c.muted = color(ClassicColor::Inset);
        c.muted_foreground = color(ClassicColor::Muted);
        c.accent = color(ClassicColor::Selected);
        c.accent_foreground = c.foreground;
        c.input = c.border;
        c.group_box = color(ClassicColor::Surface);
        c.popover = c.group_box;
        c.popover_foreground = c.foreground;
        c.secondary = c.muted;
        c.secondary_foreground = c.foreground;
        c.secondary_hover = color(ClassicColor::Hover);
        c.secondary_active = c.accent;
        c.list_hover = c.secondary_hover;
        c.list_active = c.accent;
        c.list_active_border = c.accent_foreground;
        c.switch = color(ClassicColor::Disabled);
        c.switch_thumb = color(ClassicColor::Canvas);
        c.group_box_foreground = c.foreground;
        c.sidebar = color(ClassicColor::Rail);
        c.sidebar_border = c.border;
        c.sidebar_foreground = c.foreground;
        c.sidebar_accent = color(ClassicColor::Selected);
        c.sidebar_accent_foreground = color(ClassicColor::Accent);
        c.primary = color(ClassicColor::Accent);
        c.primary_foreground = color(ClassicColor::OnAccent);
        c.ring = c.primary;
        c.button_primary = c.primary;
        c.button_primary_foreground = c.primary_foreground;
        c.button_primary_hover = if self.accent.is_some() {
            c.primary
        } else {
            color(ClassicColor::ChartFiltered)
        };
        c.button_primary_active = c.button_primary_hover;
        c.button = c.group_box;
        c.button_foreground = c.foreground;
        c.button_hover = color(ClassicColor::Hover);
        c.button_active = c.sidebar_accent;
        c.button_secondary = c.muted;
        c.button_secondary_foreground = c.foreground;
        c.button_secondary_hover = c.button_hover;
        c.button_secondary_active = c.button_active;
        c.tab_bar = c.background;
        c.tab_active_foreground = c.primary;
        c.tab_foreground = c.muted_foreground;
        c.table = c.group_box;
        c.table_head = c.muted;
        c.table_even = c.background;
        c.table_head_foreground = c.foreground;
        c.table_row_border = c.border;
        c.table_hover = c.button_hover;
        c.table_active = c.sidebar_accent;
        c.success = color(ClassicColor::Success);
        c.warning = color(ClassicColor::Warning);
        c.danger = color(ClassicColor::Danger);
        c.chart_1 = color(ClassicColor::Blue);
        c.chart_2 = color(ClassicColor::ChartFiltered);
        c.chart_4 = color(ClassicColor::Pink);
        c.chart_5 = color(ClassicColor::Orange);
        if self.contrast {
            apply_high_contrast_actions(theme, self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn scoped_font_families_reach_gpui_text_style_without_replacing_weight(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Context, FontWeight, Render, RenderOnce, Window};

        const EXPECTED: [(FontRole, &str); 4] = [
            (FontRole::Headings, "Fixture Heading"),
            (FontRole::Navigation, "Fixture Navigation"),
            (FontRole::Body, "Fixture Default"),
            (FontRole::Data, "Fixture Default"),
        ];

        #[derive(gpui::IntoElement)]
        struct ReadStyle {
            role: FontRole,
            family: &'static str,
            observed: Rc<Cell<[bool; 4]>>,
        }

        impl RenderOnce for ReadStyle {
            fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
                let font = window.text_style().font();
                assert_eq!(font.family, self.family);
                assert_eq!(font.weight, FontWeight::SEMIBOLD);
                let mut observed = self.observed.get();
                observed[self.role.index()] = true;
                self.observed.set(observed);
                div().child("Nguyễn · 越南 · 123")
            }
        }

        struct RenderAreas(Rc<Cell<[bool; 4]>>);

        impl Render for RenderAreas {
            fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
                let _scope = paint_scope(cx);
                div().children(EXPECTED.map(|(role, family)| {
                    let element = div().font_weight(FontWeight::SEMIBOLD);
                    let element = if role == FontRole::Data {
                        role_font_in(element, role, cx)
                    } else {
                        with_role_font(element, role)
                    };
                    element.child(ReadStyle {
                        role,
                        family,
                        observed: Rc::clone(&self.0),
                    })
                }))
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
            super::super::preferences::FontCatalog::get_or_load(cx, |_| {
                EXPECTED.map(|(_, name)| name.to_owned()).to_vec()
            });
            let style = Style::parse(
                br#"{"version":4,"theme":"dark","palette":"classic","language":"en","font":{"family":"Fixture Default"},"font_overrides":{"headings":{"family":"Fixture Heading"},"navigation":{"family":"Fixture Navigation"},"data":{"family":"Missing fixture"}},"size":16,"compact":false,"contrast":false,"reduce_motion":false}"#,
            ).unwrap();
            update(cx, style, WindowAppearance::Dark);
        });
        let observed = Rc::new(Cell::new([false; 4]));
        let (_, cx) = cx.add_window_view(|_, _| RenderAreas(Rc::clone(&observed)));
        cx.run_until_parked();
        assert_eq!(observed.get(), [true; 4]);
    }

    #[test]
    fn imported_accents_do_not_recolor_the_filtered_series() {
        // This valid dark accent is exactly the Uploaded series color.
        let accents = [0x0057_d9b8, 0x0000_6153];
        let mut json = serde_json::to_value(Style::default()).unwrap();
        json["accent"] = serde_json::json!(accents);
        let style = Style::parse(&serde_json::to_vec(&json).unwrap()).unwrap();
        let color = |rgb| Hsla::from(gpui::rgb(rgb));

        for (light, accent, default_accent, filtered) in [
            (false, accents[0], 0x00b3_a6ff, 0x00ab_9efa),
            (true, accents[1], 0x0056_41bf, 0x0074_61d6),
        ] {
            let custom = Palette {
                light,
                accent: style.accent,
                ..Palette::default()
            };
            let default = Palette {
                accent: None,
                ..custom
            };
            let mut theme = Theme::default();
            custom.apply(&mut theme);
            assert_eq!(theme.colors.chart_2, color(filtered));
            assert_ne!(theme.colors.success, color(filtered));
            assert_eq!(theme.colors.primary, color(accent));
            assert_eq!(theme.colors.button_primary_hover, color(accent));
            default.apply(&mut theme);
            assert_eq!(theme.colors.chart_2, color(filtered));
            assert_eq!(theme.colors.primary, color(default_accent));
            assert_eq!(theme.colors.button_primary_hover, color(filtered));
        }
    }

    #[test]
    fn preserves_dark_light_and_system_appearance_for_studio_and_settings() {
        assert_eq!(Preference::Dark.next(), Preference::Light);
        assert_eq!(Preference::Light.next(), Preference::System);
        assert_eq!(Preference::System.next(), Preference::Dark);

        let dark = Preference::Dark.palette(WindowAppearance::Light);
        let light = Preference::Light.palette(WindowAppearance::Dark);
        assert_eq!(Preference::System.palette(WindowAppearance::Light), light);
        assert_eq!(
            Preference::System.palette(WindowAppearance::VibrantDark),
            dark,
        );

        assert_ne!(
            dark.classic_rgb(ClassicColor::Canvas),
            light.classic_rgb(ClassicColor::Canvas)
        );
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn theme_update_early_returns_for_unchanged_community_palette(cx: &mut gpui::TestAppContext) {
        use super::super::appearance::Choice;

        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::default();
            style.palette = Choice::AyuDark;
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

    #[cfg(feature = "gpui-ui-test")]
    fn wcag_contrast_ratio(a: Hsla, b: Hsla) -> f32 {
        use gpui::Rgba;

        fn luminance(color: Hsla) -> f32 {
            let rgba = Rgba::from(color);
            let linear = |channel: f32| {
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b)
        }
        let (hi, lo) = {
            let la = luminance(a);
            let lb = luminance(b);
            if la >= lb { (la, lb) } else { (lb, la) }
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[cfg(feature = "gpui-ui-test")]
    fn assert_high_contrast_theme_aaa(palette: super::super::appearance::Choice, theme: &Theme) {
        use gpui::Background;

        let c = &theme.colors;
        let t = &theme.tokens;
        for (name, fg, bg) in [
            ("button", c.button_foreground, c.button),
            ("button_hover", c.button_foreground, c.button_hover),
            ("button_active", c.button_foreground, c.button_active),
            (
                "button_primary",
                c.button_primary_foreground,
                c.button_primary,
            ),
            (
                "button_primary_hover",
                c.button_primary_foreground,
                c.button_primary_hover,
            ),
            (
                "button_primary_active",
                c.button_primary_foreground,
                c.button_primary_active,
            ),
            ("button_danger", c.button_danger_foreground, c.button_danger),
            (
                "button_danger_hover",
                c.button_danger_foreground,
                c.button_danger_hover,
            ),
            (
                "button_danger_active",
                c.button_danger_foreground,
                c.button_danger_active,
            ),
            ("tab", c.tab_foreground, c.tab_bar),
            ("tab_active", c.tab_active_foreground, c.tab_bar),
        ] {
            let ratio = wcag_contrast_ratio(fg, bg);
            assert!(
                ratio >= 7.0,
                "{palette:?} HC {name} contrast ratio {ratio:.2} < 7.0"
            );
        }
        for (name, fg, token_bg) in [
            (
                "token.button",
                c.button_foreground,
                Background::from(t.button),
            ),
            (
                "token.button_hover",
                c.button_foreground,
                Background::from(t.button_hover),
            ),
            (
                "token.button_active",
                c.button_foreground,
                Background::from(t.button_active),
            ),
            (
                "token.button_primary",
                c.button_primary_foreground,
                Background::from(t.button_primary),
            ),
            (
                "token.button_primary_hover",
                c.button_primary_foreground,
                Background::from(t.button_primary_hover),
            ),
            (
                "token.button_primary_active",
                c.button_primary_foreground,
                Background::from(t.button_primary_active),
            ),
            (
                "token.button_danger",
                c.button_danger_foreground,
                Background::from(t.button_danger),
            ),
            (
                "token.button_danger_hover",
                c.button_danger_foreground,
                Background::from(t.button_danger_hover),
            ),
            (
                "token.button_danger_active",
                c.button_danger_foreground,
                Background::from(t.button_danger_active),
            ),
        ] {
            let solid = token_bg
                .as_solid()
                .unwrap_or_else(|| panic!("{palette:?} HC {name} must resolve to a solid fill"));
            let ratio = wcag_contrast_ratio(fg, solid);
            assert!(
                ratio >= 7.0,
                "{palette:?} HC {name} contrast ratio {ratio:.2} < 7.0"
            );
        }
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn high_contrast_button_and_tab_colors_meet_wcag_aaa(cx: &mut gpui::TestAppContext) {
        use super::super::appearance::Choice;

        cx.update(|cx| {
            gpui_component::init(cx);
            for (palette, preference, appearance) in [
                (Choice::Classic, Preference::Dark, WindowAppearance::Dark),
                (Choice::Classic, Preference::Light, WindowAppearance::Light),
                (Choice::AyuLight, Preference::Light, WindowAppearance::Light),
                (
                    Choice::AuroraLight,
                    Preference::Light,
                    WindowAppearance::Light,
                ),
                (Choice::AyuDark, Preference::Dark, WindowAppearance::Dark),
                (
                    Choice::CatppuccinLatte,
                    Preference::Light,
                    WindowAppearance::Light,
                ),
                (
                    Choice::CatppuccinMocha,
                    Preference::Dark,
                    WindowAppearance::Dark,
                ),
                (
                    Choice::SolarizedLight,
                    Preference::Light,
                    WindowAppearance::Light,
                ),
                (
                    Choice::SolarizedDark,
                    Preference::Dark,
                    WindowAppearance::Dark,
                ),
            ] {
                let mut style = Style::default();
                style.theme = preference;
                style.palette = palette;
                style.contrast = true;
                update(cx, style, appearance);
                assert_high_contrast_theme_aaa(palette, Theme::global(cx));
            }
        });
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    struct HighContrastButtonHarness;

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    impl Render for HighContrastButtonHarness {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            cx: &mut Context<'_, Self>,
        ) -> impl IntoElement {
            use gpui_component::Selectable as _;
            use gpui_component::button::{Button, ButtonVariants as _};

            div()
                .size_full()
                .p_4()
                .flex()
                .gap_3()
                .bg(cx.theme().background)
                .child(
                    Button::new("hc-primary")
                        .primary()
                        .label("Save profile")
                        .debug_selector(|| "hc-primary".to_owned()),
                )
                .child(
                    Button::new("hc-default")
                        .label("Revert")
                        .debug_selector(|| "hc-default".to_owned()),
                )
                .child(
                    Button::new("hc-selected")
                        .selected(true)
                        .label("Selected")
                        .debug_selector(|| "hc-selected".to_owned()),
                )
                .child(
                    Button::new("hc-danger")
                        .danger()
                        .label("Trash")
                        .debug_selector(|| "hc-danger".to_owned()),
                )
        }
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    fn rendered_button_fill(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Hsla {
        let center = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing rendered bounds for {selector}"))
            .center();
        cx.update(|window, _| {
            let center = center.scale(window.scale_factor());
            window
                .painted_quads()
                .into_iter()
                .filter(|quad| {
                    !quad.background.is_transparent()
                        && quad.bounds.contains(&center)
                        && quad.content_mask.bounds.contains(&center)
                })
                .max_by_key(|quad| quad.order)
                .and_then(|quad| quad.background.as_solid())
                .unwrap_or_else(|| panic!("missing solid painted quad for {selector}"))
        })
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn high_contrast_rendered_buttons_keep_aaa_contrast_across_interactive_states(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::appearance::Choice;
        use gpui::{Modifiers, MouseButton, Point};

        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| HighContrastButtonHarness);
        for (palette, preference, appearance) in [
            (Choice::Classic, Preference::Light, WindowAppearance::Light),
            (Choice::Classic, Preference::Dark, WindowAppearance::Dark),
            (Choice::AyuLight, Preference::Light, WindowAppearance::Light),
            (
                Choice::AuroraLight,
                Preference::Light,
                WindowAppearance::Light,
            ),
        ] {
            cx.update(|_, app| {
                let mut style = Style::default();
                style.theme = preference;
                style.palette = palette;
                style.contrast = true;
                update(app, style, appearance);
            });
            cx.run_until_parked();

            let (primary_fg, default_fg, danger_fg) = cx.update(|_, app| {
                let c = &app.theme().colors;
                (
                    c.button_primary_foreground,
                    c.button_foreground,
                    c.button_danger_foreground,
                )
            });

            for (selector, fg, check_hover_change) in [
                ("hc-primary", primary_fg, true),
                ("hc-default", default_fg, true),
                ("hc-selected", default_fg, false),
                ("hc-danger", danger_fg, true),
            ] {
                cx.simulate_mouse_move(Point::default(), None, Modifiers::none());
                cx.run_until_parked();
                let normal = rendered_button_fill(cx, selector);
                assert!(
                    wcag_contrast_ratio(fg, normal) >= 7.0,
                    "{palette:?} {selector} normal contrast < 7.0"
                );

                let center = cx.debug_bounds(selector).unwrap().center();
                cx.simulate_mouse_move(center, None, Modifiers::none());
                cx.run_until_parked();
                let hovered = rendered_button_fill(cx, selector);
                assert!(
                    wcag_contrast_ratio(fg, hovered) >= 7.0,
                    "{palette:?} {selector} hover contrast < 7.0"
                );
                if check_hover_change {
                    assert_ne!(
                        hovered, normal,
                        "{palette:?} {selector} hover must stay visually distinct"
                    );
                }

                cx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
                cx.run_until_parked();
                let pressed = rendered_button_fill(cx, selector);
                assert!(
                    wcag_contrast_ratio(fg, pressed) >= 7.0,
                    "{palette:?} {selector} active contrast < 7.0"
                );
                cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
                cx.run_until_parked();
            }
        }
    }
}
