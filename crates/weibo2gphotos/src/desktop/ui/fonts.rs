//! Bundled IBM Plex Sans/Serif/Mono typography plus Windows CJK and symbol fallbacks.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily, FontId};

use crate::platform::assets::{DISPLAY_FONT_TTF, MONO_FONT_TTF, UI_FONT_TTF};

const UI_FONT_KEY: &str = "ui_plex_sans";
const DISPLAY_FONT_KEY: &str = "ui_plex_serif";
const MONO_FONT_KEY: &str = "ui_plex_mono";
const CJK_FONT_KEY: &str = "win_cjk";
const SYMBOL_FONT_KEY: &str = "win_segoe_symbol";

// Shared by egui widgets and manually painted labels.
const CAPTION_SIZE: f32 = 12.0;
pub(super) const CAPTION: FontId = FontId::proportional(CAPTION_SIZE);
pub(super) const BODY: FontId = FontId::proportional(14.0);
pub(super) const MONO: FontId = FontId::monospace(CAPTION_SIZE);
pub(super) const ICON: FontId = FontId::proportional(18.0);

pub(super) fn heading() -> FontId {
    FontId::new(18.0, display_family())
}

pub(super) fn title() -> FontId {
    FontId::new(24.0, display_family())
}

const CJK_CANDIDATES: &[&str] = &[
    "msyh.ttc",
    "msyh.ttf",
    "simsun.ttc",
    "simhei.ttf",
    "malgun.ttf",
];
const SYMBOL_CANDIDATES: &[&str] = &["seguisym.ttf"];

// Phosphor subset with only the icons the Studio UI uses (Phosphor Icons are MIT licensed, via egui-phosphor).
egui_phosphor::subset! {
    pub mod icons {
        use regular::{
            ARROW_CLOCKWISE, ARROW_UP_RIGHT, ARROWS_CLOCKWISE, CARET_DOWN, CARET_LEFT, CARET_RIGHT,
            CHART_BAR, CHECK, CHECK_CIRCLE, CLOCK, CLOUD_ARROW_UP, DATABASE, FOLDERS, FUNNEL, GEAR_SIX,
            IMAGES, MAGNIFYING_GLASS, MONITOR, MOON, PLAY, SKIP_BACK, SKIP_FORWARD, SQUARES_FOUR,
            STAR, STOP, SUN, WARNING_CIRCLE, X,
        };
    }
}

pub(crate) use icons::regular::{
    ARROW_UP_RIGHT, CARET_DOWN, CARET_LEFT, CARET_RIGHT, CHECK, PLAY, SKIP_BACK, SKIP_FORWARD,
    STAR, STOP, X,
};

/// Resolve `%WINDIR%/Fonts` on Windows (falling back to `C:/Windows/Fonts`).
#[must_use]
pub fn default_windows_fonts_dir() -> PathBuf {
    let windir =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    windir.join("Fonts")
}

/// Named family for editorial display text (headings and hero values).
#[must_use]
pub fn display_family() -> FontFamily {
    FontFamily::Name("Display".into())
}

fn load_first_available_font(dir: &Path, candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    for &file_name in candidates {
        let path = dir.join(file_name);
        if let Ok(bytes) = fs::read(&path)
            && read_fonts::FileRef::new(&bytes)
                .ok()
                .and_then(|file| file.fonts().next())
                .is_some_and(|face| face.is_ok())
        {
            return Some((file_name.to_owned(), bytes));
        }
    }
    None
}

/// Build [`FontDefinitions`] with the bundled Plex faces first in each family (Sans for UI text,
/// Mono for numbers, Serif in the named [`display_family`]) and CJK/symbol fonts from `fonts_dir`
/// as fallbacks, returning `(definitions, system_filenames_loaded)`.
#[must_use]
pub fn build_font_definitions_from_dir(fonts_dir: &Path) -> (FontDefinitions, Vec<String>) {
    let mut defs = FontDefinitions::default();
    let mut loaded = Vec::new();

    for (key, bytes) in [
        (UI_FONT_KEY, UI_FONT_TTF),
        (DISPLAY_FONT_KEY, DISPLAY_FONT_TTF),
        (MONO_FONT_KEY, MONO_FONT_TTF),
    ] {
        let mut face = FontData::from_static(bytes);
        if key != DISPLAY_FONT_KEY {
            // Enlarge labels and numbers without scaling headings, icons or the entire viewport.
            face.tweak.scale = 1.125;
            face.tweak.subpixel_binning = Some(false);
        }
        defs.font_data.insert(key.to_owned(), Arc::new(face));
    }

    // Explicit chains instead of egui's defaults: the bundled Plex faces replace Ubuntu-Light
    // and Hack, so each script has exactly one text font before egui's icon/emoji faces.
    let mut proportional = vec![UI_FONT_KEY.to_owned()];
    let mut monospace = vec![MONO_FONT_KEY.to_owned(), UI_FONT_KEY.to_owned()];
    let mut display = vec![DISPLAY_FONT_KEY.to_owned(), UI_FONT_KEY.to_owned()];

    for (candidates, key) in [
        (CJK_CANDIDATES, CJK_FONT_KEY),
        (SYMBOL_CANDIDATES, SYMBOL_FONT_KEY),
    ] {
        if let Some((file_name, bytes)) = load_first_available_font(fonts_dir, candidates) {
            defs.font_data
                .insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
            for family in [&mut proportional, &mut monospace, &mut display] {
                family.push(key.to_owned());
            }
            loaded.push(file_name);
        }
    }

    // Keep egui's built-in icon/emoji faces as last-resort fallbacks.
    for fallback in ["egui-icons", "NotoEmoji-Regular", "emoji-icon-font"] {
        if defs.font_data.contains_key(fallback) {
            for family in [&mut proportional, &mut monospace, &mut display] {
                family.push(fallback.to_owned());
            }
        }
    }

    defs.families.insert(FontFamily::Proportional, proportional);
    defs.families.insert(FontFamily::Monospace, monospace);
    defs.families.insert(display_family(), display);

    // Register the Phosphor subset right after each text face so PUA icon codepoints resolve before the CJK/symbol fallbacks in every family we use.
    icons::regular::add_to_fonts(&mut defs);
    for family in [FontFamily::Monospace, display_family()] {
        if let Some(keys) = defs.families.get_mut(&family) {
            keys.insert(keys.len().min(1), icons::regular::FONT_NAME.to_owned());
        }
    }

    (defs, loaded)
}

