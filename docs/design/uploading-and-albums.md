# Uploading and album membership

[Documentation](../README.md#design-decisions) ·
[Membership](#google-photos-album-deduplication) ·
[Batches](#batch-commit-and-in-memory-media) ·
[Sessions](#direct-uploads-and-session-pooling) ·
[Duplicates](#the-remote-duplicate-guard) ·
[Metadata](#post-batch-background-work) ·
[Shards](#year-sharded-overflow-albums)

Follow a batch from memory to its Google Photos album. The stored album ID
determines where later batches go, including when a run resumes after a failure.

## Google Photos album deduplication

**Decision.** Bind each local album to one explicit Google Photos ID before
running a live sync. Verify that ID without writing to Google Photos, and use it
for every UID in the album. Titles are for display and optional lookup, not
authority to write.

### Album membership and creation

| Situation | Action |
| :--- | :--- |
| Only preview requested | Show the saved ID and exact-title candidates with `album bind --name "Local album"`. No Google Photos or binding writes. |
| Choose an existing album | Pass the exact remote ID with `album bind --name "Local album" --id <ID> --apply`. A changed saved binding also requires `--replace`. The ID cannot belong to any other primary or shard, including an unconfigured album. |
| Create an empty album | Use `album bind --name "Local album" --create --apply`. An existing exact-title match blocks creation; select an ID explicitly. |
| Live sync begins | Read-check the saved primary and each tracked shard by exact ID when that local album first has work, before staging its bytes. Skip a missing or inaccessible destination; other verified albums may continue. |
| A saved ID changes or Google rejects it during sync | Stop the affected attachment, keep the saved ID and any committed photo keys, and do not look up another album by title. |

An existing tracked shard can be targeted by its start year using
`--shard-start`, without changing the primary or any other shard. Verification
proves the album is readable now; Google Photos still decides whether an
attachment can be written when it arrives. Binding an existing album never
reorders it. [Explicit sort](./metadata-and-covers.md#album-sort-order) remains
separate.

### Checkpoints

The [offline recovery campaign](sync-recovery-tests.md) documents how to
replay interrupted commits, lost replies, failed attachments, and SQLite
failures against disposable ledgers, including what hash lookup cannot prove.

- A live run verifies each saved ID on first use, caches the result for that
  run, and checks the saved IDs again at attachment time. A blocked destination
  does not use up per-photo retry attempts or cause fallback to a different
  album.
- A library commit can still land just before attachment fails. The confirmed
  keys stay pending without reupload, and can be attached after access is
  restored or the user explicitly binds a replacement.
- An attachment HTTP 404 can mean either the photo or the album was removed.
  Reconcile a photo only if the exact saved album still answers a read and the
  stored payload hash confirms absence. A visible hash or unavailable lookup
  leaves the upload pending. If the lookup returns a replacement media ID for
  the same hash, save that ID and retry the same destination on the next run.

### Credential expiry

Eligible RPC and Scotty upload requests (`send_with_fresh_token`) handle an
initial HTTP 401 by invalidating the cached bearer token, refreshing it via
`bearer_token`, and retrying once. `COMMIT_UPLOAD` (`post_proto_commit`) is the
exception: it never replays a commit after HTTP 401 because a server-side commit
may already have succeeded and replaying tickets would duplicate items. See
[Authentication and request headers](../reference/gphotos-rpc.md#authentication-and-request-headers).

Terminal sync failure is reserved for confirmed credential expiry — when token
refresh fails, when a retry after refresh (or an unretried `COMMIT_UPLOAD`)
still returns HTTP 401, or when HTTP 400 or 403 comes from
`android.googleapis.com/auth` or carries an authentication error such as
`BadAuthentication` or `NeedsBrowser`:

1. `upload_batch_to_album` and `commit_batch` propagate
   `RpcError::GoogleAuthExpired`.
2. Sync receives `SyncError::GoogleAuthExpired`. `sync_run::run_sync` records
   `status='failed'` with `event=run_failed`.
3. The CLI exits with code `1`.

**Consequences.** If an explicit creation is not confirmed, preview before
retrying. A candidate title does not replace a saved ID automatically.

**Where it lives.**

- [`attach.rs`](../../crates/w2g-gphotos/src/uploader/attach.rs) and
  [`recovery.rs`](../../crates/w2g-gphotos/src/uploader/recovery.rs) — checked
  attachment and stale album ID recovery.
- [`album_bindings.rs`](../../crates/w2g-sync/src/album_bindings.rs) and
  [`album_binding.rs`](../../crates/weibo2gphotos/src/cli/album_binding.rs) —
  local preflight, on-demand destination verification and the explicit binding
  command.
- [`bindings.rs`](../../crates/w2g-db/src/albums/bindings.rs) — album ID and
  sort marker.
- [`rpc/transport/endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs) —
  `RpcApi::create_album` and the other endpoint calls.
- [`rpc/client/albums.rs`](../../crates/w2g-gphotos/src/rpc/client/albums.rs) —
  `add_to_album` and `add_to_existing_album`.

## Batch commit and in-memory media

**Decision.** Keep every downloaded original in memory for its batch, stream it
straight to Google Photos, and drop buffers on commit or discard.

**Context.** Writing originals to a scratch directory adds filesystem churn,
timestamp hand-offs, and orphan cleanup on shutdown. Every screening, EXIF, Live
Photo mux, SHA-1, and upload step works directly on `Vec<u8>` bytes, so no image
touches disk.

**Rules.**

- `w2g_weibo::cdn::fetch_image_bytes` downloads each `/large` original into
  memory, enforcing the per-image cap (`IMAGE_MAX_BYTES`).
- `CandidateResult` carries the in-memory `filename` and
  `data: Option<Arc<[u8]>>` bytes alongside its screening metadata, and
  `collect_upload_items` wraps each matched item in
  `w2g_gphotos::uploader::UploadItem` (`data: Arc<[u8]>`).
- `commit_prepared_batch` and `discard_prepared_batches` drop `PreparedBatch`
  results on commit, failure, or discard so buffers return to the allocator
  right away.

**Where it lives.**

- [`prepare.rs`](../../crates/w2g-sync/src/commit/batch/prepare.rs) — batch
  preparation and `UploadItem` assembly.
- [`settle.rs`](../../crates/w2g-sync/src/scheduler/commit_group/settle.rs) —
  releasing prepared batch buffers on commit or discard.
- [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) — capped in-memory `/large`
  downloads.

## Direct uploads and session pooling

**Decision.** Upload photos directly to Scotty without a remote duplicate check,
then commit each batch in chunked first-party Protobuf RPCs over a persistent
pooled session.

**Context.** `state.sqlite3` deduplicates fresh items locally. Remote hash
lookups are still needed to recover unconfirmed commits. Separating concurrent
Scotty uploads from Spanner commits avoids per-user lock contention and HTTP 409
re-uploads, while the `prost` codecs (`#[derive(Message)]` and
`prost::encoding`) encode payloads directly in Rust.

### Upload and session

- `commit_batch` passes
  `force_upload = !settings.safety.check_remote_duplicates` because
  `state.sqlite3` (`photos`, `posts`, `photos.phash`) already deduplicates
  locally (see
  [visual deduplication via pHash](./screening-and-deduplication.md#visual-deduplication-via-phash)).
- Skipping `find_remote_media_by_hash` and sending 1-RTT raw Scotty `PUT`
  requests reduces per-photo traffic to one `PUT` plus one shared batch commit.
- Batch `Client::stage_upload` runs Stage 1 across a fixed `threads` pool
  snapshot; streaming single-item `Client::stage_single_item`
  (`uploader::stage_one_upload`) reads `AutoBalancer::target_upload()`
  dynamically. Both are bounded globally by `UploadConcurrencyGate`.
- Foreground commit-blocking Stage 1 uploads (retries, unstaged fallbacks, and
  byte-identical re-uploads) preempt concurrent Stage 1 uploads via
  `Client::enter_upload_retry_priority`
  (`UploadConcurrencyGate::enter_retry()`), while retries throttle width via the
  narrower `retry_upload_concurrency`.
- `Client::commit_staged_detailed` (`Client::commit_staged`) runs Stage 2,
  committing staged items in chunks of `COMMIT_BATCH_SIZE` via
  `RpcBackend::commit_uploads`.
- `upload_items_to_library` and `attach_uploaded_items_to_album` decouple
  library-level Stage 1+2 upload from per-album/shard Stage 3 attachment,
  letting `PreparedGroup` batches share one `commit_uploads` RPC.
- In `commit_prepared_group`, eligible existing-ID, non-splitting albums
  (`can_preattach_album`) run Stage 3 attachment concurrently across up to
  `MAX_CONCURRENT_ALBUM_ATTACHES` workers before ordered per-album DB
  settlement; new-album creation and auto-split albums stay sequential.
- [`stage_worker.rs`](../../crates/w2g-sync/src/scheduler/streaming_upload/stage_worker.rs)
  (`w2g-upload-*`) drains `ReadyPool` continuously into `StagedSingleItem`s
  while the [collector](../../crates/w2g-sync/src/scheduler/streaming_upload/collector.rs)
  packs up to `COMMIT_BATCH_SIZE` staged items
  per Stage 2 RPC, keeping Scotty `PUT` uploads overlapped with server commits.
- When a batch commit fails with a definitive rejection (such as HTTP `400`,
  non-auth `403`, or `UploadRejected`), `Client` falls back to
  concurrent binary splitting across up to `FALLBACK_COMMIT_WORKERS` workers:
  healthy sub-batches commit in a single `RpcBackend::commit_uploads` RPC and
  only narrowed 1-item leaves fall back to `RpcBackend::commit_upload`, without
  re-uploading bytes.
- Explicit HTTP `409` and `429` skip or halt binary splitting so retries
  back off without multiplying RPC load.
- For HTTP `500`, `502`, `503`, `504`, transport loss, undecodable replies
  and count mismatches, `Client` checks each SHA-1 instead of replaying a
  possibly successful commit. This applies to
  full chunks, split chunks, and single-item leaves. The
  `commit-count-mismatch:` prefix prevents unresolved items from being staged
  again in the same run.
- `ReqwestRpcTransport` separates small RPC calls (`rpc_client`: HTTP/2 adaptive
  window + keep-alive) from bulk Scotty `PUT` uploads (`upload_client`:
  `http1_only`, TCP keep-alive + `tcp_nodelay`) so uploads do not multiplex on
  one HTTP/2 socket.
- Each direct (non-proxy) transport builds its own
  `FastestIpResolver::for_google_photos()` Arc and shares it only between its
  internal RPC and upload clients
  ([`dns.rs`](../../crates/w2g-core/src/net/dns.rs)), probing IPv4/IPv6
  candidates for Google Photos hosts in parallel, caching the fastest reachable
  POP, and keeping remaining candidates as fallbacks. Separate transports do not
  share a cache.
- `upload_timeout_for_bytes` preserves base timeouts below
  `DEFAULT_TIMEOUT_SECS`; otherwise it scales the timeout by payload size
  without reducing it below the base timeout. The transport collects underlying
  `reqwest` error causes when constructing `RpcError::Transport`.
- `rpc/protocol.rs` and `search/collection_codec.rs` expose wire codecs with
  `#[derive(prost::Message)]` structs, while `proto.rs` backs streaming
  `ProtoWriter` / `ProtoReader` helpers and static const `SpecNode` field-mask
  trees with `prost::encoding`.

### Token and transport retries

- `RpcApi::bearer_token` validates `REQUIRED_AUTH_KEYS` in `GP_AUTH_DATA`,
  checks the cache under lock, and exchanges them at `AUTH_TOKEN_URL` outside
  the lock with an expiry safety margin (`TOKEN_EXPIRY_BUFFER`), caching
  terminal `GoogleAuthExpired` errors.
- Concurrent upload workers may duplicate an exchange when the cache is stale;
  the fetch runs outside the lock and the last store wins (no recheck on store),
  so a just-refreshed token is never served stale beyond the safety margin.
- RPC calls retry `409`, `429`, `500`, `502`, `503`, and `504` up to `RETRIES`
  times with exponential backoff and `Retry-After` capped at
  `RETRY_AFTER_MAX_SECS` (values per
  [Google Photos RPC tuning table](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set)).
- Scotty upload `PUT` requests, `CREATE_ALBUM_URL`, and `COMMIT_UPLOAD_URL`
  calls force 0 retries (`max_retries = 0`), and `PhotosSearchItems` is
  single-attempt (`allow_retry = false`), so consumed upload bodies and
  non-idempotent creates/commits never replay automatically (HTTP 409 commit
  retries are client-level, not transport retries).
- Priority mutations (`commit_upload`, `commit_uploads`, `create_album`,
  `add_media_to_album`, `rename_album`, `set_archived`) and pre-staged
  `upload_batch_to_album` / `commit_prepared_group` RPCs enter `PriorityGate`
  and wait up to `PRIORITY_DRAIN_WAIT_SECS` for active background calls to
  finish; `commit_prepared_group` releases `PriorityGate` before local
  `settle_group_batches` database writes so background metadata RPCs are not
  starved during DB settlement.
- Background caption, favorite, and trash RPCs wait up to
  `PRIORITY_MUTATION_WAIT_SECS` while priority commits or album mutations run.
  Keeping `PRIORITY_MUTATION_WAIT_SECS` above `DEFAULT_TIMEOUT_SECS` prevents
  background calls from breaking into an active commit.
- Scotty uploads, numeric `6439526531001121323/*` RPCs, and non-search
  `PhotosFeService` endpoints use server quota buckets separate from
  `PhotosSearchItems`, while `PriorityGate` coordinates in-process mutations
  ([Google Photos RPCs](../reference/gphotos-rpc.md#quota-buckets-and-rate-limits)).

### Upload failures

- A failed Scotty upload or rejected commit item (including HTTP 400 for a
  malformed file) logs and skips that item while the rest of the batch uploads.
- Per-item error reasons propagate through `StagedUpload.item_errors`,
  `CommitOutcome.item_errors`, and `UploadResult.item_errors` so `batch.rs`
  stores the real reason in `state.sqlite3` (`last_error`, falling back to
  `"Google Photos upload did not return media_key"` only when absent).
- Confirmed credential expiry fails the whole batch instead of being swallowed
  (see [Credential expiry](#credential-expiry)).
- The error progress event of each failed file is sent before the error escapes,
  so the run still reports the files it could not upload.
- Before `GoogleAuthExpired` escapes Stage 2, `Client` reports how many new
  commits it already confirmed.
- `w2g_gphotos::error` defines `RpcError::GoogleAuthExpired`,
  `google_auth_status`, `is_auth_failure`, and `is_fatal_google_error`, keeping
  the Google Photos layer independent of app modules.
- `GOOGLE_AUTH_STATUSES` (`[400, 401, 403]`) stays shared for non-retryable
  mutation failures (`is_fatal_google_error`), while `is_auth_failure` narrows
  400/403 to confirmed credential refusals.
- `RpcApi` and `Client` redact URL query strings (`?upload_id=...`) from request
  and HTTP errors before logging so upload tokens never reach logs.

**Recovery.**
[`commit/lifecycle.rs`](../../crates/w2g-sync/src/commit/lifecycle.rs) handles
single and grouped uploads, split workers, forced replacements after HTTP 404,
and byte-identical replacements:

1. Match each requested filename to one `(uid, pid)` and filter staged tickets
   to the requested payloads. Reject ambiguous mappings or mismatched ticket
   hashes before Stage 2.
2. Store the actual payload SHA-1 on each
   [pending row](./storage-and-run-safety.md#the-queue) before the library
   commit. Store confirmed media keys in one transaction across all
   participating albums before the first attach. A failed checkpoint stops the
   next step.
3. On retry, attach by stored media key. If only the hash survived, look up that
   original hash even under `force_upload`. Only a confirmed miss permits
   uploading current bytes. The diagnostic in `last_error` never selects the
   recovery path.
4. Settle groups containing pending uploads or already-trashed content per
   album. Skip attach for content found trashed at confirmation. On attach
   failure or force stop, report only the affected album's keys. A failed attach
   counts once toward the
   [watch retry limit](./discovery-and-queue.md#two-phase-live-feed-watch) after
   RPC retries and stale-key recovery. Authentication errors, cancellation and
   successful recovery consume no attempts.

SQLite and Google Photos cannot commit atomically. Recovery after a lost reply
depends on the remote hash lookup finding the item; trashing an item in flight
cannot undo an upload that already landed.

**Where it lives.**

- [`proto.rs`](../../crates/w2g-gphotos/src/proto.rs) — `prost::encoding`-backed
  `ProtoWriter`, `ProtoReader`, `WireKind`, and static `SpecNode` mask-tree
  encoder.
- [`dedup.rs`](../../crates/w2g-gphotos/src/dedup.rs) — SHA-1 hashing
  (`calculate_sha1_hash`, `encode_sha1_base64`) and `sha1_bytes_to_dedup_key`.
- [`auth.rs`](../../crates/w2g-gphotos/src/auth.rs) — `GP_AUTH_DATA` validation,
  normalization, and email extraction.
- [`library_masks.rs`](../../crates/w2g-gphotos/src/rpc/library_masks.rs) —
  static `SpecNode` field-mask trees for library state RPCs.
- [`rpc/protocol.rs`](../../crates/w2g-gphotos/src/rpc/protocol.rs) — typed wire
  structs (`ScottyTicket`, `CommitItem`, `UploadQuality`, `MediaItem`,
  `AlbumItem`, `LibraryPage`) and `#[derive(prost::Message)]` Protobuf
  request/response codecs.
- [`rpc/gate.rs`](../../crates/w2g-gphotos/src/rpc/gate.rs) — `PriorityGate`,
  `PriorityGuard`, and `BackgroundGuard` serialization.
- [`rpc/backend.rs`](../../crates/w2g-gphotos/src/rpc/backend.rs) — `RpcBackend`
  trait decoupling `Client` from `RpcApi`.
- [`dns.rs`](../../crates/w2g-core/src/net/dns.rs) and
  [`fastest_ip.rs`](../../crates/w2g-core/src/net/fastest_ip.rs) — shared
  `FastestIpResolver` (`reqwest::dns::Resolve` adapter over `FastestIpCache`).
- [`rpc/transport.rs`](../../crates/w2g-gphotos/src/rpc/transport.rs) —
  `RpcApi`, `RpcTransport`, `ReqwestRpcTransport`, `REQUIRED_AUTH_KEYS`, token
  exchange, and retry logic.
- [`rpc/client.rs`](../../crates/w2g-gphotos/src/rpc/client.rs) — `Client`
  (`GPhotosClient`), `StagedUpload`, two-stage upload path, batch commit
  fallback, and remote lookup.
- [`uploader.rs`](../../crates/w2g-gphotos/src/uploader.rs) — `UploadItem`,
  `UploadResult`, `upload_batch_to_album`, and `stage_batch_upload`.
- [`error.rs`](../../crates/w2g-gphotos/src/error.rs) — `GPhotosError`,
  credential-expiry vs non-retryable 4xx classification, and URL redaction.
- [`sync_run.rs`](../../crates/w2g-sync/src/sync_run.rs) — top-level
  `GoogleAuthExpired` handling and non-zero exit.

## The remote duplicate guard

**Decision.** Provide one config switch that puts the remote duplicate lookup
back in front of every upload.

**Context.** `force_upload = true` is the right default, because `state.sqlite3`
deduplicates locally. The remote lookup costs one extra API call per photo.
Deleting `state.sqlite3` does not delete the Google Photos album, so a fresh
database would re-upload every photo as a duplicate.

**Rules.**

- `check_remote_duplicates = true` in `[safety]` of `config.toml` sets
  `force_upload = false`.
- `w2g_gphotos::rpc::client::Client` then calls `find_remote_media_by_hash`
  before each upload.
- When the photo already exists in the library, the upload is skipped and the
  existing media key is returned and added to the album.
- The lookup matches the SHA-1 of the uploaded bytes, so a photo whose bytes
  changed since the upload is not recognized as the same photo.
- The guard protects against a lost database, not against a changed encoding.
- A photo recognized instead of uploaded keeps the same dedup key, because the
  key comes from the same bytes.
- Its caption and favorite follow the same owner checks as a fresh upload.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `check_remote_duplicates` | `false` | `true` adds one library lookup per photo and skips the upload when the photo is already in the library. |

**Consequences.**

- The guard adds one lookup request per photo before the Scotty upload, so it
  stays off by default.
- It is meant for the recovery case: a fresh or restored `state.sqlite3` against
  an album that already holds the photos.
- The schema-reset hazard it answers is described in
  [the state database](./storage-and-run-safety.md#the-state-database).

**Where it lives.**

- [`config.rs`](../../crates/w2g-core/src/config.rs) — the
  `safety.check_remote_duplicates` switch.
- [`sync_run.rs`](../../crates/w2g-sync/src/sync_run.rs) —
  `should_force_upload` reads `settings.safety.check_remote_duplicates`.
- [`rpc/client/upload.rs`](../../crates/w2g-gphotos/src/rpc/client/upload.rs) —
  the `find_remote_media_by_hash` lookup.

## Post-batch background work

**Decision.** Run live caption, favorite, startup repair and displaced-photo
Trash work on the background `PostBatchWorker`. Guarded uploads do not send a
caption with the commit: once the returned media key is known, owner checks
distinguish fresh items from library aliases. See
[Captions and favorites](./metadata-and-covers.md#captions-and-favorites).

**Context.** Captions and favorites change the library item, not just the album
attachment. The worker keeps these requests off the upload loop; shared work
remains in SQLite until all its tracked owners can be verified.

### Threads and stop bounds

- `PostBatchWorker` starts one channel-driven coordinator thread
  (`w2g-metadata`) backed by `crossbeam-channel` and a lock-free MPMC
  `MetadataPool` capped at `MAX_METADATA_WORKERS` when the discovery-first
  scheduler starts.
- Live batches queue `submit_metadata` (bounded lookahead via
  `METADATA_JOBS_IN_FLIGHT`) and `submit_trash` (`trash_displaced_targets`) onto
  `PostBatchWorker`. Entries with `caption_applied = true` skip
  `get_post_metadata`, `set_caption`, and `count_pending_captions`, and queued
  pure-favorite jobs coalesce across UIDs per `Client::set_favorites` RPC so
  background favorites stay caught up under sustained commit traffic.
- `--album` limits discovery and new uploads to the selected albums. `--uids`
  narrows discovery and
  [pending uploads](../../crates/w2g-sync/src/scheduler/queue.rs) to the
  selected accounts, leaving other accounts' pending photos untouched.
- At the start of a live sync,
  [`sync_missing_metadata`](../../crates/w2g-sync/src/sync_run.rs) collects
  pending metadata. Displaced-copy Trash retries run only when
  `[safety].trash_displaced_duplicates = true`. With `--album` or `--uids`, all
  tracked owners of an eligible library item must belong to the selected logical
  albums and UIDs. Other items stay pending for a full sync, as does
  library-wide recovery of missing keys. Dry runs and Live Feed Watch skip
  startup work.
- When idle between live batches (and not stopping), `PostBatchWorker` drains
  `StartupMetadataBacklog` slices (pending `displaced_trash` retries, captions
  bounded by `STARTUP_CAPTION_SLICE`, then pending favorites).
- Live batch metadata and startup backlog slices watch both `stop_event` and
  `force_event`, halting immediately on graceful stop while unapplied captions
  and favorites stay durable in `state.sqlite3`. Displaced-photo trash watches
  only `force_event` so committed duplicate retirements finish cleaning up.
- On shutdown, `PostBatchWorker::close` waits up to `METADATA_JOIN_TIMEOUT` on
  normal completion, `GRACEFUL_STOP_METADATA_TIMEOUT` on graceful stop, or a
  short grace after a zero timeout on force stop (no `metadata_timeout` event on
  immediate abort), clearing unstarted pool items on immediate abort.
- A run without a `PostBatchWorker` keeps inline `apply_metadata_entries` and
  displaced trash behavior.
- Auth failures (`GoogleAuthExpired`) in background metadata or displaced trash
  record `worker.auth_error`, drain queues, and abort the sync run.

**Tuning.** Global `[runtime]` and `[favorites]` defaults live in
[`config.example.toml`](../../config.example.toml) and
[`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs).

| Constant | Default | Effect |
| :--- | :--- | :--- |
| `MAX_METADATA_WORKERS` | `3` | Ceiling on `MetadataPool` worker threads (also bounded by `[runtime].upload_ceiling`). |
| `METADATA_JOBS_IN_FLIGHT` | `2` | Lookahead depth for live post-batch metadata jobs. |
| `STARTUP_CAPTION_SLICE` | `50` | Pending captions drained per idle backlog slice. |
| `METADATA_JOIN_TIMEOUT` | `300` s | Maximum wait on normal shutdown for queued background metadata to finish. |
| `GRACEFUL_STOP_METADATA_TIMEOUT` | `15` s | Maximum wait on graceful stop for queued displaced-photo trash to finish. |

**Consequences.**

- A guarded forced upload may use one post-attachment caption request so a
  commit cannot overwrite an unverified library alias. Empty captions need no
  write; neither captions nor favorites are applied to a deferred shared item.

**Where it lives.**

- [`post_batch.rs`](../../crates/w2g-sync/src/post_batch.rs),
  [`worker.rs`](../../crates/w2g-sync/src/post_batch/worker.rs),
  [`coordinator.rs`](../../crates/w2g-sync/src/post_batch/coordinator.rs),
  [`post_batch/pool.rs`](../../crates/w2g-sync/src/post_batch/pool.rs), and
  [`post_batch/backlog.rs`](../../crates/w2g-sync/src/post_batch/backlog.rs) —
  `PostBatchWorker` (`w2g-metadata`), shared pool, trash queue, startup backlog
  drain, and shutdown bounds.
- [`persist.rs`](../../crates/w2g-sync/src/commit/batch/persist.rs) — database
  updates and metadata/trash dispatch after commit.
- [`dedup/retire.rs`](../../crates/w2g-sync/src/dedup/retire.rs) — batched
  displaced-photo trash (`trash_displaced_targets`) with single-item fallback.
- [`commit/metadata.rs`](../../crates/w2g-sync/src/commit/metadata.rs) — batch
  metadata payloads (`MetadataEntry`) and the inline path.
- [`tasks.rs`](../../crates/w2g-gphotos/src/metadata/tasks.rs) — `MetadataEntry`
  (`caption_applied`) filtering and bundled batch caption/favorite task
  execution.
- [`stage_worker.rs`](../../crates/w2g-sync/src/scheduler/streaming_upload/stage_worker.rs)
  — continuous Stage 1 Scotty upload pool (`w2g-upload-*` workers).

## Year-sharded overflow albums

**Decision.** Keep the primary Google Photos album under `<Name>` for recent
years and archive older whole years into `<Name> <Start>–<End>` (or
`<Name> <Year>`) shards when primary uploads reach `18,000`.

**Context.** Google Photos enforces a hard `20,000`-item ceiling
(`ALBUM_ITEM_LIMIT`) per album. Splitting old years into separate Google Photos
collections preserves `1 UID = 1 Album` pHash deduplication and `state.sqlite3`
ownership across the configured sources' history.

### Thresholds, planning, and routing

- `w2g_db::album_shards` stores overflow shards in the `album_shards` table
  keyed by `(album_num, start_year)` inside `state.sqlite3`.
- Shard inspection, planning, repair scheduling and physical count checks count
  each uploaded library photo once per logical album, using the newest Weibo
  year among its posts. Confirmed pending reposts can update that year.
  Pending-only photos stay out of the counts. The uploaded row count gives a
  cheap upper bound for the primary threshold check. `AlbumsStore` reuses year
  counts on one connection until a local write or an external commit. This
  catches media key backfills that merge posts without changing the row count.
- Planning, uploads, repairs and cover picks use the photo's
  [Weibo calendar year](media-formats.md#exif-timestamps-and-the-display-time-zone).
  For example, a stored time of `2026-12-31T23:30:00+07:00` falls in 2027.
  Reading the year leaves existing memberships intact, but a later shard repair
  can move such photos across the year boundary.
- `plan_year_ranges` triggers at `threshold` and packs the oldest consecutive
  years up to a fraction of that limit, keeping the newest year in `<Name>`.
  This leaves room for more uploads before the next repair.
- Under the per-album lock, sync combines each batch with uploaded posts and
  confirmed library checkpoints in the same logical album. The newest Weibo year
  selects one shard, or the primary when no range covers it. An older post
  arriving later cannot move the photo back. Other logical albums keep their own
  memberships.
  - Single, grouped and retried uploads use the same routing. Only reposts
    require membership checks. Sync reads the destination, adds missing photos,
    verifies the additions, then detaches the old album-scoped item IDs from
    previously recorded years and checks those collections again. It never
    trashes the photo. The sync plan permits removal only when all tracked
    owners (including media-key aliases) belong to the selected sources in
    that logical album. Otherwise the canonical destination is attached and
    previous memberships are left intact for a separately authorized repair.
  - An interruption can leave both memberships visible until the next eligible
    retry. The pending row keeps the library key so sync can check the current
    memberships and finish without a second upload. An incomplete listing or
    conflicting keys stop the move. Use `album repair-shards` for older
    discrepancies outside the current upload history.
  - Attach pauses a single collection at its tracked physical limit
    (`COLLECTION_PAUSE_LIMIT`) instead of pushing past Google's hard ceiling.
  - Tracked counts bias to overcount: incremented before the add RPC and
    dirty-flagged, then reconciled by reading the collection.
- Sync never executes splits inline: `commit_batch_internal` and
  `commit_album_batch_with_stage` only detect triggers (layout drift or primary
  at threshold). Drift is an uncovered year or a multi-year shard at/over
  threshold; a single-year shard at/over threshold is never drift, because years
  are atomic packing units and no plan can split it further (flagging it
  re-enqueued an identical-layout rebuild forever).
  - Triggers enqueue durable jobs in `album_repair_jobs` (`w2g_db::repair_jobs`,
    one row per album with generation coalescing).
  - The Desktop scheduler drains due jobs through the `w2g-sync::maint` repair
    executor on the Google Photos maintenance lane.
  - CLI `album split` drains via the same executor with a DB claim lease
    (owner + generation fencing checked before every mutation chunk, DB-clock
    expiry).
- The executor holds the album lock for the final relist, late copies and
  routing swap. It takes the lock again for primary cleanup and rechecks the
  latest year, including confirmed uploads still waiting for their batch to
  settle. A resumed cleanup preserves photos that now belong in the primary.
  Before clearing the journal or deleting old shards, the executor verifies
  every pending photo in its current destination, even if a previous attempt
  already removed it from the primary. It confirms each requested removal by
  reading the primary again.
  - Before taking the lock, it probes existing collections and backfills missing
    `media_key`s via `find_remote_media_by_dedup_key`. For an already sharded
    album, it reads the primary's member keys to find missing photos, including
    photos whose Weibo year now falls outside an old shard.
  - It reuses a shard only when its range is unchanged, the tracked count is
    clean and matches the database, and the actual `dedup_key` set matches the
    photos in that range. It reads additional pages only for the primary and
    eligible reuse candidates during this check.
  - It builds the remaining shards and adds missing items to the primary before
    retiring old albums. In one transaction, `commit_shard_swap` updates routing
    in `state.sqlite3` and records `swap_done`, pending removals and superseded
    shells in the fenced journal.
  - A lost or expired lease makes the swap and every `set_journal`/`complete`
    refuse instead of reporting success. The new owner resumes cleanup from the
    persisted journal.
  - Repair stops if a stored remote ID also belongs to another local
    destination. If removals are pending and the primary ID is missing or
    differs from the journal, repair stops before removing any photos or
    deleting old shards. It retains the journal for a retry. It deletes
    superseded shells only when their prior ownership is known and the ID is no
    longer bound anywhere. Matching titles and older journals without ownership
    evidence do not authorize automatic deletion.
  - A crash resume journal (`RepairJournal` in the job row) records created
    shells pre-swap and pending removals/shell deletions post-swap (finished on
    resume).
  - A failed pass keeps its fully built shard shells. The next pass checks the
    journaled ranges and IDs and applies the same membership check before reuse.
  - Unverified, duplicate-range, and old-format (ids-only) journal entries keep
    the delete path, DB-referenced ids are excluded from deletion, and the
    created primary shell is deleted on abort.
  - An unchanged uploaded row count and photo snapshot
    `(dedup_key, media_key, year)` let the executor skip the final search for
    late arrivals. Posts sharing a photo can supply missing keys. Conflicting
    dedup keys for one media key or a change in the assigned year during repair
    stop the swap.
  - If the snapshot changes, repair adds late arrivals by library media key,
    looking up a missing key by dedup key. An unresolved copy stops the swap.
    With an unchanged snapshot, photos present only in a superseded remote album
    lose that membership when the album is deleted and stay in the library.
  - Repair rejects incomplete pages, malformed entries, duplicate photo keys and
    repeated page tokens. A failed recount before the swap leaves the old
    routing in place.
  - Bounded shell deletion ignores a graceful stop request: `state.sqlite3`
    already points at the new collections, so a skipped delete would have no
    retry record; leftovers are logged by id.
  - `--rebuild` skips shard reuse, including an otherwise no-op identical-layout
    `--rebalance`; `--rebuild` alone does not imply `--rebalance`.
  - Dry-run preview and live initial selection share one planner path honoring
    `--rebuild`; the primary album reconciles in place either way.
  - An ordinary `--rebalance` with no planned shards plans nothing
    (`planned_count` 0, no removals) and never collapses shards — the
    empty-layout guard keys on the actual `--rebuild`, not an internal mismatch
    replan. In a plain split, previous shards are reuse candidates, not planned
    removals.
- `PhotosRemoveItems` removes album membership by album-scoped item key
  (`arr[0]` of `PhotosGetCollection` rows; `add_media_to_album` conversely
  requires library media keys and rejects dedup keys with HTTP 404) while photos
  survive in the library. `RENAME_ALBUM` (binary protobuf, fields `1`=album key,
  `2`=new title, `3`=`1`) renames a collection by album id; both RPCs are
  verified live against throwaway albums. See
  [the RPC reference](../reference/gphotos-rpc.md).
- `weibo2gphotos album shards` inspects counts and shards, while
  `weibo2gphotos album split` previews (`--dry-run`), splits, rebalances
  (`--rebalance`), or force-rebuilds (`--rebuild`) albums on demand.
- `weibo2gphotos album repair-shards --album "<name>"` compares the actual
  members of the primary and all saved shards with the uploaded photos, even
  below the split threshold. The default is a remote read-only preview. With
  `--apply`, the command holds both operation locks, adds missing photos and
  rechecks every destination before detaching misplaced memberships. It marks
  source counts dirty before removal and reads the sources again to confirm the
  removals and record the observed counts. The command preserves album IDs, year
  ranges and untracked photos. After an error, run a fresh preview without
  `--apply` because earlier changes may have succeeded. An unresolved photo is
  skipped and returns exit code 1, even if other moves succeeded.
- `album set --rename-from` reconciles remote primary/shard titles after the DB
  commit (idempotent and re-runnable; JSON reports
  `remote_rename.attempted`/`skipped_reason`/`renamed`/`failed`).
- `album remove-items` previews (default) or (`--apply`) removes photos from the
  primary album by dedup key; photos stay in the library.
- `weibo2gphotos album prune-shells` lists (default) or deletes (`--apply`)
  Google Photos albums whose recorded id mismatches their title's album, plus
  canonical `<Name> <Year>` shard titles no longer recorded in `state.sqlite3`;
  a primary album with no recorded id is kept. Deleting an album never deletes
  its photos.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `ALBUM_SPLIT_THRESHOLD` | `18_000` | Trigger threshold: a shard or primary at/above this count (or an uncovered year) enqueues a repair. Shards pack to `2/3` of it. |
| `COLLECTION_PAUSE_LIMIT` | `19_500` | Tracked physical count at which attach pauses one collection until repair frees space. |
| `ALBUM_ITEM_LIMIT` | `20_000` | Google Photos per-album item ceiling. Canonical row: [Where limits and pacing are set](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set). |

**Where it lives.**

- [`datetime.rs`](../../crates/w2g-core/src/datetime.rs) — Weibo year boundaries
  (`display_year_from_unix_secs`), `format_album_shard_title`, and its inverse
  `parse_album_shard_title`.
- [`album_shards.rs`](../../crates/w2g-db/src/album_shards.rs) — `album_shards`
  table CRUD, `count_primary_uploaded`, and `list_album_uploaded_items`.
- [`attach.rs`](../../crates/w2g-gphotos/src/uploader/attach.rs) — year-based
  routing across primary and shard targets in `attach_uploaded_items_to_album`.
- [`album_split.rs`](../../crates/w2g-sync/src/maint/album_split.rs) —
  [planning](../../crates/w2g-sync/src/maint/album_split/plan.rs),
  [repair jobs](../../crates/w2g-sync/src/maint/album_split/repair.rs) and
  [execution](../../crates/w2g-sync/src/maint/album_split/exec.rs).
- [`repair_jobs.rs`](../../crates/w2g-db/src/repair_jobs.rs) —
  `album_repair_jobs` queue (claim/lease/fencing), repair journal, and tracked
  physical collection counts in `meta`.
- [`prune_shells.rs`](../../crates/w2g-sync/src/maint/prune_shells.rs) —
  `prune_album_shells`, matching remote titles to recorded ids and deleting
  stale shells.
- [`album_shards.rs`](../../crates/weibo2gphotos/src/cli/album_shards.rs) —
  `album shards`, `album split`, `album prune-shells`, and `album remove-items`
  CLI handlers.
