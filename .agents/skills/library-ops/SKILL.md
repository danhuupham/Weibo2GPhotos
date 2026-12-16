---
name: library-ops
description: >-
  Operate the Weibo2GPhotos library in state.sqlite3: add/rename albums
  (Sino-Vietnamese naming, real-name verification, UID lookup and ordering),
  curate and apply album covers, inspect/repair the database (check-db,
  vacuum, reset-account), set album sort order and year-shard splits, and
  trash/archive/restore Google Photos items by search or per photo.
---

# Library operations

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use `--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`). Choose one flag per command.

Run commands with `.\target\release\weibo2gphotos.exe` (or `cargo run --release -p weibo2gphotos --`). An album in `state.sqlite3` maps a Google Photos album name to the Weibo UIDs that feed it, enforcing a strict `1 UID = 1 Album` invariant. Global settings live in `config.toml` (templated by [`config.example.toml`](../../../config.example.toml)).

## Albums: naming, real names, and UIDs

### Name the album (Sino-Vietnamese)

- Use the Sino-Vietnamese reading of the artist's **credited professional name**, not a birth name or social-media handle (for example, a credited stage name may differ from both the birth name and the social-media handle). Never include handle suffixes such as English names or decorative characters. Check each character's reading:

```powershell
cargo run --release -p weibo2gphotos -- sino-vietnamese "<characters>"
cargo run --release -p weibo2gphotos -- sino-vietnamese --reverse --han-mode simplified --toon "vương giai di"
```

- `--reverse --han-mode simplified` looks up Chinese character candidates from Sino-Vietnamese syllables (lowercase, tone-marked, space-separated); `--toon` gives structured output. If `hvdic.thivien.net` is unreachable, check it manually or confirm standard Vietnamese spelling (e.g. `meosaubiet.com`). When a character has multiple readings, pick the one Vietnamese sources use for the artist. Rare characters marked `(unmatched)` take the reading of their phonetic component (e.g. `炣` -> `Khả` from `可`) — always inspect every unmatched character by hand. When you only have a Sino-Vietnamese name, run the reverse lookup or search by pinyin below, then confirm the characters against the verified Weibo account before passing `--han`.

### Research real names when only a handle exists

Use a handle's Sino-Vietnamese reading only when no credited or real name exists:

1. Inspect the bio with `cargo run --release -p weibo2gphotos -- find-uid --uid <uid> --toon` (untruncated bio).
2. Search the account's own posts first with `find-uid --uid <uid> --search-posts "我叫,真名,本名,名字,原名,叫什么" --toon` (server-side visitor search, covers old posts; `--post-limit` defaults to 200 scanned posts per UID). Then search the exact handle alongside `真名`, `本名`, `原名`, and `叫什么` on the web. Use a logged-in browser only as fallback for Douyin/Xiaohongshu (login-walled, no visitor API).
3. Follow handles in the bio to Douyin, Xiaohongshu, Bilibili, TikTok, Instagram, or Facebook; check school/alumni news posts, fan posts, hashtags, and the account's own self-introduction posts.
4. Confirm with a second independent source (never rely on a single Q&A answer). When no real name exists, use the handle's reading and omit `--han` when running `album set`.

### Find and validate UIDs

```powershell
cargo run --release -p weibo2gphotos -- find-uid --toon "<characters>"
cargo run --release -p weibo2gphotos -- find-uid --org --toon "<characters>"
```

Try pinyin if Chinese characters return no match. `find-uid` mints Sina Visitor cookies automatically when `WEIBO_COOKIE` is unset; if a personal `WEIBO_COOKIE` in the OS keyring is expired, update or clear it in **Settings → Connections** or via `weibo2gphotos auth`.

Check `verification` (`"org"`, `"personal"`, `""`) and `verified_reason`:

