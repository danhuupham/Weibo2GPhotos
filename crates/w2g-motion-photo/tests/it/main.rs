//! Real synthetic media fixtures exercise the public API offline.

use w2g_motion_photo::{MuxError, is_motion_photo, mux_jpeg};

const STILL: &[u8] = include_bytes!("../fixtures/still.jpg");
const CLIP: &[u8] = include_bytes!("../fixtures/clip.mp4");
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED_XMP: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

#[expect(
    clippy::unwrap_used,
    reason = "fixture segments fit the JPEG length field"
)]
fn segment(kind: u8, fields: &[&[u8]]) -> Vec<u8> {
    let size: usize = fields.iter().map(|field| field.len()).sum();
    let mut segment = vec![0xff, kind];
    segment.extend(u16::try_from(size + 2).unwrap().to_be_bytes());
    segment.extend(fields.iter().flat_map(|field| field.iter().copied()));
    segment
}

fn with_segments(segments: &[Vec<u8>]) -> Vec<u8> {
    let mut still = STILL[..2].to_vec();
    still.extend(segments.iter().flatten());
    still.extend_from_slice(&STILL[2..]);
    still
}

#[test]
fn appends_clip_unchanged_and_adds_a_recognizable_container() {
    let output = mux_jpeg(STILL, CLIP).unwrap();
    assert!(output.ends_with(CLIP));
    assert!(is_motion_photo(&output));
    assert_eq!(mux_jpeg(&output, CLIP), Err(MuxError::AlreadyMotionPhoto));
    let xmp = String::from_utf8_lossy(&output[..output.len() - CLIP.len()]);
    assert!(xmp.contains(r#"Item:Semantic="Primary""#));
    assert!(xmp.contains(r#"Item:Mime="video/mp4""#));
    assert!(xmp.contains(&format!(r#"Item:Length="{}""#, CLIP.len())));
}

#[test]
fn keeps_original_jpeg_segments_and_scan_bytes() {
    let exif = segment(0xe1, &[b"Exif\0\0synthetic"]);
    let icc_bytes = vec![0; 40_000];
    let icc = segment(0xe2, &[&icc_bytes]);
    let still = with_segments(&[exif, icc.clone(), icc]);
    let output = mux_jpeg(&still, CLIP).unwrap();
    assert!(is_motion_photo(&output)); // XMP is beyond the first 64 KiB.
    let xmp_start = output
        .windows(XMP.len())
        .position(|item| item == XMP)
        .unwrap()
        - 4;
    let segment_size = u16::from_be_bytes(output[xmp_start + 2..xmp_start + 4].try_into().unwrap());
    let without_xmp = [
        &output[..xmp_start],
        &output[xmp_start + 2 + usize::from(segment_size)..output.len() - CLIP.len()],
    ]
    .concat();
    assert_eq!(without_xmp, still);
}

#[test]
fn rejects_standard_or_extended_xmp_without_treating_it_as_motion() {
    for namespace in [XMP, EXTENDED_XMP] {
        let still = with_segments(&[segment(0xe1, &[namespace, b"<synthetic/>"])]);
        assert!(!is_motion_photo(&still));
        assert_eq!(mux_jpeg(&still, CLIP), Err(MuxError::ExistingXmp));
    }
}

#[test]
fn recognizes_legacy_markers_and_different_camera_prefixes() {
    let still = with_segments(&[segment(
        0xe1,
        &[
            XMP,
            br#"<rdf:Description xmlns:cam="http://ns.google.com/photos/1.0/camera/" cam:MicroVideoOffset = '42'/>"#,
        ],
    )]);
    assert!(is_motion_photo(&still));
    assert_eq!(mux_jpeg(&still, CLIP), Err(MuxError::AlreadyMotionPhoto));
    let unrelated = with_segments(&[segment(0xfe, &[b"GCamera:MotionPhoto=1"])]);
    assert!(!is_motion_photo(&unrelated));
    assert!(mux_jpeg(&unrelated, CLIP).is_ok());
}

#[test]
fn does_not_infer_motion_from_another_namespace_inactive_tags_or_comments() {
    for xml in [
        br#"<rdf:Description xmlns:cam="http://ns.google.com/photos/1.0/camera/" xmlns:other="urn:synthetic" other:MotionPhoto="1"/>"#.as_slice(),
        br#"<rdf:Description xmlns:cam="http://ns.google.com/photos/1.0/camera/" cam:MotionPhoto="0" cam:MicroVideoOffset="42"/>"#,
        br#"<rdf:Description xmlns:cam="http://ns.google.com/photos/1.0/camera/" xmlns:old="http://ns.google.com/photos/1.0/camera/" cam:MotionPhoto="0" old:MicroVideoOffset="42"/>"#,
        br#"<rdf:Description xmlns:cam="http://ns.google.com/photos/1.0/camera/"><!-- cam:MotionPhoto="1" --></rdf:Description>"#,
        br#"<rdf:RDF xmlns:cam="http://ns.google.com/photos/1.0/camera/"><rdf:Description xmlns:cam="urn:synthetic" cam:MotionPhoto="1"/></rdf:RDF>"#,
    ] {
        let still = with_segments(&[segment(0xe1, &[XMP, xml])]);
        assert!(!is_motion_photo(&still));
        assert_eq!(mux_jpeg(&still, CLIP), Err(MuxError::ExistingXmp));
    }
}

#[test]
fn rejects_a_clip_without_a_video_track() {
    let mut clip = CLIP.to_vec();
    let video_handler = clip.windows(4).position(|bytes| bytes == b"vide").unwrap();
    clip[video_handler..video_handler + 4].copy_from_slice(b"soun");
    assert_eq!(mux_jpeg(STILL, &clip), Err(MuxError::InvalidVideo));
}

#[test]
fn rejects_truncated_inputs_and_unrecognized_jpeg_trailers() {
    for invalid in [
        b"not a JPEG".as_slice(),
        b"\xff\xd8\xff\xd9",
        &STILL[..STILL.len() - 2],
    ] {
        assert!(!is_motion_photo(invalid));
        assert_eq!(mux_jpeg(invalid, CLIP), Err(MuxError::InvalidJpeg));
    }
    let with_trailer = [STILL, b"unknown trailer"].concat();
    assert_eq!(
        mux_jpeg(&with_trailer, CLIP),
        Err(MuxError::JpegTrailingData)
    );
    for invalid in [b"", &CLIP[..16], &CLIP[..CLIP.len() - 1]] {
        assert_eq!(mux_jpeg(STILL, invalid), Err(MuxError::InvalidVideo));
    }
}

#[test]
fn writes_quicktime_mime_for_branded_and_legacy_clips() {
    assert_eq!(&CLIP[4..8], b"ftyp");
    let mut branded = CLIP.to_vec();
    branded[8..12].copy_from_slice(b"qt  ");
    let without_ftyp = u32::from_be_bytes(CLIP[..4].try_into().unwrap()) as usize;
    for clip in [&branded, &CLIP[without_ftyp..]] {
        let output = mux_jpeg(STILL, clip).unwrap();
        let xmp = String::from_utf8_lossy(&output[..output.len() - clip.len()]);
        assert!(xmp.contains(r#"Item:Mime="video/quicktime""#));
        assert!(output.ends_with(clip));
    }
}
