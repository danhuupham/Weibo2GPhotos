//! Pure media magic-byte sniffers, ISO-BMFF atom constants, and Weibo photo filename helpers.

/// `GIF87a` and `GIF89a` magic headers.
pub const GIF_MAGIC_HEADERS: [&[u8]; 2] = [b"GIF87a", b"GIF89a"];

/// JPEG Start of Image marker bytes.
pub const JPEG_SOI: &[u8] = b"\xff\xd8";

/// JPEG file prefix (SOI followed by first marker prefix byte).
pub const JPEG_MAGIC: &[u8] = b"\xff\xd8\xff";

/// PNG file signature.
pub const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Exif APP1 payload prefix.
pub const EXIF_MAGIC: &[u8] = b"Exif\x00\x00";

/// ISO-BMFF / `QuickTime` top-level atom names.
pub const ATOM_FTYP: &[u8; 4] = b"ftyp";
pub const ATOM_MDAT: &[u8; 4] = b"mdat";
pub const ATOM_WIDE: &[u8; 4] = b"wide";
pub const ATOM_MOOV: &[u8; 4] = b"moov";
pub const ATOM_FREE: &[u8; 4] = b"free";
pub const ATOM_SKIP: &[u8; 4] = b"skip";

/// Return `true` when `data` begins with a supported image magic signature (JPEG, PNG, GIF, or WebP).
#[must_use]
pub fn is_image_bytes(data: &[u8]) -> bool {
    if data.starts_with(JPEG_MAGIC)
        || data.starts_with(PNG_MAGIC)
        || GIF_MAGIC_HEADERS.iter().any(|hdr| data.starts_with(hdr))
    {
        return true;
    }
    data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP"
}

/// Return `true` when `atom` matches a known top-level ISO-BMFF / `QuickTime` box tag.
#[must_use]
pub fn is_iso_bmff_atom(atom: &[u8]) -> bool {
    atom == ATOM_FTYP
        || atom == ATOM_MDAT
        || atom == ATOM_WIDE
        || atom == ATOM_MOOV
        || atom == ATOM_FREE
        || atom == ATOM_SKIP
}

/// Return `true` when `data` has at least 8 bytes and its bytes `[4..8]` form a valid ISO-BMFF atom.
#[must_use]
pub fn has_iso_bmff_header(data: &[u8]) -> bool {
    data.len() >= 8 && is_iso_bmff_atom(&data[4..8])
}

/// Format the canonical uploaded photo filename `u{uid}-p{post_id}-i{pic_idx:02}{ext}`.
///
/// `ext` may be empty (defaults to `".jpg"`), include a leading dot (`".jpg"`), or omit it (`"jpg"`).
#[must_use]
pub fn format_photo_filename(uid: &str, post_id: &str, pic_idx: usize, ext: &str) -> String {
    if ext.is_empty() {
        format!("u{uid}-p{post_id}-i{pic_idx:02}.jpg")
    } else if ext.starts_with('.') {
        format!("u{uid}-p{post_id}-i{pic_idx:02}{ext}")
    } else {
        format!("u{uid}-p{post_id}-i{pic_idx:02}.{ext}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_image_and_iso_bmff_headers() {
        assert!(is_image_bytes(b"\xff\xd8\xff\xe0rest"));
        assert!(is_image_bytes(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_image_bytes(b"GIF89a..."));
        assert!(is_image_bytes(b"RIFF\x00\x00\x00\x00WEBP"));
        assert!(!is_image_bytes(b"<!doctype html>"));

        assert!(has_iso_bmff_header(b"\x00\x00\x00\x18ftypmp42"));
        assert!(has_iso_bmff_header(b"\x00\x00\x00\x08moov"));
        assert!(!has_iso_bmff_header(b"\x00\x00\x00\x08nope"));
        assert!(!has_iso_bmff_header(b"short"));
    }

    #[test]
    fn formats_photo_filenames() {
        let name = format_photo_filename("123456", "98765", 2, ".jpg");
        assert_eq!(name, "u123456-p98765-i02.jpg");
        assert_eq!(
            format_photo_filename("123456", "98765", 10, "png"),
            "u123456-p98765-i10.png"
        );
        assert_eq!(
            format_photo_filename("123456", "98765", 1, ""),
            "u123456-p98765-i01.jpg"
        );
    }
}
