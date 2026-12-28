# CLI, modes and automation

[Project home](../README.md) ·
[Small local reports](#inspect-local-state-with-small-reports) ·
[Bind a destination](#bind-a-google-photos-destination) ·
[Inspect one album](#inspect-one-album) ·
[Settings](#edit-global-settings) ·
[Screening & metadata](#choose-a-photo-screening-mode) ·
[Studio CLI equivalents](#use-studio-workflows-from-the-cli) ·
[Schedules & startup](#configure-schedules-and-windows-startup-from-the-cli) ·
[All docs](README.md)

## Inspect local state with small reports

Use `--toon` for compact reports (`--json` for parsers). For development, point
`--home` at an existing isolated synthetic library, without overrides to real
database or config paths. Start with totals; request details only as needed:

```powershell
$fixture = "<isolated synthetic home>"
weibo2gphotos --home "$fixture" stats --toon
# Only run the follow-up commands you need.
weibo2gphotos --home "$fixture" status --toon
weibo2gphotos --home "$fixture" album list --filter "Album" --limit 5 --toon
weibo2gphotos --home "$fixture" photo list --album "Album" --status pending --limit 5 --brief --toon
weibo2gphotos --home "$fixture" photo show --uid 1000000001 --pid "PHOTO_PID" --toon
weibo2gphotos --home "$fixture" sync --plan --album "Album" --toon
```

Replace sample names and IDs with fixture values. `photo list --brief` returns
only `uid`, `pid` and `status` per photo, keeping filters and pagination (including
totals). Omit it for full rows. `--limit 5` means five photos per page; read the
returned totals before fetching another page. Use `sync --plan`, not `--dry-run`, for local-only
inspection; a dry run can use the network and save discovery state.

## Bind a Google Photos destination

For a saved profile without a primary destination, open **Albums** → **Profile**
in Studio. Paste the ID of an existing Google Photos album, choose **Review
destination…**, check the ID and title, then confirm. Studio checks access
online before saving the link locally. Use the CLI below to find an ID, create
an album or replace an existing binding.

Keep the same app home and album name for the following steps. In PowerShell,
`$w2g` points to `weibo2gphotos.exe`; on Linux, use `"$w2g"` in place of
`& $w2g`.

1. Inspect the saved binding and exact-title candidates in Google Photos
   without changing them:

   ```powershell
   $w2g = './target/release/weibo2gphotos.exe'
   & $w2g album bind --name "Event Archive" --json
   ```

   To verify a saved ID without saving anything, pass that ID with `--id` and
   omit `--apply`.

2. Choose **one** action. To use an existing album, replace the placeholder with
   its exact ID. Run the command without `--apply` first to check that the ID is
   readable. Add `--apply` to save the binding:

   ```powershell
   & $w2g album bind --name "Event Archive" --id "GOOGLE_ALBUM_ID" --apply
   ```

   To create and bind a new empty Google Photos album instead:

   ```powershell
   & $w2g album bind --name "Event Archive" --create --apply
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

**Inspect the plan without running anything.** In Studio, choose **Inspect
sync plan** in the Quick launcher for all sources, or **Inspect plan** in an
album for that saved profile. The equivalent CLI commands are:

```console
weibo2gphotos sync --plan
weibo2gphotos sync --plan --album "Event Archive" --wall-pages 1 --json
weibo2gphotos sync --plan --uids "100,200" --album "Event Archive" --toon
```

The plan reads local state only: it does not read provider credentials, start a
job, update the queue or verify remote access. Local album numbers and saved
Google album IDs are shown separately. Pending counts are a snapshot, not a
prediction. Missing or conflicting bindings block remote writes; a saved ID
must still pass the access check at execution. JSON and TOON
use the discriminator `kind: "sync_run_plan"`; these reports are not
execution receipts.
With explicit `--uids`, the request targets one local album. For UIDs
already saved under an album, name that same album. UIDs saved under different
albums require separate explicit-UID runs, or select the albums themselves.
An omitted `--album` targets `Weibo Photos`; it does not silently relocate
an existing UID to that album. The plan reports the image-wall page ceiling
(the CLI default and `--wall-pages 0` mean no explicit cap). This is not
the number of pages that discovery will find.

For a quick source check in Studio, select a saved profile under **Albums** and
choose **Check Weibo photos**. Studio reads the first Weibo wall page per saved
source and counts tracked, untracked and missing photo IDs. This can refresh
the Weibo session. It does not screen photos, add pending items or contact
Google Photos.

Use `sync --dry-run` only to test screening. It contacts Weibo and can save
discovery progress and [pending photos](design/storage-and-run-safety.md#the-queue)
in `state.sqlite3`. A later live sync can upload those photos. The `uploaded`
count estimates uploads without writing to Google Photos.

## Edit global settings

`config show` displays saved settings with defaults for omitted fields. It
can include private album names, UIDs and search terms. It does not show the
normalized runtime configuration: for example, a repeated collection is
listed as saved but selected only once at runtime. `config collections`
lists all accepted choices.

```powershell
& $w2g config show
& $w2g config collections
& $w2g config set runtime.cpu_threads=4 'metadata.mode="preserve"'
& $w2g config set --collection "Screenshots & recordings" --collection "Receipts"
```

`config set` validates and saves all changes together. Each `section.key=value`
takes a TOML value. Arrays and tables replace the entire field. Use
`--unset section.key` to restore its default. All three commands support
`--json` and `--toon`.

Use `--collection` only with names from `config collections`. Repeating it
replaces the entire saved list, drops any old unsupported entries and keeps
each selected name once, in selection order. To clear the list, use
`--unset search_trash.collections` instead. Changes can affect the next
scheduled cleanup.

`config set`, `schedule set` and `photo set-cover` save locally as soon as they
succeed. They reject `--dry-run` without saving anything.

## Choose a photo screening mode

In the app home's `config.toml`, add `mode` to the existing `[screening]`
section, or create the section if it is missing:

```toml
[screening]
mode = "all_photos"
```

`all_photos` skips face and aspect-ratio screening and does not load YuNet or
automatically favorite photos. `portrait` retains the existing screening rules.
Omitting `mode` also retains portrait behavior; a copy of
[`config.example.toml`](../config.example.toml) explicitly selects `all_photos`.

This applies to CLI, Studio, scheduled and Watch-triggered sync. It does not
enable GIFs or standalone video, turn off deduplication or Trash behavior, or
preserve original bytes. Old screening results stay in the database. To review
old exclusions, use `photo requeue --dry-run` with a specific status and album
before requeuing.

## Choose a photo metadata mode

The example config selects `[metadata].mode = "preserve"`. It leaves camera
timestamps in the source JPEG, does not automatically add Google Photos captions
or favorites, and keeps post information in the local state. The upload still
carries Weibo post time as a fallback when Google Photos has no camera time to
display.

Missing `mode` retains the previous behavior, `"curate"`: normalize the JPEG
time to the post, add descriptions and qualifying favorites, and retry pending
metadata edits on tracked items. Switching modes does not revisit old uploads or
consume pending caption/favorite work while in preserve mode. It does not
disable Motion Photo muxing, deduplication or other library policies and is not
a byte-for-byte archival guarantee. An explicitly scoped curate run leaves new
caption and favorite edits pending, as does a partial run identified from
missing or conflicting local bindings. If a saved destination instead fails a
live access check during a full run, other verified destinations can still
curate their fresh, exclusively owned items. Shared aliases remain protected.
A later scoped repair checks that every tracked owner is in scope.

## Keep your existing curation setup

Keep your `config.toml` and [state database](../README.md#state-database).
Existing titles, source order and valid Google Photos IDs are retained. Leave
the mode keys unset, or choose `portrait` screening and `curate` metadata
explicitly, to keep the existing curation behavior. Nothing requires changing
how you name albums.

One safety default changes: ordinary sync will not move displaced duplicates to
Trash without an explicit setting. Older queued moves stay pending.

Set each
[search query and its album scope](design/configuration-and-profiles.md#trash-targets-and-scoping)
in `[search_trash.keywords]`. Run `weibo2gphotos schedule show` to verify the
[cleanup mode and scope](design/operations.md#scheduled-jobs).

## Use Studio workflows from the CLI

```bash
"$w2g" dashboard --hours 24 --json
"$w2g" issues --json
"$w2g" album cover-candidates --album "My album" --json
"$w2g" photo preview --uid 1000000001 --pid PHOTO_ID --file preview.jpg --json
"$w2g" watch check --json
```

`watch check` reads the chronological Weibo feed without enqueuing, uploading,
or advancing its saved watermark. If the report says `seeded_only` or did not
reach the watermark, it is not a complete survey of unseen posts. It needs a
personal Weibo cookie and at least one configured account.

`watch run --apply` is a foreground service: it detects posts and can upload
them to Google Photos. It needs both credentials, uses the configured watch
interval unless `--interval-minutes` is given, and does not change your
configuration or start scheduled cleanup. Its JSON output is one object per
line. The watcher pauses on invalid settings until the configuration is fixed.
Do not launch it alongside Studio for the same database. To start the live
watcher, run it separately; stop it with Ctrl+C or SIGTERM:

```bash
"$w2g" watch run --apply --json
```

`dashboard`, `issues`, and `album cover-candidates` read local SQLite state. The
shortlist returns ranked photo IDs for each album target, not credentials.
`photo preview` fetches one image from the Weibo CDN and never overwrites an
existing file. Use `photo set-cover` to record a choice, then `set-covers` to
apply it through Google Photos.

To search a profile's own posts in Visitor mode, use
`find-uid --uid <uid> --search-posts <kw,...>`. Use `--post-limit` to cap the
number of posts scanned.

## Configure schedules and Windows startup from the CLI

```bash
"$w2g" schedule show --json
```

To enable scheduled sync at 08:00 and 18:30, change the saved settings:

```bash
"$w2g" schedule set --sync on --sync-at 08:00,18:30 --json
```

Only the selected settings change; surrounding TOML comments are kept. Enabling
Sync or scheduled cleanup requires at least one fixed time or a nonzero hourly
interval. If a saved schedule has neither, add a time or turn
it off with `schedule set --sync off` or `schedule set --trash off`. Use an
empty `--sync-at` or `--trash-at` to clear fixed times, use `0` to turn off an
hourly interval, and use `--cleanup-mode` (`search-and-trash`,
`archive-to-trash`, or `both`) to choose which passes the cleanup clock may run.
The [scope rules](design/operations.md#scheduled-jobs) still apply. Times use
the host's local time zone. A Linux service can set `TZ` to override it;
Windows uses the OS time zone, not a process `TZ` override. The next-run
values from `schedule show` are estimates for a fresh scheduler, not the
state of an already-running one.

Run `schedule run --apply` in the foreground under your service manager.
`--allow-maintenance` allows the configured
[scheduled cleanup](design/operations.md#scheduled-jobs) and album repair jobs.
It does not opt sync in to moving displaced duplicates to Trash; that requires
`[safety].trash_displaced_duplicates = true` and can act across all albums on an
unscoped run. The startup report shows these separately (`allow_maintenance` and
`sync_may_retry_duplicate_trash_across_albums` in JSON and TOON). Add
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
$w2g = './target/release/weibo2gphotos.exe'
& $w2g startup status --json
```

`startup enable` opens Studio minimized at login; `startup disable` removes the
registration. Use `--home` to select the state directory. Linux uses its own
service manager, not these commands.
