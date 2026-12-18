//! The legacy three-way Studio theme preference, using GPUI's window appearance.

use std::cell::Cell;

use gpui::{App, Div, Global, Rgba, SharedString, WindowAppearance, div, prelude::*, px};
use gpui_component::{Theme, ThemeMode};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Theme: Dark",
            Self::Light => "Theme: Light",
            Self::System => "Theme: System",
        }
    }

    const fn palette(self, appearance: WindowAppearance) -> Palette {
        Palette {
            light: match self {
                Self::Dark => false,
                Self::Light => true,
                Self::System => matches!(
                    appearance,
                    WindowAppearance::Light | WindowAppearance::VibrantLight
                ),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Palette {
    light: bool,
}
impl Global for Palette {}

pub(super) fn update(cx: &mut App, preference: Preference, appearance: WindowAppearance) {
    let palette = preference.palette(appearance);
    let mode = if palette.light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, None, cx);
    }
    // The remaining legacy workspaces use this until their Kit conversion.
    if cx.try_global::<Palette>().copied() != Some(palette) {
        cx.set_global(palette);
        cx.refresh_windows();
    }
}

thread_local! {
    // Keep short-lived style helpers independent of the view's concrete Context type.
    // Each render, virtual-list callback and custom input prepaint enters its App's scope.
    static PAINT_PALETTE: Cell<Palette> = const { Cell::new(Palette { light: false }) };
}

pub(super) struct PaintScope(Palette);

pub(super) fn paint_scope(cx: &App) -> PaintScope {
    PaintScope(PAINT_PALETTE.replace(cx.try_global::<Palette>().copied().unwrap_or_default()))
}

impl Drop for PaintScope {
    fn drop(&mut self) {
        PAINT_PALETTE.set(self.0);
    }
}

pub(super) fn rgb(original: u32) -> Rgba {
    gpui::rgb(PAINT_PALETTE.get().color(original))
}

/// Semantic surfaces and foregrounds shared by the Studio workspaces.
#[derive(Clone, Copy)]
pub(super) enum Tone {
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
    Warning,
    Danger,
}

pub(super) fn tone(role: Tone) -> Rgba {
    gpui::rgb(PAINT_PALETTE.get().tone(role))
}

pub(super) fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(tone(Tone::Border))
        .bg(tone(Tone::Surface))
}

pub(super) fn eyebrow(label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(tone(Tone::Muted))
        .child(label.into())
}

impl Palette {
    const fn tone(self, role: Tone) -> u32 {
        let (dark, light) = match role {
            Tone::Canvas => (0x0011_1a17, 0x00f8_f9f5),
            Tone::Rail => (0x0018_302b, 0x00f0_f2e9),
            Tone::Surface => (0x001d_2c25, 0x00ff_fefa),
            Tone::Inset => (0x0015_221c, 0x00ed_f3e8),
            Tone::Border => (0x003a_4e43, 0x00d1_dccf),
            Tone::Hover => (0x0027_3d33, 0x00e8_efe1),
            Tone::Text => (0x00f2_f6ee, 0x0026_3529),
            Tone::Muted => (0x00ab_bfb0, 0x004e_6052),
            Tone::Disabled => (0x007e_9384, 0x007b_8a7e),
            Tone::Accent => (0x00c8_e0a3, 0x0037_5b42),
            Tone::OnAccent => (0x0019_2d23, 0x00ff_ffff),
            Tone::Selected => (0x0030_4d40, 0x00e0_eadb),
            Tone::Success => (0x007e_dbbb, 0x0017_694f),
            Tone::ChartFiltered => (0x00aa_b5fd, 0x0049_65b2),
            Tone::Warning => (0x00ef_cb8b, 0x0083_490d),
            Tone::Danger => (0x00ff_a2a4, 0x00a3_2b3b),
        };
        if self.light { light } else { dark }
    }

    const fn color(self, color: u32) -> u32 {
        if self.light {
            match color {
                0x0016_1f29 => 0x00f3_f6fa,                             // window
                0x001a_2734 | 0x0026_3746 => 0x00e7_eff7,               // headers
                0x0017_2638 | 0x0022_2b38 | 0x001f_2a36 => 0x00ff_ffff, // panels
                0x0023_3545 | 0x0026_3644 | 0x002d_3949 | 0x0035_4257 => 0x00e4_ecf6, // controls
                0x002a_4056 | 0x0024_4565 | 0x0032_5e7d | 0x003b_5f84 => 0x00d8_e7f5, // hover
                0x0034_577f | 0x0024_5c81 | 0x0049_6085 => 0x00c1_d8f2, // selection
                0x0034_4250 | 0x0034_4b64 => 0x00b5_c4d4,               // outline
                0x00aa_cfff | 0x0079_b8ff | 0x0077_98ed => 0x001b_5bbb, // focus, plot
                0x00e9_eef5 | 0x00e5_edf7 | 0x00f0_f5fa => 0x0018_2335, // text
                0x00aa_b9c7 | 0x00a9_bacd | 0x00a4_b6cc | 0x00aa_b0b6 => 0x0047_5569, // muted
                0x00ff_a7a7 | 0x00ff_9994 | 0x00ff_a1a1 => 0x0099_2020, // error
                0x00f8_d37e | 0x00ed_bd70 => 0x008a_4308,               // warning
                0x0095_d6a3 | 0x004c_b496 => 0x0016_6534,               // success
                _ => color,
            }
        } else {
            // Settings and text inputs originally carried a light palette. Keep their
            // roles legible when the surrounding Studio surface uses its dark palette.
            match color {
                0x00ff_ffff => 0x0022_2b38,
                0x00f6_f8fb => 0x0016_1f29,
                0x00ee_f4fb => 0x0035_4257,
                0x0018_2335 => 0x00e9_eef5,
                0x0047_5569 | 0x0066_7085 => 0x00a9_bacd,
                0x00cb_d5e1 | 0x00d9_e2ef => 0x0050_6174,
                0x0016_6534 => 0x0095_d6a3,
                0x0092_400e => 0x00f8_d37e,
                _ => color,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        assert_eq!(dark.color(0x0016_1f29), 0x0016_1f29);
        assert_eq!(light.color(0x0016_1f29), 0x00f3_f6fa);
        assert_eq!(dark.color(0x00ff_ffff), 0x0022_2b38);
        assert_eq!(light.color(0x00ff_ffff), 0x00ff_ffff);
    }
}
