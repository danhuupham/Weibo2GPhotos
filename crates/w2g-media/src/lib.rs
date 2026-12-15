//! Media screening, decoding, EXIF/XMP mutation, perceptual hashing, `YuNet` ONNX inference, and Motion Photo muxing.

#![forbid(unsafe_code)]

pub mod aspect_ratio;
pub mod decode;
pub mod exif_mutate;
pub mod face_filter;
pub mod gif_filter;
pub mod image_ops;
pub mod jpeg_segments;
pub mod media_magic;
pub mod motion_photo;
pub mod phash;
pub mod phash_index;
pub mod photo_scorer;
pub mod quality;
pub mod yunet;
