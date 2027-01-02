# Configuration and per-album profiles

[Documentation](../README.md#design-decisions) ·
[Per-album profiles](#per-album-profiles) ·
[Global settings](#config-schema-and-tables) · [Overrides](#override-allowlist)
· [Album CLI](#resolution-and-cli-management) ·
[Search-based trash](#search-based-trash) · [Recovery](#recovery)

Use `config.toml` for global preferences and `state.sqlite3` for album
membership and overrides. See
[crate boundaries](./architecture.md#crate-layer-topology) for ownership.

## Per-album profiles

**Decision.** Store global settings in typed TOML tables. Keep each album and
its `AlbumOverrides` in the `albums` table.

**Context.** Albums can have different mixes of portraits and group shots.
Database profiles allow these differences, enforce `1 UID = 1 Album` and keep
album renames O(1).

| File | Responsibility |
| :--- | :--- |
| [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs) | Global configuration schema, defaults, validation and album overrides |
| [`config.rs`](../../crates/w2g-core/src/config.rs) | Configuration loading, parsing and persistence |
| [`config.example.toml`](../../config.example.toml) | Example configuration |
| [`desktop_config.rs`](../../crates/w2g-platform/src/desktop_config.rs) | Desktop preferences |

### Config schema and tables

#### Global settings

- `ConfigDocument` section structs use `#[serde(default, deny_unknown_fields)]`.
  `PhashConfig` carries no serde attributes, and `AlbumOverrides` relies on the
  check on `RawAlbumEntry`.
- `parse_config_doc_str` strips a UTF-8 byte-order mark. Missing or blank files
  use `ConfigDocument::default()`.
- Invalid TOML or unknown keys abort the run.
- `save_config_doc` validates and re-parses the rendered TOML before writing
  `config.toml` atomically with `w2g_core::paths::write_bytes_atomic`.

**Settings → Performance** exposes face inference device, workers,
memory, page delay and feed discovery (`[runtime]` and `[discovery]`). Face inference
is global. An existing configuration without `runtime.inference_device` means
`"auto"`;
`"cpu"` forces CPU. Studio writes the opaque `"gpu:<adapter-key>"` for a
selected GPU model at its OS-reported location (Windows adapter interface or
Linux PCI slot). This distinguishes identical models in separate slots without
storing a raw device path. If that location disappears, the preference is kept
and screening tries CPU. Replacing a card with the same model in the same slot
can look unchanged: this is a location preference, not a hardware serial.
A GPU without a unique reported location can still be used by Auto, but is
not offered individually. Menu order and driver names are never device IDs.
The single-choice Settings fields use dropdowns; device names need a location
suffix only when models have the same display name. The detector session line
reports the cached session when available, including a recovery to CPU; it
does not imply a job is running or predict which GPU Automatic will use.
After reconnecting hardware or repairing its driver, use **Refresh GPU list**.
A successful rescan lets the next job retry the saved Auto/GPU device without
changing the current settings or interrupting work already running.
This changes face inference, not Studio rendering, the number of CPU
workers, or which photos pass the configured filters.

#### Album records

- Each `StoredAlbum` record in the `albums` table (keyed by the monotonic
  `album_num` primary key) defines `name`, optional `han` (Chinese name),
  non-empty `uids`, and `overrides` (`AlbumOverrides`).
- Use the title the user chooses. It can be a topic, event, collection, person
  or account handle. The optional `han` field adds a Chinese name for lookup; it
  does not constrain the title.
- `1 UID = 1 Album` is enforced by `AlbumsStore` (`upsert_album_entry`,
  `upsert_album_preserving_metadata`, and `ensure_runtime_album_for_uids`),
  rejecting any UID already owned by another configured album with
  `DbError::InvalidInput`.
- An album can take multiple selected Weibo accounts. Group related accounts
  when their posts belong in the same destination. An artist and studio are one
  example, not a restriction on account types.

#### TOML sections

Find each section's keys and recommended setup in
[`config.example.toml`](../../config.example.toml).

| Section | Purpose |
| :--- | :--- |
| `[runtime]` | Face inference device, auto-balancer ceilings, CPU screening cap, and in-memory `ReadyPool` byte cap (`0` = auto/default resolution) |
| `[discovery]` | Wall crawl pacing and fast-feed trigger discovery |
| `[screening]` | Choose All photos (`all_photos`) or Faces only (`portrait`) and tune the face filters |
| `[phash]` | Perceptual deduplication distances and UID overrides |
| `[favorites]` | Aesthetic scoring and favorite threshold |
| `[desktop]` | Tray close behavior, independent built-in schedules, and Live Feed Watch polling |
| `[search_trash]` | Cleanup collections and keyword rules; optional Archive sweep |

Live sync automatically retires eligible duplicates and applies Weibo photo
metadata. For compatibility, configuration parsing accepts old `[safety]`
booleans and `[metadata].mode` but ignores them.

### Screening mode

`[screening].mode` is run-wide. When omitted, it defaults to Faces only
(`portrait`), so existing configurations keep the same behavior. The example
configuration
selects `all_photos` for a fresh setup. In `all_photos`, the face, aspect
ratio and automatic favorite rules do not run; media validation, pHash
deduplication and the other upload policies still apply. Face filter overrides
remain saved and take effect again when the mode returns to Faces only.

### Override allowlist

- [`AlbumOverrides`](../../crates/w2g-core/src/config_profiles/album_profile.rs)
  defines the allowed overrides persisted in `StoredAlbum`.
- `validate_album_entry` trims names, normalizes non-empty UIDs, and rejects
  invalid float ranges (`0.0..=1.0` for confidence and face ratio, `0.0..=100.0`
  for `favorite_min_score`) or empty `aspect_ratios` overrides (while
  `enable_aspect_ratio_filter` is true).
- Pacing (`wall_page_delay`), `screening.mode` and `enable_aspect_ratio_filter`
  stay run-wide in `config.toml`, while GIF rejection, reciprocal aspect ratios,
  pHash deduplication, batch sizing, and prefetch depth are fixed engine
  invariants. pHash per-UID thresholds stay in `[phash].same_uid_overrides`.

### Resolution and CLI management

- `load_settings_with_albums` resolves `Settings.albums` and
  `Settings.album_configs` from configured `state.sqlite3` entries
  (`AlbumsStore::list_configured_albums`) plus CLI `--album` and `--uids`
  selections (the no-database path passes `&[]`).
- `Settings::settings_for_album(album)` overlays declared overrides onto
  run-wide settings (`Cow<Settings>`), borrowing unchanged settings when an
  album has no overrides.
- `--album` and `--uids` select targets at runtime without mutating
  `state.sqlite3` profiles; `--uids` targets `--album` (default `Weibo Photos`)
  and inherits overrides only when that name matches a configured album.
- `weibo2gphotos album list [--filter <TEXT>] [--limit <N>] [--json | --toon]`
  shows albums whose name, Han name, or UID contains `TEXT`, ignoring case and
  Vietnamese accents. `--limit` bounds output while both structured formats
  report the full matched `total` alongside the shown `count`.
- `weibo2gphotos album set --name <NAME> [--han <HAN>] --uids <UIDS> [--create-only | --rename-from <OLD>] [--json | --toon]`
  and `weibo2gphotos album remove --name <NAME> [--json | --toon]` provide
  atomic CRUD on `state.sqlite3` alongside Desktop Studio. In Studio, **Albums →
  New** requires a title not already stored locally, including titles reserved
  by earlier syncs. Select an existing profile in the roster to edit its
  sources; `album set` can still update it by name.
- `album set --create-only` checks the normalized name and UID ownership in
  the same transaction as creation. It rejects even unconfigured historical
  owners and creates only an unbound local profile, without loading Google
  Photos credentials or reconciling remote titles.
- `album set --rename-from <OLD>` performs an O(1) rename in `state.sqlite3` by
  updating one `albums` row. `sync_search_trash_album_rename` updates album
  references in `config.toml`.
- Removing an album in Studio or with `album remove` calls
  [`sync_search_trash_album_remove`](../../crates/w2g-core/src/config.rs). It
  removes the name from include lists and preserves exclusions because the
  removed album can still have tracked uploads.

Removing the last name from a keyword’s `only` list preserves `only = []`;
that keyword still matches nothing. Other rules keep their own scopes.

### Album identity

- The album name travels with each candidate through
  `ScreeningContext.album_name`, and its resolved face thresholds travel as
  `ScreeningContext.face_policy` (a `FacePolicy` from `w2g-media`), so screening
  applies per-album filters consistently across every batch.
- Each `AlbumFilters` holds resolved screening and favorites sections plus
  run-wide limits. The default filters, per-album filters and lazy
  `AlbumHashIndex` instances share one `Arc<PhashConfig>`, including UID
  overrides. No album retains a copy of the full `Settings` or album list.
- Commit metadata resolves the threshold through
  `commit::metadata::favorite_min_score` (`favorites.min_score` when
  `best_photos`); startup favorite repair uses
  `AlbumFilters::favorites_for_album`.
- UID order inside `StoredAlbum.uids` (`uid_rank` `0..N` on `StoredUser`) serves
  as the
  [album rank tie-breaker](./screening-and-deduplication.md#quality-first-replacement).

**Where it lives.**

- [`config.rs`](../../crates/w2g-core/src/config.rs) — loads global
  `config.toml`, resolves credentials via
  [`credentials.rs`](../../crates/w2g-core/src/credentials.rs), and owns atomic
  `save_config_doc`, `load_settings_with_albums`, `[search_trash]` sync helpers,
  and `Settings`.
- [`ConfigDocument`](../../crates/w2g-core/src/config_profiles.rs) combines
  [global settings](../../crates/w2g-core/src/config_profiles/schema.rs) and
  [cleanup settings](../../crates/w2g-core/src/config_profiles/cleanup.rs).
  [Validation](../../crates/w2g-core/src/config_profiles/validation.rs) covers
  both the document and individual album entries.
- [`crud.rs`](../../crates/w2g-db/src/albums/crud.rs) — `AlbumsStore` CRUD
  (`list_configured_albums`, `upsert_album_entry`, `remove_configured_album`,
  `ensure_runtime_album_for_uids`), `1 UID = 1 Album` enforcement, and O(1)
  rename.
- [`desktop_config.rs`](../../crates/w2g-platform/src/desktop_config.rs)
  — persists `[desktop]` schedule settings and
  `[search_trash].scheduled_cleanup`. Pure schedule math (`next_scheduled_run`,
  `next_interval_run`, `next_combined_run`, `due_schedule_slot`) lives in
  [`scheduler.rs`](../../crates/w2g-desktop/src/scheduler.rs).
- [`models.rs`](../../crates/w2g-sync/src/models.rs) — `AlbumFilters` (small
  per-album `screening`/`favorites` copies, `Arc`-shared `phash`, run scalars,
  `face_policy()`) and `AlbumProfileFilters`, the shared screening policy
  bundle.
- [`sync_run.rs`](../../crates/w2g-sync/src/sync_run.rs) — builds
  `AlbumProfileFilters` for each run and loads the one per-run `YuNet` detector
  in Faces only mode (`build_face_filter`); the Desktop Studio cache in
  [`jobs/sync.rs`](../../crates/w2g-desktop/src/jobs/sync.rs) likewise holds one detector per model path.

## Search-based trash

**Decision.** Google Photos search determines which items match Search & Trash.
A local upload record is not required. Album restrictions use locally known
owners, not a remote inventory of album membership.

**Context.** Google Photos detects OCR text and visual labels server-side that
no local filter can infer, and utility collections hold saved queries that
cannot be emptied in bulk from the web UI.

### Credentials

The first-party Google Photos client (`w2g_gphotos::rpc::client::Client`)
handles search, trash listings, moves and restores. Missing or expired
`GP_AUTH_DATA` stops a live pass before it changes state.

| Preview | Dependencies | Remote changes |
| :--- | :--- | :--- |
| `search-and-trash --dry-run` | `GP_AUTH_DATA` (Google Photos search) and existing `state.sqlite3` (read-only) | None |
| `restore-trash --dry-run` | Existing `state.sqlite3` (read-only); no `GP_AUTH_DATA` | None |

`search-and-trash --dry-run` queries Google Photos and reads the existing
database for ownership and reporting. It does not change photos or local rows.
`restore-trash --dry-run` reads only `state.sqlite3` and requires no
`GP_AUTH_DATA`.

### Keyword and collection search

Keywords and utility collections share the same Google Photos search quota.
Choose a collection in Studio under **Cleanup** or use
[`config set --collection`](../cli-and-automation.md#edit-global-settings).
Only the titles listed by `config collections` are accepted. The client resolves
each selected title against the account at search time, except for
`Screenshots & recordings`, which uses the built-in category. See the
[search protocol reference](../reference/gphotos-rpc.md#search-query-schema-and-server-behavior)
and [collection codec](../../crates/w2g-gphotos/src/search/collection_codec.rs)
for wire formats.

#### Page limits

Each keyword reads two result classes: most recent and most relevant (which
includes archived items). An advancing token can require another keyword page
even if the current page is empty or contains only known keys.

Search reads the required keyword pages first, then each eligible collection
in order. Each collection stops at its first nonempty page, the end of
results or **five pages total**, whichever comes first. If the fifth page
still has a fresh cursor, `capped_collections` names that collection.
This is a normal page limit. Later pages can still contain matches.

Search spends any remaining quota on optional keyword pages. A recoverable
read failure is logged and stops optional deepening without changing the
required scan status. An explicit Stop, authentication failure or other fatal
error still aborts before applying changes.
A key eligible under multiple completed sources is processed once. Matching
local uploads retain the eligible source labels for [recovery](#recovery).

### Budget and errors

Preview and apply both spend the
[shared rolling search budget](storage-and-run-safety.md#the-single-instance-lock).
Keywords and collections share [55 calls per rolling 45 minutes](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set).
Each search page attempt, including an empty page or a search retry, consumes
one slot. Catalog lookups and transport-level authentication replay are not
separately metered by this search budget. When quota runs out,
[completed sources can still apply](#search-completion-and-safe-retry).

### Trash targets and scoping

Configure collections and keyword rules in **Settings → Cleanup** or TOML:

```toml
[search_trash]
collections = ["Screenshots & recordings"]

[search_trash.keywords]
"poster" = "all"
"rehearsal" = { except = ["Aster Vale"] }
'"press preview"' = { only = ["Aster Vale", "Bảo Lam"] }
```

For **Search & Trash**, both manual and scheduled:

| Source or keyword rule | Eligible Google Photos matches |
| :--- | :--- |
| Collection or `"all"` | Any result from that source, including untracked photos and restored items still marked trashed locally. |
| `except` only | Skip a photo if **any known owner** is excluded. With no known owner, it remains eligible. |
| `only` | Require **at least one known owner** in the list. Unknown-only items do not qualify. This takes precedence over `except`, even for the same album; `only = []` matches nothing. |

Each source is independent. One eligible source is enough even if another
excludes the same photo. A shared photo moves to Trash everywhere, not just
in the album that matched. Exact-phrase quotes are supported; unquoted
[`-term` is not](../reference/gphotos-rpc.md#search-query-schema-and-server-behavior).

#### Search runs and scheduled cleanup

- For Search & Trash, one-run CLI filters (`--album` / `--exclude-album`)
  are an **additional restriction**: ownership must be known and all local owners, including
  media-key aliases, must pass. They do not edit saved keyword rules.
- Shared `[search_trash].include_albums` and `exclude_albums` do **not** restrict
  Trash. They still apply to manual **Search & Archive**, which only archives
  locally tracked uploads and retains its stricter all-owner checks.
- Preview with `search-and-trash --dry-run` before enabling the
  [cleanup schedule](operations.md#scheduled-jobs). Check the
  [scan status](#search-completion-and-safe-retry); partial results are not a
  complete inventory. Preview takes neither mutation lock. Live Search & Trash
  and Search & Archive take the DB run lock before `.gphotos_maint.lock`.

### Search completion and safe retry

Search & Trash and Search & Archive evaluate all required keyword classes as
one group and each collection separately. If a required keyword read fails,
its incomplete group cannot supply actionable matches; independent collections
can still finish. A missing, unreadable or stalled collection does not discard
other completed sources. Exhausted quota or persistent throttling stops further
search reads, including collection lookups.
An explicit stop during scanning or an authentication failure prevents the
entire Search plan from applying.

JSON and TOON report the overall `status` as `complete`, `deferred` (no page
read before throttling), `partial` (quota interrupted the scan after some
reads), `unavailable` (missing collection or unreadable source), `stalled`
(required pagination could not advance), or `stopped`. Check
`unavailable_collections` for names. `required_pages_read` counts decoded pages before optional deepening.

**An incomplete scan exits with code `1` and may have applied changes.** Check
`completed_sources`, `trashed` or `archived`, and `failed` before retrying.
Only finished sources contribute to the plan. With no completed sources,
`matched` can show observed keyword candidates for diagnosis and no changes
are made. A dry run never applies changes. Failed mutation batches also exit
with code `1` and earlier successful batches stay applied.

If the user stops during application, the scan status stays unchanged.
The result exits with code `1` and reports
`not_completed` for the remaining work, separately from confirmed changes and
remote failures. Already confirmed changes stay applied. A request sent before
the stop may have changed Google Photos even if its outcome was not confirmed.
A new Search & Trash pass searches again. It may retry any eligible key the
service still returns, regardless of an earlier local Trash mark.

Retry after the rolling quota allows the required scan, or correct a missing
collection. If the required source set regularly exceeds a full quota window,
run smaller groups of sources. In scheduled `both` mode, Archive-to-Trash can
still run when Search reports an incomplete status.
A hard Search error or a stop request prevents that sweep.

### Local key matching in Search

In per-source reports, `found` counts observed keys, `uploaded` is the subset
with an exact local upload, and `eligible` counts planned targets for that
source. These counts can overlap across sources. The Trash plan deduplicates
keys for the pass, preserving known source labels on existing local uploads.
Successfully applied counts describe keys in accepted batches, not individual
remote verification. No local upload or recovery record is created for an
untracked match. Restore those items directly in Google Photos.

### Archive staging and manual archive cleanup

- **`search_and_archive_pass` (`weibo2gphotos search-and-archive`)** reuses the
  same keyword/collection walk and search quota. Its shared and per-keyword
  album filters still require known ownership fully within scope. It archives
  matched `uploaded` items in `ARCHIVE_BATCH_SIZE` batches via
  `PhotosSetArchiveState`.
- Archived rows retain exact keyword and collection provenance in
  `photos.last_error` while keeping `status = 'uploaded'`. Search & Archive
  skips rows already carrying a local archive note, so manually unarchived false
  positives are not re-archived.
- **`archive_to_trash_pass` (`weibo2gphotos archive-to-trash`)** lists every
  item currently in Google Photos Archive via `PhotosGetUserItems`
  (`sourceCode = 2`), intersects with `uploaded` rows in `state.sqlite3`,
  trashes them in batches of `TRASH_BATCH_SIZE`, and transitions matching rows
  to `trashed`. It carries forward known source labels or records `archive` for
  manually archived items.
- `restore-trash --keyword archive` falls back to rows marked `"archive"` when
  no keyword or collection actually named `archive` is recorded.

### Recording trashed rows

- Remote trash runs before the `state.sqlite3` update so a remote failure leaves
  the row `uploaded`.
- `photos::mark_trashed_by_dedup_keys` marks matching `uploaded` rows `trashed`,
  recording the source in `last_error` and preserving `uploaded_at`. A
  structured source list is stored without truncation when a single note cannot
  represent exact labels.

### Recovery

- `maintenance::search_trash::restore_trash_sources_pass` (and single-source
  `restore_trash_pass`) reverses one or more keywords or utility collection
  labels (repeatable `--keyword`) while leaving unrelated matches trashed.
- Pass a label as written, or prefix it with `search:` or `collection:` to limit
  the source type. A photo matched by several sources can be restored by any one
  of them. Older comma-joined notes and legacy Archive notes with prefixes
  shared by keywords, collections, or manual actions can be ambiguous. Old
  manually entered notes that imitate a reserved source label cannot be
  distinguished from source records. If an older note is ambiguous, preview and
  use `photo restore --target UID:PID` instead of guessing a source.
- `w2g_gphotos::trash::list_trash_dedup_keys` enumerates the Google Photos bin
  once via `PhotosGetUserTrash` up to `MAX_TRASH_PAGES`, and
  `w2g_gphotos::trash::restore_trash_batch` restores eligible items in
  `RESTORE_BATCH_SIZE` batches via `PhotosDeleteItems` action `3`.
- Archive and bin listings follow a fresh cursor even when a page yields no
  new keys. If a cursor repeats, `archive-to-trash` and live `restore-trash`
  report an incomplete scan and send no mutation batches. Restore also rejects
  malformed bin page envelopes, item-list slots, unusable item keys and
  continuation tokens before applying any batch; it never treats them as a
  completed listing.
- Restore acts on existing Google Photos items without re-uploading. After a
  batch is accepted and its local update succeeds, trashed local rows sharing
  the exact key return to `uploaded`, with `last_error` cleared and
  `uploaded_at` preserved. Acceptance is not individual confirmation; a remote
  failure leaves those rows unchanged. If Google Photos accepts a batch but
  local persistence fails, Restore reports an error and affected rows may
  still look trashed locally. Resolve the persistence error and verify the
  remote state before retrying: a new bin scan may no longer list those keys.
- The Studio receipt distinguishes unique local candidate keys, candidates not
  listed in a completed bin scan, accepted batches and keys, and updated local
  rows. Missing keys are not proof of permanent deletion. The CLI's legacy
  `restored` count remains unique local candidates for a dry run and local rows
  updated for a live run; its log reports these separate units.
- If Stop interrupts a restore, completed batches stay restored. Run the same
  command again to retry only the remaining matches.
- `weibo2gphotos restore-trash --dry-run` reads `state.sqlite3` only without
  `GP_AUTH_DATA`. Live runs take the paired DB-then-maint locks, authenticate
  with `GP_AUTH_DATA`, and update `state.sqlite3`.

| Key | Default | Effect |
| :--- | :--- | :--- |
| `search_trash.collections` | `[]` | Selected titles from `config collections`, in search order. |
| `search_trash.keywords` | `{}` | Each [query and its album scope](#trash-targets-and-scoping) in search order. |
| `search_trash.scheduled_cleanup` | `search_and_trash` | Add the independent Archive sweep with `both`. See [schedules and migration](operations.md#scheduled-jobs). |
| `search_trash.include_albums` / `exclude_albums` | Omitted / `[]` | Shared filters for manual Search & Archive only; an explicit empty include list matches nothing for that command. |

See
[Google Photos RPC limits](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set)
for paging, request budget and batch sizes. The entry points are
[`search_trash.rs`](../../crates/w2g-sync/src/maint/search_trash.rs) and
[`search_trash_restore.rs`](../../crates/w2g-sync/src/maint/search_trash_restore.rs).