- Dedicated artist studios carry `"verification": "org"` (`微博官方认证`, Blue V), even when `screen_name` omits `工作室` or the artist's name (e.g. a playful fan-run studio name that contains neither `工作室` nor the artist's name). `--org` queries Weibo's Blue-V filter (`auth=org_vip`), matching `verified_reason` directly so creative-named and low-follower studios surface reliably.
- If `--org "<characters>"` finds no studio and the personal `screen_name` uses a shortened stage name (e.g. a full stage name shortened to a nickname handle), re-run `--org` with that shortened name and also search `"<characters>工作室"` without `--org`.
- If an actor/singer has no `"org"` studio, review secondary accounts in the general results, search by the personal `screen_name`, and inspect bios (`--uid <uid> --toon`) to catch unverified staff/assistant accounts.

Selection rules:

- Only actors, singers and other artists have a dedicated studio account (`XX工作室`, `XX Official`); influencers and bloggers generally do not, so look for one only for an artist/actor/singer.
- Reject unverified name squatters (`"verification": ""` claiming `XX工作室`) and personal Yellow-V bloggers/studios (`"verification": "personal"`), unless bio/links confirm an official artist-run staff account. An exact-name `"verification": ""` personal account is acceptable when its bio independently confirms identity; inspect it with `find-uid --uid <uid> --toon` first.
- Include only accounts that represent that single artist: the personal account, a studio account, or a single-artist fan/super-topic account the user explicitly approves.
- **Never** add multi-artist company/agency accounts (they mix other artists into the album).
- **Avoid** adding fan-club/fan accounts (`后援会`, `粉丝会`, `粉丝团`, `网宣`, `超话`) unless the user explicitly asks and the account covers that one artist only.
- Each UID may belong to **one album only** (`1 UID = 1 Album` enforced in `state.sqlite3`).

### Order UIDs and update `state.sqlite3`

The UID order (position in `StoredAlbum.uids`, persisted as `uid_rank` `0..N` on the `users` row) is the deduplication tie-breaker after photo quality: studio account first (if any), personal account next, any additional account for the same artist after that.

Use the `album` CLI to inspect, add, O(1) rename, update, or remove albums atomically in `state.sqlite3` (while syncing any `[search_trash]` album references in `config.toml` and reconciling remote Google Photos primary/shard titles — check the `remote_rename` field; re-running `album set` retries any mismatched titles):

```powershell
cargo run --release -p weibo2gphotos -- album list --toon --limit 30
cargo run --release -p weibo2gphotos -- album list --toon --filter "Album Mẫu"
cargo run --release -p weibo2gphotos -- album set --name "Album Mẫu" --han "示例艺人" --uids "1000000001,1000000002" --toon
cargo run --release -p weibo2gphotos -- album set --name "New Name" --rename-from "Old Name" --uids "1000000001,1000000002" --toon
cargo run --release -p weibo2gphotos -- album remove --name "Album Mẫu" --toon
cargo run --release -p weibo2gphotos -- album shards --min-uploaded 10000 --by-year --toon
cargo run --release -p weibo2gphotos -- album split --dry-run --toon
```

