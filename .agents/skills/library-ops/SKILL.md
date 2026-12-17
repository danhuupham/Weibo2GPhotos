---
name: library-ops
description: >-
  Operate the Weibo2GPhotos library in state.sqlite3: add/rename albums
  (user-selected titles, account lookup and source ordering),
  curate and apply album covers, inspect/repair the database (check-db,
  vacuum, reset-account), set album sort order and year-shard splits, and
  trash/archive/restore Google Photos items by search or per photo.
---

# Library operations

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use `--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`). Choose one flag per command.

Use the Windows or Linux CLI from the [setup guide](../../../README.md#get-started),
or run the commands below from a source checkout with Cargo. An album in
`state.sqlite3` maps a Google Photos title to the Weibo accounts that feed it.
A source UID can belong to only one configured album. Global settings live in
`config.toml` (see [the example](../../../config.example.toml)).

## Albums: titles and source accounts

Use the title and accounts the user selected. Do not infer a personal name,
change the title's language or spelling, or add related accounts without a
request. If the destination has no stored ID, live sync can
[adopt a same-title Google Photos album](../../../docs/design/uploading-and-albums.md#album-membership-and-creation).
If several destinations are plausible, confirm which one the user wants. If
multiple remote albums share that title, do not start live sync until the
intended album has a unique title. The CLI cannot select a remote album by ID.
For a separate destination, choose a title that isn't already in the library.

### Find and verify accounts

Use `find-uid --uid "<uid>" --toon` when the account ID is known. For a name or
handle, use `find-uid "<query>" --toon`; pinyin and `--org` are optional search
aids. Distinguish similar accounts using the profile, bio and official links.
A verification badge alone does not prove an account matches the requested
source. If it remains ambiguous, ask the user which result to use. Do not
research private identity behind a handle as part of routine album setup.

If requested, use `sino-vietnamese "<characters>"` to suggest a reading, or
provide a known Chinese spelling separately in `--han`. Neither is required
to save an album.

### Save the source list

Preserve the requested account order, or put an explicitly preferred source
first. [UID order](../../../docs/design/configuration-and-profiles.md#album-identity)
breaks ties after photo quality; no account type takes precedence by default.
Supply the complete UID list when editing or renaming an album.

Use the `album` CLI to manage albums in `state.sqlite3`. Renames also update
`[search_trash]` references in `config.toml`. Check `remote_rename` for Google Photos
title changes and repeat `album set` to retry mismatches.

> [!WARNING]
> Review [search filters](../../../docs/design/configuration-and-profiles.md#resolution-and-cli-management) before `album remove`.
> Removing the only album in `include_albums` or a `keyword_includes` entry can widen
> the next cleanup to all tracked uploads.

```powershell
cargo run --release -p weibo2gphotos -- album list --toon --filter "<name>"
cargo run --release -p weibo2gphotos -- album set --name "<name>" --uids "<uids>" --toon
cargo run --release -p weibo2gphotos -- album set --name "<new name>" --rename-from "<old name>" --uids "<uids>" --toon
cargo run --release -p weibo2gphotos -- album remove --name "<name>" --toon
```

Edit [per-album overrides](../../../docs/design/configuration-and-profiles.md#per-album-profiles) in **Albums** → **Edit Album**. Confirm saved membership and UID order with `album list --filter "<name>" --toon`.

Use `weibo-follow --uid "<uids>" --toon` to check follow status with a personal session. Add `--follow` only when requested. Respect the [follow limits](../../../docs/design/operations.md#retry-exceptions-and-follows). Stop on `limit_reached` or the first follow error and report followed, deferred and failed UIDs. Allow a cooldown and resume only in a later session with user confirmation.

## Album covers

When the user wants a custom cover, choose and apply it after uploads settle. Picks live in the `album_covers` table of `state.sqlite3`, one row per Google Photos target (primary album or year shard).

### Pick covers in Desktop Studio

Launch Desktop Studio (`.\target\release\weibo2gphotos.exe` or `cargo run --release -p weibo2gphotos -- app`) and open **Albums** → **Covers** (press `4` or use `Ctrl+K`).

- Select the main album or year shard in the [cover review](../../../docs/design/metadata-and-covers.md#the-cover-review). Each target has its own shortlist and pick. Use Refresh to retry failed previews.
- Picking a tile saves the selection locally. Use **Apply Dry-Run** to preview and **Apply Covers** to publish picks.
- **Set as cover** in **Photo Loupe** selects an uploaded photo, resolves the target by [Weibo calendar year](../../../docs/design/uploading-and-albums.md#year-sharded-overflow-albums) and starts applying covers for that album.
- On the CLI, `photo set-cover --pid <PID> [--uid <UID>]` saves a local pick. Add `--dry-run` to resolve the target without saving.

### Preview and apply covers via CLI

Preview the same scope before applying covers. A live run needs `GP_AUTH_DATA` and both [operation locks](../../../docs/design/storage-and-run-safety.md#the-single-instance-lock). Exit code `2` indicates lock contention.

```powershell
cargo run --release -p weibo2gphotos -- set-covers --album "<name>" --dry-run --toon
cargo run --release -p weibo2gphotos -- set-covers --album "<name>" --toon
```

Review planned, applied, skipped and unresolved picks separately. An unresolved or failed target returns exit code `1`, including in previews. Check `last_error` for failures. Use `--force` or **Force re-apply** to [reapply a saved pick](../../../docs/design/metadata-and-covers.md#applied-markers) after a manual change in Google Photos.

## Database maintenance, sort order, and year shards

`check-db`, `stats`, and `status` open `state.sqlite3` read-only without taking the run lock, so they can run beside a live sync:

```powershell
cargo run --release -p weibo2gphotos -- check-db
cargo run --release -p weibo2gphotos -- status --toon
```

`vacuum` (`wal_checkpoint(TRUNCATE)` + `VACUUM` on `state.sqlite3`), `rebuild-indexes [--toon]` (recreating missing indexes, then `REINDEX`/`ANALYZE`), and live `reset-account --mode wipe` acquire `.weibo2gphotos.lock` and exit with code `2` if a sync is running (stop the sync first with `cargo run --release -p weibo2gphotos -- stop`), whereas `reset-account --mode discovery` runs a short-lived `state.sqlite3` transaction alongside a live `sync`:

```powershell
cargo run --release -p weibo2gphotos -- vacuum
cargo run --release -p weibo2gphotos -- rebuild-indexes --toon
```

Use `reset-account` for account resets. Never edit `state.sqlite3` externally. Choose `discovery` to keep posts and photos, or `wipe` to remove their local records. Preview the selected mode and UIDs. Omit `--dry-run` only for an authorized reset.

```powershell
cargo run --release -p weibo2gphotos -- reset-account --uid "<uid>" --mode "<mode>" --dry-run --toon
```

- `reset-account --toon` returns `ok: true` and an `accounts` list even for a single UID. On a handler error, check `ok: false` and the `error` message.
- `wipe` deletes the `users` row plus `posts`/`photos` for that UID atomically while keeping `albums` rows intact, then sweeps DB-wide stale cover picks (photo missing or no longer `Uploaded`). Because remote Google Photos albums still hold those photos, re-syncing without `check_remote_duplicates` may create duplicates unless the remote duplicate guard matches their bytes.

### Google Photos album sort order (`Newest first`)

Live sync tries to apply `Newest first` when it first creates or adopts an album.
Use `set-sort-order` when the user requests this setting or wants to reapply
it. Live runs need `GP_AUTH_DATA` and both operation locks, and exit `2` on
contention. A dry run does not acquire the locks:

```powershell
cargo run --release -p weibo2gphotos -- set-sort-order --album "<name>" --dry-run --toon
cargo run --release -p weibo2gphotos -- set-sort-order --album "<name>" --toon
```

### Overflow album year shards

Inspect the [year-shard plan](../../../docs/design/uploading-and-albums.md#year-sharded-overflow-albums) before changing an album. Sync queues repairs for the Desktop scheduler. The CLI uses the same repair process.

```powershell
cargo run --release -p weibo2gphotos -- album shards --album "<name>" --by-year --toon
cargo run --release -p weibo2gphotos -- album split --album "<name>" --dry-run --toon
cargo run --release -p weibo2gphotos -- album prune-shells --album "<name>" --toon
cargo run --release -p weibo2gphotos -- album remove-items --album "<name>" --dedup-key "<keys>" --toon
```

These commands inspect or preview changes. A live split needs the run lock and Google Photos credentials. Keep the album scope and omit `--dry-run` to execute the selected plan. Both `prune-shells` and `remove-items` preview by default and require `--apply` to make changes. Removing items from the primary album keeps the photos in the library.

Use `--rebuild` to skip shard reuse on eligible splits. To merge shards back into the primary album, preview `--rebalance --rebuild` explicitly. A split can delete superseded Google Photos albums. If cleanup was interrupted, inspect `prune-shells` results against tracked IDs before applying. Removing an album leaves its photos in the library.

### Desktop Studio, scheduler, and Windows startup

Follow the [Studio launch guidance](../sync-ops/SKILL.md#cold-starting-desktop-studio-in-the-background-windows) for the interactive Windows session. Opening Studio can start scheduled work or Live Feed Watch.

- Configure recurring sync, Live Feed Watch and scheduled cleanup in **Settings** → **Schedule & startup** or under `[desktop]` in [`config.toml`](../../../config.example.toml).
- **Scheduled Search & Trash** also [moves tracked uploads in Archive to Trash](../../../docs/design/operations.md#scheduled-jobs), even for excluded albums. Preview both steps with `search-and-trash --dry-run` and `archive-to-trash --dry-run`.
- For [Windows startup](../../../docs/design/operations.md#windows-startup), select **Start in the tray when I sign in to Windows**, then **Save Schedule**.
- Closing the window hides to the system tray when `close_to_tray = true`; quit cleanly via the tray menu.

## Search-based trash, search-and-archive, and archive-to-trash

### Run search-based trash

For a requested live run, allow time for the paced search to complete. Run it in the background or use a timeout suitable for the search scope.

```powershell
if (Test-Path target\release\weibo2gphotos.exe) { .\target\release\weibo2gphotos.exe search-and-trash } else { cargo run --release -p weibo2gphotos -- search-and-trash }
```

Add `--dry-run` only when asked to count matches first (still authenticates with `GP_AUTH_DATA` and uses search RPC quota to query Google Photos, while leaving Google Photos items and `state.sqlite3` unchanged). Pass `--album <ALBUM>` or `--exclude-album <ALBUM>` (repeatable or comma-separated) to restrict or exclude specific configured albums for a single run without editing `config.toml`. Pass `--config PATH` or `--db PATH` to target non-default files.

Operational rules:

- Live search runs alongside `sync`. It skips the DB run lock, takes `.gphotos_maint.lock` under `app_home` and exits with code `2` if another maintenance job holds it.
- Search previews skip both the DB run and maintenance locks. Live searches and previews use the separate [search budget lock](../../../docs/design/storage-and-run-safety.md#the-single-instance-lock) to reserve calls.
- Keyword and collection searches share a [rolling request budget](../../../docs/reference/gphotos-rpc.md#where-limits-and-pacing-are-set). Allow for pacing and retries when estimating completion.
- `[search_trash]` accepts keywords and utility collections by name or `/documents/` URL. Pass-wide album filters apply to both. Use `keyword_includes` and `keyword_excludes` to refine individual keywords.
- With an active include filter, search skips sources that have no eligible albums left after filtering. After the [initial keyword pages](../../../docs/design/configuration-and-profiles.md#page-limits), it spends leftover budget on more keyword pages while reserving calls for eligible collections.
- Avoid unquoted `-term` tokens. Google returns HTTP 500 and config validation rejects them. Use quoted phrases or album filters instead.
- Real runs move matches to the Google Photos bin and mark matching `uploaded` rows `trashed` with `last_error` recording the matched source note (`search:<keyword>` or `collection:<label>`), returning exit code `1` if any batch fails remotely. Pass `--toon` to `search-and-trash`, `search-and-archive`, `archive-to-trash`, or `restore-trash` for structured output.

Report the scope, matches, skipped items, changes and failures from the structured result or logs. Distinguish a preview or an empty result from a failed search. Include any authentication, quota or configuration error without exposing secrets.

### Run search-and-archive (review in Archive before trashing)

Walks `[search_trash]` `keywords` and `collections` using the same `.search_rpc_budget.json` quota, pass-wide/per-keyword album scopes, and `--album` / `--exclude-album` CLI flags, but moves matched uploaded items to Google Photos **Archive** instead of Trash (`PhotosSetArchiveState`, `archive:<source>` audit note in `state.sqlite3`). Photos already marked `archive:*` are skipped on future runs so any false positives you manually unarchive in Google Photos stay unarchived.

```powershell
cargo run --release -p weibo2gphotos -- search-and-archive --album "<name>" --dry-run
cargo run --release -p weibo2gphotos -- search-and-archive --album "<name>"
```

### Move reviewed / manual Archive items to Trash (`archive-to-trash`)

Enumerates every item currently in Google Photos **Archive** via `GP_AUTH_DATA` (`PhotosGetUserItems`, `sourceCode = 2`), intersects with `uploaded` rows in `state.sqlite3` (covering both `search-and-archive` matches left in Archive and photos you manually archived in Google Photos), moves them to Trash in batches of 50, and marks them `trashed` (`collection:<label>` if archived from a collection, `search:<source>` if archived by keyword search, or `archive` if manually archived). Needs only `GP_AUTH_DATA` + `state.sqlite3` (`config.toml` is not required).

```powershell
cargo run --release -p weibo2gphotos -- archive-to-trash --dry-run
cargo run --release -p weibo2gphotos -- archive-to-trash
```

### Restore a removed keyword, collection, or `archive`

Remove the keyword or collection from `[search_trash]` in `config.toml` first (otherwise future `search-and-trash` / `search-and-archive` runs will match the items again). Pass `--keyword` once per keyword or collection label, or `--keyword archive` to restore items that were manually archived and trashed by `archive-to-trash`. Always preview with `--dry-run` before restoring.

```powershell
cargo run --release -p weibo2gphotos -- restore-trash --keyword "<keyword>" --dry-run
cargo run --release -p weibo2gphotos -- restore-trash --keyword "<keyword>"
```

Rules:

- `--dry-run` reads `state.sqlite3` only (no `GP_AUTH_DATA`, `config.toml`, or lock); live runs use `GP_AUTH_DATA` (`PhotosGetUserTrash` + `PhotosDeleteItems`) without requiring `config.toml`, acquire `.weibo2gphotos.lock` then `.gphotos_maint.lock` (exit `2` on contention), and walk the bin once across all `--keyword` arguments.
- Restores items whose `last_error` matches `collection:<label>` or `search:<keyword>` (or `archive` for manually archived items when neither note matches); multi-source or already-purged bin items are skipped.
- Resets restored `trashed` rows back to `uploaded` and clears `last_error`.

### Per-photo and post operations (`photo {list, show, set-cover, trash, archive, unarchive, restore, requeue}`)

Use the `photo` subcommand group for AI-Agent-friendly, read-only queries and targeted Google Photos mutations (all supporting `--toon` and `--dry-run` on mutations, via `state.sqlite3` + `GP_AUTH_DATA` without requiring `config.toml`; live `trash`/`archive`/`unarchive`/`restore` mutations acquire `.weibo2gphotos.lock` then `.gphotos_maint.lock` and exit `2` on contention, while `--dry-run` previews and the read-only, `set-cover`, and `requeue` commands run lock-free beside `sync`):

```powershell
# Read-only inspection
cargo run --release -p weibo2gphotos -- photo list --album "<name>" --status uploaded --toon
cargo run --release -p weibo2gphotos -- photo show --pid "<pid>" --toon

# Preview the intended operation and scope
cargo run --release -p weibo2gphotos -- photo trash --post-id "<post_id>" --dry-run --toon
cargo run --release -p weibo2gphotos -- photo archive --target "<uid>:<pid>" --dry-run --toon
cargo run --release -p weibo2gphotos -- photo requeue --status "<status>" --album "<name>" --dry-run --toon
```

Rules:

- `--stdin` reads `PID` or `UID:PID` one per line (ignoring blank lines and `#` comments) to avoid command-line length limits on large batches.
- If a bare `--pid` matches multiple UIDs, `photo` mutations fail the item with `ambiguous_pid: matches UIDs …`; `photo show`/`set-cover` instead error with `matches multiple UIDs (…); pass --uid to disambiguate`.
- `photo trash` defaults `last_error` to `"manual"` (and `photo archive` defaults to `"archive:manual"`), while `photo unarchive` clears `archive:*` notes and `photo restore` restores `trashed` rows regardless of note.
- `photo requeue --status <status>` resets rejected/failed photos of that status (`no_face`, `multi_face`, `invalid_ratio`, `gif`, `duplicate`, `failed`) back to `pending` for re-screening; `--album`/`--uid` scope it and `--dry-run` only previews counts. `photo set-cover` picks one uploaded photo as its album cover (see [Album covers](#preview-and-apply-covers-via-cli)).
