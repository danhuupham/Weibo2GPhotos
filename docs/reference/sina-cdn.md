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
| `orj360` | Up to 360 px wide; tall photos may be cropped | Last resort for the **Photos** gallery only |
| `mw690` | Proportional, up to 690 px wide | **Photos** gallery; **Photo Loupe** when the native JPEG width fits, and fallback |
| `mw1024` | Proportional, up to 1024 px wide | Screening preview (`preview_url`), CLI photo preview; **Photo Loupe** for long photos, native widths over 690 and up to 1024 px, and fallback |
| `mw2000` | Proportional, up to 2000 px wide | **Photo Loupe** for other photos, including those with unknown dimensions |
| `large` | Untouched original | Download, fallback screening (`large_url`), `pic_ids` expansion fallback and explicitly opened GIF animation |

**Gallery and Loupe.** The [Photos gallery](../design/studio-photo-wall.md)
crops oriented `mw690` images locally from the top at a minimum 3:10 aspect
ratio, not a fixed pixel size. A Lanczos3 downscale targets the column width
in device pixels, allowing room for fullscreen. The Loupe never applies the
gallery crop. If the JPEG photo ID and recorded dimensions agree in the same
orientation and fit the decoder limits, the Loupe starts at `mw690` or
`mw1024` when the native width fits. Otherwise it requests
`mw1024` when the stored height exceeds twice the width, or `mw2000` for
ordinary photos. Selection and prefetch use the same rule. The smaller
native-width route rejects incompatible aspect ratios and insufficient
decoded detail, allowing a larger proportional preview to recover from a
rotation or poor rendition. If larger routes are missing or unusable, it
keeps the best proportional full frame with at least half the width and
height expected for its rendition's width cap. Tiny or cropped responses
are not substitutes.
Speculative oversized upgrades still defer until selection; access
denials and throttling stop immediately. Resizing the window or changing
DPI resamples retained pixels locally without another CDN request.

**Download limits.** Gallery thumbnails, CLI photo previews and speculative
Loupe requests allow 2 MiB per response. An explicitly opened Loupe still
allows 8 MiB. An oversized prefetch waits for selection rather than caching a
lower-resolution substitute. For missing, oversized or undecodable selected
previews, the Loupe tries `mw2000` → `mw1024` → `mw690`, starting at `mw1024`
for long photos. A missing or unusable native-width `mw690` route can try
`mw1024` and then `mw2000`; native-width `mw1024` can try `mw2000` then
`mw690`. A native-width response that exceeds its byte limit does not trigger
a larger width request. The gallery can fall back from `mw690` to `orj360`.
A valid response ends the chain. Access denials, throttling, connection errors and
service failures never trigger a different size. Only the opened GIF with
motion enabled requests animation: `large` then `mw1024` and `mw690` if the
previous candidate is missing, not animated, or beyond the decode limits.
The three routes share a 24 MiB body budget (12, 8 and 4 MiB respectively, plus
one oversize-detection byte per route), including interrupted shard reads.
Denials, transport and service failures stop this bounded sequence.

**Old JPEGs.** Some older libraries stored the literal width suffix `&690`
as part of a short Sina photo ID. For that exact ID format, the Photos gallery
and Loupe use one extensionless `https://ss12.sinaimg.cn/mw690/<id>&690`
request (2 MiB limit). They keep the stored PID for selection and lookup;
no database rewrite or general relaxation of path validation is needed.

For short JPEG IDs without a suffix, if every shard for the first canonical
Studio rendition reports HTTP 404 or 410, a
recognized old identifier gets one proportional `ss1.sinaimg.cn/bmiddle/<pid>&690`
preview attempt. No legacy attempt is made after a failed connection, denied
access, throttling or a service failure. This legacy request keeps the 2 MiB
limit and has no original-image fallback. The photo ID and stored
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
| `bmiddle` | About 440 px wide | Proportional. Not a general fallback. |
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
| `ThumbSize::dir` | `small` → `thumb300`, `grid` → `orj360`, `medium` → `mw690`, `preview` → `mw1024`, `loupe` → `mw2000` | [`sina_cdn.rs`](../../crates/w2g-core/src/net/sina_cdn.rs) | Studio thumbnail resolver in [`thumbnails.rs`](../../crates/w2g-studio-core/src/thumbnails.rs) and [`dashboard_cache.rs`](../../crates/w2g-desktop/src/dashboard_cache.rs). |
| `preview_url` | `mw1024` | [`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs) | In-memory preview URL on `Candidate` ([`models.rs`](../../crates/w2g-sync/src/models.rs)). |
| `large_url` | `large` | [`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs) | Downloaded original URL on `Candidate` ([`models.rs`](../../crates/w2g-sync/src/models.rs)), with `pic_ids` fallback in [`parser.rs`](../../crates/w2g-weibo/src/parser.rs). |
