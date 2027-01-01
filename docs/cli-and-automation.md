# CLI, modes and automation

[Project home](../README.md) · [Run the examples](#run-the-examples) ·
[Small local reports](#inspect-local-state-with-small-reports) ·
[Bind a destination](#bind-a-google-photos-destination) ·
[Inspect one album](#inspect-one-album) ·
[Settings](#edit-global-settings) ·
[Screening & metadata](#choose-a-photo-screening-mode) ·
[Studio CLI equivalents](#use-studio-workflows-from-the-cli) ·
[Schedules & startup](#configure-schedules-and-windows-startup-from-the-cli) ·
[All docs](README.md)

## Run the examples

On **Windows**, [download and verify the release](distributions.md#install-a-verified-download).
Open PowerShell in the folder containing `weibo2gphotos.exe`:

```powershell
$w2g = '.\weibo2gphotos.exe'
& $w2g --help
```

For a [Windows source build](../CONTRIBUTING.md#build-on-windows), use
`$w2g = '.\target\release\weibo2gphotos.exe'` from the repository root instead.

On **Linux**, [set `w2g` and `W2G_HOME`](linux.md#install-or-build-the-linux-cli).
In Bash, replace `& $w2g` with `"$w2g"`, as in `"$w2g" sync --help`.
Use the same app home throughout. Replace the fictional artist name `Aster Vale` and sample IDs
with your own values.

Local agents with terminal access should run these same CLI commands directly.
See [the installed agent guide](agent-integration.md) or run
`weibo2gphotos skills guide` for the full workflow. Set up a private
[agent workspace](agent-integration.md#set-up-an-agent-workspace) once with
`workflow setup` and open the agent in that directory. Read the note with
`workflow show ABSOLUTE_WORKSPACE`. Both commands require an absolute
`--home` or `W2G_HOME`. The private note is separate from public skills.

Use `--json` for scripts or `--toon` for compact [TOON](https://toonformat.dev/)
reports. Both have the same fields and exit codes. Choose one or neither;
`app` and the Markdown commands `skills guide` / `skills show`
retain their fixed formats. Check the exit code even if you get a report.
Some command errors that return `ok: false` and `error` also include a stable
`code`: `database_not_found`, `record_not_found`, `photo_not_found`,
`database_error` or `invalid_input`. A code never grants permission to
initialize a library or repeat a write. Other reports and argument parsing
retain their existing error contracts.

<details>
<summary>All subcommands in this source version</summary>

The executable `weibo2gphotos.exe` runs all subcommands directly (`app`, `skills`, `workflow`, `album`, `auth`, `config`, `inference`, `photo`, `sync`, `watch`, `schedule`, `startup`, `dashboard`, `issues`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

</details>

## Start and stop sync

After [setting up a library](user-guide.md#set-up-in-desktop-studio) and
[inspecting its plan](#inspect-one-album), use the saved album title in these
examples. The following sync commands start live uploads.

| Action | PowerShell |
| :--- | :--- |
| Sync one album | `& $w2g sync --album "Aster Vale"` |
| Sync all albums in this terminal | `& $w2g sync` |
| Sync all albums in Studio (Windows only) | `& $w2g sync --background` |
| Inspect Studio, locks and runs | `& $w2g status` |
| Open Studio in the tray (Windows only) | `& $w2g app --minimized` |
| Stop the active Studio job | `& $w2g stop` |
| Quit Studio | `& $w2g quit` |

Use Ctrl+C to stop a foreground job in its terminal. For the installed
version's complete command list, run `& $w2g --help`; run
`& $w2g sync --help` for sync options.

## Inspect local state with small reports

For development, set `$fixture` to an existing synthetic library, not a real
config or database. In Bash, use `fixture='/path/to/fixture'`. Start with
totals and request only the details you need:

```powershell
$fixture = '<isolated synthetic home>'
& $w2g --home "$fixture" stats --toon
& $w2g --home "$fixture" status --toon
& $w2g --home "$fixture" album list --filter "Aster" --limit 5 --toon
& $w2g --home "$fixture" photo list --album "Aster Vale" --status pending --limit 5 --brief --toon
& $w2g --home "$fixture" photo show --uid 1000000001 --pid "PHOTO_PID" --toon
& $w2g --home "$fixture" sync --plan --album "Aster Vale" --toon
```

For `album list`, `--offset` skips matched albums before applying `--limit`.
Without a limit, the CLI returns all remaining matches. JSON and TOON report
the matched `total`, returned `count`, requested `offset` and
`next_offset` (null when done). `--limit 0` returns the count only, with no
continuation. Keep the filter and limit unchanged while following offsets.
Each page reads current state, not a snapshot; restart if albums changed.

`photo list --brief` returns only `uid`, `pid` and `status` per photo. Filters,
pagination and totals stay the same. `--limit 5` returns up to five photos per
page. Use [`sync --plan`](#inspect-one-album), not `sync --dry-run`, to stay offline.

## Bind a Google Photos destination

**In Studio**, open **Albums** → **Profile** for an unbound profile. Paste a
Google Photos album ID, choose **Review destination…** to check access online,
verify the ID and title, then confirm.

**In the CLI**, [set up your shell](#run-the-examples). If you need a new local
profile, [look up the UID](user-guide.md#i-cant-find-an-account) and save it first.
`--create-only` rejects existing titles and owned UIDs, including historical
profiles that no longer appear in `album list`. Do not drop the flag to work
around a conflict: plain `album set` can replace sources and reuse a binding.

```powershell
& $w2g album set --create-only --name "Aster Vale" --uids 1000000001
```

For the saved profile:

1. Inspect the saved binding and exact-title candidates in Google Photos
   without changing them:

   ```powershell
   & $w2g album bind --name "Aster Vale" --json
   ```

   To verify a saved ID without saving anything, pass that ID with `--id` and
   omit `--apply`.

2. Choose **one** action. To use an existing album, replace the placeholder with
   its exact ID. Run the command without `--apply` first to check that the ID is
   readable. Add `--apply` to save the binding:

   ```powershell
   & $w2g album bind --name "Aster Vale" --id "GOOGLE_ALBUM_ID" --apply
   ```

   To create and bind a new empty Google Photos album instead:

   ```powershell
   & $w2g album bind --name "Aster Vale" --create --apply
   ```

   Creation uses the local title and refuses an existing exact-title match.
   After saving the new ID, the command sets **Newest first**. If sorting fails,
   the binding stays saved. The
   [sort retry](design/metadata-and-covers.md#album-sort-order) applies to
   all year shards, so check the target before retrying. Binding an
   existing ID preserves its order. An existing remote album can have a
   different title if you know its exact ID. Keep any valid saved ID; changing
   it requires `--replace` and an explicit choice of where future uploads should
   go. A successful read check does not grant write access.

## Inspect one album

| Check | Network and side effects |
| :--- | :--- |
| **Inspect plan** in an album, **Inspect sync plan** in Quick Launcher (all sources), or `sync --plan` | Local only. Reads no credentials, starts no job and leaves the queue unchanged. |
| **Albums** → **Check Weibo photos** | Reads the first Weibo wall page per saved source. Counts tracked, untracked and missing photo IDs. Can refresh the session, but does not screen, queue or contact Google Photos. |
| `sync --dry-run` | Contacts Weibo and tests screening. Can save discovery progress and [pending photos](design/storage-and-run-safety.md#the-queue) **for a later live upload**. The `uploaded` count is an estimate; nothing is uploaded to Google Photos. |

Inspect one album, all profiles or one explicit UID:

```powershell
& $w2g sync --plan --album "Aster Vale"
& $w2g sync --plan
& $w2g sync --plan --album "Aster Vale" --uids 1000000001 --wall-pages 1 --json
```

With `--uids`, name the one album those UIDs belong to. Omitting `--album`
with `--uids` targets `Weibo Photos`; it never moves a saved UID. For sources
in different albums, select the albums or run separate commands. `--wall-pages`
sets a ceiling per account, not a prediction. Omit it or use `0` for no cap.

A plan (`kind: "sync_run_plan"` in JSON and TOON) shows local album numbers,
saved Google album IDs and current pending counts separately. It does not verify
remote access. Missing or conflicting bindings block writes; a saved ID still
needs an online access check at sync time.

## Edit global settings

`config show` includes defaults for omitted fields and may show private album
names, UIDs and search terms. It lists repeated collections as saved, even
though each is used only once at runtime. `config collections` lists valid names.

```powershell
& $w2g config show
& $w2g config collections
```

`config set`, `schedule set` and `photo set-cover` save locally as soon as they
succeed. They reject `--dry-run`. Run only the change you intend.

`config set` validates and saves all assignments together. Each `section.key=value`
takes a TOML value. Arrays and tables replace the entire field. Use
`--unset section.key` to restore its default.

```powershell
& $w2g config set runtime.cpu_threads=4 "metadata.mode='preserve'"
```

In builds with the new device picker (not v0.1.0), you can choose CPU explicitly:

```powershell
& $w2g config set "runtime.inference_device='cpu'"
```

`--collection` replaces the **entire** list and can affect the next scheduled
cleanup. Use names from `config collections`. Repeated names are kept once,
in selection order. Use `--unset search_trash.collections` to clear the list.

```powershell
& $w2g config set --collection "Screenshots & recordings" --collection "Receipts"
```

In builds with the new device picker (not v0.1.0), check the processor
independently of a library using `inference list --json`
for individually selectable hardware, or run the bundled geometric test drawing
through an existing, verified YuNet file. Neither command uses an account or
downloads a model. Cached GPU runtime components may be initialized. These are
diagnostics, not performance benchmarks.

```powershell
& $w2g inference list --json
& $w2g inference check --model $modelPath --device cpu --json
& $w2g inference check --model $modelPath --device auto --json
```

The report includes the requested preference, effective backend and effective
device **after** inference (including fallback), plus the face count. A WebGPU
device key comes from the allocated device, not from the requested preference.
If Automatic uses a GPU without a persistent identifier, `effective_backend`
is `webgpu` and `effective_device` is null. To check a particular card,
use the exact `gpu:…` value returned by `inference list`.

## Choose a photo screening mode

In the app home's `config.toml`, add `mode` to the existing `[screening]`
section, or create the section if it is missing:

```toml
[screening]
mode = "all_photos"
```

**All photos** (`all_photos`) skips face and aspect-ratio screening and does
not load YuNet or automatically favorite photos. **Faces only** uses the
configured face filters and optional aspect-ratio filter. Its persisted value
remains `portrait` in TOML, JSON and TOON for compatibility. Omitting
`mode` selects Faces only; a copy of
[`config.example.toml`](../config.example.toml) explicitly selects `all_photos`.

This applies to CLI, Studio, scheduled and Watch-triggered sync. It does not
enable GIFs or standalone video, turn off deduplication or Trash behavior, or
preserve original bytes. Old screening results stay in the database. To review
old exclusions, use `photo requeue --dry-run` with a specific status and album
before requeuing.

## Choose a photo metadata mode

**Original metadata** (`[metadata].mode = "preserve"` in the example) leaves
camera timestamps in the source JPEG, does not automatically add Google Photos
captions or favorites, and keeps post information in the local state. The
upload still carries Weibo post time as a fallback when Google Photos has no
camera time to display.

**Weibo metadata** (`"curate"`, also the default when omitted) clears the JPEG
camera date and sends the Weibo post time as the upload timestamp. It adds
eligible captions and favorites and retries pending metadata edits on tracked
items. Switching modes does not revisit old
uploads or consume pending caption/favorite work with Original metadata. It
does not disable Motion Photo muxing, deduplication or other library policies
and is not a byte-for-byte archival guarantee. An explicitly scoped Weibo
metadata run leaves new caption and favorite edits pending, as does a partial
run identified from missing or conflicting local bindings. If a saved
destination instead fails a live access check during a full run, other verified
destinations can still curate their fresh, exclusively owned items. Shared
aliases remain protected. A later scoped repair checks that every tracked owner
is in scope.

## Keep your existing curation setup

Keep your `config.toml` and [state database](../README.md#keep-your-library-safe).
Existing titles, source order and valid Google Photos IDs are retained. Leave
the mode keys unset, or choose Faces only (`portrait`) screening and Weibo
metadata (`curate`) explicitly, to keep the existing curation behavior. Nothing
requires changing how you name albums.

Live sync retires eligible replaced duplicates automatically after the winning
upload. Legacy `[safety].trash_displaced_duplicates` values (true or false)
are accepted when loading older files but no longer affect sync; new config
output omits the setting. Older queued retirements retry within the next
eligible run's verified ownership scope.

Set each
[search query and its album scope](design/configuration-and-profiles.md#trash-targets-and-scoping)
in `[search_trash.keywords]`. Run `& $w2g schedule show` to verify the
[cleanup mode and scope](design/operations.md#scheduled-jobs).

## Use Studio workflows from the CLI

Read local dashboard totals, issues and ranked cover candidates:

```powershell
& $w2g dashboard --hours 24 --json
& $w2g issues --json
& $w2g album cover-candidates --album "Aster Vale" --json
```

`photo preview` downloads one image from the Weibo CDN without overwriting an
existing file. Use `photo set-cover` to save a choice locally, then `set-covers`
to apply it in Google Photos.

```powershell
& $w2g photo preview --uid 1000000001 --pid "PHOTO_PID" --file preview.jpg --json
```

`watch check` reads the chronological Weibo feed without enqueuing, uploading,
or advancing its saved watermark. If the report says `seeded_only` or did not
reach the watermark, it is not a complete survey of unseen posts. It needs a
personal Weibo cookie and at least one configured account.

```powershell
& $w2g watch check --json
```

`watch run --apply` is a foreground service: it detects posts and can upload
them to Google Photos. It needs both credentials, uses the configured watch
interval unless `--interval-minutes` is given, and does not change your
configuration or start scheduled cleanup. Its JSON output is one object per
line. The watcher pauses on invalid settings until the configuration is fixed.
Do not launch it alongside Studio for the same database. To start the live
watcher, run it separately; stop it with Ctrl+C or SIGTERM:

```powershell
& $w2g watch run --apply --json
```

To search a profile's own posts in Visitor mode, use
`& $w2g find-uid --uid 1000000001 --search-posts "encore"`. Add `--post-limit`
to cap the number of posts scanned.

## Configure schedules and Windows startup from the CLI

```powershell
& $w2g schedule show --json
```

To enable scheduled sync at 08:00 and 18:30, change the saved settings:

```powershell
& $w2g schedule set --sync on --sync-at "08:00,18:30" --json
```

Only the selected settings change; surrounding TOML comments are kept. Enabling
Sync or scheduled cleanup requires at least one fixed time or a nonzero hourly
interval. If a saved schedule has neither, add a time or turn
it off with `schedule set --sync off` or `schedule set --cleanup off`. Use an
empty `--sync-at` or `--cleanup-at` to clear fixed times, use `0` to turn off an
hourly interval and clear its saved anchor, and use `--cleanup-mode`
(`search-and-trash`, `archive-to-trash`, or `both`) to choose which passes the
cleanup clock may run.
The [scope rules](design/operations.md#scheduled-jobs) still apply. Times use
the host's local time zone. A Linux service can set `TZ` to override it;
Windows uses the OS time zone, not a process `TZ` override. The next-run
values from `schedule show` are estimates for a fresh scheduler, not the
state of an already-running one.
For an anchored interval, use `--sync-start 2027-01-01T03:00:00+07:00` (or
`--cleanup-start`) with a nonzero `--sync-every-hours` (or
`--cleanup-every-hours`) and clear the daily times. An empty start clears the
anchor and restores legacy process-relative interval behavior. Existing
`--trash`, `--trash-at`, `--trash-every-hours`, and `--trash-start` remain
accepted aliases.

Run `schedule run --apply` in the foreground under your service manager.
`--allow-maintenance` allows the configured
[scheduled cleanup](design/operations.md#scheduled-jobs) and album repair jobs.
It is independent of automatic duplicate retirement during live sync.
An unscoped sync can retry eligible displaced copies across configured albums,
subject to destination and ownership checks. The startup report shows these
separately (`allow_maintenance` and `sync_may_retry_duplicate_trash_across_albums`
in JSON and TOON). Add
`--with-watch` to run configured Live Feed Watch in the same process. Do not run
the scheduler, standalone watcher, and Studio simultaneously against the same
database. The scheduler and standalone watcher report each failed background job
in the log and on the terminal (a `job_failed` record for JSON or TOON), without
printing raw job errors. A failed job does not stop the service. With an
initialized database, `status` shows the active foreground service and its PID;
structured output uses `foreground_service`. The `stop` command controls Studio
jobs only. For a graceful foreground stop, use Ctrl+C in its terminal, SIGTERM
on Linux, or stop it through your service manager.

On Windows only, inspect login startup from PowerShell:

```powershell
& $w2g startup status --json
```

`startup enable` opens Studio minimized at login; `startup disable` removes the
registration. Use `--home` to select the state directory. Linux uses its own
service manager, not these commands.