/// Install the bundled Plex typography plus Windows CJK and symbol fallbacks into `ctx`.
pub fn install_windows_fonts(ctx: &egui::Context) {
    let fonts_dir = default_windows_fonts_dir();
    let (defs, _loaded) = build_font_definitions_from_dir(&fonts_dir);
    ctx.set_fonts(defs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use read_fonts::TableProvider;

    fn assert_vietnamese_coverage(font: &[u8]) {
        let face = read_fonts::FileRef::new(font)
            .ok()
            .and_then(|file| file.fonts().next())
            .and_then(Result::ok)
            .expect("bundled font bytes must parse");
        let cmap = face.cmap().expect("bundled font must have a cmap");
        // Every Vietnamese base letter and tone mark, plus a placeholder Han-Viet name.
        let sample = "ĐđĂăÂâÊêÔôƠơƯưÁáÀàẢảÃãẠạẮắẰằẲẳẴẵẶặẤấẦầẨẩẪẫẬậÉéÈèẺẻẼẽẸẹẾếỀềỂểỄễỆệ\
ÍíÌìỈỉĨĩỊịÓóÒòỎỏÕõỌọỐốỒồỔổỖỗỘộỚớỜờỞởỠỡỢợÚúÙùỦủŨũỤụỨứỪừỬửỮữỰựÝýỲỳỶỷỸỹỴỵ Album Mẫu";
        for c in sample.chars().filter(|c| !c.is_whitespace()) {
            assert!(cmap.map_codepoint(c).is_some(), "missing glyph for {c:?}");
        }
    }

    #[test]
    fn test_bundled_fonts_parse_and_cover_vietnamese() {
        assert_vietnamese_coverage(UI_FONT_TTF);
        assert_vietnamese_coverage(DISPLAY_FONT_TTF);
        assert_vietnamese_coverage(MONO_FONT_TTF);
    }

    #[test]
    fn small_ui_and_mono_digits_stay_legible_and_use_one_bitmap() {
        let ctx = egui::Context::default();
        let (defs, _) = build_font_definitions_from_dir(Path::new(r"Z:\missing-fonts-dir"));
        ctx.set_fonts(defs);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            for font in [CAPTION, MONO] {
                let line = ui
                    .painter()
                    .layout_no_wrap("1111".into(), font, egui::Color32::WHITE);
                let glyphs = &line.rows[0].glyphs;
                assert_eq!(glyphs.len(), 4);
                let bitmap = glyphs[0].uv_rect;
                assert!(bitmap.size.y >= 9.0, "small digit: {bitmap:?}");
                assert!(glyphs.iter().all(|g| g.uv_rect == bitmap));
            }
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn test_font_families_layer_bundled_faces_before_fallbacks() {
        let (defs, loaded) = build_font_definitions_from_dir(Path::new(r"Z:\missing-fonts-dir"));
        assert_eq!(loaded.len(), 0);

        let proportional = &defs.families[&FontFamily::Proportional];
        assert_eq!(proportional[0], UI_FONT_KEY);
        assert_eq!(proportional[1], icons::regular::FONT_NAME);

        let monospace = &defs.families[&FontFamily::Monospace];
        assert_eq!(monospace[0], MONO_FONT_KEY);
        assert_eq!(monospace[1], icons::regular::FONT_NAME);
        assert_eq!(monospace[2], UI_FONT_KEY);

        let display = &defs.families[&display_family()];
        assert_eq!(display[0], DISPLAY_FONT_KEY);
        assert_eq!(display[1], icons::regular::FONT_NAME);
        assert_eq!(display[2], UI_FONT_KEY);

        for family in [proportional, monospace, display] {
            assert!(family.iter().any(|k| k == "egui-icons"));
            assert!(!family.iter().any(|k| k == "Ubuntu-Light" || k == "Hack"));
        }
    }
}
