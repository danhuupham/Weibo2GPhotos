//! Thin facade re-exporting core magic-byte constants, JPEG segment walking, and image ops.

pub use crate::image_ops::*;
pub use crate::jpeg_segments::*;
pub use w2g_core::media_magic::{
    ATOM_FREE, ATOM_FTYP, ATOM_MDAT, ATOM_MOOV, ATOM_SKIP, ATOM_WIDE, EXIF_MAGIC,
    GIF_MAGIC_HEADERS, JPEG_MAGIC, JPEG_SOI, PNG_MAGIC, has_iso_bmff_header, is_image_bytes,
    is_iso_bmff_atom,
};
