# Storage and run safety

[Documentation](../README.md#design-decisions) · [Database](#the-state-database)
· [Schema](#schema) · [Queue](#the-queue) · [Status](#status-vocabulary) ·
[Run safety](#run-safety) · [Locks](#the-single-instance-lock) ·
[Schema checks](#the-schema-gate)

SQLite preserves the queue across restarts. Process locks coordinate active
syncs and maintenance jobs.

## The state database

**Decision.** Store pipeline state in `state.sqlite3` using SQLite WAL mode.
Only `w2g-db` accesses bundled `rusqlite`. The photo record itself acts as the
work queue.

**Context.** Discovery, screening and upload can span hours and must survive
restarts. A numeric `album_num` supports O(1) renames, `1 UID = 1 Album` and
indexed scans.

> [!WARNING]
> Keep a current backup. Removing or archiving `state.sqlite3` leaves the remote
> library intact but loses local album IDs and upload history. A new database
> can lead to duplicate uploads.

### Schema

- This build opens and creates the current schema (`SCHEMA_VERSION` stamped as
  `PRAGMA user_version`). Only the immediately preceding version can be
  upgraded. See [the schema gate](#the-schema-gate).
- Table definitions, keys, and indexes live in
  [`schema.rs`](../../crates/w2g-db/src/schema.rs). All tables are `STRICT`;
  natural-key tables (`meta`, `albums`, `album_shards`, `album_covers`, `users`,
  `posts`, `photos`) are also `WITHOUT ROWID`, while `sync_runs`, `job_runs` and
  `album_repair_jobs` are `STRICT` only. `album_shards` and `album_covers` are
  keyed `(album_num, start_year)`; in `album_covers` only,
  `start_year = i32::MIN` names the primary album (shards reject that sentinel
  and hold real start years).
- Status columns store the canonical text strings (`pending`, `uploaded`, …);
  booleans are `0/1` integers. `phash` is zero-padded 16-hex `TEXT` because
  `u64` exceeds SQLite's signed integers.
- `albums.uids` and `albums.overrides` are JSON text holding the ordered UID
  list and `AlbumOverrides`. The `meta` table holds counters and feed-watermark
  keys (see `schema.rs`).
- Derived photo columns are recomputed on every write in Rust: epoch-millisecond
  timestamps, a score sort key (score only when positive and finite, else
  `NULL`), and a folded note from `last_error`.

### Storage layout and indexes

- Archive timestamps keep their original fixed offset, fractional precision,
  and previously accepted leap seconds; derived epoch milliseconds floor
  negative fractions. The Jiff-based calendar and wall-clock scheduler do
  not require a schema migration. When an extreme stored date cannot be
  projected into the system time zone, Studio shows the original value
  rather than substituting another instant.
  The scheduler refreshes the Unix system-zone cache at its existing poll.
  Windows uses the OS zone rather than a process `TZ` override and preserves
  fixed offsets when automatic daylight changes are disabled. Other standard
  Windows zone IDs map to Jiff's IANA rules, not custom transition rules.
- The database runs in WAL mode. The writer connection uses `synchronous=FULL`
  (writer commits survive power loss; `NORMAL` would silently weaken
  durability), a busy timeout (see Tuning), and a bounded page cache.
- `DbHandle::with_write` serializes writes on one writer `Mutex<Connection>`
  inside `BEGIN IMMEDIATE` transactions. Short-lived writers alongside `sync`
  serialize through the busy timeout instead of failing, provided batch
  transactions stay short.
- `ReadOnlyPool` is a bounded pool of read-only connections, checked out per
  query inside a `BEGIN`/`COMMIT` read snapshot. It invalidates idle connections
  on file removal or read errors. Read-only WAL access may create `-wal`/`-shm`
  sidecars, so the directory must be writable and local.
- `db_version_token` hashes the main file size/mtime plus the WAL content. Pure
  reads create an empty WAL and do not churn the token; committed writes and
  checkpoints do.
- `StoredAlbum` carries inert `cover_pid`/`cover_score`/`cover_synced` columns
  that no live feature consumes; live covers are rows in `album_covers`.
  `StoredUser` keeps the album link, configured rank, last-checked time, and
  empty streak.
- `photos` omits `album_name`; `to_photo_item` resolves it via
  `uid -> users.album_num -> albums.name`. Renaming an album updates one
  `albums` row, so renames stay O(1) and never touch photo rows.
- Every write transaction updates rows atomically; SQLite maintains all indexes
  inside the same transaction, and aggregate counters are computed `COUNT`/`SUM`
  queries over covering indexes instead of maintained counter tables. Index
  definitions live in [`schema.rs`](../../crates/w2g-db/src/schema.rs): covering
  indexes serve taken browsing and album scopes, partial indexes serve uploads,
  score order, sparse passes, and note search, and post queues use a per-user
  status/time index plus pending-photo counts. Dashboard computes uploaded
  counts, bytes, favorites, live embeddings and captions in one covering-index
  pass. Retry summaries compare covered keys with the smaller of the pending
  and failed status sets. A bounded count detects small positive-attempt
  ranges that can be checked directly. When that range
  and the temporary keys would visit at least as many entries as all photos,
  a sequential table pass counts retries and finds their maximum instead.
- `record_discovery_page_with_failures` commits the page's posts, pending
  photos, unresolved post failures, and next cursor together, eliding no-op
  write transactions when nothing changes. `record_album_batch_sync` commits
  multi-UID batches, retryable failures, post status updates, and any new album
  record in one transaction.
- Shard routing looks up posts by `idx_photos_dedup` and `idx_photos_media`,
  scoped to one logical album. A writable open of the current schema builds
  missing indexes without changing the schema version.
- Bookkeeping columns (`created_at`, `updated_at`, `discovered_at`,
  `sync_runs.started_at`, `job_runs.started_at` and `job_runs.finished_at`) hold
  naive UTC SQL strings. `parse_utc_datetime` reads every naive stamp as UTC.
- `processed_at` and `uploaded_at` hold offset-aware machine-local RFC 3339.
  `posted_at` and `taken_at` keep the offset Weibo sent; sortable instants also
  live in the derived millisecond columns.

### The queue

- The queue is a status, not a separate table, and a queued photo has
  `status = "pending"`. A commit updates that record in place to its terminal
  status atomically with its indexes, as
  [index-first discovery and the durable pending queue](./discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue)
  describes.
- `sync --dry-run` still runs
  [discovery](../../crates/w2g-sync/src/discovery/mod.rs), which can persist
  posts, pending photos and page cursors. The preview skips Google Photos
  changes and leaves queued photos available for a later live sync.
- Upload progress is stored on the pending row itself (`media_key`/`dedup_key`,
  no extra table); see [`photos.rs`](../../crates/w2g-db/src/photos.rs):

  | Stored keys | Meaning |
  | :--- | :--- |
  | dedup only | Commit unconfirmed: reconcile by the stored payload hash |
  | media (+dedup) | Committed to the library: attach pending, do not re-upload |
  | neither | Fresh, or explicitly rolled back (dead key cleared after repeated HTTP 404) |

- `pending_upload` reads only pending rows. `checkpoint_uploads` writes a batch
  in one transaction (creating missing stubs) without advancing
  `batches_synced`; a `trashed` checkpoint refreshes its post, and undoing a
  stored `uploaded`/`trashed` row is rejected. `record_photo_failure` preserves
  stored keys; requeue clears them.
- `is_post_known` and `is_pid_known` are primary-key point lookups during
  incremental discovery, while `get_known_post_ids` serves every non-failed post
  ID for full-backfill and `get_known_pids` serves every photo PID across
  statuses.

### Status vocabulary

- One module spells the status strings:
  [`constants.rs`](../../crates/w2g-core/src/constants.rs). `w2g-db` binds typed
  enums (`PhotoStatus`, `PostStatus`, `CaptionStatus`, `RunStatus`) from
  [`models.rs`](../../crates/w2g-core/src/models.rs), and
  `w2g_sync::models::ScreenOutcome` and Desktop Studio filters read the same
  names.
- Status text is parsed on read; an unknown value reports corruption instead of
  silently misclassifying rows. `ScreenOutcome::Matched` is the in-memory
  screening state, and rows record `uploaded` only after upload succeeds.

### Failures are durable

- `record_photo_failure` increments `photos.attempts`, stores `last_error`, and
  leaves the status at `pending`. A successful commit clears `last_error`.
- `record_attach_failures` increments `photos.attempts` only for pending rows
  that still match the failed attachment's UID, PID and media key. The
  checkpoint keeps both upload keys and the `attach-pending` diagnostic.
- `record_discovery_failures` increments `posts.attempts` and stores
  `last_error`. It marks the post `failed` only when the post has no pending
  photos.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `DEFAULT_DB_FILENAME` | `"state.sqlite3"` | Active SQLite database file name. |
| `SCHEMA_VERSION` | `21` | Active schema version (stamped as `PRAGMA user_version`); upgrades one version behind, rejects newer. |
| `BUSY_TIMEOUT` | `30s` | Writer-contention budget per connection; short writers wait out the sync batch. |

### Integrity checks and maintenance

| Operation | Scope |
| :--- | :--- |
| `SyncDatabase::check_integrity` | `PRAGMA integrity_check` and shard structural parity |
| `ReadOnlyDb::check_integrity` (`check-db`) | `quick_check` and shard structural parity |
| `check_consistency` | Relationships between photos, users, posts, albums and covers |
| `vacuum` | `wal_checkpoint(TRUNCATE)` followed by `VACUUM` under `.weibo2gphotos.lock` |
| `rebuild-indexes` | Recreate missing indexes, then run `REINDEX` and `ANALYZE` |

Extend `check_consistency` in the same change as any new relation. Its checks
include pending posts without pending photos, completed posts with pending
photos, pending photos with missing posts and uploads linked to unknown users,
accounts without an album or missing albums.

**Consequences.**

- When starting fresh, the
  [remote duplicate guard](./uploading-and-albums.md#the-remote-duplicate-guard)
  can reuse library items whose bytes match.
- **WAL backups.** A copy of `state.sqlite3` alone misses recent commits still
  in `state.sqlite3-wal`. Keep the database and its sidecars together in a
  consistent snapshot.
- **Checkpoint and snapshot options.** The `vacuum` command includes a
  checkpoint. SQLite's `VACUUM INTO` creates a separate snapshot.
- Measure timings on the target hardware because the machine and cache affect
  results.
- `--wall-pages 1` caps discovery per account, allowing pending uploads while
  withholding full-sync completion. See
  [page budget and completion](./discovery-and-queue.md#page-budget-and-completion).
- Albums reaching the split threshold split older calendar years into tracked
  shards in `album_shards` (see
  [year-sharded overflow albums](./uploading-and-albums.md#year-sharded-overflow-albums));
  numbered overflow albums from `add_to_album` remain a fallback only when a
  single call exceeds the per-album item limit.

**Where it lives.**

- [`core.rs`](../../crates/w2g-db/src/core.rs) and
  [`readonly.rs`](../../crates/w2g-db/src/readonly.rs) — `SyncDatabase` facade,
  schema gate, integrity checks, `VACUUM` maintenance, `ReadOnlyDb`, bounded
  `ReadOnlyPool`, and `require_current_schema`.
- [`schema.rs`](../../crates/w2g-db/src/schema.rs) and
  [`rows.rs`](../../crates/w2g-db/src/rows.rs) — current-schema DDL, indexes,
  pragmas, gate helpers, persisted row types, and upsert statements.
- [`constants.rs`](../../crates/w2g-core/src/constants.rs) and
  [`models.rs`](../../crates/w2g-core/src/models.rs) — `SCHEMA_VERSION`,
  `PHOTO_*`, `POST_*`, `CAPTION_APPLIED`, and typed status enums (`PhotoStatus`,
  `PostStatus`, `CaptionStatus`, `RunStatus`).
- [`tx_mutations.rs`](../../crates/w2g-db/src/tx_mutations.rs),
  [`values.rs`](../../crates/w2g-db/src/values.rs), and the domain stores in
  [`albums.rs`](../../crates/w2g-db/src/albums.rs),
  [`album_covers.rs`](../../crates/w2g-db/src/album_covers.rs),
  [`metadata.rs`](../../crates/w2g-db/src/metadata.rs),
  [`discovery.rs`](../../crates/w2g-db/src/discovery.rs),
  [`photos.rs`](../../crates/w2g-db/src/photos.rs),
  [`runs.rs`](../../crates/w2g-db/src/runs.rs),
  [`job_runs.rs`](../../crates/w2g-db/src/job_runs.rs), and
  [`repair_jobs.rs`](../../crates/w2g-db/src/repair_jobs.rs).

## Run safety

**Decision.** Take the OS run lock before a pipeline run or schema upgrade.
Read-only handles and `SyncDatabase::open_existing` require the current schema.

**Context.** Two overlapping runs would duplicate uploads and interleave writes
to the same rows. A mismatched database would fail later in the middle of a
batch with records already half written.

### The single-instance lock

[`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs) defines the CLI
lock policy. [`cli/mod.rs`](../../crates/weibo2gphotos/src/cli/mod.rs) declares
the flags. Studio sync/watch/album writes follow the same protocol
([`jobs_sync.rs`](../../crates/weibo2gphotos/src/desktop/jobs_sync.rs),
[`config_service.rs`](../../crates/weibo2gphotos/src/desktop/config_service.rs));
maintenance follows `classify_and_lock_maint_job` in
[`jobs_maintenance.rs`](../../crates/weibo2gphotos/src/desktop/jobs_maintenance.rs).

| CLI job | DB run lock | Maintenance lock |
| :--- | :--- | :--- |
| Paired live maintenance mutation (CLI) | First | Second |
| Foreground sync, including `sync --dry-run` | Yes | No |
| Album writes (`album set` / `album remove`, Studio album edit) | Yes, after the config OS lock | No |
| CLI `album split` (live) | Yes | No |
| Database maintenance such as `vacuum` and `rebuild-indexes` | Yes | No |
| Live search pass (CLI or Studio) | First | Second |
| Studio maint lanes (`archive-to-trash`, `restore-trash`, `set-covers`, `set-sort-order`) | No | Yes |
| Studio or scheduled shard repair | First | Second |
| Maintenance preview (`--dry-run` or `prune-shells` / `remove-items` without `--apply`) | No | No |

- **Lock order.** `.weibo2gphotos.lock` before `.gphotos_maint.lock`, released
  in reverse; if the second acquire fails, the first is released immediately.
  Album writes: config mutex (Studio) → config OS lock → run lock. Sync/watch:
  run lock alone, never the config OS lock under it.
- **Snapshot under the lock.** Foreground sync and Studio `start_sync` /
  `start_watch_sync` take the run lock before loading settings and albums. The
  worker holds the lock through the run. Album writes hold it through the
  mutation. Watch commits and retries use the current UID-to-album map, so a
  rename during polling routes work to the current album.
- **Contention.** Run lock: exit `2` (text/JSON) / Studio `Conflict`, with
  holder and lock path. Config OS lock: exit `1`.
- **Search.** Live Search & Trash and Search & Archive hold both locks through
  target selection and the remote write; previews hold neither.
- **Search budget.** [`RpcBudget`](../../crates/w2g-gphotos/src/search.rs) uses
  `File::try_lock()` on `.search_rpc_budget.lock` while reserving a call. It
  saves timestamps atomically in `.search_rpc_budget.json` under `app_home`.
  Search previews share this budget.

#### Account resets and reports

- `reset-account` requires an existing database. `reset-account --dry-run` uses
  a read-only handle and can run alongside sync.
- `reset-account --mode discovery` and lock-free reports skip the DB run lock.
  Short writes serialize against the sync writer through the busy timeout.
- `reset-account --mode wipe` atomically deletes the UID's `posts`, `photos`,
  the `users` row, stale cover picks, and late-photo Watch state while
  preserving `albums`.
- `stop` never opens the database.

#### Process lock lifetime

- The lock is an OS advisory byte-range lock (`LockFileEx` with
  `LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY` on Windows). A crashed
  process releases it automatically.
- The lock file is never unlinked on release. Unlinking it while another process
  holds an open handle could produce two independent lock files.
- On Windows the locked byte sits at a fixed offset past the holder text. The
  holder text at the start of the file (`pid=<pid> started=...`) stays readable
  by a competing process and records the PID and start time.
- An in-process registry rejects a second `ProcessLock` for the same path.
  Windows lets a second handle of the same process lock the same byte, so the
  registry guards against self-reentry.

### The schema gate

- Database opens on both writable and read-only handles verify
  `PRAGMA user_version` and the required tables before serving reads or writes.
- Back up `state.sqlite3` before upgrading. The upgrade is one-way. A previous
  binary will refuse the migrated file.
- Under the run lock, `SyncDatabase::open` and `open_existing_for_upgrade`
  can upgrade the previous schema. The migration, required-table checks,
  missing-index repair and version stamp share one transaction. A failure rolls
  back the whole step. Other non-current versions are rejected. Only `open`
  can create a file.
- Start Desktop Studio or run `weibo2gphotos rebuild-indexes` to upgrade.
  If another process holds the lock at startup, Studio can retry on the next
  sync. Sync (including `--dry-run`) upgrades before loading configured albums.
  Discovery resets, scheduler probes and History writes never upgrade the file.
- A current-schema database with missing indexes can be repaired in place with
  `weibo2gphotos rebuild-indexes`, which recreates missing indexes, then runs
  `REINDEX` and `ANALYZE`; data rows are never rewritten by it.
- When `state.sqlite3` is missing, `db_version_token` returns a fixed hash of
  `main:missing;` (the literal `"missing"` appears only as the Desktop Studio
  app-state `db_version`), `ReadOnlyDb`/`ReadOnlyPool` opens fail with
  `DbError::NotFound`, and Desktop Studio read helpers return empty payloads
  without creating a database file.

#### Rollback to a previous build

1. Before upgrading, keep the previous executable and a private backup. Stop
   active jobs, quit Studio and stop scheduled or service-managed starts.
   Verify no Studio, CLI sync, watcher or maintenance process uses the actual
   database or config paths. Copy the stopped app home, including
   `config.toml`, Studio preferences, `state.sqlite3` and any SQLite WAL/SHM
   sidecars. If `--db` or `--config` selects files elsewhere, or the files are
   symlinks, also back up their resolved physical files and database sidecars,
   not just the links. Keep credential stores and backups private.
2. Verify the backup before upgrading: make a separate copy, point the previous
   executable at that copy and run `check-db`, `album list` and `stats` to
   confirm integrity and expected counts. If using `--db` or `--config`,
   explicitly point them to the copied files. Upgrade the original home with
   the new build only after verification; keep the backup and previous
   executable until the new build passes its release checks.
3. To roll back, stop the new build and keep its upgraded files intact. Copy
   the pre-upgrade backup to a separate restored home and use the previous
   executable with `--home`. Point any explicit `--db` or `--config` paths
   at the restored physical copies, never the upgraded files or a symlink
   back to them. Repeat the integrity and count checks before opening Studio
   or running sync. The previous executable must not open or alter the upgraded
   database.
4. A database rollback does not reverse Google Photos operations. Keep
   automatic sync, Watch and scheduled Archive/Trash stopped until you account
   for uploads, bindings and cleanup actions after the backup. Reconcile any
   differences before resuming live work; old local history can otherwise
   cause duplicate uploads or outdated cleanup scope.

For the v20 → v21 transition, the offline
[`check-schema-rollback.sh`](../../.github/scripts/check-schema-rollback.sh)
fixture runs on Linux with Bash and Python 3:

```sh
bash .github/scripts/check-schema-rollback.sh /path/to/v20/weibo2gphotos /path/to/v21/weibo2gphotos
```

It creates a temporary home with two synthetic albums and three UIDs using the
old build, verifies a copy of the stopped-home backup, upgrades only the live
fixture with `rebuild-indexes`, checks that the old build refuses both read
and write access to v21, and verifies integrity, album configuration, statistics
and settings after restoring the backup to another temporary home. This does
not exercise a native window, photo uploads or remote mutations.

**Consequences.**

- A stale lock file on disk does not block a run, because only a live holder
  locks the byte. Keeping the file on disk prevents a second process from
  locking a different inode.

**Where it lives.**

- [`lock.rs`](../../crates/weibo2gphotos/src/platform/lock.rs) — `ProcessLock`
  and lock path resolution.
- [`cli/mod.rs`](../../crates/weibo2gphotos/src/cli/mod.rs) and
  [`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs) — lock
  acquisition (`with_lock`, `with_db_and_maint_locks`) and contention exit code.
- [`core.rs`](../../crates/w2g-db/src/core.rs) — schema gate and SQLite handle
  management.
- [`maintenance.rs`](../../crates/weibo2gphotos/src/cli/maintenance.rs) —
  database maintenance subcommands (`stats`, `status`, `check-db`, `vacuum`,
  `rebuild-indexes`, `reset-account`).
- [`desktop/ipc.rs`](../../crates/weibo2gphotos/src/desktop/ipc.rs) —
  `.weibo2gphotos.app.lock` endpoint discovery and `stop` IPC, running without
  opening `state.sqlite3`.
- [`search_trash.rs`](../../crates/w2g-sync/src/maint/search_trash.rs) — keyword
  and collection searches that share the
  [RPC budget](../../crates/w2g-gphotos/src/search.rs). Live searches acquire
  the DB run lock before the maintenance lock.
