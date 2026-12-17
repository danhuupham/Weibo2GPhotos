//! Mux a JPEG still and a compatible MP4/MOV clip without decoding or transcoding.

#![forbid(unsafe_code)]

mod jpeg;
mod video;

use std::fmt;

const XMP_NAMESPACE: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// Why a JPEG and video could not be muxed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxError {
    /// The input is not a structurally complete JPEG.
    InvalidJpeg,
    /// The still already advertises Motion Photo or legacy `MicroVideo` metadata.
    AlreadyMotionPhoto,
    /// The JPEG carries standard or extended XMP that this muxer cannot merge.
    ExistingXmp,
    /// The JPEG already carries data after its end marker.
    JpegTrailingData,
    /// The clip is not a supported MP4/MOV container or has invalid box sizes.
    InvalidVideo,
    /// The output cannot be represented or allocated.
    OutputTooLarge,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidJpeg => "expected a complete JPEG",
            Self::AlreadyMotionPhoto => "JPEG already carries motion metadata",
            Self::ExistingXmp => "JPEG already contains XMP that cannot be merged",
            Self::JpegTrailingData => "JPEG already has trailing data",
            Self::InvalidVideo => "expected a compatible MP4 or MOV clip",
            Self::OutputTooLarge => "cannot allocate or represent the motion photo",
        })
    }
}

impl std::error::Error for MuxError {}

/// Return whether a JPEG advertises Motion Photo or legacy `MicroVideo` in its header XMP.
///
/// This is a metadata check, not proof that an embedded clip is present or playable.
#[must_use]
pub fn is_motion_photo(jpeg: &[u8]) -> bool {
    jpeg::has_motion_metadata(jpeg)
}

/// Add Android Motion Photo 1.0 XMP and append the encoded clip unchanged.
///
/// The JPEG is not re-encoded, and existing metadata is not deleted. If the JPEG
/// has standard/extended XMP, is already muxed, or carries a trailer, return a
/// typed error instead. The clip is checked for container framing, not codec
/// compatibility or successful playback.
///
/// # Errors
///
/// See [`MuxError`] for the rejected inputs.
pub fn mux_jpeg(jpeg: &[u8], clip: &[u8]) -> Result<Vec<u8>, MuxError> {
    let insert_at = jpeg::insertion_offset(jpeg)?;
    let mime = video::mime(clip).ok_or(MuxError::InvalidVideo)?;
    let xmp = build_xmp(clip.len(), mime);
    let payload_len = XMP_NAMESPACE.len() + xmp.len();
    let Ok(seg_len) = u16::try_from(payload_len + 2) else {
        return Err(MuxError::OutputTooLarge);
    };
    let output_len = jpeg
        .len()
        .checked_add(payload_len + 4)
        .and_then(|len| len.checked_add(clip.len()))
        .ok_or(MuxError::OutputTooLarge)?;
    let mut output = Vec::new();
    if output.try_reserve_exact(output_len).is_err() {
        return Err(MuxError::OutputTooLarge);
    }
    let (before, after) = jpeg.split_at(insert_at);
    output.extend_from_slice(before);
    output.extend_from_slice(b"\xff\xe1");
    output.extend_from_slice(&seg_len.to_be_bytes());
    output.extend_from_slice(XMP_NAMESPACE);
    output.extend_from_slice(xmp.as_bytes());
    output.extend_from_slice(after);
    output.extend_from_slice(clip);
    Ok(output)
}

fn build_xmp(motion_length: usize, video_mime: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
  <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
    <rdf:Description rdf:about=""
        xmlns:GCamera="http://ns.google.com/photos/1.0/camera/"
        xmlns:Container="http://ns.google.com/photos/1.0/container/"
        xmlns:Item="http://ns.google.com/photos/1.0/container/item/"
        GCamera:MotionPhoto="1"
        GCamera:MotionPhotoVersion="1"
        GCamera:MotionPhotoPresentationTimestampUs="-1">
      <Container:Directory>
        <rdf:Seq>
          <rdf:li rdf:parseType="Resource">
            <Container:Item Item:Mime="image/jpeg" Item:Semantic="Primary"/>
          </rdf:li>
          <rdf:li rdf:parseType="Resource">
            <Container:Item Item:Mime="{video_mime}" Item:Semantic="MotionPhoto" Item:Length="{motion_length}"/>
          </rdf:li>
        </rdf:Seq>
      </Container:Directory>
    </rdf:Description>
  </rdf:RDF>
</x:xmpmeta>
"#
    )
}
