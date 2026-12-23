# JPEG Motion Photo muxer

Internal, non-publishable Rust crate with no runtime crate dependencies. It
takes a complete JPEG and an already encoded MP4/MOV clip and writes the
[JPEG form of Android Motion Photo 1.0](https://developer.android.com/media/platform/motion-photo-format).
It checks that the clip declares a video track. It does not decode or transcode
video, check device codec support, or handle HEIC/AVIF stills. When writing the
returned bytes to disk, use a name ending in `MP.jpg` as recommended by the
format; some readers rely on that name.

`mux_jpeg` appends the exact clip bytes and inserts one XMP packet. It leaves
the original JPEG's other segments and scans unchanged. It returns a typed error
for invalid data, existing XMP, a JPEG trailer, or a still that already
advertises motion metadata. In particular, it never silently deletes existing
XMP. `is_motion_photo` recognizes ordinary camera XMP attributes in the JPEG
header; it does not validate playback.

## Synthetic fixtures and interoperability

[`still.jpg`](tests/fixtures/still.jpg) and
[`clip.mp4`](tests/fixtures/clip.mp4) are 16×16 color patterns generated with
FFmpeg's `testsrc2`. They contain no captured media or personal data and are
distributed under the project's [MIT license](../../LICENSE). The clip is two
H.264 frames, with no audio. To regenerate from the crate directory with FFmpeg
and its libx264 encoder:

```bash
ffmpeg -f lavfi -i testsrc2=size=16x16:rate=2 -frames:v 1 -threads 1 -map_metadata -1 -update 1 tests/fixtures/still.jpg
ffmpeg -f lavfi -i testsrc2=size=16x16:rate=2 -frames:v 2 -threads 1 -map_metadata -1 -an -c:v libx264 -pix_fmt yuv420p -movflags +faststart tests/fixtures/clip.mp4
```

Verified with [ExifTool 13.58](https://github.com/exiftool/exiftool/tree/13.58)
as an independent Motion Photo reader. From the workspace root:

```bash
fixtures=crates/w2g-motion-photo/tests/fixtures
out=$(mktemp -d)
cargo run --locked -p w2g-motion-photo --example mux -- "$fixtures/still.jpg" "$fixtures/clip.mp4" "$out/synthetic-MP.jpg"
exiftool -ee -s -MotionPhoto -MotionPhotoVersion -MotionPhotoVideo "$out/synthetic-MP.jpg"
exiftool -ee -b -MotionPhotoVideo "$out/synthetic-MP.jpg" > "$out/extracted.mp4"
cmp "$fixtures/clip.mp4" "$out/extracted.mp4"
ffprobe -v error -show_entries stream=codec_name,width,height "$out/extracted.mp4"
```

ExifTool reports Motion Photo version 1 and extracts a byte-identical clip.
This extraction check covers MP4; ExifTool 13.58 does not extract QuickTime
trailers. FFprobe recognizes the extracted H.264 video and the muxed file as a
16×16 JPEG. This is a local interoperability check; it does not verify playback
in Google Photos, on Pixel or Samsung devices, or in other gallery apps. The
Rust tests do not require FFmpeg or ExifTool.
