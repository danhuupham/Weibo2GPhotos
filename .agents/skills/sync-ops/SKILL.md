---
name: sync-ops
description: >-
  Start a Weibo2GPhotos sync (background via Desktop Studio IPC or
  foreground/scoped), stop an active sync gracefully or forcefully, and
  inspect live run status, counters, or recent logs. Use when asked to start,
  stop, monitor, diagnose, or check sync progress.
---

# Sync operations

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use `--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`). Choose one flag per command.

Run commands with `.\target\release\weibo2gphotos.exe` (or `cargo run --release -p weibo2gphotos --`). Run start/stop immediately without state pre-checks (`status`/`check-db`) unless the user asked to inspect state first.

## Start a background sync

`sync --background` sends the authenticated `sync_start` NDJSON command over loopback TCP IPC (`127.0.0.1`) to the running Desktop Studio (reading port and token from `.weibo2gphotos.app.lock`).

> [!WARNING]
> Studio instances share a [lock per database directory](../../../docs/design/operations.md#cli-ipc-control).
> `--home`, `--config` and `--db` set paths for a new Studio process. A running
> instance keeps its own paths, even for a different database filename in that directory.
> Use foreground `sync` when the requested paths differ from Studio's.

### If Desktop Studio is already running

`sync --background`, `quit`, and `status --toon` return promptly from any shell tool (interactive or sandboxed); `stop` instead waits up to 180s for the job to drain — give it the 240s timeout below:

```powershell
if (Test-Path target\release\weibo2gphotos.exe) { .\target\release\weibo2gphotos.exe sync --background --toon } else { cargo run --release -p weibo2gphotos -- sync --background --toon }
```

### Cold-starting Desktop Studio in the background (Windows)

Launch the **windowless GUI launcher** `target\release\weibo2gphotos-studio.exe` (`#![windows_subsystem = "windows"]`) detached via `Start-Process` in the user's **interactive Windows session** (e.g. unsandboxed `pwsh` MCP or user terminal), wait briefly for `.weibo2gphotos.app.lock`, and then send `sync --background`:

```powershell
Start-Process -FilePath "$PWD\target\release\weibo2gphotos-studio.exe" `
  -ArgumentList "--home `"$PWD`" --minimized" `
  -WorkingDirectory "$PWD"
Start-Sleep -Seconds 2
.\target\release\weibo2gphotos.exe --home "$PWD" sync --background --toon
```

> **Windows pitfalls:**
> - **Never pass `--gui-host` manually** (`weibo2gphotos.exe ... app --gui-host`): it is a hidden internal flag; the GUI runs inside the console binary attached to your terminal, so closing the terminal kills the app.
> - **Never cold-start from a sandboxed / job-object shell** (`run_command`): isolated desktops hide GUI windows and terminate spawned background processes when the command exits.
> - **Prefer `Start-Process weibo2gphotos-studio.exe`**: it clears handle inheritance (`bInheritHandles = FALSE`) and spawns `weibo2gphotos.exe` with `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` and null stdio, so the terminal returns immediately and closing it never kills Desktop Studio.

### Scope a sync

- `--album "Name"` selects a configured album. With `--uids`, it names the destination (default `Weibo Photos`). Only a matching configured name supplies [album overrides](../../../docs/design/configuration-and-profiles.md#resolution-and-cli-management).
- `--uids "1000000001,1000000002"` limits discovery to those accounts. A live sync can still upload pending photos from other accounts in the same album.
- Even with `--album` or `--uids`, [startup repairs](../../../docs/design/uploading-and-albums.md#post-batch-background-work) can apply captions and retry moving displaced photos to Trash across the database.
- `--wall-pages N` caps image-wall pages per account (`0` means unlimited). A live sync can still upload previously queued photos.
- `--dry-run` leaves Google Photos unchanged. Discovery can still save [pending photos and page cursors](../../../docs/design/storage-and-run-safety.md#the-queue) for future runs.

Report the Desktop Studio IPC status, log path (`logs/weibo2gphotos.log`), and any forwarded flags. On non-zero exit (conflict if a job or external lock is active, or startup/IPC failure), report the exact message and exit code.

For a live foreground sync of all configured albums, omit `--background`.

```powershell
cargo run --release -p weibo2gphotos -- sync --wall-pages 1 --toon
```

## Stop an active sync

Give the command at least a `240000` ms timeout (graceful stop drains and commits the in-flight batch and its metadata):

```powershell
if (Test-Path target\release\weibo2gphotos.exe) { .\target\release\weibo2gphotos.exe stop --toon } else { cargo run --release -p weibo2gphotos -- stop --toon }
```

Add `--force` only when the user asks for an immediate or forced abort (cuts remaining post-detail fetches and post-batch metadata calls short; also upgrades an active graceful stop). `stop` sends the authenticated `sync_stop` NDJSON command to the running Desktop Studio. Report the exact IPC response and exit code (`0` when stopped or stop accepted — without a `job_id`, `stop` targets the active sync job or, when none is running, the newest maintenance job — and `1` if no Desktop Studio is running or if still stopping).

## Shut down Desktop Studio

Use `quit` to close Desktop Studio gracefully (same IPC port/token as `stop`); it waits up to 15 s for the process and lock to be released. Prefer this over killing the process; stop an active sync first if you want the in-flight batch committed. Exit `0` means the app exited, `1` means no app was running or the exit timed out.

```powershell
if (Test-Path target\release\weibo2gphotos.exe) { .\target\release\weibo2gphotos.exe quit --toon } else { cargo run --release -p weibo2gphotos -- quit --toon }
```

## Check live status and logs

Prefer a single read-only TOON status call (takes no run lock, never creates a missing database, and includes live `desktop_app` state alongside `state.sqlite3` when Desktop Studio is active; the database opens before the app probe, so a missing or stale-schema database returns only the error envelope). Use `stats --toon` when only database totals are needed:

```powershell
cargo run --release -p weibo2gphotos -- status --toon
```

For detailed log history, inspect `logs/weibo2gphotos.log` (single-line structured records at `INFO` by default with local `YYYY-MM-DD HH:MM:SS` stamps, `run=<id>` or `job=<name>`, `src=<module>`, optional pool `thread=<name>`, `event=<name>` ahead of worker context `uid`/`album`/`batch`/`post`/`pid`, and `err_type`/`http_status`/`err` on failures; set `W2G_LOG_LEVEL=DEBUG` for debug chatter; rotates at local midnight with 14 `.gz` backups):

```powershell
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' event=run_summary ' | Select-Object -Last 1
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' event=search_trash_done ' | Select-Object -Last 1
Select-String -Path logs/weibo2gphotos.log -Pattern ' (WARNING|ERROR) run=17 '
Select-String -Path logs/weibo2gphotos.log -Pattern ' event=(batch_committed|uid_done|discovery_done|retry|run_summary|scheduler_done) ' | Select-Object -Last 20
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' job=search-and-trash ' | Select-Object -Last 20
```

## Diagnose a slow or stalled sync

When `uploaded` in `progress`/`status --toon` stops moving while the run is still `running`, work in this order:

1. `status --toon` twice ~60 s apart: a flat counter means stall, not completion.
2. Last `pipeline_snapshot`: read `path=`.
3. `album_lock_wait` lines: which album, how long.
4. That album's row in `album_repair_jobs` (SQL below).
5. Phase split: `batch_phase_timing` + `attach_timing` + `preattach_timing` + `group_settle_timing`.

### Event glossary (fields as logged)

| Event (`src`) | Fields | Meaning |
| :--- | :--- | :--- |
| `pipeline_snapshot` (`scheduler.streaming`) | `path`, `staged_len`, `ready_items`, `ready_mb`, `dl_target`, `ul_target` | Emitted after each settled group. `path` is `single`/`inline_group`/`parallel`/`failed`/`aborted` (settle label); `waiting` = watchdog, no settle for 30 s. |
| `batch_phase_timing` (`commit.batch`) | `album`, `batch`, `items`, `upload_attach_ms`, `collect_ms`, `persist_ms`, `post_persist_ms` | Per-batch phase split inside commit. |
| `attach_timing` (`uploader.attach`) | `album`, `items`, `duration_ms`, `detail` | Per-album/shard attach RPC time; also logged on attach error. |
| `preattach_timing` (`scheduler.prefetch`) | `duration_ms`, `albums` | Phase A preattach for the whole group. |
| `group_settle_timing` (`scheduler.prefetch`) | `duration_ms`, `batches` | Phase B settle (persist/retire/dispatch) for the whole group. |
| `cross_album_upload_committed` (`scheduler.prefetch`) | `albums`, `uploaded`, `duration_ms` | Multi-album Stage 2 library commit time. |
| `album_lock_wait` | `album`, `wait_ms` | Only when the wait exceeded 1000 ms; stop-aborted waits at or under 1000 ms log nothing. Sources: `uploader.attach`, `album_split.repair`. |
| `album_repair_enqueue_skipped` (`commit.batch`) | `album`, `reason`, `state`, `generation` | Drift enqueue coalesced because a job is already pending/running for that album. Expected, not a failure. |

`upload_attach_ms=0` on a preattached batch is expected, not free: attach already ran in Phase A, so its cost sits in `preattach_timing`/`attach_timing`, not in `batch_phase_timing`.

### Stall signatures

- **Repair-lock convoy**: uploaded flat + repeated `path=waiting` + large `album_lock_wait` + repair `state='running'` for that album. Repair now holds the album lock only for the swap segment (relist old collections + late-item copies + DB swap + journal); probing, shard creation, and post-swap cleanup run unlocked, so other albums (and this album, against old routing) keep uploading during most of a repair. A stall can still occur during the swap window itself: the lock then covers relisting primary + superseded collections, and the in-order settler head-of-line-blocks other albums behind a group waiting on it. Stop stays responsive because the lock wait is stop-aware. (Attach-pending items now drain in batches of up to 50 instead of 1-by-1; the rare multi-item 404 isolation loop still re-attaches per item and releases/reacquires the lock between items. Late copies into a verified-kept shard leave its physical count dirty, so a later repair rebuilds that shard — accepted v1 cost, rare path only.)
- **Commit saturation** (steady state, not a stall): batches keep committing, `staged_len=100` (cap) and `ready_mb` near the pool cap, `path` cycling `single`/`parallel`. Uploaded still rises.
- **Google-side commit trouble**: repeated `batch_commit_conflict_retry` / `batch_commit_fallback`, or `album_attach_pending` / `attach_pending_persist_failed`, without a running repair or lock wait. Do not blame locks without steps 3-4 above.

```powershell
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' event=pipeline_snapshot ' | Select-Object -Last 5
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' event=album_lock_wait ' | Select-Object -Last 20
Select-String -Path logs/weibo2gphotos.log -SimpleMatch ' event=batch_phase_timing ' | Select-Object -Last 10
Select-String -Path logs/weibo2gphotos.log -Pattern ' event=(batch_commit_conflict_retry|batch_commit_fallback|album_attach_pending|attach_pending_persist_failed) ' | Select-Object -Last 10
sqlite3 -header -column "file:state.sqlite3?mode=ro" "SELECT album_name, state, reason, generation, handled_generation, lease_owner, lease_expires_at, updated_at FROM album_repair_jobs WHERE state IN ('pending','running') ORDER BY updated_at DESC;"
```

`album_repair_jobs` timestamps (`lease_expires_at`, `updated_at`) are UTC; log timestamps are local — allow for the offset before calling a lease stale. The table has no `attempt_count` column; schema authority is `crates/w2g-db/src/schema.rs`. Vietnamese album names may mojibake in some console encodings; numeric `*_ms` fields are unaffected.

### Baselines (measured, not targets)

- No clean post-Phase-A long-window baseline measured yet. Undated historical reference only: long-window run-level averages (`duration_sec > 5000`, stall time included) measured 0.59-2.65 uploaded/s, median 1.77/s on pre-Phase-A code.
- Record clean-window measurements (window length, uploaded delta, avg `upload_attach_ms`, any repair running during it) instead of inventing thresholds.
- Revisit the repair lock hold only if swap-window convoys recur, e.g. total `album_lock_wait` over 30 min/day attributable to swap segments. Until then, the stop-aware lock and the logs above are the mitigation.
