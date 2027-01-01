---
name: sync-ops
description: >-
  Start a Weibo2GPhotos sync (background via Desktop Studio IPC or
  foreground/scoped), stop an active sync gracefully or forcefully, and
  inspect live run status, counters, or recent logs. Use when asked to start,
  stop, monitor, diagnose, or check sync progress.
---

# Sync operations

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use
`--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`).
Choose one flag per command.

For an installed library, use the verified CLI and the same app home throughout.
The Windows `target/release` and Cargo examples below are for source checkouts;
substitute the installed executable for normal library operations.

On Linux, use the binary and persistent app home from the
[headless setup](../../../docs/linux.md#headless-linux-x86_64). For an
authorized sync, run `weibo2gphotos sync` in the foreground without
`--background`. For recurring work, see the
[schedule CLI](../../../docs/cli-and-automation.md#configure-schedules-and-windows-startup-from-the-cli).
Use `status --toon` or logs to inspect a run. A foreground scheduler or watcher
appears as `foreground_service` once its database is initialized. Stop a
foreground process with Ctrl+C, SIGTERM or the service manager; `stop` and
`quit` are for Studio jobs, not headless services.

## Start a background sync

On Windows, `sync --background` sends the authenticated `sync_start` NDJSON
command over loopback TCP IPC (`127.0.0.1`) to the running Desktop Studio
(reading port and token from `.weibo2gphotos.app.lock`).

> [!WARNING]
> Studio instances share a
> [lock per database directory](../../../docs/design/operations.md#cli-ipc-control).
> `--home`, `--config` and `--db` set paths for a new Studio process. A running
> instance keeps its own paths, even for a different database filename in that
> directory. Use foreground `sync` when the requested paths differ from
> Studio's.

### If Desktop Studio is already running

Send the requested sync options to the running Studio instance.

```powershell
if (Test-Path target/release/weibo2gphotos.exe) { ./target/release/weibo2gphotos.exe sync --background --toon } else { cargo run --release -p weibo2gphotos -- sync --background --toon }
```

### Cold-starting Desktop Studio in the background (Windows)

Launch the [modern Studio host](../../../docs/design/operations.md#window-tray-and-job-lanes)
in the user's interactive Windows session. Avoid isolated sessions or shells
that terminate child processes on exit. Set `$appHome` to the explicitly
intended library path, not an incidental working directory.

```powershell
Start-Process -FilePath (Join-Path $PWD 'target/release/weibo2gphotos.exe') `
  -ArgumentList "--home `"$appHome`" app --minimized" `
  -WorkingDirectory "$PWD"
```

Only the compatibility ZIP uses the separate `weibo2gphotos-studio.exe`
launcher. Leave the internal `--gui-host` flag to that launcher. Omit
`--minimized` for a visible window. Once Studio is ready, send `sync --background`
with the requested scope only if the user asked to start a sync.

### Scope a sync

Inspect the offline plan with `sync --plan`, optionally passing the same album
and UID flags plus `--json` or `--toon`. The read-only plan does not call
either provider or update discovery state. A saved destination still needs a
run-time access check; future discoveries and uploads are unknown.

- `--album "Name"` selects a configured album. With `--uids`, it names the
  single destination (default `Weibo Photos` for ad-hoc/unconfigured UIDs). For
  a UID already saved under another local album, pass that exact album name;
  use separate runs for UIDs with different owners. A matching configured name
  supplies [album overrides](../../../docs/design/configuration-and-profiles.md#resolution-and-cli-management).
- `--uids "<uid1>,<uid2>"` limits discovery and queued uploads to those
  accounts. A live sync can still upload previously queued photos from the
  selected accounts. Configure and bind the target local album before a live
  run; an unconfigured target is preview-only.
- A live run verifies the
  [saved Google album ID](../../../docs/cli-and-automation.md#bind-a-google-photos-destination)
  when that album first has work and reuses the result for the run. An unbound
  or unreadable album is blocked while other albums continue. Do not bind or
  replace a destination from a title alone.
- [Startup repairs](../../../docs/design/uploading-and-albums.md#post-batch-background-work)
  respect the selected album and account scope. Live sync automatically moves
  eligible displaced duplicates to Trash after the winner upload, subject to
  verified destinations and ownership checks. Other queued work stays pending.
- `--wall-pages N` caps image-wall pages per account (`0` or omission means no
  cap). The offline plan reports this ceiling, not a forecast of pages found.
  A saved cursor on an indexed account resumes incremental discovery and stops at
  the known-post limit. A live sync can still upload previously queued photos.
- `--dry-run` leaves Google Photos unchanged. Discovery can still save
  [pending photos and page cursors](../../../docs/design/storage-and-run-safety.md#the-queue)
  for future runs.

Report the Desktop Studio IPC status, log path (`logs/weibo2gphotos.log`), and
any forwarded flags. On non-zero exit (conflict if a job or external lock is
active, or startup/IPC failure), report the exact message and exit code.

For a foreground sync, omit `--background` and keep the requested scope.

## Stop an active sync

For a Windows Studio job, allow more time than the
[CLI stop timeout](../../../crates/weibo2gphotos/src/cli/dispatch/ipc_control.rs) so a
graceful stop can finish the in-flight batch and its metadata.

```powershell
if (Test-Path target/release/weibo2gphotos.exe) { ./target/release/weibo2gphotos.exe stop --toon } else { cargo run --release -p weibo2gphotos -- stop --toon }
```

Add `--force` only when the user asks for an immediate or forced abort (cuts
remaining post-detail fetches and post-batch metadata calls short; also upgrades
an active graceful stop). `stop` sends the authenticated `sync_stop` NDJSON
command to the running Desktop Studio. Report the exact IPC response and exit
code (`0` when stopped or stop accepted — without a `job_id`, `stop` targets the
active sync job or, when none is running, the newest maintenance job — and `1`
if no Desktop Studio is running or if still stopping).

## Shut down Desktop Studio

Use `quit` to close Desktop Studio gracefully (same IPC port/token as `stop`);
it waits up to 15 s for the process and lock to be released. Prefer this over
killing the process; stop an active sync first if you want the in-flight batch
committed. Exit `0` means the app exited, `1` means no app was running or the
exit timed out.

```powershell
if (Test-Path target/release/weibo2gphotos.exe) { ./target/release/weibo2gphotos.exe quit --toon } else { cargo run --release -p weibo2gphotos -- quit --toon }
```

## Check live status and logs

Prefer a single read-only TOON status call (takes no run lock, never creates a
missing database, and includes live `desktop_app` state alongside
`state.sqlite3` when Desktop Studio is active; the database opens before the app
probe, so a missing or stale-schema database returns only the error envelope).
Use `stats --toon` when only database totals are needed:

```powershell
cargo run --release -p weibo2gphotos -- status --toon
```

Use the
[structured logs](../../../docs/design/operations.md#logging-and-encoding) in
`logs/weibo2gphotos.log`. Filter by the relevant run ID or job and time window,
including rotated logs when needed. Check `run_summary` or `run_failed` for the
outcome. Keep private account and media details out of reports.

## Diagnose a slow or stalled sync

1. Compare
   [progress](../../../docs/design/operations.md#the-periodic-progress-report)
   for the same run across an observed interval. Check discovery, filtering,
   retries and committed batches before interpreting a flat upload count.
2. Use `pipeline_snapshot` to locate the wait in the
   [upload pipeline](../../../docs/design/discovery-and-queue.md#the-prefetched-batch-pipeline).
   A full queue with continuing commits indicates backpressure. Repeated
   `path=waiting` records warrant checking the last completed stage.
3. Compare `batch_phase_timing`, `cross_album_upload_committed`,
   `attach_timing`, `preattach_timing` and `group_settle_timing`. Attachment can
   finish before the batch is persisted, so a zero batch attachment time can
   hide work recorded at group level.
4. For suspected lock contention, correlate `album_lock_wait` with a
   [repair](../../../docs/design/uploading-and-albums.md#year-sharded-overflow-albums)
   for the same album and interval. Inspect
   [`album_repair_jobs`](../../../crates/w2g-db/src/schema.rs) read-only with
   `mode=ro`. Compare UTC database timestamps with local log times. Check commit
   retries and attachment failures separately.

Report the interval, counter changes, relevant timings and any overlapping work.
Distinguish observed delays from suspected causes.