Use Desktop Studio (`Albums` -> `Edit Album`) for per-album `AlbumOverrides` stored on `StoredAlbum` (`solo_only`, `face_confidence_threshold`, `min_face_ratio`, `multi_face_confidence_threshold`, `aspect_ratios`, `favorite_min_score`, `favorite_best_photos`; see [`Per-album profiles`](../../../docs/design/configuration-and-profiles.md#per-album-profiles)).

Validate stored albums (prefer `--filter`/`--limit` over a full dump) and optionally check or follow the added UIDs (requires a personal `WEIBO_COOKIE` in the OS keyring; `--follow` caps at 9 POSTs per run (`MAX_FOLLOWS_PER_RUN`) and reports deferred UIDs so a later run can continue; POSTs are paced with a jittered 4-9 second delay to stay below Weibo's rate limit, whose exact threshold and window are unknown. Do not chain immediate re-runs to evade the per-run cap — leave a cooldown between follow sessions. Stop at once when `limit_reached` is reported or on the first follow error (e.g. HTTP 400): report the followed/deferred/failed UIDs, wait for cooldown, and resume only in a later session after user confirmation):

```powershell
cargo run --release -p weibo2gphotos -- album list --toon --filter "<Name>"
cargo test -p w2g-db --test db_tests
cargo run --release -p weibo2gphotos -- weibo-follow --uid "<uids>" --toon
cargo run --release -p weibo2gphotos -- weibo-follow --uid "<uids>" --follow --toon
```

## Album covers

Curate and apply Google Photos album covers after uploads settle. Picks live in the `album_covers` table of `state.sqlite3`, one row per Google Photos target (primary album or year shard).

### Pick covers in Desktop Studio

Launch the native `egui` Desktop Studio app (`.\target\release\weibo2gphotos.exe` or `cargo run --release -p weibo2gphotos -- app`) and switch to **Albums** -> **Cover Sheet** (press `4` or use `Ctrl+K`):

- The roster lists every Google Photos target of the configured albums. Selecting an album loads each target's [ranked shortlist](../../../crates/w2g-sync/src/maint/cover_picker.rs) from `state.sqlite3` (read-only), shown as square, center-cropped Sina CDN thumbnails.
- Studio keeps thumbnails in memory across album changes and prefetches the next target in the filtered roster. Use Refresh to reload the selected shortlist and retry failed thumbnails.
- Selecting a candidate tile calls `PickerState::pick_cover_blocking` in-process and writes the pick to `state.sqlite3`. After the pick succeeds, the sheet advances to the next unpicked target: the next chip of the same album (wrapping once within the group), then the next unpicked album below the current one in the visible roster (no album-level wrap; a failed pick stays put).
- Use **Set as cover** in the `Photo Loupe` of `Photos` for any uploaded photo. The worker resolves the photo in `state.sqlite3`, routes it by [Weibo calendar year](../../../docs/design/uploading-and-albums.md#year-sharded-overflow-albums) and writes the pick. A loupe pick also starts a `SetCovers` job for that album, so Google Photos shows the new cover without a separate **Apply Covers** click.
- For agents without the GUI, the same pick is available on the CLI: `photo set-cover --pid <PID> [--uid <UID>] [--dry-run] [--toon]` resolves the album/year shard from `state.sqlite3` and writes the pick (`--dry-run` only resolves).
- A split album shows chips for each Google Photos album (`Main`, then each year range); each chip has its own candidate grid and cover.
- `Apply Dry-Run` and **Apply Covers** in the toolbar run the `set-covers` pass directly. The **Force re-apply** checkbox re-applies picks already marked applied (the loupe auto-apply never forces).

### Preview and apply covers via CLI

Always dry-run first, then apply (live runs use `GP_AUTH_DATA`, acquire `.weibo2gphotos.lock` then `.gphotos_maint.lock`, and exit `2` on contention; `--dry-run` is lock-free):

```powershell
cargo run --release -p weibo2gphotos -- set-covers --dry-run
cargo run --release -p weibo2gphotos -- set-covers [--album "Name"] [--force]
```

- Planned/applied summaries go to `stdout` (pass `--toon` for agent review), unresolved/failure messages go to `stderr`, and structured events go to `logs/weibo2gphotos.log`. Both text and structured reports list `skipped` picks separately from `applied`. Reads picks from `state.sqlite3`.
- Uses `PhotosGetCollection` (matching by `dedup_key`, up to 200 pages) and `PhotosSetCollectionCover`, skipping albums already displaying the chosen cover. Picks already marked applied for their target (with no `last_error`) are skipped with no RPC; pass `--force` (or tick **Force re-apply**) to re-apply them — manual cover changes in Google Photos are only repaired that way or by picking again. Pending covers apply on up to 4 workers; each pick's target is the main album ID or the matching shard album ID, so a shard photo is never applied to the main album.
- On success the pick row records the applied cover and album ids; on failure it records `last_error`. Exits with `1` if any selected album fails or stays unresolved (including on `--dry-run`), or on live runs if `GP_AUTH_DATA` is missing or invalid.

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

To reset discovery for one or more accounts (keeping `album_id` and existing photo rows) or wipe local `posts`/`photos` rows (preserving `albums`), **always use `reset-account`** instead of mutating `state.sqlite3` externally:

```powershell
# Preview without locking or modifying state.sqlite3:
cargo run --release -p weibo2gphotos -- reset-account --uid "<UID>" --mode discovery --dry-run --toon
cargo run --release -p weibo2gphotos -- reset-account --uid "<UID>" --mode wipe --dry-run --toon

# Apply immediately (discovery reset keeps posts/photos; wipe clears posts/photos for that UID):
cargo run --release -p weibo2gphotos -- reset-account --uid "<UID>" --mode discovery
cargo run --release -p weibo2gphotos -- reset-account --uid "<UID>" --mode wipe
```

- `reset-account --toon` returns `ok: true` and an `accounts` list even for a single UID. On a handler error, check `ok: false` and the `error` message.
- `wipe` deletes the `users` row plus `posts`/`photos` for that UID atomically while keeping `albums` rows intact, then sweeps DB-wide stale cover picks (photo missing or no longer `Uploaded`). Because remote Google Photos albums still hold those photos, re-syncing without `check_remote_duplicates` may create duplicates unless the remote duplicate guard matches their bytes.

### Google Photos album sort order (`Newest first`)

Apply `Newest first` to newly created albums via `GP_AUTH_DATA` (`PhotosReorderCollection`; live runs acquire `.weibo2gphotos.lock` then `.gphotos_maint.lock` and exit `2` on contention, while `--dry-run` is lock-free):

```powershell
cargo run --release -p weibo2gphotos -- set-sort-order --dry-run
cargo run --release -p weibo2gphotos -- set-sort-order
cargo run --release -p weibo2gphotos -- set-sort-order --album "Album Mẫu"
```

### Overflow album year shards

Google Photos enforces a `20,000`-item ceiling per album. `sync` never splits inline: at `ALBUM_SPLIT_THRESHOLD` (`18,000`, packed to 12,000 for headroom) or on layout drift it enqueues a durable repair job (`album_repair_jobs`); the Desktop scheduler drains the queue (per-album lock + lease fencing, incremental executor that reuses verified shards and reconciles the primary in place), and CLI `album split` drains through the same executor. Attach pauses a single collection at tracked physical count `19,500`:

```powershell
# Lock-free read-only inspection (filter by min count, album, or per-year breakdown):
cargo run --release -p weibo2gphotos -- album shards --min-uploaded 10000 --by-year --toon
cargo run --release -p weibo2gphotos -- album shards --album "Album Mẫu" --toon

# Dry-run plan (lock-free, no GP_AUTH_DATA) and live execution (acquires .weibo2gphotos.lock):
cargo run --release -p weibo2gphotos -- album split --dry-run --toon
cargo run --release -p weibo2gphotos -- album split --album "Album Mẫu" --toon
cargo run --release -p weibo2gphotos -- album split --album "Album Mẫu" --rebalance --toon
cargo run --release -p weibo2gphotos -- album split --rebalance --rebuild --dry-run --toon

# List stale Google Photos shells left by older splits (needs GP_AUTH_DATA), then delete them:
cargo run --release -p weibo2gphotos -- album prune-shells --toon
cargo run --release -p weibo2gphotos -- album prune-shells --album "Album Mẫu" --apply --toon

# Remove specific photos from an album's primary collection (photos stay in the library):
cargo run --release -p weibo2gphotos -- album remove-items --album "Album Mẫu" --dedup-key "dk1,dk2" --toon
cargo run --release -p weibo2gphotos -- album remove-items --album "Album Mẫu" --dedup-key "dk1,dk2" --apply --toon
```

`album split --rebuild` is the escape hatch when kept-range reuse is suspected: on eligible splits it skips shard reuse and keeps an existing reachable primary collection in place. In `--dry-run` previews, ordinary `--rebalance` with no new ranges plans nothing (`planned_count=0`, `plans=[]`) — shard collapse/merge-back needs explicit `--rebalance --rebuild`, while `--rebuild` alone retains plain split eligibility. `album set --rename-from` also reconciles remote Google Photos titles for the primary and all shards; re-running `album set` re-attempts any titles left mismatched (see the `remote_rename` field). A split deletes its superseded Google Photos albums, but an interrupted or failed delete can leave duplicate album shells that `state.sqlite3` no longer tracks; `prune-shells` matches remote titles to current album/shard ids, previews by default, keeps a main album whose id is unknown, flags shard-shaped titles that are not recorded at all, and deleting an album never deletes its photos.

### Desktop Studio, scheduler, and Windows startup

Running the windowless launcher `target\release\weibo2gphotos-studio.exe` (or `weibo2gphotos.exe` with no subcommand / `app [--minimized]`) opens the native pure-Rust `egui` Desktop Studio paired with a pure-`std` loopback NDJSON IPC server (`127.0.0.1:0`) and Windows System Tray icon:

Launch from an interactive Windows session only (`Start-Process` with `weibo2gphotos-studio.exe`), and never pass the internal `--gui-host` flag manually or cold-start from a sandboxed/job-object shell. Full launch rules: [sync-ops](../sync-ops/SKILL.md#cold-starting-desktop-studio-in-the-background-windows) and [Desktop Studio lifecycle and IPC control](../../../docs/design/operations.md#desktop-studio-lifecycle-and-ipc-control).

```powershell
# Recommended detached background launch (survives closing the terminal):
Start-Process -FilePath "$PWD\target\release\weibo2gphotos-studio.exe" -WorkingDirectory "$PWD"
Start-Process -FilePath "$PWD\target\release\weibo2gphotos-studio.exe" -ArgumentList '--minimized' -WorkingDirectory "$PWD"

# Direct CLI launch (spawns detached host with CREATE_NO_WINDOW; focuses existing window if already running):
.\target\release\weibo2gphotos.exe
.\target\release\weibo2gphotos.exe app --minimized
```

- Configure recurring sync, live feed watch, and search-and-trash schedules (`auto_sync_enabled`, `auto_sync_times`, `auto_sync_interval_hours`, `auto_trash_enabled`, `auto_trash_times`, `auto_trash_interval_hours`, `live_watch_enabled`, `live_watch_interval_minutes`, `close_to_tray`) under `[desktop]` in `config.toml` or in Desktop Studio under **Settings** -> **Auth & Schedule**. Recurring schedules default to `false`, `[]`, and `0`; live watch defaults to `false` and `10`; `close_to_tray` defaults to `true`.
- Enable **Run at Windows login** in Desktop Studio to register `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`Weibo2GPhotos` = `"\"<exe>\" --home \"<app_home>\" --minimized"`, preferring sibling `weibo2gphotos-studio.exe` when present).
- Closing the window hides to the system tray when `close_to_tray = true`; quit cleanly via the tray menu.

## Search-based trash, search-and-archive, and archive-to-trash

### Run search-based trash

Run immediately without pre-checks unless the user asked for `--dry-run`. Because the walk is paced and takes many minutes, run it in the background or with a `900000` ms timeout:

```powershell
if (Test-Path target\release\weibo2gphotos.exe) { .\target\release\weibo2gphotos.exe search-and-trash } else { cargo run --release -p weibo2gphotos -- search-and-trash }
```

Add `--dry-run` only when asked to count matches first (still authenticates with `GP_AUTH_DATA` and uses search RPC quota to query Google Photos, while leaving Google Photos items and `state.sqlite3` unchanged). Pass `--album <ALBUM>` or `--exclude-album <ALBUM>` (repeatable or comma-separated) to restrict or exclude specific configured albums for a single run without editing `config.toml`. Pass `--config PATH` or `--db PATH` to target non-default files.

Operational rules:

- Live runs acquire only `.gphotos_maint.lock` under `app_home` (not `.weibo2gphotos.lock`), so `search-and-trash` runs beside a live `sync` while serializing against other live `search-and-trash` / `search-and-archive` passes (or scheduled `auto_trash`) and the paired live maintenance commands (`album prune-shells --apply`, `album remove-items --apply`, live `photo` mutations, `set-covers`, `set-sort-order`, `archive-to-trash`, `restore-trash`), which acquire `.weibo2gphotos.lock` then `.gphotos_maint.lock`; contention on the maint lock exits with code `2`, and `--dry-run` previews take no lock.
- `PhotosSearchItems` shares one server quota bucket across JSPB keywords and Protobuf `/documents/` collections (isolated from `sync`, `archive-to-trash`, `restore-trash`, `set-covers`, and `set-sort-order`), with both a ~20–30 calls/min burst limit (retried via `RETRY_SEARCH` at ~30s base delay) and a hard 60-call / 45-minute rolling ceiling guarded by the 55-call budget in `.search_rpc_budget.json` (see [Where limits and pacing are set](../../../docs/reference/gphotos-rpc.md#where-limits-and-pacing-are-set)).
- `[search_trash]` keys `keywords` and `collections` (plain collection names like `"Identity"`, `"Screenshots & recordings"` or `/documents/` URLs) in `config.toml` run via `GP_AUTH_DATA` against `PhotosSearchItems`. Pass-wide `include_albums` and `exclude_albums` apply to both `keywords` and `collections`, while `[search_trash.keyword_includes]` and `[search_trash.keyword_excludes]` refine individual keywords (pruning any keyword or collection whose effective `included \ excluded` album set is empty before making RPC calls, walking up to `SCOPED_KEYWORD_MAX_PAGES = 5` pages per result class for album-scoped keywords vs `1` for unscoped keywords, then deepening pending keyword classes round-robin with leftover budget up to `DEEPEN_MAX_EXTRA_PAGES = 10` extra pages per class while reserving `DEFAULT_COLLECTION_MAX_PAGES = 1` call per eligible collection; collections are not deepened). `SCOPED_KEYWORD_MAX_PAGES` and `DEFAULT_COLLECTION_MAX_PAGES` are owned by [configuration-and-profiles.md](../../../docs/design/configuration-and-profiles.md#recovery). Scheduled Desktop Studio `auto_trash` runs automatically chain `archive-to-trash` right after `search-and-trash`. Never put unquoted `-term` negation tokens in `keywords` (Google's parser crashes with `HTTP 500`, and config validation rejects them; use `"exact phrase"` quotes or album scope rules instead).
- Real runs move matches to the Google Photos bin and mark matching `uploaded` rows `trashed` with `last_error` recording the matched source note (`search:<keyword>` or `collection:<label>`), returning exit code `1` if any batch fails remotely. Pass `--toon` to `search-and-trash`, `search-and-archive`, `archive-to-trash`, or `restore-trash` for structured output.

Report the exact outcome from stdout/stderr or `logs/weibo2gphotos.log`:

- Success / no-op: `"No uploaded library photos matched the configured search sources."`, `"Trashed N of M matched photo(s) (F failed)."` (`event=search_trash_done`), or `"[dry-run] Would trash N matched photo(s) across K source(s) (skipped S excluded)."` (`event=search_trash_dry_run`).
- Auth / budget / config errors: report any `GP_AUTH_DATA` auth error, RPC budget exhaustion, rate limit, or missing `state.sqlite3`.

### Run search-and-archive (review in Archive before trashing)

Walks `[search_trash]` `keywords` and `collections` using the same `.search_rpc_budget.json` quota, pass-wide/per-keyword album scopes, and `--album` / `--exclude-album` CLI flags, but moves matched uploaded items to Google Photos **Archive** instead of Trash (`PhotosSetArchiveState`, `archive:<source>` audit note in `state.sqlite3`). Photos already marked `archive:*` are skipped on future runs so any false positives you manually unarchive in Google Photos stay unarchived.

```powershell
cargo run --release -p weibo2gphotos -- search-and-archive --dry-run
cargo run --release -p weibo2gphotos -- search-and-archive --album "Album Mẫu" --dry-run
cargo run --release -p weibo2gphotos -- search-and-archive
```

### Move reviewed / manual Archive items to Trash (`archive-to-trash`)

Enumerates every item currently in Google Photos **Archive** via `GP_AUTH_DATA` (`PhotosGetUserItems`, `sourceCode = 2`), intersects with `uploaded` rows in `state.sqlite3` (covering both `search-and-archive` matches left in Archive and photos you manually archived in Google Photos), moves them to Trash in batches of 50, and marks them `trashed` (`collection:<label>` if archived from a collection, `search:<source>` if archived by keyword search, or `archive` if manually archived). Needs only `GP_AUTH_DATA` + `state.sqlite3` (`config.toml` is not required).

```powershell
cargo run --release -p weibo2gphotos -- archive-to-trash --dry-run
cargo run --release -p weibo2gphotos -- archive-to-trash
```

### Restore a removed keyword, collection, or `archive`

Remove the keyword or collection from `[search_trash]` in `config.toml` first (otherwise future `search-and-trash` / `search-and-archive` runs will match the items again). Pass `--keyword` once per keyword or collection label (repeatable; e.g. `--keyword 'Identity' --keyword 'Books & magazines'`), or `--keyword archive` to restore items that were manually archived and trashed by `archive-to-trash`. Always preview with `--dry-run` before restoring:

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
# Read-only inspection (no GP_AUTH_DATA required)
cargo run --release -p weibo2gphotos -- photo list --album "Album Mẫu" --status uploaded --page 1 --per-page 20 --toon
cargo run --release -p weibo2gphotos -- photo show --pid <PID> --toon

# Preview and execute mutations by --pid, --post-id, --target UID:PID, or --stdin
cargo run --release -p weibo2gphotos -- photo trash --pid <PID1>,<PID2> --dry-run --toon
cargo run --release -p weibo2gphotos -- photo trash --post-id <POST_ID> --note manual --toon
cargo run --release -p weibo2gphotos -- photo archive --target <UID>:<PID> --toon
cargo run --release -p weibo2gphotos -- photo unarchive --pid <PID> --toon
cargo run --release -p weibo2gphotos -- photo restore --pid <PID> --toon
cargo run --release -p weibo2gphotos -- photo requeue --status no_face --dry-run --toon
cargo run --release -p weibo2gphotos -- photo requeue --status failed --album "Album Name" --toon
```

Rules:

- `--stdin` reads `PID` or `UID:PID` one per line (ignoring blank lines and `#` comments) to avoid command-line length limits on large batches.
- If a bare `--pid` matches multiple UIDs, `photo` mutations fail the item with `ambiguous_pid: matches UIDs …`; `photo show`/`set-cover` instead error with `matches multiple UIDs (…); pass --uid to disambiguate`.
- `photo trash` defaults `last_error` to `"manual"` (and `photo archive` defaults to `"archive:manual"`), while `photo unarchive` clears `archive:*` notes and `photo restore` restores `trashed` rows regardless of note.
- `photo requeue --status <status>` resets rejected/failed photos of that status (`no_face`, `multi_face`, `invalid_ratio`, `gif`, `duplicate`, `failed`) back to `pending` for re-screening; `--album`/`--uid` scope it and `--dry-run` only previews counts. `photo set-cover` picks one uploaded photo as its album cover (see [Album covers](#preview-and-apply-covers-via-cli)).
