# Sina CDN image sizes

[Documentation](../README.md#reference) · [URL format](#request-shape) ·
[Image sizes](#size-prefixes) · [Source files](#where-the-sizes-are-set)

Use the size prefix to tell a grid thumbnail from a screening preview or the
original download. See
[Sina CDN ingestion](../design/operations.md#sina-cdn-ingestion) for referer,
shard, GIF and clip pacing rules.

## Request shape

Image rows in `photos` store `(pid, ext)`.
[`sina_url(pid, ext, size)`](../../crates/w2g-core/src/sina_cdn.rs) rebuilds
each URL using this pattern.

```text
https://wx1.sinaimg.cn/<size>/<pid><ext>
```

- **Extension.** Add a leading dot if missing and use `.jpg` when `ext` is
  empty.
- **Clips.** Companion clips keep their full `live_video_url`.
- **Hosts.** `is_weibo_media_url` accepts HTTP and HTTPS on `video.weibo.com`,
  `sinaimg.cn` and `*.sinaimg.cn` without regard to case.
- **Shards.** Hosts outside `(wx|tvax|ww)[1-4].sinaimg.cn`, including `tva*` and
  `us.*`, pass the guard without shard folding.
- **Local checks.** `is_sina_gif_pid` handles 32/34-character `g2`, `g3` and
  `g6` GIF PIDs. `parse_sina_pid_dimensions` reads `j2`, `j3` and `j6`
  dimensions.

## Size prefixes

### Sizes requested by the app

| Prefix | Shape | Use |
| :--- | :--- | :--- |
| `thumb300` | 300 × 300 square | **Albums** cover tiles |
| `orj360` | Can be cropped | Last fallback in the **Photos** gallery, never a full-frame Loupe preview |
| `mw690` | Proportional | Smaller full-frame fallback for **Photos** and **Photo Loupe** |
| `mw1024` | Proportional, up to 1024 px wide | Screening preview (`preview_url`), **Photos** gallery and **Photo Loupe** still preview |
| `large` | Untouched original | Download, fallback screening (`large_url`), `pic_ids` expansion fallback and explicitly opened GIF animation |

[Photos gallery previews](../design/studio-photo-wall.md) center-crop extreme
panoramas only in the gallery. Portrait previews are fitted without further
cropping; the Loupe retains the full frame.
Gallery decoding limits retained pixels; GIF animation has separate limits and
is requested only for the opened photo with motion enabled.

Older short JPEG identifiers may have used extensionless Sina URLs. If every
shard for the first canonical Studio rendition reports HTTP 404 or 410, a
recognized old identifier gets one proportional `ss1.sinaimg.cn/bmiddle/<pid>&690`
preview attempt. No legacy attempt is made after a failed connection, denied
access, throttling or a service failure. The same preview byte and decoding
limits apply, and there is no original-image fallback. The photo ID and stored
extension stay unchanged. The original source host is not retained in the
database, so recovery is best effort and cannot guarantee obsolete or deleted
media are still available.

### Other incoming prefixes

`WEIBO_SIZE_RE` recognizes the following forms. The pipeline rewrites incoming
size segments before requesting a thumbnail, preview or original.

| Prefix | Shape | Notes |
| :--- | :--- | :--- |
| `square` | 80 × 80 | Center crop |
| `thumb<N>` | N × N square | Square thumbnail. Matches `/thumb\d+/`, so any `thumb<N>` (for example `thumb150`, `thumb180`) is rewritten. |
| `thumbnail` | Up to 120 px | Special crop with no guarantee of a square |
| `small` | About 200 px on the long edge | Proportional. The app never requests `/small/`. |
| `bmiddle` | About 440 px wide | Proportional with no height cap |
| `mw<N>` | Up to N px wide | Proportional. Matches `/mw\d+/`. |
| `orj<N>` | Up to N px wide | Re-encoded JPEG. Matches `/orj\d+/`. |
| `oslarge` | About 690 px wide | Proportional. Matches `/oslarge/`. |

When `largest` is absent, [`parser.rs`](../../crates/w2g-weibo/src/parser.rs)
selects `mw2000` from `pic_infos` before
[`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs)
rewrites the first slash-delimited size segment.

`render_square_jpeg_cover` in
[`decode.rs`](../../crates/w2g-media/src/decode.rs) applies EXIF orientation,
center-crops, and resizes any decoded image to a square JPEG.

## Where the sizes are set

| Setting | Value | Defined in | What it sets |
| :--- | :--- | :--- | :--- |
| `ThumbSize::dir` | `small` → `thumb300`, `grid` → `orj360`, `medium` → `mw690`, `preview` → `mw1024` | [`sina_cdn.rs`](../../crates/w2g-core/src/net/sina_cdn.rs) | Studio thumbnail resolver in [`thumbnails.rs`](../../crates/w2g-studio-core/src/thumbnails.rs) and [`dashboard_cache.rs`](../../crates/w2g-desktop/src/dashboard_cache.rs). |
| `preview_url` | `mw1024` | [`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs) | In-memory preview URL on `Candidate` ([`models.rs`](../../crates/w2g-sync/src/models.rs)). |
| `large_url` | `large` | [`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs) | Downloaded original URL on `Candidate` ([`models.rs`](../../crates/w2g-sync/src/models.rs)), with `pic_ids` fallback in [`parser.rs`](../../crates/w2g-weibo/src/parser.rs). |
