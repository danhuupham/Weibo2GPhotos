# Metadata, covers, and album order

[Documentation](../README.md#design-decisions) · [Scoring](#the-photo-score) ·
[Cover list](#the-cover-list) · [Review](#the-cover-review) ·
[Sort order](#album-sort-order) ·
[Captions and favorites](#captions-and-favorites)

Follow a photo from its score to the cover shortlist, then see how Studio
applies the selection and how Google Photos receives captions, favorites and
album order.

## The photo score

**Decision.** Score every photo for how well it works as an album cover.

**Context.** The score ranks photos by face size and crop retention only, so it
ignores blur, lighting, pose, and background.

### Score components

`photo_scorer::compute_photo_score` evaluates the 1:1 center crop for both
portrait and landscape albums. The components contribute equally to a score from
`0.0` to `100.0`.

| Component | What it measures | Scoring examples |
| :--- | :--- | :--- |
| Face size | Visible face area as a share of the frame | Below `0.2%` earns `0`. From `30%` through `75%` earns `50`. |
| Square crop retention | Share of the face inside the crop | An unclipped face earns `50`. A face cut in half earns about `12`. |

- **Close-ups.** Above `75%` of the frame, face size points decrease linearly to
  `44.0` at `95%` and `42.5` at `100%`.
- **Crop edges.** Up to `15%` of the face box height can extend past the top
  edge for hair and forehead. Only clipped area reduces retention.
- **Other features.** Position, hair across the eyes, head pose and YuNet
  confidence carry no penalty.

### Scoring and storage

- `face_filter` usually scores the `mw1024` preview. For a match, Stage 2
  rescores the normalized box at `/large` dimensions.
- If the preview is skipped, unavailable or undecodable, Stage 2 runs YuNet on
  `/large`. [Long vertical photos](screening-and-deduplication.md#long-vertical-photos)
  identified in Faces only mode are screened and hashed from the original rather
  than reusing a potentially cropped preview. Their face bounds still refer to
  the complete image.
- A long edge under `960` px or a non-flat monochrome frame gives
  `photo_score = 0.0`. Monochrome frames meet both thresholds of pixel standard
  deviation above `10.0` and mean HSV saturation below `20.0`.
- Zero-score photos can still pass screening and sort behind scored photos.
- Each uploaded photo keeps its score in `photos.photo_score`. Favorites use the
  same value with `favorite_min_score`.

### Face bounds and gallery previews

Screening saves the highest-confidence face after deduplication, even for photos
rejected by the solo filter. The `photos` columns `face_x`, `face_y`, `face_w`
and `face_h` store the left edge, top edge, width and height as fractions of the
full frame. Requeueing a photo clears all four values.

The [Photos gallery](studio-photo-wall.md) fills tiles from 3:10 to 2:1 with
centered thumbnails. The CDN may already have cropped a tall image to its top
portion. Loupe requests a proportional preview and scrolls long photos.
Neither uses face bounds to crop. Browsing does not run face detection or backfill
missing coordinates, and does not change the database or screening results.
Cover scoring, the Cover Sheet and square JPEG covers still use center crops.

**Where it lives.**

- [`photo_scorer.rs`](../../crates/w2g-media/src/photo_scorer.rs) — computes
  `photo_score`.
- [`face_filter.rs`](../../crates/w2g-media/src/face_filter.rs) — enforces the
  resolution and monochrome gates and calls `compute_photo_score`.
- [`gallery.rs`](../../crates/w2g-studio-photos/src/view/gallery.rs) and
  [`loupe.rs`](../../crates/w2g-studio-photos/src/view/loupe.rs) fit the full photo
  inside their respective viewports.
- [`metadata.rs`](../../crates/w2g-db/src/metadata.rs) — ranks album favorites
  by `photo_score`.

## The cover list

**Decision.** Store the chosen cover of every Google Photos album target in the
`album_covers` table of `state.sqlite3`, and apply it explicitly.

**Context.** A chosen cover has to be applied explicitly. The web interface
offers "Use as album cover" only for a photo inside its album, and only for the
web photo id of that photo.

### Cover picks and remapping

- `album_covers` is keyed by `(album_num, start_year)`: `i32::MIN` names the
  primary Google Photos album and any other value names the start year of a year
  shard. Each row records `uid`, `pid`, `media_key`, `dedup_key`, `picked_at`,
  `updated_at`, the applied cover/album ids and time, and `last_error`.
- The media key is the upload identifier stored in the state database. While
  file names also identify photos, the media key resolves the database row
  directly.
- Picking a cover writes the row atomically through
  `AlbumsStore::set_cover_pick`, which resolves the photo's target (primary or
  shard), removes a pick of the same photo at another target of the album, and
  clears the applied state.
- Splitting or rebalancing an album remaps its rows onto the new shards in the
  same write transaction: stale picks are deleted, moved picks are relocated,
  and two picks landing on one target keep the newest.
- Inserting a brand-new shard does not remap existing picks, because the photos
  physically remain in the primary Google Photos album until the split pass
  moves them. `check_consistency` may report the year mismatch until a
  rebalance, which is accepted.
- `weibo2gphotos set-covers` reads the picks from `state.sqlite3` at run time
  and never writes a cover list back.

### The two ids of a photo

- The **media key** comes from upload for the mobile API and lives in
  `state.sqlite3`. The **web photo id** identifies photo URLs, library state,
  and album covers.
- Both ids open the same photo in the web interface, and neither can be derived
  from the other, so a database media key never matches a library cover id.
- The web endpoint to set an album cover requires the web photo id, so a cover
  run resolves every target photo to that id first.
- A third identifier tracks the file bytes: the **deduplication key**, derived
  from the SHA-1 digest computed after final image processing. Both the library
  state and album items carry it to match a database row to a library item.

### Applying a cover

- In GPUI Studio, **All albums** is the default Cover apply scope. It applies
  saved cover choices across all albums with saved Google Photos destinations,
  not just the album currently displayed. Choose **Current album** to apply
  picks for the exact saved logical album and its own persisted shards. A
  different album's shard with the same title is never selected by the typed
  planner. Missing saved bindings block the current-album pass. Either scope
  rejects a selected destination shared with another saved slot before any
  remote requests. The scope choice stays in effect during the session. Both
  scopes require an explicit Apply review; **Force re-apply** is off by
  default. The public CLI keeps its existing title-filter semantics.
- `w2g_gphotos::collections::find_album_item` queries `PhotosGetCollection` with
  `GP_AUTH_DATA`, returning each photo's item id, thumbnail URL, and
  deduplication key across paginated responses (capped at 200 pages by
  `collections::DEFAULT_MAX_PAGES`), stopping once the target photo appears.
- The target photo is matched by its `dedup_key` from `state.sqlite3`, avoiding
  guesses about capture time or display time zone.
- The same response reports the album's current cover id (`arr[3][40]`),
  avoiding a separate library-state sync before checking.
- `w2g_gphotos::collections::set_album_cover` applies the cover via
  `PhotosSetCollectionCover`
  (`[album_id, null, thumb_url, [[photo_id], dedup_key]]`).
- When that endpoint returns an empty or busy failure
  (`RpcError::CoverNotAccepted`), the call retries with 15 s and 30 s cool-downs
  (three attempts total) before failing the album.
- Because the backend takes a moment to persist a new cover, a cover-only
  first-page read polls `PhotosGetCollection` (2 attempts, 2 s apart) until the
  applied cover matches or retries run out.
- Albums whose current cover already matches the target photo id are skipped
  without an update call.
- A pick already marked applied for the target album (and carrying no
  `last_error`) is skipped with no RPC at all; `set-covers --force` or the
  Desktop **Force re-apply** toggle overrides the skip. Manual cover changes
  made inside Google Photos are invisible to this skip until a force run or a
  re-pick.
- Any cover entry whose album has no matching uploaded photo in `state.sqlite3`,
  lacks `dedup_key`, or cannot be resolved via `PhotosGetCollection` counts as a
  failure so the exit code reflects unapplied entries. A pick without a usable
  `dedup_key` fails at plan time without scanning the album, because a database
  media key can never match an album item id.
- Pending covers apply on up to 4 workers; outcomes are buffered and the CAS
  marker writes flush on the caller thread after the pool, so already-completed
  stamps survive a stop or auth abort. Scan and set-cover backoff honour the
  stop event between pages and retries; a sibling worker's auth/abort halt is
  observed between covers, not mid-RPC.
- Per-album RPC errors are logged and skipped so remaining albums finish while
  failing the overall pass exit status.

### Applied markers

- A successful apply records `applied_cover_id`, `applied_album_id`, and
  `applied_at` on the pick row and clears `last_error`; a failure stores
  `last_error`.
- Both outcomes are compare-and-set against the snapshot the run planned from. A
  row that changed or was remapped meanwhile is left alone and the target is
  reported as failed instead of stamping the new row.
- An apply therefore re-fails safe on a stale row, and `check_consistency`
  reports the stale pick; no extra revalidation runs beyond that CAS.

**Where it lives.**

- [`collections.rs`](../../crates/w2g-gphotos/src/collections.rs) —
  `find_album_item`, `read_album_page`, and `set_album_cover` over
  `PhotosGetCollection` and `PhotosSetCollectionCover`.
- [`set_covers.rs`](../../crates/w2g-sync/src/maint/set_covers.rs) and
  [`covers.rs`](../../crates/weibo2gphotos/src/cli/covers.rs) — headless
  cover-apply pass and CLI wrapper (`cmd_set_covers`).
- [`album_covers.rs`](../../crates/w2g-db/src/album_covers.rs) and
  [`bindings.rs`](../../crates/w2g-db/src/albums/bindings.rs) — own the
  `album_covers` table, target resolution, remapping, and the applied markers.

## The cover review

**Decision.** Choose a cover for each Google Photos album target from its
highest-ranked photos in Desktop Studio (**Albums** → **Library** → **Cover**)
and apply the pick from `state.sqlite3`.

**Context.** The photo score measures face size and how much of the face
survives the square crop. It cannot judge a pose, a blur, a background, or a
sticker, so the owner picks the cover visually in Desktop Studio.

### The roster and shortlist

- `PickerState::albums_blocking(focus)` reads `state.sqlite3` read-only. It
  returns one `PickerAlbum` per Google Photos target of every configured album:
  the primary entry plus one per year shard.
- `ReadOnlyDb::query_cover_targets` reads the configured targets and picks
  together. In the same snapshot it scans only the focused album's uploaded
  photos once, ranking the primary album and each year shard separately.
  Studio requests all eligible candidates for the focused album (zero limit)
  only in **Cover**. Selecting or refreshing an album in **Profile** reads
  the primary binding and cover receipt without ranking photos.
  The CLI and default [picker](../../crates/w2g-sync/src/maint/cover_picker.rs)
  still return up to 36 photos per target. Other albums have no candidate rows.
- The candidates of a target are its uploaded photos, ordered by highest photo
  score, then newest capture time, then `pid`. The main album excludes photos
  archived into shards; each shard holds only its own year range.
- A photo without a media key is left out, because a pick names its photo by
  that key.
- `total` counts targets and `picked` counts targets with a cover row, so an
  album with a pick but no shortlist still leaves `Needs cover` and counts in
  the progress meter.
- The
  [Cover Sheet](../../crates/w2g-studio-albums/src/cover/actions.rs)
  prioritizes the saved cover and visible page, then preloads up to four
  thumbnails from the next page. At most four loads run concurrently. The
  sheet reuses pending and cached thumbnails only when the photo ID and
  normalized CDN extension match. It releases replaced GPU images.

### Cover Sheet page

- [`cover_picker.rs`](../../crates/w2g-sync/src/maint/cover_picker.rs) loads
  cover candidates and saves local picks for Studio and the CLI.
- A split album shows one chip per Google Photos album (`Main`, then each year
  range) above the grid.
- Desktop Studio paginates all ranked photos as square tiles. It shows the
  pager only for multiple pages and resets to page 1 on an album or slot
  change. A saved cover stays visible even when it is no longer eligible.
- Selecting a tile writes the pick to `state.sqlite3`. If the same Cover view
  is still active when the write succeeds, the sheet advances to the next
  unpicked chip, then to the next unpicked album below it in the roster.
  Switching tabs or reloading the sheet keeps the pick without moving the
  selection. A failed pick stays put.
- The Cover Sheet requests fresh cells when the workspace opens, the selection
  changes or the user refreshes. It reserves one row for target chips during the
  first read and keeps loaded candidates visible during refresh. It skips
  superseded requests.

### Making a pick

- In **Albums** → **Library** → **Cover**, inspect the thumbnails and click the
  chosen cover.
- In the **Photo Loupe**, **Set as cover** accepts uploaded photos with a cover
  target and a media key. Both Studio entry points save
  only if the photo still belongs to the album and year slot shown when it was
  loaded. If the destination changed, refresh or reopen the photo before picking
  again. Slots follow the
  [Weibo calendar year](uploading-and-albums.md#year-sharded-overflow-albums).
- A Loupe pick requests an automatic cover update only for the exact photo just
  saved and the Google Photos destination saved when the photo was opened. If
  the pick or binding changes before the job checks it, no request is sent. An
  unresolved or shared binding cannot be applied. Automatic updates match the
  approved photo key only; unlike explicit Apply, they never fall back to a
  collection photo ID. A Cover Sheet pick only updates the database and waits
  for **Apply…** and confirmation of **Apply to Google Photos**.
- The automatic job checks the saved pick and binding under the run and
  maintenance locks. If a direct database writer changes local state after that
  check, the already-approved request can still reach the original destination;
  it never switches to a different photo or destination. The job does not record
  a stale result against the new pick or binding.
- `weibo2gphotos photo set-cover --pid <PID> [--uid <UID>] [--json | --toon]`
  is the CLI form of the same pick: it resolves the photo in `state.sqlite3`
  (the UID is required only when the PID exists under several accounts), prints
  the album title and media key, and saves the local pick.
  Apply it with `set-covers --album <TITLE>`.
- A pick returns the resolved title and updated roster without re-ranking the
  source album. Studio keeps cells for unchanged targets and requests the next
  album directly, without refreshing library-wide statistics on each pick.

**Consequences.**

- A cover review runs over listed albums after discovery and uploads settle.

**Where it lives.**

- [`cover_picker.rs`](../../crates/w2g-sync/src/maint/cover_picker.rs) —
  DB-backed roster and pick.
- [`album_shards.rs`](../../crates/w2g-db/src/album_shards.rs) — resolves one
  uploaded photo to its cover album title (main album or year shard) and media
  key.
- [`cover/grid.rs`](../../crates/w2g-studio-albums/src/cover/grid.rs)
  and
  [`thumbnails.rs`](../../crates/w2g-studio-core/src/thumbnails.rs)
  — render **Albums** → **Library** → **Cover** and fetch Sina CDN thumbnails.
- [`queries/covers.rs`](../../crates/w2g-db/src/queries/covers.rs) — reads the
  roster and ranks photos for the picker and the individual queries in
  [`lookup.rs`](../../crates/w2g-db/src/photos/lookup.rs).
- [`library-ops`](../../.agents/skills/library-ops/SKILL.md) — covers the review
  and picker workflow.

## Album sort order

**Decision.** Set newly created albums to newest-first through the first-party
`PhotosReorderCollection` RPC using `GP_AUTH_DATA`. Keep the order of existing
albums unless the user explicitly runs the sort command.

**Context.** Google Photos creates albums in `"Recently added"` order by
default. Because catch-up runs upload older posts later, albums must be
explicitly ordered newest-first (`SortItemBy::TIMESTAMP`, descending) so recent
photos stay at the top.

**Rules.**

- [`album bind --create --apply`](../../crates/weibo2gphotos/src/cli/album_binding.rs)
  saves the verified ID, then sets **Newest first** on that new primary or year
  shard alone. A sort failure keeps the binding and reports a warning
  (`sort_warning` in JSON and TOON). Previews and binding an existing ID leave
  the order alone.
- `apply_newest_first_sort_order_slot` automatically sends
  `PhotosReorderCollection` (`AlbumSortOrder::NewestFirst`) and marks
  `albums.sort_synced` via `AlbumStore::mark_sorted` (`AlbumsStore::mark_sorted`
  in `w2g-db`) only when this upload creates an album. Adopting an existing
  album or replacing a stale ID does not reorder the destination. Any failure
  logs a warning and leaves `sort_synced` at `0` without failing the
  already-committed upload batch.
- `weibo2gphotos set-sort-order` reads any remaining albums the database still
  marks as unsorted, sends `PhotosReorderCollection`
  (`[album_id, null, 4, null, null, null, null, [2, true]]`) with
  `GP_AUTH_DATA`, and marks the exact primary or year shard as sorted. If its
  binding changes while Google Photos is responding, the command reports the
  logical album as failed and leaves the replacement eligible for the next run.
- A failed album keeps the marker at `0`, so the next `set-sort-order` pass
  tries it again. A named album (`--album`) is sorted whatever the marker says,
  so a lost order can be repaired without a new album.
- Saving a different remote album ID resets the marker without changing the
  album order. The explicit sort command can update it later.
- Missing or expired `GP_AUTH_DATA` fails the standalone `set-sort-order` pass
  without touching the database.

**Where it lives.**

- [`recovery.rs`](../../crates/w2g-gphotos/src/uploader/recovery.rs) — applies
  `NewestFirst` once when creating an album.
- [`set_sort_order.rs`](../../crates/w2g-sync/src/maint/set_sort_order.rs) and
  [`covers.rs`](../../crates/weibo2gphotos/src/cli/covers.rs) — headless
  sort-order pass and CLI wrapper (`cmd_set_sort_order`).
- [`collections.rs`](../../crates/w2g-gphotos/src/collections.rs) —
  `set_album_sort_orders` via `PhotosReorderCollection`.
- [`bindings.rs`](../../crates/w2g-db/src/albums/bindings.rs) — owns the
  `sort_synced` marker.

## Captions and favorites

**Policy.** Original metadata (`[metadata].mode = "preserve"`) skips inline
captions, later caption/favorite writes, and their startup repair, including
when the upload reuses an existing Google Photos item. Local source metadata
and pending repair state remain. Weibo metadata (`"curate"`, the default when
omitted) applies the behavior below. Scoped Weibo metadata runs normalize JPEG
time but defer new metadata until an eligible ownership-filtered startup. On a
full live run, a new attachment's Google media key is authoritative only after
upload. Captions therefore do not travel in the upload request. After
attachment, an item tracked only by the verified album receives its caption and
favorite in the same run. Shared keys wait for startup verification of all
owners. This costs one request for a non-empty caption on a fresh upload, not
an album read for each configured destination.

**Context.** The crawler knows more about a photo than its pixels. The post
text, the device, and the timestamp are indexed in `posts`, but without a
caption an album photo is searchable by nothing but its file name.

### Addressing an item and the caption

- Google Photos addresses single items by dedup key rather than media key.
  `dedup::sha1_bytes_to_dedup_key` derives it as the unpadded URL-safe Base64
  encoding of the raw 20-byte SHA-1 digest.
- Screening computes `CandidateResult.sha1` after EXIF normalization and Live
  Photo muxing. `UploadItem.hash_value` carries this digest; a byte-identical
  replacement recomputes it after mutation. `UploadItem::dedup_key` supplies the
  same key for the upload checkpoint and the final photo record.
- `caption_format::build_caption` puts post text first. The footer includes the
  source device,
  [Weibo post time](media-formats.md#exif-timestamps-and-the-display-time-zone)
  and `https://weibo.com/{uid}/{bid}` when available.
- Post text is truncated before appending the footer so long posts never drop
  the link. `build_captions_by_post` populates `""` only for posts with neither
  text nor footer fields, but the pending queue filters empty captions to
  `None`; they remain caption-pending until metadata preparation marks empty
  captions applied without an RPC.

### Applying the metadata

- Lower-level uploads can encode an explicitly supplied non-empty caption in
  Stage 2 (`COMMIT_UPLOAD` field `20`). Guarded live sync passes no inline
  caption; it uses the persisted post and the attached item's dedup and media
  keys for curation instead.
- `sync_run::run_sync` runs startup metadata repair (`sync_missing_metadata`
  with deferred backlog), performing bounded `backfill_dedup_keys` repair
  synchronously and handing pending captions and favorites
  (`StartupMetadataBacklog`) to `PostBatchWorker` to drain in
  `STARTUP_CAPTION_SLICE` slices between live batches (slice size:
  [Post-batch background work](./uploading-and-albums.md#post-batch-background-work)).
- Each startup backlog slice first verifies the destination album of its items,
  reusing the run's on-demand verification cache. Items whose album cannot be
  verified, or whose library item is also tracked by such an album, are skipped
  for the run and stay pending in `state.sqlite3`.

### Durability, repair, and favorites

- Caption RPCs use concurrent single-item `Client::set_caption` calls
  (`SET_CAPTION_URL`, serialized with active commits via `PriorityGate` in
  [`rpc/gate.rs`](../../crates/w2g-gphotos/src/rpc/gate.rs)) across up to
  `CAPTION_WORKERS` (`6`) workers in `CAPTION_SYNC_CHUNK` (`100`) chunks.
- Each call follows `RETRY_MUTATION`, where HTTP 400, 401, and 403 are fatal
  (`is_fatal_google_error`). An auth expiry failure sets a chunk-local abort
  flag, cancels queued work, settles in-flight sibling calls, flushes completed
  database outcomes, and returns immediately, while transient exhaustion marks
  only that photo failed for retry on the next run.
- Caption chunks in both live batch `apply_metadata_task` and
  `sync_missing_captions` flush `photos.caption_status` and
  `photos.caption_attempts` in one `state.sqlite3` write transaction per chunk
  via `mark_captions_applied` and `mark_captions_failed` while keeping caption
  text sourced from `posts`. Failed captions stay eligible for retry.
- `metadata.rs` defines caption eligibility uniformly: `uploaded`, non-null
  `dedup_key`, and `caption_status` other than `applied`.
- `apply_favorites` honors per-album `favorite_best_photos` and
  `favorite_min_score` overrides.
- `backfill_dedup_keys` reads library state via initial-sync cursor pagination.
  When no metadata work is pending, the check finishes locally without any API
  calls.
- Photos reaching `favorite_min_score` are only marked favorite, never unmarked,
  with `photos.is_favorite` recording completion. Batch paths (`PostBatchWorker`
  and `apply_metadata_entries`) and `apply_favorites` bundle qualifying photos
  into `Client::set_favorites` RPCs, chunked by `FAVORITE_BATCH_SIZE` and then
  re-chunked by `ALBUM_BATCH_SIZE` inside the client (both `500` today, so the
  effective RPC size is the smaller cap; see
  [Where limits and pacing are set](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set)).
- Before sending `set_favorites`, `favorite_photos` filters queued `(uid, pid)`
  pairs through `MetadataStore::filter_favoritable_photos`
  (`status == Uploaded && !is_favorite`) so photos concurrently trashed by
  `search-and-trash` or displaced by pHash dedup do not trigger HTTP 400 batch
  rejections. When an in-flight race still returns HTTP 400, `favorite_photos`
  re-filters and retries the clean batch once before falling back to single-item
  calls, suppressing warnings for photos already retired in `state.sqlite3`.
- Secondary `state.sqlite3` indexes in `w2g-db` serve the favorite, caption, and
  missing-dedup-key passes so startup repair avoids scanning every uploaded
  photo row.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `[favorites].best_photos` (`AlbumOverrides.favorite_best_photos`) | `true` | Marks qualifying high-scoring photos as favorite during `sync` (overridable per album in `state.sqlite3`). |
| `[favorites].min_score` (`AlbumOverrides.favorite_min_score`) | `75.0` | Minimum `photo_score` required to favorite a photo (overridable per album in `state.sqlite3`). |

**Where it lives.**

- [`sync_run.rs`](../../crates/w2g-sync/src/sync_run.rs) — runs startup
  `sync_missing_metadata` and passes `StartupMetadataBacklog` to
  `PostBatchWorker`.
- [`commit/metadata.rs`](../../crates/w2g-sync/src/commit/metadata.rs) and
  [`caption_format.rs`](../../crates/w2g-sync/src/commit/caption_format.rs) —
  builds caption text and batch metadata payloads (`MetadataEntry`, skipping DB
  post lookups and `report_missing_captions` checks when all captions are
  Stage-2-applied) plus the inline path.
- [`tasks.rs`](../../crates/w2g-gphotos/src/metadata/tasks.rs) — filters
  `caption_applied` entries and executes bundled batch caption/favorite tasks.
- [`captions.rs`](../../crates/w2g-gphotos/src/metadata/captions.rs) — applies
  captions concurrently and backfills dedup keys.
- [`favorites.rs`](../../crates/w2g-gphotos/src/metadata/favorites.rs) — applies
  favorites.
- [`metadata.rs`](../../crates/w2g-db/src/metadata.rs) — owns caption and
  favorite queries and state updates.
