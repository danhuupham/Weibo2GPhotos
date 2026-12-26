# Codebase map by task

[Documentation](README.md) · [Source of truth](#source-of-truth) ·
[Task map](#task-map) · [Focused routes](#focused-routes) ·
[Offline tests](#offline-tests) · [Skills](#skills)

Use [`AGENTS.md`](../AGENTS.md) for repository rules. Each task links to its
design decisions and source modules. See the
[agent workflow](README.md#for-agents) and [offline tests](#offline-tests) for
verification.

## Source of truth

- **CLI flags** — [`cli/mod.rs`](../crates/weibo2gphotos/src/cli/mod.rs)
- **`config.toml`** — [`config.rs`](../crates/w2g-core/src/config.rs),
  [`config_profiles.rs`](../crates/w2g-core/src/config_profiles.rs) and
  [`desktop_config.rs`](../crates/weibo2gphotos/src/platform/desktop_config.rs)
- **`state.sqlite3`** — [`SCHEMA_VERSION`](../crates/w2g-core/src/constants.rs),
  [`schema.rs`](../crates/w2g-db/src/schema.rs) and `require_current_schema` in
  [`readonly.rs`](../crates/w2g-db/src/readonly.rs)

## Task map

[Accounts and discovery](#accounts-and-discovery) ·
[Media and uploads](#media-and-uploads) ·
[Studio and operations](#studio-and-operations) · [Workspace](#workspace)

### Accounts and discovery

| Task and design | Crates and entry points |
| :--- | :--- |
| **Choose albums, UIDs and follows** (`album`, `--album`, `--uids`)<br>[Profiles](design/configuration-and-profiles.md#per-album-profiles) | `w2g-core` › [`config_profiles.rs`](../crates/w2g-core/src/config_profiles.rs)<br>`w2g-db` › [`albums.rs`](../crates/w2g-db/src/albums.rs)<br>`w2g-weibo` › [`find_uid.rs`](../crates/w2g-weibo/src/find_uid.rs) |
| **Look up Sino-Vietnamese names**<br>[Profiles](design/configuration-and-profiles.md#per-album-profiles) | `weibo2gphotos` › [`sino_vietnamese.rs`](../crates/weibo2gphotos/src/services/sino_vietnamese.rs) |
| **Authenticate and fetch media** (`auth`)<br>[Sessions](design/operations.md#pacing-and-session-verification) · [CDN requests](design/operations.md#sina-cdn-ingestion) · [Sizes](reference/sina-cdn.md) | `w2g-core` › [`credentials.rs`](../crates/w2g-core/src/credentials.rs) · [`sina_cdn.rs`](../crates/w2g-core/src/sina_cdn.rs)<br>`w2g-weibo` › [`session.rs`](../crates/w2g-weibo/src/session.rs) · [`qr_login.rs`](../crates/w2g-weibo/src/qr_login.rs) · [`client.rs`](../crates/w2g-weibo/src/client.rs) · [`cdn.rs`](../crates/w2g-weibo/src/cdn.rs)<br>`w2g-gphotos` › [`auth.rs`](../crates/w2g-gphotos/src/auth.rs) · [`embedded_auth.rs`](../crates/w2g-gphotos/src/embedded_auth.rs)<br>`weibo2gphotos` › [`platform/keyring.rs`](../crates/weibo2gphotos/src/platform/keyring.rs) · [`cli/auth.rs`](../crates/weibo2gphotos/src/cli/auth.rs) · [`desktop/gpui_ui/weibo_qr.rs`](../crates/weibo2gphotos/src/desktop/gpui_ui/weibo_qr.rs) · [`desktop/gpui_ui/google_auth.rs`](../crates/weibo2gphotos/src/desktop/gpui_ui/google_auth.rs) |
| **Index walls and drain the queue**<br>[Resumption](design/discovery-and-queue.md#incremental-catch-up-and-discovery-resumption) · [Queue](design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue) | `w2g-sync` › [`discovery/mod.rs`](../crates/w2g-sync/src/discovery/mod.rs)<br>`w2g-weibo` › [`feed.rs`](../crates/w2g-weibo/src/feed.rs) |

### Media and uploads

| Task and design | Crates and entry points |
| :--- | :--- |
| **Screen previews before `/large`**<br>[YuNet](design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection) · [Ratios](design/screening-and-deduplication.md#photographic-aspect-ratio-filtering) · [GIFs](design/screening-and-deduplication.md#gif-filtering) | `w2g-sync` › [`screen/mod.rs`](../crates/w2g-sync/src/screen/mod.rs)<br>`w2g-media` › [`decode.rs`](../crates/w2g-media/src/decode.rs) · [`yunet.rs`](../crates/w2g-media/src/yunet.rs) |
| **Find visual duplicates**<br>[pHash](design/screening-and-deduplication.md#visual-deduplication-via-phash) | `w2g-media` › [`phash_index.rs`](../crates/w2g-media/src/phash_index.rs)<br>`w2g-sync` › [`arbitrate.rs`](../crates/w2g-sync/src/dedup/arbitrate.rs) |
| **Name and date files**<br>[Names](design/media-formats.md#file-names) · [EXIF](design/media-formats.md#exif-timestamps-and-the-display-time-zone) · [Order](design/media-formats.md#photo-order-inside-a-post) | `w2g-core` › [`media_magic.rs`](../crates/w2g-core/src/media_magic.rs)<br>`w2g-media` › [`exif_mutate.rs`](../crates/w2g-media/src/exif_mutate.rs) |
| **Package Live Photos**<br>[Muxing](design/media-formats.md#live-photo-muxing) · [Failures](design/media-formats.md#companion-clip-failures) · [Sources](design/media-formats.md#companion-clip-sources) | `w2g-motion-photo` › [`lib.rs`](../crates/w2g-motion-photo/src/lib.rs)<br>`w2g-sync` › [`screen/live.rs`](../crates/w2g-sync/src/screen/live.rs) |
| **Upload and split albums**<br>[Membership](design/uploading-and-albums.md#google-photos-album-deduplication) · [Shards](design/uploading-and-albums.md#year-sharded-overflow-albums) · [RPCs](reference/gphotos-rpc.md) | `w2g-gphotos` › [`uploader.rs`](../crates/w2g-gphotos/src/uploader.rs) · [`rpc/client.rs`](../crates/w2g-gphotos/src/rpc/client.rs)<br>`w2g-db` › [`album_shards.rs`](../crates/w2g-db/src/album_shards.rs)<br>`w2g-sync` › [`album_split.rs`](../crates/w2g-sync/src/maint/album_split.rs) |
| **Score photos and apply metadata**<br>[Scoring](design/metadata-and-covers.md#the-photo-score) · [Background work](design/uploading-and-albums.md#post-batch-background-work) | `w2g-media` › [`photo_scorer.rs`](../crates/w2g-media/src/photo_scorer.rs)<br>`w2g-sync` › [`commit/metadata.rs`](../crates/w2g-sync/src/commit/metadata.rs)<br>`w2g-gphotos` › [`metadata/captions.rs`](../crates/w2g-gphotos/src/metadata/captions.rs) |
| **Review covers and sort albums**<br>[Review](design/metadata-and-covers.md#the-cover-review) · [Order](design/metadata-and-covers.md#album-sort-order) | `w2g-sync` › [`cover_picker.rs`](../crates/w2g-sync/src/maint/cover_picker.rs) · [`set_covers.rs`](../crates/w2g-sync/src/maint/set_covers.rs)<br>`w2g-db` › [`album_covers.rs`](../crates/w2g-db/src/album_covers.rs)<br>`w2g-gphotos` › [`collections.rs`](../crates/w2g-gphotos/src/collections.rs) |

### Studio and operations

| Task and design | Crates and entry points |
| :--- | :--- |
| **Build the UI or inspect progress**<br>[Studio architecture](design/desktop-studio-ui.md#studio-architecture) · [Runtime and verification](design/desktop-studio-ui.md#runtime-and-verification) · [Window/tray safety](design/desktop-studio-ui.md#window-tray-and-loopback-ipc-safety) · [Reports](design/operations.md#the-periodic-progress-report) · [Logs](design/operations.md#logging-and-encoding) | `weibo2gphotos` › [`desktop/gpui_ui/mod.rs`](../crates/weibo2gphotos/src/desktop/gpui_ui/mod.rs) · [`desktop/dashboard_cache.rs`](../crates/weibo2gphotos/src/desktop/dashboard_cache.rs)<br>`w2g-sync` › [`progress/report.rs`](../crates/w2g-sync/src/progress/report.rs) |
| **Use Studio data and Live Feed Watch from the CLI**<br>[Commands](cli-and-automation.md#use-studio-workflows-from-the-cli) | `weibo2gphotos` › [`cli/headless.rs`](../crates/weibo2gphotos/src/cli/headless.rs) · [`desktop/watcher.rs`](../crates/weibo2gphotos/src/desktop/watcher.rs) |
| **Control Studio sync** (`sync --background`, `stop`)<br>[Shutdown](design/operations.md#graceful-shutdown) · [IPC](design/operations.md#desktop-studio-lifecycle-and-ipc-control) · [Prefetch](design/discovery-and-queue.md#the-prefetched-batch-pipeline) | `w2g-sync` › [`scheduler/run.rs`](../crates/w2g-sync/src/scheduler/run.rs)<br>`weibo2gphotos` › [`desktop/runtime/mod.rs`](../crates/weibo2gphotos/src/desktop/runtime/mod.rs) · [`desktop/ipc.rs`](../crates/weibo2gphotos/src/desktop/ipc.rs) |
| **Schedule jobs and maintenance**<br>[Trash](design/configuration-and-profiles.md#search-based-trash) · [Startup](design/operations.md#built-in-scheduler-and-windows-startup) · [RPCs](reference/gphotos-rpc.md) | `w2g-sync` › [`search_trash.rs`](../crates/w2g-sync/src/maint/search_trash.rs)<br>`w2g-gphotos` › [`search.rs`](../crates/w2g-gphotos/src/search.rs)<br>`weibo2gphotos` › [`cli/maintenance.rs`](../crates/weibo2gphotos/src/cli/maintenance.rs) · [`desktop/scheduler.rs`](../crates/weibo2gphotos/src/desktop/scheduler.rs) · [`platform/startup.rs`](../crates/weibo2gphotos/src/platform/startup.rs) |
| **Change storage or locking**<br>[Database](design/storage-and-run-safety.md#the-state-database) · [Schema gate](design/storage-and-run-safety.md#the-schema-gate) · [Locks](design/storage-and-run-safety.md#run-safety) | `w2g-db` › [`schema.rs`](../crates/w2g-db/src/schema.rs) · [`core.rs`](../crates/w2g-db/src/core.rs)<br>`weibo2gphotos` › [`platform/lock.rs`](../crates/weibo2gphotos/src/platform/lock.rs) |

### Workspace

| Task and design | Crates and entry points |
| :--- | :--- |
| **Check boundaries, versions, lints and CI**<br>[Architecture](design/architecture.md#rust-first-architecture) · [Version policy](design/architecture.md#technology-and-version-policy) · [Lint policy](design/architecture.md#strict-lint-governance) | `xtask` › [`xtask/main.rs`](../crates/xtask/src/main.rs) · [`check_versions.rs`](../crates/xtask/src/check_versions.rs) · [`check_docs.rs`](../crates/xtask/src/check_docs.rs)<br>Workspace › [`Cargo.toml`](../Cargo.toml) · [`clippy.toml`](../clippy.toml) · [`ci.yml`](../.github/workflows/ci.yml) |
| **Guard agent actions**<br>[Run safety](design/storage-and-run-safety.md#run-safety) | `w2g-guard-hook` › [`lib.rs`](../crates/w2g-guard-hook/src/lib.rs)<br>[`guard_command.ps1`](../.agents/hooks/guard_command.ps1) |

Use each library crate's `lib.rs` as its public entry point (`xtask` is
binary-only, with no `lib.rs`). The task runner starts in
[`xtask/main.rs`](../crates/xtask/src/main.rs). The application also has a
[CLI entry point](../crates/weibo2gphotos/src/main.rs) and a
[Studio launcher](../crates/weibo2gphotos/src/bin/weibo2gphotos-studio.rs).
Check the [crate boundaries](design/architecture.md#four-layer-crate-topology)
before adding a dependency. Use `rg` or `fd` within a crate to find related
files.

## Focused routes

These starting points pair a design decision with its source files and a first
offline check.

### Shutdown and buffering

[Prefetched batches](design/discovery-and-queue.md#the-prefetched-batch-pipeline)
· [`ready_pool.rs`](../crates/w2g-sync/src/scheduler/ready_pool.rs) ·
[`abort.rs`](../crates/w2g-sync/src/scheduler/abort.rs)

```powershell
cargo test -p w2g-sync --test streaming_ready_pool
```

### Upload recovery

[Upload failures](design/uploading-and-albums.md#upload-failures) ·
[`commit/lifecycle.rs`](../crates/w2g-sync/src/commit/lifecycle.rs) ·
[`photos.rs`](../crates/w2g-db/src/photos.rs)

```powershell
cargo test -p w2g-sync --test scheduler_rotation lost_commit_reply
cargo test -p w2g-sync --test batch_commit attach
```

### Album overrides

[Per-album profiles](design/configuration-and-profiles.md#per-album-profiles)
span the editor and persistence layers.

- **Editor** —
  [`albums/draft.rs`](../crates/weibo2gphotos/src/desktop/gpui_ui/albums/draft.rs)
  (`AlbumDraft`) and
  [`albums/mod.rs`](../crates/weibo2gphotos/src/desktop/gpui_ui/albums/mod.rs)
- **Profiles and storage** —
  [`config_profiles.rs`](../crates/w2g-core/src/config_profiles.rs),
  [`rows.rs`](../crates/w2g-db/src/rows.rs)
- **Screening** — [`sync_run.rs`](../crates/w2g-sync/src/sync_run.rs),
  [`face_filter.rs`](../crates/w2g-media/src/face_filter.rs)

```powershell
cargo test -p w2g-core --test config_and_sort_tests
cargo test -p w2g-sync --test album_screening
cargo test -p weibo2gphotos --features gpui-studio --lib albums::draft
```

### Shard repair

[Year shards](design/uploading-and-albums.md#year-sharded-overflow-albums) ·
[`album_shards.rs`](../crates/weibo2gphotos/src/cli/album_shards.rs) ·
[`album_split.rs`](../crates/w2g-sync/src/maint/album_split.rs) ·
[`repair_jobs.rs`](../crates/w2g-db/src/repair_jobs.rs)

```powershell
cargo test -p w2g-sync --test maintenance_tests album_repair
cargo test -p w2g-sync --test repair_fencing
cargo test -p w2g-db --test db_tests repair_jobs
```

## Offline tests

Run `cargo test -p <crate>` or `cargo nextest run -p <crate>` from the
repository root. Most integration tests live under `crates/<crate>/tests/`.

| Area | Selected test suites |
| :--- | :--- |
| Core, settings and database | [`runtime_tests.rs`](../crates/w2g-core/tests/runtime_tests.rs) · [`config_and_sort_tests.rs`](../crates/w2g-core/tests/config_and_sort_tests.rs) · [`db_tests.rs`](../crates/w2g-db/tests/db_tests.rs) |
| Sync pipeline | [`pipeline_and_screen.rs`](../crates/w2g-sync/tests/pipeline_and_screen.rs) · [`batch_commit.rs`](../crates/w2g-sync/tests/batch_commit.rs) · [`dedup_rollback.rs`](../crates/w2g-sync/tests/dedup_rollback.rs) · [`streaming_ready_pool.rs`](../crates/w2g-sync/tests/streaming_ready_pool.rs) |
| Media and RPCs | [`phash_and_yunet.rs`](../crates/w2g-media/tests/phash_and_yunet.rs) · [`rpc_protocol_test.rs`](../crates/w2g-gphotos/tests/rpc_protocol_test.rs) · [`rpc_transport_test.rs`](../crates/w2g-gphotos/tests/rpc_transport_test.rs) · [`fe_maintenance_rpc_test.rs`](../crates/w2g-gphotos/tests/fe_maintenance_rpc_test.rs) |
| Weibo client | [`feed.rs`](../crates/w2g-weibo/tests/feed.rs) · [`find_uid.rs`](../crates/w2g-weibo/tests/find_uid.rs) · [`parser.rs`](../crates/w2g-weibo/tests/parser.rs) · [`session_and_client.rs`](../crates/w2g-weibo/tests/session_and_client.rs) · [`weibo_follow.rs`](../crates/w2g-weibo/tests/weibo_follow.rs) |
| CLI, Studio and guard | [`progress_maintenance_cli.rs`](../crates/weibo2gphotos/tests/progress_maintenance_cli.rs) · [`desktop_tests.rs`](../crates/weibo2gphotos/tests/desktop_tests.rs) · [`dashboard_cache_tests.rs`](../crates/weibo2gphotos/tests/dashboard_cache_tests.rs) · [`guard_hook_tests.rs`](../crates/w2g-guard-hook/tests/guard_hook_tests.rs) |

The full set lives under `crates/*/tests/`.

## Skills

Use the [shared agent skills](README.md#shared-agent-skills) for development and
operational workflows.
