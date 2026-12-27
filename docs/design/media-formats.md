# Media formats and file names

[Documentation](../README.md#design-decisions) · [File names](#file-names) ·
[EXIF](#exif-timestamps-and-the-display-time-zone) ·
[Live Photos](#live-photo-muxing) · [Clip failures](#companion-clip-failures) ·
[Clip sources](#companion-clip-sources) ·
[Photo order](#photo-order-inside-a-post)

A file name identifies the original post. Its timestamps control display order,
and a companion clip can turn the JPEG into a Motion Photo.

## File names

**Decision.** Name uploads `u{uid}-p{post_id}-i{idx:02d}{ext}`.

**Context.** The name identifies the source account, post and photo position in
the Google Photos grid. Renaming an album leaves the file name intact.

### File name example

The file `u1000000001-p1000000000000001-i07.jpg` breaks down as follows.

| Part | Meaning |
| :--- | :--- |
| `u1000000001` | Weibo account UID |
| `p1000000000000001` | Post ID |
| `i07` | Seventh photo in the post |
| `.jpg` | Extension from the original download URL. `photo_ext` defaults to `.jpg` and preserves extensions such as `.png`. |

The name contains neither the date nor the album name.

**Where it lives.** [`media_magic.rs`](../../crates/w2g-core/src/media_magic.rs)
formats canonical photo filenames (`format_photo_filename`), and
[`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) derives the extension
(`photo_ext`, `generate_photo_filename`).

## EXIF timestamps and the display time zone

**Decision.** `[metadata].mode = "preserve"` keeps the JPEG camera timestamp.
In `"curate"` mode (the default when the setting is omitted), JPEG offsets
and captions use Weibo time (`+08:00`). [Album
years](uploading-and-albums.md#year-sharded-overflow-albums) use the original
Weibo posting time in either mode; [app activity](desktop-studio-ui.md) uses
the system time zone.

**Context.** Google Photos reads the EXIF date first and the commit upload
timestamp second. A poster's camera keeps its own offset, so a Beijing post shot
on a phone set to `-06:00` displays a day early. Two photos of one post can also
land on different days.

**Rules in curate mode.**

- `pin_jpeg_exif_time` rewrites every `YYYY:MM:DD HH:MM:SS` EXIF date string
  (such as `DateTimeOriginal` and `DateTime`) to `0000:00:00 00:00:00` in
  memory.
- The [Weibo parser](../../crates/w2g-weibo/src/parser.rs) preserves explicit
  offsets and assumes Weibo time when a post has no offset. Converting the
  display time leaves the Unix timestamp unchanged.
- Every `OffsetTime*` value uses the
  [Weibo offset](../../crates/w2g-core/src/constants.rs).
- When an existing Exif APP1 carries offset tags, the in-place rewrite keeps the
  EXIF segment length unchanged.
- A JPEG without Exif APP1 or offset tags gets a minimal synthetic Exif APP1
  carrying the invalid date and three Weibo offset tags. Any valid EXIF
  `Orientation` (`0x0112`) tag is parsed via
  `image::metadata::Orientation::from_exif_chunk` and preserved.
- `find_exif_app1` walks JPEG marker segments rather than scanning the first 64
  bytes, so an Exif APP1 behind an XMP APP1 or large APP2 is still found.
- An invalid date makes Google Photos anchor the instant by `upload_timestamp`,
  which `w2g_gphotos::rpc::client::Client` sends from `UploadItem.timestamp`
  (`w2g_gphotos::uploader::UploadItem`).

**Consequences.**

- Preserve mode skips EXIF normalization, but upload time still uses the post
  as a fallback. Google Photos decides which timestamp to display. Motion
  Photo muxing and other file operations can still change the bytes.
- The [per-photo ordering adjustment](#photo-order-inside-a-post) still applies
  to the upload timestamp.
- Changing the display zone leaves stored timestamps, uploaded files and applied
  captions intact. Rebuilding a JPEG with a different EXIF offset changes its
  SHA-1, so a
  [remote hash lookup](uploading-and-albums.md#the-remote-duplicate-guard) can
  miss the earlier upload.
- In curate mode, the original camera capture time is not recoverable from the
  uploaded bytes or from `state.sqlite3`. The database stores the offset Weibo
  post time in `taken_at` and `taken_ts` in either mode.

**Where it lives.**
[`exif_mutate.rs`](../../crates/w2g-media/src/exif_mutate.rs) owns the EXIF
rewrite. [`jpeg_segments.rs`](../../crates/w2g-media/src/jpeg_segments.rs) owns
the shared JPEG segment walker (`jpeg_segments`), re-exported through
[`media_magic.rs`](../../crates/w2g-media/src/media_magic.rs), building on magic
constants in
[`w2g-core/src/media_magic.rs`](../../crates/w2g-core/src/media_magic.rs).

## Live Photo muxing

**Decision.** The pipeline muxes the companion clip into the JPEG as a Google
Motion Photo, with the clip appended as the last bytes of the file.

**Context.** A Live Photo is two files on Weibo. Google Photos plays it as one
item only when the clip travels inside the still.

**Rules.**

- The dependency-free internal crate follows the
  [Android Motion Photo 1.0 format](https://developer.android.com/media/platform/motion-photo-format)
  for ordinary JPEG stills. It inserts a camera XMP packet with a two-item
  container directory. The video item records the exact length of the final,
  unchanged encoded clip.
- The muxer checks JPEG marker and MP4/MOV box boundaries and requires a video
  track. It does not decode images, validate video codecs, or transcode clips.
  Compatible QuickTime brands and unbranded QuickTime clips use
  `video/quicktime`; MP4 clips use `video/mp4`.
- Preserve non-XMP JPEG metadata and scan bytes in place. Reject existing
  standard or extended XMP and unknown JPEG trailers instead of dropping data.
  Recognize both Motion Photo and legacy `MicroVideo` in header XMP, including
  APP1 after large leading segments.
- During streaming, Stage 2 screens `/large` before fetching a separate
  companion clip. The sync keeps already-muxed images intact. If the muxer
  rejects the input, sync logs the reason and uploads the original still
  unchanged with `live_embedded=0` and no mux version.

**Where it lives.**
[`w2g-motion-photo`](../../crates/w2g-motion-photo/src/lib.rs) writes the
container; its
[fixture and reader check](../../crates/w2g-motion-photo/README.md) are offline.
[`live.rs`](../../crates/w2g-sync/src/screen/live.rs) calls it during screening.

## Companion clip failures

**Decision.** An unusable companion clip never costs the photo its still. The
still uploads on its own when the clip is gone or exceeds the in-memory cap.

**Context.** Weibo clips disappear from the CDN for a while and come back, so a
transient failure must not be treated as a permanent one. A clip that is gone or
past the size cap fails the same way on every retry and must not block the
photo.

### Clip pacing

- `ReqwestTransport::fetch_live_video_gated` uses the shared `LiveClipGate`
  (`LIVE_CLIP_MAX_IN_FLIGHT = 2`, `LIVE_CLIP_MIN_INTERVAL = 400ms`). The gate
  leaves previews and `/large` downloads unthrottled.
- HTTP `418` or `429` starts a shared cooldown of `6.0` seconds. It doubles up
  to `20.0` seconds, honors a larger `Retry-After` and resets on a successful
  video response.
- Gated clip fetches make up to 3 jittered attempts under
  `RETRY_LIVE_CLIP_PACED` (parameters:
  [Pacing and session verification](./operations.md#pacing-and-session-verification))
  with a 25-second per-request timeout (`LIVE_CLIP_TIMEOUT_SECS`), polling
  `StopEvent` every `100ms` so shutdown never blocks.

### Clip outcomes

The downloader streams at most `LIVE_CLIP_MAX_BYTES` (100 MiB). It rejects an
oversized `Content-Length` before reading the body. A valid clip is longer than
`VIDEO_MIN_HEADER_BYTES` (512 bytes) and starts with an ISO-BMFF or QuickTime
atom (`ftyp`, `mdat`, `wide`, `moov`, `free` or `skip`); bodies at or under 512
bytes fail as `LiveClipGone`.

| Condition | What happens to the photo |
| :--- | :--- |
| HTTP `404`/`410`, or a `200` body without a clip | Upload the still immediately (Weibo can return the JPEG at the `.mov` URL). |
| Declared or streamed length exceeds the cap | Upload the still immediately. |
| Transport error, unexpected status or no clip after retries | Keep `pending` and log `live_clip_retry` (`live photo video unavailable`). |
| Shutdown interrupts the download | Keep `pending` (`Download aborted by shutdown`). |

Error variants returned by `ReqwestTransport::fetch_live_video_gated`:

- **Permanent fallback.** `MediaFetchError::LiveClipGone` (HTTP `404`/`410` or
  non-clip `200`) and `MediaFetchError::LiveClipTooLarge` (oversized stream or
  header).
- **Retryable deferrals.** `MediaFetchError::Network` or `Ok(None)` (exhausted
  retries), and `MediaFetchError::Aborted` (shutdown).

**Consequences.**

- Permanent failures skip the in-run retry. The still has `live_embedded=0` and
  no mux version.
- `ReqwestTransport::fetch_live_video_gated` propagates network and shutdown
  errors. `mux_live_photo` returns `fetch_failed: true` for these errors or an
  empty result after retries.
- A later run retries pending photos without an attempt cap.

**Where it lives.** [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) fetches and
caps the clip.
[`live_clip_gate.rs`](../../crates/w2g-weibo/src/live_clip_gate.rs) owns
`LiveClipGate`. [`live.rs`](../../crates/w2g-sync/src/screen/live.rs) falls back
to the still on permanent clip errors.
[`candidate.rs`](../../crates/w2g-sync/src/screen/candidate.rs) records
retryable failures.

## Companion clip sources

**Decision.** The pipeline fetches a companion clip only from the Sina CDN or
from Weibo's own video host.

**Context.** The clip URL comes out of the API response, so a response could
name any host. The pipeline must not turn that into an outbound request.

**Rules.**

- Only `livephoto` media entries carry companion clips. Other types such as
  `gif` can include a `video` field and are ignored.
- `normalize_live_video_url` reads `video` first, keeps only the `livephoto`
  parameter on `video.weibo.com/media/play` (stripping ephemeral parameters like
  `Expires`, `ssig`, `KID`), and validates the inner URL.
- When `video` is missing, disallowed, or fails validation, the parser falls
  back to building the clip URL from `fid`.
- Every clip URL must be an HTTP or HTTPS URL of `*.sinaimg.cn` or of
  `video.weibo.com`. Anything else is dropped with a warning.

**Where it lives.** [`parser.rs`](../../crates/w2g-weibo/src/parser.rs) parses
the post payload and builds the clip URL.

## Photo order inside a post

**Decision.** The pipeline offsets the timestamps of one post so that the first
photo of the post is the newest one.

**Context.** A post publishes its photos in an order that the album should keep.
The upload timestamp is the only order Google Photos shows.

**Rules.**

- Each candidate timestamp is offset by `(photos in the post - pic_idx)`
  seconds.
- `i01` is the newest picture of the post, and the last picture keeps the post
  time.
- `UploadItem.timestamp` (`w2g_gphotos::uploader::UploadItem`) sends the offset
  timestamps directly to `w2g_gphotos::rpc::backend::RpcBackend::commit_upload`
  (`RpcApi::commit_upload`), so a newest-first album shows the pictures of a
  post in the order they were posted.

**Where it lives.**
[`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs)
applies the offset.
[`prepare.rs`](../../crates/w2g-sync/src/commit/batch/prepare.rs) forwards it on
`UploadItem`.
