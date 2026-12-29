//! Embedded static assets compiled into the binary.

/// Application logo PNG bytes embedded at compile time.
pub const W2G_LOGO_PNG: &[u8] = include_bytes!("../assets/w2g_logo.png");

/// Bundled IBM Plex Sans UI font (OFL 1.1, see `assets/fonts/OFL.txt`).
pub const UI_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf");

/// Bundled IBM Plex Serif display font for headings and hero values.
pub const DISPLAY_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/IBMPlexSerif-SemiBold.ttf");

/// Bundled IBM Plex Mono font for numbers, IDs, and chart labels.
pub const MONO_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf");

/// Family names and unchanged font files for both registration and the Settings catalogue.
pub const BUNDLED_FONTS: &[(&str, &[u8])] = &[
    (
        "Be Vietnam Pro",
        include_bytes!("../assets/fonts/BeVietnamPro-Regular.ttf"),
    ),
    (
        "Crimson Pro",
        include_bytes!("../assets/fonts/CrimsonPro-Variable.ttf"),
    ),
    ("IBM Plex Mono", MONO_FONT_TTF),
    ("IBM Plex Sans", UI_FONT_TTF),
    ("IBM Plex Serif", DISPLAY_FONT_TTF),
    (
        "Lexend",
        include_bytes!("../assets/fonts/Lexend-Variable.ttf"),
    ),
    ("Lora", include_bytes!("../assets/fonts/Lora-Variable.ttf")),
    (
        "Space Mono",
        include_bytes!("../assets/fonts/SpaceMono-Regular.ttf"),
    ),
];

#[cfg(test)]
mod tests {
    use super::W2G_LOGO_PNG;

    #[test]
    fn embedded_logo_asset_is_valid_png() {
        assert!(W2G_LOGO_PNG.len() > 100);
        assert_eq!(
            &W2G_LOGO_PNG[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
        );
    }
}
