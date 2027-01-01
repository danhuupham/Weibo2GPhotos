# Codebase map by task

[Documentation](README.md) · [Source of truth](#source-of-truth) ·
[Task map](#task-map) · [Focused routes](#focused-routes) ·
[Offline tests](#offline-tests) · [Skills](#skills)

Start with [`AGENTS.md`](../AGENTS.md), then select one task below. Read the
linked owner and relevant design section, not every crate or document. For long
files, locate headings or symbols first (`rg -n '^#{2,4} ' docs/design/desktop-studio-ui.md`
or `rg -n 'symbol' crates/w2g-studio/src`) and read the matching range. Use
[focused tests](#focused-routes), and [compact CLI reports](cli-and-automation.md#inspect-local-state-with-small-reports)
when investigating behavior without Studio.

## Source of truth

- **CLI flags** — [`cli.rs`](../crates/weibo2gphotos/src/cli.rs) · [`cli/args.rs`](../crates/weibo2gphotos/src/cli/args.rs)
- **`config.toml`** — [`config.rs`](../crates/w2g-core/src/config.rs),
  [`config_profiles.rs`](../crates/w2g-core/src/config_profiles.rs) and
  [`desktop_config.rs`](../crates/w2g-platform/src/desktop_config.rs)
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
| **Look up Sino-Vietnamese names**<br>[Profiles](design/configuration-and-profiles.md#per-album-profiles) | `w2g-desktop` › [`services/sino_vietnamese.rs`](../crates/w2g-desktop/src/services/sino_vietnamese.rs) |
| **Authenticate and fetch media** (`auth`)<br>[Sessions](design/operations.md#pacing-and-session-verification) · [CDN requests](design/operations.md#sina-cdn-ingestion) · [Sizes](reference/sina-cdn.md) | `w2g-core` › [`credentials.rs`](../crates/w2g-core/src/credentials.rs) · [`sina_cdn.rs`](../crates/w2g-core/src/sina_cdn.rs)<br>`w2g-weibo` › [`session.rs`](../crates/w2g-weibo/src/session.rs) · [`qr_login.rs`](../crates/w2g-weibo/src/qr_login.rs) · [`client.rs`](../crates/w2g-weibo/src/client.rs) · [`cdn.rs`](../crates/w2g-weibo/src/cdn.rs)<br>`w2g-gphotos` › [`auth.rs`](../crates/w2g-gphotos/src/auth.rs) · [`embedded_auth.rs`](../crates/w2g-gphotos/src/embedded_auth.rs)<br>`w2g-platform` › [`keyring.rs`](../crates/w2g-platform/src/keyring.rs)<br>`weibo2gphotos` › [`cli/auth.rs`](../crates/weibo2gphotos/src/cli/auth.rs)<br>`w2g-studio-settings` › [`weibo_qr.rs`](../crates/w2g-studio-settings/src/weibo_qr.rs) · [`google_auth.rs`](../crates/w2g-studio-settings/src/google_auth.rs) |
| **Index walls and drain the queue**<br>[Resumption](design/discovery-and-queue.md#incremental-catch-up-and-discovery-resumption) · [Queue](design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue) | `w2g-sync` › [`discovery.rs`](../crates/w2g-sync/src/discovery.rs)<br>`w2g-weibo` › [`feed.rs`](../crates/w2g-weibo/src/feed.rs) |

### Media and uploads

| Task and design | Crates and entry points |
| :--- | :--- |
| **Screen previews before `/large`**<br>[YuNet](design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection) · [Ratios](design/screening-and-deduplication.md#photographic-aspect-ratio-filtering) · [GIFs](design/screening-and-deduplication.md#gif-filtering) | `w2g-sync` › [`screen.rs`](../crates/w2g-sync/src/screen.rs)<br>`w2g-media` › [`decode.rs`](../crates/w2g-media/src/decode.rs) · [`yunet.rs`](../crates/w2g-media/src/yunet.rs) |
| **Find visual duplicates**<br>[pHash](design/screening-and-deduplication.md#visual-deduplication-via-phash) | `w2g-media` › [`phash_index.rs`](../crates/w2g-media/src/phash_index.rs)<br>`w2g-sync` › [`arbitrate.rs`](../crates/w2g-sync/src/dedup/arbitrate.rs) |
| **Name and date files**<br>[Names](design/media-formats.md#file-names) · [EXIF](design/media-formats.md#exif-timestamps-and-the-display-time-zone) · [Order](design/media-formats.md#photo-order-inside-a-post) | `w2g-core` › [`media_magic.rs`](../crates/w2g-core/src/media_magic.rs)<br>`w2g-media` › [`exif_mutate.rs`](../crates/w2g-media/src/exif_mutate.rs) |
| **Package Live Photos**<br>[Muxing](design/media-formats.md#live-photo-muxing) · [Failures](design/media-formats.md#companion-clip-failures) · [Sources](design/media-formats.md#companion-clip-sources) | `w2g-motion-photo` › [`lib.rs`](../crates/w2g-motion-photo/src/lib.rs)<br>`w2g-sync` › [`screen/live.rs`](../crates/w2g-sync/src/screen/live.rs) |
| **Upload and split albums**<br>[Membership](design/uploading-and-albums.md#google-photos-album-deduplication) · [Shards](design/uploading-and-albums.md#year-sharded-overflow-albums) · [RPCs](reference/gphotos-rpc.md) | `w2g-gphotos` › [`uploader.rs`](../crates/w2g-gphotos/src/uploader.rs) · [`rpc/client.rs`](../crates/w2g-gphotos/src/rpc/client.rs)<br>`w2g-db` › [`album_shards.rs`](../crates/w2g-db/src/album_shards.rs)<br>`w2g-sync` › [`album_split.rs`](../crates/w2g-sync/src/maint/album_split.rs) |
| **Score photos and apply metadata**<br>[Scoring](design/metadata-and-covers.md#the-photo-score) · [Background work](design/uploading-and-albums.md#post-batch-background-work) | `w2g-media` › [`photo_scorer.rs`](../crates/w2g-media/src/photo_scorer.rs)<br>`w2g-sync` › [`commit/metadata.rs`](../crates/w2g-sync/src/commit/metadata.rs)<br>`w2g-gphotos` › [`metadata/captions.rs`](../crates/w2g-gphotos/src/metadata/captions.rs) |
| **Review covers and sort albums**<br>[Review](design/metadata-and-covers.md#the-cover-review) · [Order](design/metadata-and-covers.md#album-sort-order) | `w2g-sync` › [`cover_picker.rs`](../crates/w2g-sync/src/maint/cover_picker.rs) · [`set_covers.rs`](../crates/w2g-sync/src/maint/set_covers.rs)<br>`w2g-db` › [`album_covers.rs`](../crates/w2g-db/src/album_covers.rs)<br>`w2g-gphotos` › [`collections.rs`](../crates/w2g-gphotos/src/collections.rs) |

### Studio and operations

| Task and design | Crates and entry points |
| :--- | :--- |
| **Shell, toolbar and navigation** · [Shortcuts and layout](design/desktop-studio-ui.md#shell-layout-and-shortcuts) | `w2g-studio` › [root](../crates/w2g-studio/src/root.rs) · [navigation](../crates/w2g-studio/src/root/navigation.rs) · [chrome](../crates/w2g-studio/src/root/chrome.rs) |
| **Window size and tray** · [Native window](design/desktop-studio-ui.md#window-tray-and-loopback-ipc-safety) | `w2g-studio` › [window host](../crates/w2g-studio/src/shell/window.rs) · `w2g-studio-core` › [preferences](../crates/w2g-studio-core/src/preferences.rs) |
| **Dashboard and charts** · [Dashboard](design/desktop-studio-ui.md#dashboard) | `w2g-studio-monitor` › [view](../crates/w2g-studio-monitor/src/dashboard/view.rs) · [metrics](../crates/w2g-studio-monitor/src/dashboard/metrics.rs) · [controls](../crates/w2g-studio-monitor/src/dashboard/controls.rs) · `w2g-desktop` › [overview cache](../crates/w2g-desktop/src/dashboard_cache.rs) |
| **Activity, History and Issues** · [Active jobs](design/desktop-studio-ui.md#active-jobs) | `w2g-studio` › [activity sheet](../crates/w2g-studio/src/activity_sheet.rs) · `w2g-studio-monitor` › [activity](../crates/w2g-studio-monitor/src/activity.rs) · [history](../crates/w2g-studio-monitor/src/history.rs) · [issues](../crates/w2g-studio-monitor/src/issues.rs) |
| **Console progress and logs** · [Reports](design/operations.md#the-periodic-progress-report) · [Logs](design/operations.md#logging-and-encoding) | `w2g-sync` › [progress report](../crates/w2g-sync/src/progress/report.rs) |
| **Personal workflow** · [Agent guide](agent-integration.md#use-a-personal-workflow) | `w2g-platform` › [private storage](../crates/w2g-platform/src/workflow.rs) · `w2g-studio-settings` › [editor](../crates/w2g-studio-settings/src/workflow.rs) · `weibo2gphotos` › [CLI](../crates/weibo2gphotos/src/cli/dispatch.rs) · [MCP](../crates/weibo2gphotos/src/cli/mcp.rs) |
| **Edit global library settings**<br>[Studio settings](user-guide.md#which-settings-can-i-edit-in-studio) · [CLI settings](cli-and-automation.md#edit-global-settings) | `w2g-studio-settings` › [page drafts](../crates/w2g-studio-settings/src/library.rs) · [controls](../crates/w2g-studio-settings/src/library/view.rs)<br>`w2g-desktop` › [group saves and conflict checks](../crates/w2g-desktop/src/config_service/library.rs)<br>`weibo2gphotos` › [CLI commands](../crates/weibo2gphotos/src/cli/config.rs) |
| **General, schedule and appearance settings** · [Settings](design/desktop-studio-ui.md#settings) | `w2g-studio-settings` › [state](../crates/w2g-studio-settings/src/state.rs) · [actions](../crates/w2g-studio-settings/src/actions.rs) · [view](../crates/w2g-studio-settings/src/view.rs) · `w2g-studio-core` › [theme](../crates/w2g-studio-core/src/theme.rs) · [locale](../crates/w2g-studio-core/src/locale.rs) |
| **Photo grid, Loupe and cleanup** · [Photos](design/desktop-studio-ui.md#photos) | `w2g-studio-photos` › [gallery](../crates/w2g-studio-photos/src/view/gallery.rs) · [Loupe](../crates/w2g-studio-photos/src/loupe.rs) · [cleanup](../crates/w2g-studio-photos/src/cleanup.rs) |
| **Album roster, binding and covers** · [Albums](design/desktop-studio-ui.md#albums) · [Cover review](design/metadata-and-covers.md#the-cover-review) | `w2g-studio-albums` › [roster](../crates/w2g-studio-albums/src/roster.rs) · [cover actions](../crates/w2g-studio-albums/src/cover/actions.rs) · [binding](../crates/w2g-studio-albums/src/cover/binding.rs) · `w2g-studio-monitor` › [album status](../crates/w2g-studio-monitor/src/album_status.rs) |
| **Sync run plan** (`sync --plan`) · [Run policy](design/sync-policy-boundaries.md#run-policy) | `w2g-sync` › [planner](../crates/w2g-sync/src/run_plan.rs) · `w2g-studio-core` › [plan dialog](../crates/w2g-studio-core/src/sync_plan.rs) · [planner tests](../crates/w2g-sync/tests/it/sync_run_plan.rs) |
| **Use Studio data and Live Feed Watch from the CLI**<br>[Commands](cli-and-automation.md#use-studio-workflows-from-the-cli) | `weibo2gphotos` › [`cli/headless.rs`](../crates/weibo2gphotos/src/cli/headless.rs)<br>`w2g-desktop` › [`watcher.rs`](../crates/w2g-desktop/src/watcher.rs) · [polling](../crates/w2g-desktop/src/watcher/poll.rs) · [dispatch](../crates/w2g-desktop/src/watcher/dispatch.rs) |
| **Control Studio sync** (`sync --background`, `stop`)<br>[Shutdown](design/operations.md#graceful-shutdown) · [IPC](design/operations.md#desktop-studio-lifecycle-and-ipc-control) · [Prefetch](design/discovery-and-queue.md#the-prefetched-batch-pipeline) | `w2g-sync` › [`scheduler/run.rs`](../crates/w2g-sync/src/scheduler/run.rs)<br>`w2g-desktop` › [`runtime.rs`](../crates/w2g-desktop/src/runtime.rs) · [`ipc.rs`](../crates/w2g-desktop/src/ipc.rs)<br>`weibo2gphotos` › [sync handlers](../crates/weibo2gphotos/src/cli/dispatch/sync_handlers.rs) · [IPC control](../crates/weibo2gphotos/src/cli/dispatch/ipc_control.rs) |
| **Schedule jobs and maintenance**<br>[Trash](design/configuration-and-profiles.md#search-based-trash) · [Startup](design/operations.md#built-in-scheduler-and-windows-startup) · [RPCs](reference/gphotos-rpc.md) | `w2g-sync` › [`search_trash.rs`](../crates/w2g-sync/src/maint/search_trash.rs)<br>`w2g-gphotos` › [`search.rs`](../crates/w2g-gphotos/src/search.rs)<br>`weibo2gphotos` › [`cli/maintenance.rs`](../crates/weibo2gphotos/src/cli/maintenance.rs)<br>`w2g-desktop` › [`scheduler.rs`](../crates/w2g-desktop/src/scheduler.rs) · [schedule updates](../crates/w2g-desktop/src/runtime/schedule.rs) · [maintenance lanes](../crates/w2g-desktop/src/jobs/maintenance_lane.rs)<br>`w2g-platform` › [`startup.rs`](../crates/w2g-platform/src/startup.rs) |
| **Change storage or locking**<br>[Database](design/storage-and-run-safety.md#the-state-database) · [Schema gate](design/storage-and-run-safety.md#the-schema-gate) · [Locks](design/storage-and-run-safety.md#run-safety) | `w2g-db` › [`schema.rs`](../crates/w2g-db/src/schema.rs) · [`core.rs`](../crates/w2g-db/src/core.rs)<br>`w2g-platform` › [`lock.rs`](../crates/w2g-platform/src/lock.rs) |

### Workspace

| Task and design | Crates and entry points |
| :--- | :--- |
| **Check boundaries, versions, lints and CI**<br>[Architecture](design/architecture.md#rust-first-architecture) · [Version policy](design/architecture.md#technology-and-version-policy) · [Lint policy](design/architecture.md#strict-lint-governance) | `xtask` › [`xtask/main.rs`](../crates/xtask/src/main.rs) · [`check_docs.rs`](../crates/xtask/src/check_docs.rs)<br>Workspace › [`Cargo.toml`](../Cargo.toml) · [`clippy.toml`](../clippy.toml) · [`ci.yml`](../.github/workflows/ci.yml) |
| **Change MCP tools or exported AI skills** · [Agent integration](agent-integration.md#install-or-read-the-public-skills) | `weibo2gphotos` › [tool contracts](../crates/weibo2gphotos/src/cli/mcp/tools.rs) · [MCP server](../crates/weibo2gphotos/src/cli/mcp.rs) · [skill export](../crates/weibo2gphotos/src/cli/agent_skills.rs) · [MCP client tests](../crates/weibo2gphotos/tests/standalone_mcp.rs) · [CLI skill tests](../crates/weibo2gphotos/tests/agent_skills_cli.rs) |
| **Guard agent actions**<br>[Run safety](design/storage-and-run-safety.md#run-safety) | `w2g-guard-hook` › [`guard_hook.rs`](../crates/w2g-guard-hook/src/guard_hook.rs) · [`evaluate.rs`](../crates/w2g-guard-hook/src/guard_hook/evaluate.rs)<br>[`guard_command.ps1`](../.agents/hooks/guard_command.ps1) |

Use each library crate's `lib.rs` as its public entry point (`xtask` is
binary-only, with no `lib.rs`). The task runner starts in
[`xtask/main.rs`](../crates/xtask/src/main.rs). The application also has a
[CLI entry point](../crates/weibo2gphotos/src/main.rs) and a
[Studio launcher](../crates/weibo2gphotos/src/bin/weibo2gphotos-studio.rs).
Check the [crate boundaries](design/architecture.md#crate-layer-topology)
before adding a dependency. Use `rg` or `fd` within a crate to find related
files.

## Focused routes

These starting points pair a design decision with its source files and a first
offline check.

### Shutdown and buffering

[Prefetched batches](design/discovery-and-queue.md#the-prefetched-batch-pipeline)
· [`ready_pool.rs`](../crates/w2g-sync/src/scheduler/ready_pool.rs) ·
[`abort.rs`](../crates/w2g-sync/src/scheduler/abort.rs) ·
[Prefetch admission](../crates/w2g-sync/src/scheduler/streaming_prefetch/admission.rs) ·
[Upload slots](../crates/w2g-sync/src/scheduler/streaming_upload/slot_gate.rs)

```powershell
python -B .github/scripts/dev-check.py test w2g-sync streaming_ready_pool:: --test it
```

### Upload recovery

[Upload failures](design/uploading-and-albums.md#upload-failures) ·
[`commit/lifecycle.rs`](../crates/w2g-sync/src/commit/lifecycle.rs) ·
[`checkpoints.rs`](../crates/w2g-db/src/photos/checkpoints.rs) ·
[Batch persistence](../crates/w2g-sync/src/commit/batch/persist.rs)

```powershell
python -B .github/scripts/dev-check.py test w2g-sync scheduler_rotation::tests::lost_commit_reply --test it
python -B .github/scripts/dev-check.py test w2g-sync batch_commit:: --test it
```

### Album overrides

[Per-album profiles](design/configuration-and-profiles.md#per-album-profiles)
span the editor and persistence layers.

- **Editor** —
  [`draft.rs`](../crates/w2g-studio-albums/src/draft.rs)
  (`AlbumDraft`) and
  [profile editor](../crates/w2g-studio-albums/src/view/editor.rs)
- **Profiles and storage** —
  [`album_profile.rs`](../crates/w2g-core/src/config_profiles/album_profile.rs),
  [`rows.rs`](../crates/w2g-db/src/rows.rs),
  [`crud.rs`](../crates/w2g-db/src/albums/crud.rs)
- **Screening** — [`sync_run.rs`](../crates/w2g-sync/src/sync_run.rs),
  [`face_filter.rs`](../crates/w2g-media/src/face_filter.rs)

```powershell
python -B .github/scripts/dev-check.py test w2g-core config_and_sort:: --test it
python -B .github/scripts/dev-check.py test w2g-sync album_screening:: --test it
python -B .github/scripts/dev-check.py test w2g-studio-albums draft:: --lib --studio
```

### Shard repair

[Year shards](design/uploading-and-albums.md#year-sharded-overflow-albums) ·
[`album_shards.rs`](../crates/weibo2gphotos/src/cli/album_shards.rs) ·
[`repair.rs`](../crates/w2g-sync/src/maint/album_split/repair.rs) ·
[`repair_jobs.rs`](../crates/w2g-db/src/repair_jobs.rs)

```powershell
python -B .github/scripts/dev-check.py test w2g-sync maintenance::tests::split_repair::album_repair --test it
python -B .github/scripts/dev-check.py test w2g-sync repair_fencing:: --test it
python -B .github/scripts/dev-check.py test w2g-db repair_jobs --test it
```

## Offline tests

Run the scoped helper from the repository root for filtered tests so a stale
test name cannot silently pass. Run `cargo test --locked -p <crate>` or
`cargo nextest run -p <crate>` for an entire headless package. Most integration tests live under
`crates/<crate>/tests/`.
For Studio, start with the matching cross-workspace test file in
[`crates/w2g-studio/tests/ui/`](../crates/w2g-studio/tests/ui); e.g.,
filter Dashboard tests with `python -B .github/scripts/dev-check.py studio dashboard::`.
The [development tools](../CONTRIBUTING.md#development-tools) table covers
other scoped checks and the full gate.

| Area | Selected test suites |
| :--- | :--- |
| Core, settings and database | [`runtime.rs`](../crates/w2g-core/tests/it/runtime.rs) · [`config_and_sort.rs`](../crates/w2g-core/tests/it/config_and_sort.rs) · [`it/main.rs`](../crates/w2g-db/tests/it/main.rs) |
| Sync pipeline | [`pipeline_and_screen.rs`](../crates/w2g-sync/tests/it/pipeline_and_screen.rs) · [`batch_commit.rs`](../crates/w2g-sync/tests/it/batch_commit.rs) · [`dedup_rollback.rs`](../crates/w2g-sync/tests/it/dedup_rollback.rs) · [`streaming_ready_pool.rs`](../crates/w2g-sync/tests/it/streaming_ready_pool.rs) |
| Media and RPCs | [`it/main.rs`](../crates/w2g-media/tests/it/main.rs) · [`rpc_protocol.rs`](../crates/w2g-gphotos/tests/it/rpc_protocol.rs) · [`rpc_transport.rs`](../crates/w2g-gphotos/tests/it/rpc_transport.rs) · [`fe_maintenance_rpc.rs`](../crates/w2g-gphotos/tests/it/fe_maintenance_rpc.rs) |
| Weibo client | [`feed.rs`](../crates/w2g-weibo/tests/it/feed.rs) · [`find_uid.rs`](../crates/w2g-weibo/tests/it/find_uid.rs) · [`parser.rs`](../crates/w2g-weibo/tests/it/parser.rs) · [`session_and_client.rs`](../crates/w2g-weibo/tests/it/session_and_client.rs) · [`weibo_follow.rs`](../crates/w2g-weibo/tests/it/weibo_follow.rs) |
| CLI, Studio and guard | [`maintenance_cli.rs`](../crates/weibo2gphotos/tests/it/maintenance_cli.rs) · [`desktop.rs`](../crates/w2g-desktop/tests/it/desktop.rs) · [`dashboard_cache.rs`](../crates/w2g-desktop/tests/it/dashboard_cache.rs) · [`ui/main.rs`](../crates/w2g-studio/tests/ui/main.rs) · [`it/main.rs`](../crates/w2g-guard-hook/tests/it/main.rs) |

The full set lives under `crates/*/tests/`.

## Skills

Use the [shared agent skills](README.md#shared-agent-skills) for development and
operational workflows.
