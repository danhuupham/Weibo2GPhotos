# Screening and deduplication

[Documentation](../README.md#design-decisions) ·
[Face detection](#two-stage-screening-and-yunet-face-detection) ·
[Duplicates](#visual-deduplication-via-phash) ·
[Aspect ratios](#photographic-aspect-ratio-filtering) · [GIFs](#gif-filtering)

A candidate can fail a local check, a preview check or a full-size check. The
album's perceptual hash (pHash) index then helps choose between visually similar
photos.

In Faces only (`portrait`)
[screening mode](configuration-and-profiles.md#screening-mode), the preview and
original stages run the configured face and aspect-ratio checks. In
`all_photos`, they still validate and hash supported stills but skip those
checks and do not load YuNet. This setting does not reconsider already rejected
photos or change duplicate handling.

## Two-stage screening and YuNet face detection

**Decision.** Check dimensions and GIF markers locally, then screen the `mw1024`
preview when useful. Reuse the preview analysis if the original passes
validation.

**Context.** A preview is much smaller than the `/large` original. Rejecting
unsuitable images early saves downloads, and reusing a successful analysis
avoids decoding pixels and running YuNet twice.

### Candidates and gates

The parser skips `type == "video"` entries in `mix_media_info.items` and
`pic_infos`. It expands only the remaining `pic_ids` that it has neither seen
nor classified as video.

| Stage | Check | Outcome |
| :--- | :--- | :--- |
| Local PID | Base-36 size from `j2`/`j3`/`j6` PIDs | Reject invalid aspect ratios early; skip preview for small originals (`<= 1280` px) or known tall images in Faces only |
| GIF filter | `g2`/`g3`/`g6` PIDs (even `.jpg`), `image/gif` or `GIF87a`/`GIF89a` | Reject locally or stop preview on attempt 1 |
| Stage 1 (preview) | GIF, aspect ratio, RGB decode and YuNet face check | Compute pHash on match |
| Stage 2 (original) | Re-check GIF and aspect ratio, then validate container | Reuse matched preview if valid; otherwise decode and run YuNet on `/large` |

Gate identifiers and types:

- **Local PID checks.** `parse_sina_pid_dimensions` reads base-36
  `(width, height)` from 32-character `j2`/`j3` or 34-character `j6` PIDs and
  returns `ScreenOutcome::InvalidRatio` before a request; originals with
  `max(w, h) <= 1280` (`SMALL_ORIGINAL_PREVIEW_SKIP_DIM`) skip `mw1024` and
  fetch `/large` directly.
- **GIF filter.** `is_sina_gif_pid` rejects 32/34-character `g2`, `g3`, and `g6`
  PIDs locally, and `PreviewFetch::Gif` stops previews reporting `image/gif`,
  `GIF87a`, or `GIF89a` on the first attempt. GIF rejection is a fixed rule with
  no config toggle.
- **Preview and original stages.** Stage 1 decodes once under `CpuLimiter`, runs
  `ClearFaceFilter::analyze_rgb`, and calls `compute_phash_from_rgb` on
  `Matched`; Stage 2 reuses the matched preview where possible or runs YuNet on
  `/large` if preview screening was skipped or decoding failed.

### Original validation

- **Reuse.** A matched preview needs a valid pHash and a successful
  `is_structurally_valid_image(&large_bytes)` check.
  `FaceAnalysis::score_for_dimensions` uses the original header dimensions while
  retaining the preview pHash.
- **Container checks.** JPEG requires SOF, SOS and a post-SOS EOI. PNG requires
  IHDR, IDAT and IEND. WebP uses RIFF bounds.
- **Fallback.** Otherwise, decode with `decode_rgb8(&large_bytes)` and recompute
  the hash with `compute_phash_from_rgb`.

### YuNet execution and thresholds

- `OrtYunetDetector` reads the global [face inference preference](configuration-and-profiles.md#global-settings).
  CPU is explicit; Auto can use an eligible WebGPU hardware adapter and
  falls back to CPU when acceleration is unavailable. A saved adapter is
  identified by model and OS-reported slot/instance, not menu order. Dawn
  verifies the allocated device's parent adapter. An unidentifiable GPU can
  participate in Auto but cannot be selected or silently substituted by name.
  The legacy Windows build retains DirectML for automatic acceleration.
- A callback downloads the model from `YUNET_URL` only if the file is missing or
  smaller than `YUNET_MIN_BYTES`. The detector rejects a cached file that meets
  the size minimum but fails the ONNX header or SHA-256 check.
- The detector loads the verified ONNX bytes directly. It borrows RGB previews
  that fit the inference limit and writes the BGR channels into the reusable
  tensor, padding both dimensions to multiples of 32.
- The legacy DirectML path keeps a dynamic session for uncommon sizes. Frequent padded sizes can
  use fixed-size sessions to reduce inference time at the cost of additional GPU
  memory. [`yunet.rs`](../../crates/w2g-media/src/yunet.rs) bounds this cache
  and tracks recent sizes.
- A fixed-size session failure drops the cache and retries on the dynamic
  session. A successful DirectML rebuild starts with an empty cache. CPU
  fallback uses one dynamic session.
- `CpuLimiter` bounds workers through `resolve_cpu_permits(cpu_threads)`. A
  value of `0` uses `default_cpu_permits()`, clamped to `2..=3`.
- `lower_current_thread_priority()` applies `THREAD_PRIORITY_LOWEST` and Windows
  EcoQoS to keep background CPU use low.
- `ClearFaceFilter` requires a face whose longer side reaches `min_face_ratio`
  of the inference view's long edge (see below for strips). Faces with `score >= 0.90`
  (`FACE_SIZE_GRACE_SCORE`) receive a 20% size allowance (`SIZE_GRACE = 0.8`).
- With `solo_only` enabled, two or more distinct high-confidence faces after IoU
  deduplication cause rejection.
- One `YuNet` detector is built per run (cached once per model path and inference device in Desktop
  Studio) and never rebuilt per album. Per-album thresholds travel as a
  `FacePolicy` on `ScreeningContext.face_policy` into each
  `FaceAnalyzer::analyze_rgb` call, so one image can pass one album's solo gate
  and fail another's; direct `ClearFaceFilter` calls without a policy use its
  stored defaults.

### Long vertical photos

When an oriented image is at least three times as tall as it is wide, shrinking
the whole image can erase a face near the bottom. In Faces only mode the
detector scans overlapping, full-width views, normally two image widths tall.
It measures minimum face size against that local span, not the whole strip.
For extreme strips it enlarges the views to cover every row with at most 16
views; each uses the usual bounded inference and fallback passes. It maps all
boxes back into the full photo before counting distinct faces and scoring
composition. A failure in any view is not recorded as “no face.”

A known tall PID goes directly to the original after the usual GIF/aspect
checks. If the source dimensions are unknown but the preview is visibly tall,
check the original's shape and faces: the CDN may crop a strip. If a fetched
original turns out to be tall, use its pixels for face bounds and pHash, even
when the preview was square and passed. An opaque PID and a non-tall preview
that fails screening still give no reason to fetch an unseen original. The
configured aspect limits remain in force and existing records are not
reclassified. All photos mode still skips detection.

### Second pass

YuNet trains on WIDER FACE, where most faces are small, so it can miss close-ups
at full scale. The detector stops as soon as a face passes the gates.

1. **Check eligibility.** If the first inference finds no passing face, try the
   resize pass only when the preview's long edge exceeds `SECOND_PASS_DIM`
   (`512` px).
2. **Resize and map back.** Downscale with `resize_inter_area_u8`
   (`INTER_AREA`). Exact half-size RGB frames use a rounded 2×2 average.
   Fractional resizing accumulates one output row at a time. Multiply the 14 box
   and landmark elements by the inverse scale, leaving the score at index 14
   unchanged.
3. **Recheck size.** Apply the same preview-space size gate. Narrow eye-landmark
   spacing alone does not exclude side profiles or occluded faces.
4. **Try the fallback.** If neither pass succeeds, use a neutral-gray
   `FALLBACK_SQUARE_DIM` (`320×320`) canvas at `[0°, -90°, +90°]`
   (`FALLBACK_ANGLES_DEG`). Rotate boxes back to preview coordinates after each
   attempt.

IoU deduplication merges overlapping boxes within each inference at
`IOU_DEDUP_THRESHOLD = 0.3`. The passes never contribute overlapping sets of
accepted faces.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `min_face_ratio` | `0.05` | Minimum face size relative to the inference view (the local two-width span on long vertical photos). |
| `face_confidence_threshold` | `0.80` | Confidence a face needs to pass the gate. |
| `multi_face_confidence_threshold` | `0.85` | Confidence a face needs to count toward the solo filter. |
| `solo_only` | `true` | Reject photos with two or more distinct high-confidence faces. |
| `SECOND_PASS_DIM` | `512` | Preview long edge above which a second inference runs. |

**Where it lives.**

- [`yunet.rs`](../../crates/w2g-media/src/yunet.rs) — YuNet ONNX model SHA-256
  verification, callback-injected download (`ensure_yunet_model_with`),
  `YunetDetector`, `OrtYunetDetector` (`ort` WebGPU/CPU, or legacy DirectML), and NMS decoding.
- [`face_filter.rs`](../../crates/w2g-media/src/face_filter.rs) —
  `ClearFaceFilter`, the per-analysis `FacePolicy`, face-size and monochrome
  gates, and second pass.
- [`decode.rs`](../../crates/w2g-media/src/decode.rs),
  [`jpeg_segments.rs`](../../crates/w2g-media/src/jpeg_segments.rs), and
  [`image_ops.rs`](../../crates/w2g-media/src/image_ops.rs) — orientation-aware
  RGB decoding (`decode_rgb8`), JPEG segment walking, and
  `resize_inter_area_u8`.
- [`screen.rs`](../../crates/w2g-sync/src/screen.rs) and
  [`screen/candidate.rs`](../../crates/w2g-sync/src/screen/candidate.rs) —
  verdict-to-`ScreenOutcome` mapping, per-candidate screening, and reservation
  hand-off.
- [`cpu.rs`](../../crates/w2g-sync/src/cpu.rs) — `CpuLimiter` and worker thread
  priority lowering.
- [`parser.rs`](../../crates/w2g-weibo/src/parser.rs) — `pic_ids` expansion.

## Visual deduplication via pHash

**Decision.** Hash every photo with a 64-bit pHash and deduplicate inside an
album through a two-tier threshold, arbitrating every collision by image quality
first and UID config rank second.

**Context.** One photo reaches an album through several accounts, or repeatedly
within the same account at different crop or JPEG compression levels. The album
must keep the highest-quality copy (preferring Live Photos, higher resolution,
and larger still payload bytes) and fall back to the album's UID config order
and earliest post time to break quality ties.

### Hash and collision

- Compute the hash with a 2D DCT on a 32x32 downscaled grayscale image,
  thresholding the 64 low-frequency coefficients against their median.
- `find_duplicates` returns every stored album hash the candidate collided with,
  closest first. `reserve` and `claim` return a `Reservation` carrying
  `duplicate` and `matched_hashes`.
- Persist the hash as `photos.phash` (16-hex text, uploaded-only index), loaded
  on demand via `get_album_phashes` into a bounded 32-album LRU cache of
  `AlbumHashIndex` instances seeded with `(phash, pid, uid)`.
- A stored hash owned solely by the candidate's own UID collides only within
  `[phash].same_uid_threshold`, while a hash owned by another UID (or shared by
  multiple UIDs) collides within `[phash].cross_uid_threshold`. The narrow tier
  keeps the account's own burst frames distinct, and the wide tier sits above
  the re-encode noise of a repost.
- `[phash].same_uid_overrides` groups UIDs by the same-UID threshold they use
  (for example `6 = ["1234567890"]`), replacing `[phash].same_uid_threshold` for
  those UIDs within `0..=[phash].cross_uid_threshold`; the validated settings
  flatten the groups back into a per-UID map.
- The 9-way pigeonhole index checks each candidate's Hamming distance against
  the cross-UID threshold before tracking distinct hashes or looking up owners.
  This is safe because every same-UID threshold is at most that limit.
- A hash with an unnamed owner uses the cross-UID threshold. A matching hash
  appears only once even when several chunks match.
- The hash has no fixed popcount because the pHash functions threshold the 64
  DCT coefficients against their median (the mean of the two middle values).
  Ties on the middle coefficients lower the bit count below 32, and Hamming
  distances can be odd.

### Reservation

- Screening runs inside the download worker pool, so `AlbumHashIndex::reserve`
  does the duplicate lookup and the hash reservation under one mutex. That
  closes the check-then-register window that would let two identical photos in
  one batch both upload.
- `Reservation` carries the claim to the commit, and `Reservation::commit` locks
  it in once the item is in Google Photos.
- Dropping an uncommitted `Reservation` (on rejection, failed download or
  upload, failed commit, discarded prefetched batch, or panic) releases the hash
  back from the index so the next run retries the photo.
- A reservation that lost the duplicate check is inert (`owns = false`), and its
  `commit` and `Drop` are no-ops, so a loser's failure path never drops the
  owner's hash.

### Quality-first replacement

- `quality.rs` ranks colliding copies strictly in this order:
  1. Embedded Live Photo (`live_embedded == true`) beats any still image.
  2. Total pixel count (`width * height`) wins when it exceeds every survivor by
     more than `QUALITY_MARGIN_PCT`; missing dimensions skip this gate rather
     than losing blindly.
  3. Comparable still payload bytes (`final_bytes - live_bytes` when all
     survivors are Live Photos with known `live_bytes`, otherwise `final_bytes`)
     win when larger by more than `5%`; missing byte counts skip this gate.
  4. Tie-breakers inside the `5%` envelope: album UID config rank (lower index
     first) > earliest `posted_ts` (post publication time, not offset photo
     timestamp) > earliest `pic_idx` > exact byte count > exact pixel count >
     `pid` > `uid`.
- Both cross-UID and same-UID collisions run through this arbitration. After a
  matched `mw1024` preview with exact `parse_sina_pid_dimensions`,
  `is_guaranteed_losing_duplicate` checks committed `AlbumHashIndex` and
  `state.sqlite3` rows read-only.
- If every colliding key is committed and either an existing copy is an embedded
  Live Photo while the candidate is still, or committed pixels beat the
  candidate beyond `QUALITY_MARGIN_PCT` (`5%`), screening returns
  `ScreenOutcome::Duplicate` and skips `/large` and `.mov` downloads. The pixel
  comparison uses only committed Live Photo copies when the candidate itself
  carries a live URL (the live-tier filter).
- Otherwise `process_candidate` carries colliding `deferred_matches` hashes
  forward after `/large` download and Live Photo muxing to arbitrate against
  committed `state.sqlite3` rows via `resolve_displaced_photos` (requiring a win
  over every colliding copy).
- When a winner beats all colliding rows but at least one lacks `dedup_key`,
  `resolve_displaced_photos` reports `missing_dedup_key = true` and leaves the
  candidate `ScreenOutcome::Failed` (`pending` retry) instead of terminal
  `duplicate`.
- `process_candidate` checks `PhotosStore::find_same_album_pid_verdict` to
  short-circuit already-resolved `pid`s in the same album; colliding streaming
  candidates carry `deferred_matches` to `arbitrate_and_push_colliding`, where
  `resolve_displaced_photos` arbitrates via `select_best_copy`
  (`dedup/arbitrate.rs`) under `album_prepare_lock` and claims with
  `replaceable_keys` before `ReadyPool` admission.
- Before pHash reservation and upload, `finalize_screened_original` (and
  `commit_batch` before attach) checks
  `PhotosStore::trashed_notes_for_dedup_keys` against the dedup index: when the
  candidate's SHA-1 `dedup_key` is already `trashed` with no active `uploaded`
  copy, it short-circuits to `ScreenOutcome::Trashed` carrying the existing
  trash note instead of re-uploading or triggering `HTTP 404` on a trashed
  Google Photos key.
- Collisions against an in-flight batch's reservations wait on
  `AlbumHashIndex::wait_until_settled` (excluding same-batch reservation keys
  during intra-batch arbitration) until the earlier batch persists to
  `state.sqlite3` and commits (or releases on failure/abort). Coalesced
  multi-UID `AlbumRunState` batches keep sibling UIDs inside one batch so
  cross-UID reposts resolve in RAM before upload.

### Replacement at commit time

- `commit_batch` runs displacement after `record_album_batch_sync` commits the
  winners and before settling its in-memory pHash reservations (see
  [batch commit order](./uploading-and-albums.md#batch-commit-and-in-memory-media)).
  `retire_displaced_items` calls `photos::mark_replaced_batch` (status-guarded
  on `uploaded`) to mark every losing row `duplicate` with `last_error` prefixed
  by `DISPLACED_TRASH_PENDING_PREFIX` (`trash-pending:`) when a `dedup_key`
  exists, deleting any stale cover pick pointing to the retired photo while
  keeping `uploaded_at` intact.
- The winner uploads before anything is trashed. Each displaced row becomes
  `duplicate` and leaves `AlbumHashIndex` before remote cleanup. Live sync
  automatically retires eligible replaced copies only when the resolved run
  plan permits Trash and the destination and ownership checks pass. This
  applies to ordinary, scheduled, and Watch-triggered replacements,
  independently of screening mode, without enabling scheduled maintenance.
  Dry runs leave Google Photos unchanged. Remote retirement waits for upload,
  attach and reconciliation workers to finish, then rechecks the exact scope,
  durable receipts and current library references.
- `trash_displaced_targets` strips `trash-pending:` only after successful remote
  Trash or when another active `uploaded` row still owns the key and must be
  kept. A pending upload sharing that dedup key or media key defers Trash
  without settling the receipt until upload reconciliation or attachment resolves.
  If cleanup fails, stops, or cannot verify scope, the original stays in Google
  Photos and the job stays pending for a later eligible sync.
  Targeted Watch drains skip startup retries. Legacy preference values no
  longer suppress this behavior.

### Byte-identical pairs

- Google Photos deduplicates identical bytes to one item, so the new upload and
  a displaced item can share a dedup key. Trashing that key removes the only
  copy, and re-uploading identical bytes after deletion still returns the same
  item.
- When a winner shares a displaced copy's `media_key`, `replace_identical_items`
  mutates the image container and
  [checkpoints the new payload hash](./uploading-and-albums.md#upload-failures)
  before re-upload. Only a distinct, attached replacement permits retirement of
  the old copy.
- `mutate_image_for_fresh_upload` inserts a JPEG COM segment carrying `w2g`
  right after SOI for JPEGs (`mutate_jpeg_for_fresh_upload`) or an ancillary PNG
  `tEXt` chunk right before `IEND` for PNGs. Every decoder skips these inert
  markers cleanly.
- The fresh `UploadItem` carries the winner's post time directly in `timestamp`,
  so the new item lands on the date of the winning post.
- Every displaced row is marked terminal `duplicate` first, and only then are
  non-matching old remote items trashed. Both `media_key` and `dedup_key` are
  checked so a re-upload that resolved back to any existing displaced item
  leaves it untrashed.
- The commit's key maps are updated in place so captions and favorites target
  the fresh item instead of the trashed one.
- A failed re-upload resets the in-flight `PhotoRecord` back to `pending` via
  `mark_winner_failed` (plus the plan-time pending reset) and unregisters it
  from `AlbumHashIndex`, leaving existing items untouched.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `[phash].same_uid_threshold` | `2` | Collision distance against a hash owned by the candidate's own UID. |
| `[phash].cross_uid_threshold` | `6` | Collision distance against a hash owned by another UID of the album. |
| `[phash].same_uid_overrides` | `{}` | Maps a same-UID threshold to the UIDs using it instead of `[phash].same_uid_threshold`. |
| `QUALITY_MARGIN_PCT` | `5` | Minimum percentage lead (`5%`) in pixels or comparable bytes required to win cleanly over an equal tier before falling through to rank/date tie-breakers. |

**Where it lives.**

- [`decode.rs`](../../crates/w2g-media/src/decode.rs) and
  [`phash.rs`](../../crates/w2g-media/src/phash.rs) — orientation-aware
  `decode_rgb8` and 64-bit DCT hash (`compute_phash_from_bytes`,
  `compute_phash_from_rgb`, `compute_phash_from_gray`).
- [`phash_index.rs`](../../crates/w2g-media/src/phash_index.rs) — 9-way
  Pigeonhole `AlbumHashIndex`, settlement wait, and `Reservation`.
- [`quality.rs`](../../crates/w2g-media/src/quality.rs) — quality-first
  comparator (`PhotoQuality`, `select_best_copy`).
- [`dedup/arbitrate.rs`](../../crates/w2g-sync/src/dedup/arbitrate.rs) —
  cross-batch and intra-batch collision arbitration
  (`resolve_displaced_photos`).
- [`dedup/retire.rs`](../../crates/w2g-sync/src/dedup/retire.rs) —
  byte-identical re-upload (`replace_identical_items`), retirement
  (`retire_displaced_items`), and remote displaced-item trashing.
- [`screen/candidate.rs`](../../crates/w2g-sync/src/screen/candidate.rs) —
  post-`/large` quality arbitration hand-off.
- [`commit/batch.rs`](../../crates/w2g-sync/src/commit/batch.rs) — commit order.
- [`phash.rs`](../../crates/w2g-db/src/albums/phash.rs) — `get_album_phashes`
  and `find_uploaded_photos_by_phashes`.
- [`exif_mutate.rs`](../../crates/w2g-media/src/exif_mutate.rs) —
  `mutate_image_for_fresh_upload` and `mutate_jpeg_for_fresh_upload`.

## Photographic aspect ratio filtering

**Decision.** Reject non-photographic images before the full `/large` download
and the YuNet inference.

**Context.** A portrait collection may not need screenshot strips, infographics
or banners. An archive may deliberately keep them. Aspect ratio is only a filter
on shape, not a judgment about the value of the content.

**Rules.**

- The default list holds one ratio per shape: `1:1`, `2:3`, `3:4`, `4:5`, `5:7`,
  `9:16`. Square and widescreen formats are accepted.
- Each ratio always accepts its reciprocal automatically, so `3:2` matches `2:3`
  and `16:9` matches `9:16`.
- Phone-screenshot strips (`20:9`, tall banners) and other non-photographic
  ratios are rejected unless added to `aspect_ratios`.
- `get_image_dimensions_from_bytes` reads PNG, JPEG, GIF, and WebP dimensions
  from the image header without full decoding, falling back to `image` crate
  decoding only when header parsing fails.
- `jpeg_segments` walks the JPEG header for dimension and EXIF APP1 lookup. The
  [Motion Photo muxer](media-formats.md#live-photo-muxing) separately validates
  the complete container before appending a trailer.
- Each caller applies its own bounds check on each segment. The walker skips
  fill bytes (`FF FF`), handles standalone markers (`TEM`, `RST0`..`RST7`), and
  yields empty-payload segments (`length == 2`).
- A rejected image gets `ScreenOutcome::InvalidRatio` and increments
  `stats.invalid_ratio`. The status persists into `photos` as `'invalid_ratio'`,
  which prevents a re-screen without marking the parent post as failed.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `enable_aspect_ratio_filter` | `true` | Enable or disable aspect-ratio filtering globally. |
| `aspect_ratios` | `1:1`, `2:3`, `3:4`, `4:5`, `5:7`, `9:16` | Accepted ratios (reciprocals are always allowed automatically). |
| `ASPECT_RATIO_TOLERANCE` | `0.03` | Relative tolerance of the match, so adjacent standard ratios never overlap. |

**Where it lives.**

- [`aspect_ratio.rs`](../../crates/w2g-media/src/aspect_ratio.rs) — ratio list,
  tolerance, and header dimension parser.
- [`jpeg_segments.rs`](../../crates/w2g-media/src/jpeg_segments.rs) — shared
  JPEG segment walker (`jpeg_segments`), re-exported by
  [`media_magic.rs`](../../crates/w2g-media/src/media_magic.rs).

## GIF filtering

**Decision.** Reject animated and static GIF media before the full-resolution
`/large` download and the YuNet inference.

**Context.** A GIF is never a still photo worth uploading, and the CDN serves
some of them behind a `.jpg` extension.

**Rules.**

- `is_gif_url` inspects the `.gif` extension immediately and `is_sina_gif_pid`
  detects 32/34-character `g2`/`g3`/`g6` GIF PIDs (often served under `.jpg`),
  bypassing network I/O unconditionally.
- `fetch_preview_checked` (`PreviewFetch::Gif`) aborts preview streams on the
  response headers (`Content-Type: image/gif`) or opening chunk
  (`GIF87a`/`GIF89a`) without falling back to `/large`, and `is_gif_bytes`
  checks `GIF87a` and `GIF89a` headers on the preview buffer and on any `/large`
  original, releasing any pHash reservation if `/large` is a GIF.
- A rejected image gets `ScreenOutcome::Gif` and increments `stats.gif`. The
  status persists into `photos` as `'gif'`, which prevents a re-screen without
  failing the parent post.

**Where it lives.** [`gif_filter.rs`](../../crates/w2g-media/src/gif_filter.rs)
— the URL check, the magic-byte check, and `GifFilter`.
