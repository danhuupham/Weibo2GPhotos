# Discovery and the pending queue

[Documentation](../README.md#design-decisions) ·
[Resumption](#incremental-catch-up-and-discovery-resumption) ·
[Feed](#fast-feed-trigger-discovery-and-slow-reconciliation) ·
[Image wall](#desktop-image-wall-indexing) ·
[Queue](#index-first-discovery-and-the-durable-pending-queue) ·
[Prefetch](#the-prefetched-batch-pipeline)

Discovery saves a cursor and pending photos together. The scheduler can then
process the newest pending photos across albums, even after an interrupted
crawl.

## Incremental catch-up and discovery resumption

**Decision.** Resume a partial account from its saved wall cursor. For a
completed account, scan recent posts until the known-post streak reaches
`WALL_KNOWN_STREAK_LIMIT` (`3`).

**Context.** Walking a large account can take hours. Saving each completed page
lets a later run pick up where the previous run stopped.

### Resume and incremental catch-up

The `users.discovery_completed` flag and `users.discovery_cursor` column
determine where a run begins and when it stops.

| Account state | Start | How the walk proceeds |
| :--- | :--- | :--- |
| Initial backfill | Saved cursor or page 1 | Skip known post IDs and continue to the end of the wall. |
| Indexed history (`discovery_completed = true`) | Saved catch-up cursor or page 1 | Stop at the consecutive known-post limit. Count distinct posts only. An unseen post resets the streak. |

- **Scheduling.** Process initial backfills and saved cursors first, rotating
  after `BACKFILL_SLICE_PAGES` pages per turn. Only accounts with indexed
  history and no unfinished cursor qualify for feed or freshness skips.
- **Lookups.** `DiscoveryStore::is_post_known` and
  `DiscoveryStore::is_pid_known` query `state.sqlite3` in O(log N) without
  loading full ID sets into memory.
- **Quiet accounts.** `DiscoveryStore::record_uid_wall_checked` saves
  `last_checked_ts` and `empty_streak` on `StoredUser` in `users` so later runs
  can space out checks.

### Page budget and completion

`--wall-pages N` (`Settings.max_wall_pages`) counts pages when fetched, per
account and per run. At the limit, discovery finishes indexing the current page
and saves the next cursor. The scheduler still processes pending rows.

A page cap or interruption preserves the account's indexed history. The cursor
tracks unfinished pages independently so the next run can reach unseen posts
below the first page. An interrupted catch-up retries the unfinished page from
the previous checkpoint. A stop or expired login discards uncommitted posts and
detail failures from that catch-up page; failures from committed pages are still
retried. Only a discovery or full-sync completion marker proves the history was
indexed. Without either marker, resume from the saved cursor and scan to the
end, even when the account has a previous wall check and uploaded batches. An
explicit discovery reset clears the wall check and starts a full walk from page
1.

**Completion requires more than finishing discovery.** `discovery_completed` can
be true while `full_sync_completed` remains false. Full completion requires all
of the following.

- Discovery reached the end of the wall and processing finished for every
  pending photo.
- Discovery and uploads had no failures.
- No stop was in progress and no page cap applied.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `--wall-pages` (CLI) | `0` | Maximum image-wall pages fetched per account for one run (`0` = unlimited). |
| `BACKFILL_SLICE_PAGES` | `8` | Wall pages per turn for each incomplete account during two-tier round-robin backfill. |

**Consequences.**

- A graceful stop finishes the page in flight and keeps its progress.
- A completed account stops after the known-streak limit with O(log N) lookups,
  keeping RAM flat at large row counts.
- A malformed wall page never completes an account. The cursor stays where it
  was, so the next run walks the account again instead of skipping its older
  photos.

**Where it lives.**

- [`discovery.rs`](../../crates/w2g-sync/src/discovery.rs) —
  `discover_uid`, `discover_pages`, and `fetch_post_detail_with_client`.
- [`rotation.rs`](../../crates/w2g-sync/src/scheduler/rotation.rs) — two-tier
  discovery scheduling, adaptive freshness backoff, and completion checks.
- [`discovery.rs`](../../crates/w2g-db/src/discovery.rs) — `DiscoveryStore`,
  `is_post_known`, `is_pid_known`, `record_uid_wall_checked`, the cursor, and
  completion flags.
- [`run.rs`](../../crates/w2g-sync/src/scheduler/run.rs) —
  `sync_all_albums_discovery_first`.

## Fast-feed trigger discovery and slow reconciliation

**Decision.** Use Weibo's chronological "最新微博" timeline feed (`friendstimeline`
/ `groupstimeline`) as a dirty-UID trigger index for followed completed
accounts, backed by slow periodic `getImageWall` reconciliation.

**Context.** Once an account completes initial backfill, most incremental
per-UID wall polls find zero new posts while paying full `wall_page_delay`
sleeps per UID. Scanning one chronological home/group timeline catches newly
published photo posts across all followed accounts in a handful of pages, while
never trusting the feed as sole source of truth without slow wall
reconciliation.

### Activation, endpoint routing, and coverage

- Fast-feed trigger discovery activates in Tier 1 (`run_completed_tier`) only
  when `feed_discovery = true`, a personal `WEIBO_COOKIE` is active, the run is
  unscoped, `--wall-pages` is uncapped, and at least `FEED_MIN_COMPLETED_UIDS`
  accounts are in Tier 1. Otherwise every UID falls back to per-UID
  `getImageWall`.
- When `[discovery].feed_group_id` is blank, `WeiboClient::get_feed_groups`
  calls `GET /ajax/feed/allGroups` once per run and selects `"最新微博"`
  (`11000<self_uid>`).
- `WeiboClient::get_group_timeline` routes `1100*` system feed IDs (`"最新微博"`) to
  `GET /ajax/feed/friendstimeline` (chronological with `since_id=0` / `max_id`)
  and custom group IDs to `GET /ajax/feed/groupstimeline`.
- `WeiboClient::fetch_followed_accounts_until` fetches
  `GET /ajax/profile/followContent` once per run (stop-aware and cached on
  `FeedSessionCache`) so only accounts confirmed as followed can skip per-UID
  wall polling on the fast path. Unfollowed accounts and accounts with pending
  `discovery_failures` always walk their image walls.

### Trigger semantics and lossless watermark

- Each feed item whose post is original, contains photos, belongs to a
  configured Tier-1 UID, and is not yet known in `state.sqlite3`
  (`!DiscoveryStore::is_post_known`) marks that UID dirty. Dirty UIDs still run
  the full `discover_uid_slice` (`getImageWall` + `get_post_detail`) flow,
  preserving full captions, timestamps, Live Photo clips, and exact photo order.
- Clean followed UIDs skipped on the fast path keep their existing
  `last_checked_ts` untouched instead of stamping a fresh check time.
- Feed progress persists in the `meta` table via `DiscoveryStore` watermark
  accessors, keeping `state.sqlite3` at the current `SCHEMA_VERSION`.
- Scan closure requires `WATERMARK_CONFIRM_POSTS` non-pinned posts whose
  `numeric_id <= wm.post_id` or
  `ts <= wm.posted_ts - WATERMARK_SAFETY_MARGIN_SECS` — or, when the feed is
  exhausted, at least one such post — while the newest watermark tracks the
  highest non-pinned `numeric_id` seen across the scan.
- If no watermark exists for the group yet, page 1 produces a candidate
  watermark (`seeded_only`) and all Tier-1 accounts still crawl walls on that
  run. The candidate persists only after the fallback wall pass succeeds within
  the failed-track gate (`can_commit_fallback_watermark`). If scanning hits
  `DEFAULT_MAX_FEED_PAGES` or a feed error before reaching the watermark, the
  run falls back to full wall walks (`handle_completed_feed_fallback`).
- The watermark advances in the `meta` table **only** after all dirty UIDs
  complete cleanly without interruption (and on fallback walks, once isolated
  non-dirty wall failures stay within the allowed tolerance).

### Slow periodic wall reconciliation

- On each full fast-feed pass, up to `FEED_RECONCILE_BUDGET_PER_PASS`
  oldest-checked overdue followed UIDs still run `getImageWall`.
- Reconciliation TTL scales from `DEFAULT_FEED_RECONCILE_HOURS` by time since
  the latest post and the account's empty streak (see Tuning).

### Two-Phase Live Feed Watch

- Before polling, the watcher checks for
  [personal cookie updates](operations.md#personal-cookie-updates) from other
  clients. A login challenge pauses polling until the credential changes,
  another Studio client successfully reads the personal feed with that login, or
  the user forces a check.
- When `[desktop].live_watch_enabled` is enabled, `LiveWatchLoop` polls on
  `[desktop].live_watch_interval_minutes` with ±10% jitter and exponential
  backoff on transient errors (bounds and default live in
  [Built-in scheduler and Windows startup](./operations.md#built-in-scheduler-and-windows-startup)
  and [`config.example.toml`](../../config.example.toml)).
- `poll_watch_feed` calls `friendstimeline` / `groupstimeline` using a cached
  `resolved_group_id`, skipping `followContent` and `getImageWall`, and checks
  `configured_uids` plus `ReadOnlyDb::is_post_known` lock-free. Extra followed
  accounts outside configured `state.sqlite3` albums are ignored in O(1).
- Unseen original photo posts are hydrated directly via
  `fetch_watch_posts_details` (`get_post_detail`) and committed with
  `commit_watch_posts` without altering `discovery_cursor` or
  `discovery_completed`.
- If an unscoped non-dry-run sync is active, `ActiveSyncBridge::try_inject`
  commits newly published posts without touching `META_FEED_WATERMARK_ID` and
  wakes `streaming_prefetch_worker` so the pending-post query schedules them
  newest-first ahead of older backlog.
- Otherwise `JobRunner::start_watch_sync` takes the
  [run lock](./storage-and-run-safety.md#run-safety) and reloads the
  UID-to-album mapping before committing. A rename between polling and dispatch
  routes the post to the current album. Both paths share one membership list per
  album across its UID lookups.
- A successful poll checks the failure index for configured accounts with
  retryable `pending` photos, even when the feed is quiet or Studio has
  restarted. A targeted run can process new posts and retries together. It skips
  wall discovery and startup metadata and reuses the cached `FaceAnalyzer`.
- Each photo gets at most one queue attempt per watch run. The inclusive limit
  on prior failures is
  [`WATCH_MAX_PENDING_ATTEMPTS`](../../crates/w2g-desktop/src/jobs.rs).
  Photos above it stay pending for a regular sync. Terminal `failed` photos stay
  out of the queue.
- Studio tracks newly discovered `(uid, post_id)` pairs in memory, including
  posts injected into a running sync. A detail recheck instead records each
  newly added `(uid, pid)` in SQLite with the pending row. On the next
  successful Watch poll, even after restarting Studio, only those late photos
  (not untouched siblings) can start their first attempt without a regular Sync.
  After that, the normal retry limit applies.
  [`JobRunner`](../../crates/w2g-desktop/src/jobs/sync.rs) drops a
  post from memory once it has no unattempted photos and rechecks the queue and
  configured accounts under the run lock before starting a worker.
- A clean empty poll saves its session watermark before checking for retries, so
  a worker startup error cannot lose the feed baseline. `seeded_only` polls keep
  watermarks in memory only. DB watermarks advance only after
  `reached_watermark` over a same-group baseline without transient detail
  errors.

#### Late photos on a newly watched post

When Live Watch first queues photos from an original post published within the
last two hours, it remembers that post for a one-time detail check. On a regular
poll at least 30 minutes later, it may check up to three due posts. The default
hourly cadence means this normally happens at the next poll, not exactly 30
minutes later. The same author must still belong to a configured album. A
transient failure gets at most one more attempt, respecting the server's retry
delay; unchecked tickets expire after three hours.

This does not rescan history or change feed order, limits, or watermarks.
`watch check` remains a read-only feed preview. A late PID is queued only if the
account has never tracked it; existing photos and earlier screening decisions
are kept. From then on a late photo is an ordinary pending photo: it goes
through normal screening and deduplication, its destination follows the
author's current album binding at sync time, and captions, favorites, album
split/reorder, and displaced-duplicate handling all apply exactly as for
photos discovered by a regular sync.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `feed_discovery` | `true` | Enable hybrid chronological feed trigger discovery for unscoped uncapped runs with `WEIBO_COOKIE`. |
| `feed_group_id` | `""` | Optional Weibo feed group/`list_id` override (blank auto-selects `"最新微博"` via `allGroups`). |
| `DEFAULT_MAX_FEED_PAGES` | `30` | Maximum chronological feed pages fetched per pass before falling back to full per-UID walls. |
| `DEFAULT_FEED_RECONCILE_HOURS` | `24` | Base hours between slow periodic `getImageWall` reconciliations for followed accounts (`2x`/`3x`/`7x` by activity). |
| `FEED_RECONCILE_BUDGET_PER_PASS` | `25` | Maximum overdue followed accounts reconciled via `getImageWall` on pass 0 of a fast-feed run. |

**Where it lives.**

- [`feed.rs`](../../crates/w2g-weibo/src/feed.rs) — `get_feed_groups`,
  `get_group_timeline`, `select_latest_weibo_group`, and response parsers.
- [`friendship.rs`](../../crates/w2g-weibo/src/friendship.rs) —
  `fetch_followed_accounts_until` for cached follow-coverage filtering.
- [`discovery/feed.rs`](../../crates/w2g-sync/src/discovery/feed.rs) —
  `scan_latest_feed`, `select_reconcile_due_indices`, `reconcile_wall_ttl_secs`,
  and constants.
- [`discovery/watch.rs`](../../crates/w2g-sync/src/discovery/watch.rs) —
  `poll_watch_feed`, `fetch_watch_posts_details`, `commit_watch_posts`, and Live
  Feed Watch types.
- [`rotation.rs`](../../crates/w2g-sync/src/scheduler/rotation.rs) —
  `run_completed_tier`, dirty/unfollowed routing, watermark commit gating, and
  trickle reconciliation.
- [`discovery.rs`](../../crates/w2g-db/src/discovery.rs) — `get_feed_watermark`
  and `set_feed_watermark` over the `meta` table.

## Desktop image wall indexing

**Decision.** Walk the Desktop Image Wall cursor by cursor, resolve every unique
`mid` through the post-detail endpoint, and write the result to the queue.

**Context.** The wall lists photo posts only. It carries no captions, no full
timestamps, and no Live Photo companion, so every entry needs a second request.

### The wall and the resolved post

- The wall is queried cursor by cursor with `sinceid` (initially `"0"`) at
  `https://weibo.com/ajax/profile/getImageWall`, returning `data.since_id` for
  the next page. Every entry with an extractable post ID is selected;
  `pid`/`pic_id`/`pic_url` only supplies an optional pid hint.
- Terminal cursor values (`None`, `0`, `'0'`, `''`) are normalized to `None`.
  Pagination then ends cleanly instead of wrapping back to page 1.
- A cursor that does not advance is an error, not a repeated page.
- Only a valid payload whose `data.list` is empty (or whose `data.since_id`
  normalizes to `None`) ends the wall. Missing or non-object `data`, or a
  non-array `data.list`, returns `WeiboError::Network` instead of marking the
  account discovered.
- Unique `mid` identifiers are resolved through `WeiboClient::get_post_detail`
  at `https://weibo.com/ajax/statuses/show` with `isGetLongText=true`. The
  resolution preserves the full-fidelity `created_at` timestamp, the post
  caption, and the Live Photo companion `.mov` stream.
- The parser extracts photos from `mix_media_info.items` in array order and from
  `pic_infos` in `pic_ids` order. It picks the first available URL from
  `largest`, `mw2000`, `original`, and `large` unchanged;
  `discovery/candidates.rs` normalizes it to `/large/`.
- Each resolved post is scanned into candidates and written to `posts` plus
  pending `photos`. The wall cursor advances only after the page has been fully
  persisted.

**Where it lives.**

- [`request.rs`](../../crates/w2g-weibo/src/client/request.rs) —
  `get_image_wall` (`ImageWallPage`), `get_post_detail`, and `WeiboError`.
- [`parser.rs`](../../crates/w2g-weibo/src/parser.rs) —
  `parse_image_wall_response`, `parse_post_str`, `scraper`-backed
  `clean_html_text`, and media extraction (cursor normalization lives in
  `w2g_core::models`).
- [`discovery.rs`](../../crates/w2g-sync/src/discovery.rs) —
  `discover_uid`, `discover_pages`, and `fetch_post_detail_with_client`.
- [`discovery.rs`](../../crates/w2g-db/src/discovery.rs) —
  `record_discovery_page`.

## Index-first discovery and the durable pending queue

**Decision.** Persist every discovered post and photo as a pending row before
any download, then drain that queue newest-first across every album.

**Context.** A full walk takes hours and mostly calls Weibo, while downloads and
uploads are slower per item and fail on their own. Indexing first keeps a
stopped run from losing work or re-crawling from page 1.

### The durable queue

- `photos` holds the complete per-image record and `posts` the per-post record;
  column definitions live in [`schema.rs`](../../crates/w2g-db/src/schema.rs).
- `large_url` and `preview_url` are not stored. They are rebuilt as
  `https://wx1.sinaimg.cn/{size}/{pid}{ext}`, which keeps a million-photo queue
  compact.
- `live_video_url` is stored, because the `usid` of the companion clip cannot be
  derived from the `pid`.
- The queue consists of `photos` records with `status = "pending"`. A commit
  updates each queued record in place to its terminal status and refreshes
  `posts` to `done` or `skipped` in the same transaction without
  delete-and-insert churn.
- Discovery inserts skip existing `(uid, post_id)` and `(uid, pid)` keys, so
  re-recording a committed page inserts zero new rows.
- `is_post_known` and `is_pid_known` perform O(log N) point lookups during
  incremental catch-up, while backfill paths load known-ID sets into RAM.

### Album-scoped coalescing and scheduling

- When ranking albums, the scheduler checks the UID and status index for a
  pending photo before reading an album's post history. The check and the lookup
  of the newest eligible post share one SQLite snapshot.
- Pending-post queries join `posts` to `users` and check for pending `photos`.
  They return posts across all UIDs of an album in
  `posted_ts DESC, uid, post_id` order.
- Scheduler state is keyed per album (`AlbumRunState`), so sibling UIDs of the
  same album never serialize behind rank-hold delays or in-flight sibling locks.
- One `AlbumRunState` batch coalesces whole posts across all UIDs of the album
  up to `photos_per_batch`, and commits multi-UID outcomes atomically.
- Albums with `uploaded == 0` receive a bootstrap priority boost so newly added
  albums populate quickly alongside established albums.
- Colliding streaming candidates are arbitrated under the album prepare lock
  before `ReadyPool` admission; duplicate `pid`s already resolved in the same
  album short-circuit in prefilter.

### Rotation and pHash cache

- The CLI calls the scheduler once with the whole configured album set instead
  of looping album by album, keeping every album progressing without starvation.
- `1 UID = 1 Album` is enforced in the `albums` table in `state.sqlite3`;
  configured UID order breaks ties.
- `AlbumHashIndex` instances load lazily from the uploaded-phash index into a
  bounded LRU cache, evicting the least-recently-used album index so startup
  stays fast and memory remains bounded.
- Discovery looks up a missing account name. After a completed wall check
  crosses the account's weekly refresh boundary, it rechecks the name.
  This does not scan inactive accounts or verify individual photos. An empty,
  unavailable, or mismatched profile never replaces a saved name; a numeric
  UID shown as a fallback is not saved as a verified name.
- Pending posts load on demand. During [watch runs](#two-phase-live-feed-watch),
  ranking and batch selection use the same attempt range for each post from
  `SyncRunOptions.pending_attempts_by_uid`.

### Threads and failures

- `sync_all_albums_discovery_first` starts discovery, streaming
  download/screening, and continuous Stage 1 upload concurrently from startup,
  so queued photos upload immediately without waiting for discovery.
- Discovery and streaming workers share scheduler state inside `SyncRunContext`,
  with attempted and in-flight tracking keyed by `(uid, post_id)` preventing
  duplicate work.
- The discovery thread runs one two-tier pass updating per-UID discovery
  progress, while commits advance stats until a post's photos all settle.
- Only the discovery thread touches `AdaptivePacer`, so processing never
  disturbs the anti-crawl pacing.
- [`feeder.rs`](../../crates/w2g-sync/src/scheduler/streaming_prefetch/feeder.rs)
  decouples network-I/O workers from CPU screening workers behind prioritized
  queues, removing per-album serialization and batch straggler barriers. Network
  concurrency follows `AutoBalancer`; CPU screening uses a separately bounded
  worker pool.
- Live Photo companion `.mov` fetches are capped relative to download width
  (`LIVE_WORKERS_CAP`) so `/large` downloads keep full download width while
  `LiveClipGate` caps signing concurrency (see
  [Companion clip failures](./media-formats.md#companion-clip-failures)).
- Uncontested screened candidates push straight into `ReadyPool`, while
  colliding candidates arbitrate under the album prepare lock so higher-quality
  copies replace weaker buffered copies before upload.
- Rejected candidates and permanent failures bypass `ReadyPool` into its
  non-upload buffer, flushing alongside upload commits or immediately when
  enough non-upload items accumulate.
- `SyncDatabase` serializes `state.sqlite3` write transactions safely, and
  per-phase `SyncStats` structs keep counters race-free.
- `attempted_posts` records every `(uid, post_id)` tried in the current pass. A
  transient failure can retry on a later watch poll or regular sync.
- A post that cannot be resolved gets `attempts + 1`, `last_error`, and
  `posts.status='failed'` (when it owns no pending photos) while the page cursor
  advances. The next discovery run retries it up front (`is_post_known` treats
  `Failed` as unknown) and clears the error on success.
- Permanent image failures (`HTTP 404`/`410`, `ResponseTooLarge` / exceeding
  `IMAGE_MAX_BYTES`, disallowed host, or un-decodable original image bytes) set
  `CandidateResult.permanent_failure = true` and commit as terminal
  `PhotoStatus::Failed` (removing them from the pending queue).
- Transient download or upload failures call `record_photo_failure`, which
  increments `photos.attempts` and stores `last_error` while keeping the photo
  `Pending`. A post with a pending failed photo stays `pending` even when its
  other photos reached a terminal status.
- An unexpected wall error retires that account from the rotation (logged as a
  warning and marked `Failed`), and the other accounts still finish. The error
  is not returned as the run result: a non-stopping run finalizes `Completed`,
  and a graceful stop finalizes `Interrupted`; full-sync marking stays unset
  either way.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `DEFAULT_PHOTOS_PER_BATCH` | `55` | Target pending photos pulled per reservation chunk (fixed in `constants.rs`). Whole posts join together, so a larger post forms its own chunk. |
| Coalescing window | `14` days | 14-day bucket ranks albums by their newest pending head; it does not bound chunk membership. |
| `AlbumHashIndex` LRU cap | `32` albums | Maximum number of per-album pHash indexes held in RAM simultaneously (albums with `in_flight_posts` stay pinned). |

**Consequences.**

- Discovery never waits for a download or an upload, however slow Google Photos
  is.
- The durable queue in `state.sqlite3` remains the durable hand-off between
  discovery and processing, while `ReadyPool` absorbs download/upload speed
  bursts in RAM.

**Where it lives.**

- [`state.rs`](../../crates/w2g-sync/src/scheduler/state.rs) — `SyncRunContext`,
  `AlbumRunState`, `UidDiscoveryPhase`, `UidDiscoveryTrack`, `AlbumIndexLru`,
  `WakeSignal`, and `streaming_post_counts`.
- [`abort.rs`](../../crates/w2g-sync/src/scheduler/abort.rs) — `RunAbort`,
  shared stop/error propagation, and `WakeSignal` waker callbacks.
- [`queue.rs`](../../crates/w2g-sync/src/scheduler/queue.rs) — album-scoped
  pending-post chunk queries (`next_album_pending_chunk`,
  `build_album_captions`) over the pending-post join query.
- [`rotation.rs`](../../crates/w2g-sync/src/scheduler/rotation.rs) — bootstrap
  boost (`uploaded == 0`), two-tier backfill, `select_next_album_streaming`, and
  adaptive freshness.
- [`ready_pool.rs`](../../crates/w2g-sync/src/scheduler/ready_pool.rs) —
  byte-bounded in-memory `ReadyPool`, atomic pHash eviction
  (`try_evict_keys_and_push`), and non-upload rejection buffer.
- [`balancer.rs`](../../crates/w2g-sync/src/scheduler/balancer.rs) — dynamic
  AIMD `AutoBalancer` adjusting `target_download` and `target_upload` from pool
  pressure and error signals.
- [`streaming_prefetch.rs`](../../crates/w2g-sync/src/scheduler/streaming_prefetch.rs)
  and
  [`streaming_upload.rs`](../../crates/w2g-sync/src/scheduler/streaming_upload.rs)
  — decoupled download/screening workers, continuous Stage 1 upload pool, and
  `COMMIT_BATCH_SIZE`-packed Stage 2 commit loop.
- [`settle.rs`](../../crates/w2g-sync/src/scheduler/commit_group/settle.rs) —
  `commit_prepared_batch`, `discard_prepared_batches`, and batch settlement
  helpers.
- [`run.rs`](../../crates/w2g-sync/src/scheduler/run.rs) —
  `sync_all_albums_discovery_first`.
- [`discovery.rs`](../../crates/w2g-sync/src/discovery.rs) —
  `discover_uid` and `discover_pages`.
- [`discovery/candidates.rs`](../../crates/w2g-sync/src/discovery/candidates.rs)
  — builds post captions, normalized `/large/` candidates, and pending
  `PhotoRecord` rows from `Post` models.
- [`discovery.rs`](../../crates/w2g-db/src/discovery.rs) — `DiscoveryStore`,
  `peek_album_pending_head_filtered`, `collect_album_pending_chunk`, and
  cursors.
- [`commits.rs`](../../crates/w2g-db/src/photos/commits.rs) —
  `find_same_album_pid_verdict`, `record_album_batch_sync`, `record_batch_sync`,
  and `record_photo_failure`.
- [`batch.rs`](../../crates/w2g-sync/src/commit/batch.rs) — `commit_batch`.

## The prefetched batch pipeline

**Decision.** Decouple download/screening from Google Photos uploads through a
byte-bounded in-memory `ReadyPool` controlled by a dynamic AIMD `AutoBalancer`,
packing matched photos into full `COMMIT_BATCH_SIZE` Stage 2 commits (value:
[Where limits and pacing are set](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set)).

**Context.** Coupling both sides behind per-album batch barriers stalls uploads
behind slow `.mov` or `/large` stragglers and underutilizes fast links.
Buffering upload-ready bytes in RAM with closed-loop concurrency keeps both
pipelines saturated without OOM or rate-limit spirals.

### ReadyPool and dynamic AutoBalancer

- `ReadyPool`
  ([`ready_pool.rs`](../../crates/w2g-sync/src/scheduler/ready_pool.rs)) holds
  screened, upload-ready `ReadyItem`s bounded by `[runtime].ready_pool_mb`,
  allowing a single oversized item when empty so large motion photos never
  deadlock.
- `AutoBalancer`
  ([`balancer.rs`](../../crates/w2g-sync/src/scheduler/balancer.rs)) starts near
  each ceiling and periodically rebalances `target_download` and `target_upload`
  using AIMD plus hysteresis up to `[runtime].download_ceiling` /
  `upload_ceiling`.
- Low `ReadyPool` fill favors downloads, high fill favors uploads, and mid-range
  fill probes both sides.
- During the drain phase (when download producers finish), `AutoBalancer`
  accelerates `target_upload` toward its ceiling to empty remaining buffered
  items quickly.
- Server/network pressure errors trigger an immediate AIMD decrease of the
  affected side (multiplicative `cur*2/3` toward its floor after severe or burst
  errors) and enforce a cooldown. Upload pressure excludes permanent
  `400`/`401`/`403`/`404` (upload `410` counts as pressure); download pressure
  also excludes `410`, oversized bodies and disallowed hosts. Permanent
  per-photo errors never throttle concurrency within their side's list.
- [`stage_worker.rs`](../../crates/w2g-sync/src/scheduler/streaming_upload/stage_worker.rs)
  runs persistent `w2g-upload-*` threads gated by `target_upload()`. They retry
  every non-authentication Stage 1 failure once.
  [Chunk assembly](../../crates/w2g-sync/src/scheduler/streaming_upload/chunking.rs)
  groups items with
  [stored upload progress](./uploading-and-albums.md#upload-failures) separately
  to keep normal commit chunks full.
- On attach `HTTP 404` in the recovered-key full-upload path
  (`full_upload_batch` when recovered keys exist), `commit_batch` isolates dead
  persisted keys. Only those items get a forced re-upload. A second 404 clears
  only the newly confirmed keys that still failed, preserving other successes
  and unconfirmed hashes. Multi-album preattach (`Preuploaded`) attaches bypass
  this isolation.
- `run_streaming_commit_loop` packs up to `COMMIT_BATCH_SIZE` (capped at
  `photos_per_batch` when smaller) staged items across one or more albums into a
  single `PreparedGroup` and piggybacks buffered `NonUploadItem`s into
  `commit_prepared_group`.
  - Phase A workers checkpoint upload progress, commit to the library and
    preattach for a bounded window of groups ahead of the settler
    (`PHASE_A_INFLIGHT_WINDOW`).
  - The collector prepares single-batch groups in sequence order. A worker
    checkpoints, uploads and attaches; the settler releases reservations for
    items excluded during preparation.
  - The commit thread settles each `PreparedGroup` in sequence order (Phase B:
    DB persist, reservations, retire, post-batch dispatch).
- When `pipeline_depth <= 1`, net and Stage 1 upload workers are forced to one
  (CPU workers still use `resolve_cpu_permits(cpu_threads)`) to preserve
  deterministic batch ordering for tests.
- Post-batch metadata and displaced-photo trash work are queued by the commit
  onto `PostBatchWorker`, so the upload loop never waits for Google Photos.

### Reservation state and termination

- Each chunk is marked in `AlbumRunState.attempted_posts`,
  `AlbumRunState.in_flight_posts`, and `streaming_post_counts` at reservation
  time; `in_flight_posts` clears once every photo of a post settles in
  `commit_prepared_group` or is discarded on stop.
- Completion checks require `in_flight_posts` for that UID to be empty before
  evaluating `full_sync_completed`, so the UID summary and completion check
  never run mid-flight.
- `streaming_prefetch_worker` closes `ReadyPool` on every exit path, which
  drains `w2g-upload-*` workers and exits `run_streaming_commit_loop` once all
  staged items settle.
- While idling, `streaming_prefetch_worker` waits on a `crossbeam-channel`
  `WakeSignal` registered with `RunAbort` (with a fallback timeout slice) before
  re-checking pending posts and discovery completion.
- Workers gate new work on
  [`RunAbort::should_abort`](../../crates/w2g-sync/src/scheduler/abort.rs):
  `is_stopping()` (a graceful or forced stop was requested) or
  `has_abort_error()` (a fatal error was recorded). They re-check it before
  claiming download or Stage 1 upload slots, popping from `ReadyPool`, and
  admitting screened candidates, so once they observe cancellation they stop
  admitting new work (work already claimed may still continue to its next
  cancellation check); `ReadyPool` space-wait and pop loops return early on the
  same check.
- A fatal abort is recorded with `record_fatal_abort` (the first error is kept),
  which then signals stop and wakes every registered waker, and the stored error
  is the run result returned by `shutdown_and_finalize`.
- On graceful stop, `run_streaming_commit_loop` drains Phase A workers and
  settles every group whose Stage 2 commit completed (in order).
  - It then discards the remaining `ReadyPool` ready items, its buffered
    non-upload items, and staged items, releasing pHash reservations and buffers
    while leaving uncommitted photos `pending` in `state.sqlite3`. Shutdown
    likewise drains any leftover ready and non-upload items and releases their
    reservations.
  - On force stop, library-committed groups keep their pre-attach checkpoints
    (pending rows with confirmed keys) for recovery on a later run instead of
    being silently dropped; settlement only warns per album.
  - Album-lock waits (attach and repair) poll the stop event, so shutdown cannot
    hang behind a long shard repair; long waits log `album_lock_wait`.
- A commit that returns an error releases the pHash reservations of its group,
  drops its buffers, and releases `in_flight_posts`.
- A graceful stop during an attach retry aborts the backoff. `commit_batch`
  records the unattached batch as failed, leaving its photos `pending` for the
  next run.

**Tuning.** Global `[runtime]` defaults live in
[`config.example.toml`](../../config.example.toml) and
[`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs).

| Key / Constant | Default | Effect |
| :--- | :--- | :--- |
| `[runtime].download_ceiling` | `0` (auto ceiling `12`) | `AutoBalancer` max concurrent download workers (`> 0` sets an explicit ceiling). |
| `[runtime].upload_ceiling` | `0` (auto ceiling `8`) | `AutoBalancer` max concurrent Stage 1 upload workers (`> 0` sets an explicit ceiling). |
| `[runtime].cpu_threads` | `0` (auto `2..=3`) | Concurrent CPU screening workers and `CpuLimiter` permits (`0` = `available_parallelism / 8` clamped `2..=3`). |
| `[runtime].ready_pool_mb` | `1024` (max `16384`) | Byte cap in MiB for in-memory `ReadyPool` (`0` resolves to `DEFAULT_READY_POOL_MB = 1024`). |
| `DEFAULT_PIPELINE_DEPTH` | `3` | Fixed concurrency toggle in [`constants.rs`](../../crates/w2g-core/src/constants.rs) (`<= 1` forces net and Stage 1 upload workers to one for deterministic tests). |

**Consequences.**

- Up to `[runtime].ready_pool_mb` (plus in-flight staging and commit chunks) of
  upload-ready media bytes live in RAM at once.
- On graceful stop, already-screened bytes waiting in `ReadyPool` are discarded
  and re-downloaded on the next run because `state.sqlite3` only marks them
  terminal after commit.

**Where it lives.** Core queue, prefetch, and commit modules are listed under
[Index-first discovery and the durable pending queue](#index-first-discovery-and-the-durable-pending-queue);
decoupled buffering, balancing, and upload orchestration live in
[`ready_pool.rs`](../../crates/w2g-sync/src/scheduler/ready_pool.rs),
[`balancer.rs`](../../crates/w2g-sync/src/scheduler/balancer.rs),
[`pool.rs`](../../crates/w2g-sync/src/scheduler/streaming_prefetch/pool.rs),
and
[`slot_gate.rs`](../../crates/w2g-sync/src/scheduler/streaming_upload/slot_gate.rs).
