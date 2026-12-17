# Configuration and per-album profiles

[Documentation](../README.md#design-decisions) · [Per-album profiles](#per-album-profiles) · [Global settings](#config-schema-and-tables) · [Overrides](#override-allowlist) · [Album CLI](#resolution-and-cli-management) · [Search-based trash](#search-based-trash) · [Recovery](#recovery)

Use `config.toml` for global preferences and `state.sqlite3` for album membership and overrides. See [crate boundaries](./architecture.md#four-layer-crate-topology) for ownership.

## Per-album profiles

**Decision.** Store global settings in typed TOML tables. Keep each album and its `AlbumOverrides` in the `albums` table.

**Context.** Albums can have different mixes of portraits and group shots. Database profiles allow these differences, enforce `1 UID = 1 Album` and keep album renames O(1).

| File | Responsibility |
| :--- | :--- |
| [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs) | Global configuration schema, defaults, validation and album overrides |
| [`config.rs`](../../crates/w2g-core/src/config.rs) | Configuration loading, parsing and persistence |
| [`config.example.toml`](../../config.example.toml) | Example configuration |
| [`desktop_config.rs`](../../crates/weibo2gphotos/src/platform/desktop_config.rs) | Desktop preferences |

### Config schema and tables

#### Global settings

- `ConfigDocument` section structs use `#[serde(default, deny_unknown_fields)]`. `PhashConfig` carries no serde attributes, and `AlbumOverrides` relies on the check on `RawAlbumEntry`.
- `parse_config_doc_str` strips a UTF-8 byte-order mark. Missing or blank files use `ConfigDocument::default()`.
- Invalid TOML or unknown keys abort the run.
- `save_config_doc` validates and re-parses the rendered TOML before writing `config.toml` atomically with `w2g_core::paths::write_bytes_atomic`.

#### Album records

- Each `StoredAlbum` record in the `albums` table (keyed by the monotonic `album_num` primary key) defines `name`, optional `han` (Chinese name), non-empty `uids`, and `overrides` (`AlbumOverrides`).
- Use the title the user chooses. It can be a topic, event, collection, person or account handle. The optional `han` field adds a Chinese name for lookup; it does not constrain the title.
- `1 UID = 1 Album` is enforced by `AlbumsStore` (`upsert_album_entry`, `upsert_album_preserving_metadata`, and `ensure_runtime_album_for_uids`), rejecting any UID already owned by another configured album with `DbError::InvalidInput`.
- An album can take multiple selected Weibo accounts. Group related accounts when their posts belong in the same destination. An artist and studio are one example, not a restriction on account types.

#### TOML sections

Find each section's keys and recommended setup in [`config.example.toml`](../../config.example.toml).

| Section | Purpose |
| :--- | :--- |
| `[runtime]` | Auto-balancer ceilings, CPU screening cap, and in-memory `ReadyPool` byte cap (`0` = auto/default resolution) |
| `[discovery]` | Wall crawl pacing and fast-feed trigger discovery |
| `[screening]` | Choose `all_photos` or `portrait` mode and tune the portrait filters |
| `[phash]` | Perceptual deduplication distances and UID overrides |
| `[favorites]` | Aesthetic scoring and favorite threshold |
| `[metadata]` | Preserve camera time or opt in to automatic remote captions/favorites and post-time normalization |
| `[safety]` | Remote duplicate lookup and explicit displaced-copy Trash consent |
| `[desktop]` | Tray close behavior, independent built-in schedules, and Live Feed Watch polling |
| `[search_trash]` | Utility collections, search keywords, and pass-wide or per-keyword album scopes |

### Screening mode

`[screening].mode` is run-wide. When omitted, it defaults to `portrait`, so
existing configurations keep the same behavior. The example configuration
selects `all_photos` for a fresh setup. In `all_photos`, the face, aspect
ratio and automatic favorite rules do not run; media validation, pHash
deduplication and the other upload policies still apply. Portrait overrides
remain saved and take effect again when the mode returns to `portrait`.

### Override allowlist

- Allowed override fields are defined by `AlbumOverrides` in `config_profiles.rs` (persisted in `StoredAlbum`); that struct is authoritative for the allowlist.
- `validate_album_entry` trims names, normalizes non-empty UIDs, and rejects invalid float ranges (`0.0..=1.0` for confidence and face ratio, `0.0..=100.0` for `favorite_min_score`) or empty `aspect_ratios` overrides (while `enable_aspect_ratio_filter` is true).
- Pacing (`wall_page_delay`), `screening.mode` and `enable_aspect_ratio_filter` stay run-wide in `config.toml`, while GIF rejection, reciprocal aspect ratios, pHash deduplication, batch sizing, and prefetch depth are fixed engine invariants. pHash per-UID thresholds stay in `[phash].same_uid_overrides`.

### Resolution and CLI management

- `load_settings_with_albums` resolves `Settings.albums` and `Settings.album_configs` from configured `state.sqlite3` entries (`AlbumsStore::list_configured_albums`) plus CLI `--album` and `--uids` selections (the no-database path passes `&[]`).
- `Settings::settings_for_album(album)` overlays declared overrides onto run-wide settings (`Cow<Settings>`), borrowing unchanged settings when an album has no overrides.
- `--album` and `--uids` select targets at runtime without mutating `state.sqlite3` profiles; `--uids` targets `--album` (default `Weibo Photos`) and inherits overrides only when that name matches a configured album.
- `weibo2gphotos album list [--filter <TEXT>] [--limit <N>] [--json | --toon]` shows albums whose name, Han name, or UID contains `TEXT`, ignoring case and Vietnamese accents. `--limit` bounds output while both structured formats report the full matched `total` alongside the shown `count`.
- `weibo2gphotos album set --name <NAME> [--han <HAN>] --uids <UIDS> [--rename-from <OLD>] [--json | --toon]` and `weibo2gphotos album remove --name <NAME> [--json | --toon]` provide atomic CRUD on `state.sqlite3` alongside Desktop Studio (`Albums` -> `Edit Album`).
- `album set --rename-from <OLD>` performs an O(1) rename in `state.sqlite3` by updating one `albums` row. `sync_search_trash_album_rename` updates album references in `config.toml`.
- Removing an album in Studio or with `album remove` calls [`sync_search_trash_album_remove`](../../crates/w2g-core/src/config.rs). It removes the name from include lists and preserves exclusions because the removed album can still have tracked uploads.

Removing the last name from an include list leaves an explicit empty list, so
scheduled cleanup never expands to other albums. To broaden the scope,
edit it intentionally and preview with `search-and-trash --dry-run` first.

### Album identity

- The album name travels with each candidate through `ScreeningContext.album_name`, and its resolved face thresholds travel as `ScreeningContext.face_policy` (a `FacePolicy` from `w2g-media`), so screening applies per-album filters consistently across every batch.
- Each `AlbumFilters` holds resolved screening and favorites sections plus run-wide limits. The default filters, per-album filters and lazy `AlbumHashIndex` instances share one `Arc<PhashConfig>`, including UID overrides. No album retains a copy of the full `Settings` or album list.
- Commit metadata resolves the threshold through `commit::metadata::favorite_min_score` (`favorites.min_score` when `best_photos`); startup favorite repair uses `AlbumFilters::favorites_for_album`.
- UID order inside `StoredAlbum.uids` (`uid_rank` `0..N` on `StoredUser`) serves as the [album rank tie-breaker](./screening-and-deduplication.md#quality-first-replacement).

**Where it lives.**

- [`config.rs`](../../crates/w2g-core/src/config.rs) — loads global `config.toml`, resolves credentials via [`credentials.rs`](../../crates/w2g-core/src/credentials.rs), and owns atomic `save_config_doc`, `load_settings_with_albums`, `[search_trash]` sync helpers, and `Settings`.
- [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs) — defines `ConfigDocument`, global section structs, `DesktopSettings`, `AlbumEntry`, `AlbumOverrides`, `AlbumConfig`, `validate_album_entry`, and `validate_config_doc`.
- [`albums.rs`](../../crates/w2g-db/src/albums.rs) — `AlbumsStore` CRUD (`list_configured_albums`, `upsert_album_entry`, `remove_configured_album`, `ensure_runtime_album_for_uids`), `1 UID = 1 Album` enforcement, and O(1) rename.
- [`desktop_config.rs`](../../crates/weibo2gphotos/src/platform/desktop_config.rs) — persists `[desktop]` settings. Pure schedule math (`next_scheduled_run`, `next_interval_run`, `next_combined_run`, `due_schedule_slot`) lives in [`desktop/scheduler.rs`](../../crates/weibo2gphotos/src/desktop/scheduler.rs).
- [`models.rs`](../../crates/w2g-sync/src/models.rs) — `AlbumFilters` (small per-album `screening`/`favorites` copies, `Arc`-shared `phash`, run scalars, `face_policy()`) and `AlbumProfileFilters`, the shared screening policy bundle.
- [`sync_run.rs`](../../crates/w2g-sync/src/sync_run.rs) — builds `AlbumProfileFilters` for each run and loads the one per-run `YuNet` detector in portrait mode (`build_face_filter`); the Desktop Studio cache in `jobs_sync.rs` likewise holds one detector per model path.

## Search-based trash

**Decision.** Trash every Google Photos item matched by `[search_trash].keywords` or `[search_trash].collections` in one bulk pass that reads Google and writes Google.

**Context.** Google Photos detects OCR text and visual labels server-side that no local filter can infer, and utility collections hold saved queries that cannot be emptied in bulk from the web UI.

### Credentials

The first-party Google Photos client (`w2g_gphotos::rpc::client::Client`) handles
search, trash listings, moves and restores. Missing or expired `GP_AUTH_DATA` stops a
live pass before it changes state.

| Preview | Dependencies | Remote changes |
| :--- | :--- | :--- |
| `search-and-trash --dry-run` | `GP_AUTH_DATA` (Google Photos search) and existing `state.sqlite3` (read-only) | None |
| `restore-trash --dry-run` | Existing `state.sqlite3` (read-only); no `GP_AUTH_DATA` | None |

`search-and-trash --dry-run` opens an existing `state.sqlite3` strictly read-only (`DbAccess::open_existing` via `ReadOnlyDb`) for uploaded-item matching (`uploaded_notes_for_dedup_keys`) and album filtering (`dedup_keys_for_albums`), while still querying Google Photos search. `restore-trash --dry-run` reads only `state.sqlite3` and requires no `GP_AUTH_DATA`.

### Keyword and collection search

The search helpers collect deduplication keys, and
`w2g_sync::maint::search_trash::search_and_trash_pass` removes duplicate keys before moving items to trash.

| Input | Request format |
| :--- | :--- |
| Keywords | `PhotosSearchItems` (JSPB) |
| Collections | `PhotosSearchItems` `field 8` (Protobuf) |

Helper mapping in [`search.rs`](../../crates/w2g-gphotos/src/search.rs):

- **Keywords (`[search_trash].keywords`).** `w2g_gphotos::search::collect_keyword_dedup_keys` sends JSPB queries.
- **Collections (`[search_trash].collections`).** `w2g_gphotos::search::collect_collection_dedup_keys` sends `application/x-protobuf` queries on `field 8`.

Named collections such as `"Identity"` and `"Screenshots & recordings"` use the
`GET_LIBRARY_STATE` descriptor at `root.10`. A `/documents/<b64>` URL supplies
the descriptor in `field 4`.

#### Page limits

- A collection walks up to `DEFAULT_COLLECTION_MAX_PAGES` non-empty pages and stops at the first empty page (`MAX_EMPTY_COLLECTION_PAGES = 0` disables empty-page skipping).
- Each keyword queries two result classes: `source = 1` is **most recent** (reverse-chronological), and `source = 2` is **most relevant** (relevance-ranked and including archived items). The walk unions both sets.
- The first pass reads up to `search::DEFAULT_MAX_PAGES` per result class for unscoped keywords or `SCOPED_KEYWORD_MAX_PAGES` for album-scoped keywords.
- With an `RpcBudget`, [`deepen_keywords`](../../crates/w2g-gphotos/src/search.rs) spends remaining calls on unfinished classes in round-robin order, up to [`DEEPEN_MAX_EXTRA_PAGES` per class](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set). During this step, `SearchOptions.reserve_calls` sets aside `DEFAULT_COLLECTION_MAX_PAGES` calls per eligible collection. Collections get no extra pages.
- The keyword search waits `SEARCH_PAGE_GAP_SEC` before continuation pages. It stops a class on an empty page, a missing or repeated token, or a page with no unseen items.

### Budget and errors

- `PhotosSearchItems` shares one server quota bucket across JSPB keyword queries and Protobuf `/documents/` collection queries, isolated from upload, library, album, archive, and trash RPCs ([Google Photos RPCs](../reference/gphotos-rpc.md#quota-buckets-and-rate-limits)).
- Google Photos enforces both a short-term burst limit and a hard rolling ceiling on `PhotosSearchItems` (observed values in [Google Photos RPCs](../reference/gphotos-rpc.md#quota-buckets-and-rate-limits)).
- `w2g_gphotos::search::RpcBudget` enforces `SEARCH_RPC_LIMIT` calls per `SEARCH_RPC_WINDOW_SEC` across processes using the [search budget lock](storage-and-run-safety.md#the-single-instance-lock).
- When the budget runs out, the walk stops cleanly (`GPhotosError::Rpc(RpcError::SearchBudgetExhausted)`) and `search_and_trash_pass` still trashes matches collected so far.
- Consecutive keyword searches pause for `SEARCH_KEYWORD_GAP_SEC`, and `RETRY_SEARCH` waits out short-term `HTTP 429` bursts while consuming one `RpcBudget` slot per attempt. Exact search pacing and retry values live in [Google Photos RPCs](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set) and [Pacing and session verification](./operations.md#pacing-and-session-verification).
- Auth or malformed RPC failures abort without guessing or mutating state.

### Trash targets and scoping

- Configured targets come from `[search_trash].collections` and `[search_trash].keywords` in `config.toml`. Unquoted `-term` negation tokens in `keywords` abort config validation because `PhotosSearchItems` rejects them with `HTTP 500` ([Search query schema](../reference/gphotos-rpc.md#search-query-schema-and-server-behavior)).
- `[search_trash].include_albums` restricts both keywords and utility collections to uploaded `dedup_key` values belonging to the listed albums in `state.sqlite3`. `[search_trash].exclude_albums` skips uploaded `dedup_key` values belonging to the listed albums across all keywords and collections.
- `[search_trash].keyword_includes` intersects with `include_albums` for one keyword, while `[search_trash].keyword_excludes` unions with `exclude_albums` for that keyword. Keywords or collections whose intersected include list becomes empty are skipped before making `PhotosSearchItems` calls; an exclude-all scope with no include list still walks and filters by dedup key.
- CLI `--album <ALBUM>` and `--exclude-album <ALBUM>` on `search-and-trash` and `search-and-archive` override `include_albums` and extend `exclude_albums` for a single pass without modifying `config.toml`.
- Album scoping resolves membership in `state.sqlite3` via the users→photos join (`dedup_keys_for_albums`) because `PhotosSearchItems` cannot combine `collection_predicate` (`16`) with text or entity predicates ([Search query schema](../reference/gphotos-rpc.md#search-query-schema-and-server-behavior)).
- `maintenance::search_trash::search_and_trash_pass` filters collected keys against `uploaded_notes_for_dedup_keys` (`PhotosStore::uploaded_notes_for_dedup_keys` / `ReadOnlyDb::uploaded_notes_for_dedup_keys`) and trashes them in batches of `TRASH_BATCH_SIZE` via `Client::move_remote_media_to_trash`.
- `--dry-run` skips `move_remote_media_to_trash` and `state.sqlite3` updates, counting matched uploaded photos after search collection completes.
- For a scoped Search & Trash or Search & Archive, every tracked owner of the library item must satisfy the same search source's album filters. Copies shared with an out-of-scope album, including aliases known only by media key, are skipped.
- Live `search-and-trash` and `search-and-archive` take the DB run lock before `.gphotos_maint.lock` in the CLI and Studio. Sync and Watch using that DB cannot change ownership between target selection and the remote write. Preview takes neither lock.
- [Scheduled cleanup](operations.md#scheduled-jobs) defaults to `search_and_trash` only. Its Search step needs a nonempty album scope for each source, or explicit `allow_all_albums = true` when the pass-wide list is omitted. For a restricted scope, library items with any tracked owner outside that scope are skipped, including shared media-key aliases.
- To automate Archive, set `scheduled_cleanup` to `archive_to_trash` or `both` and separately set `scheduled_archive_allow_all_albums = true`. Archive targets tracked uploads currently in Google Photos Archive across all albums, independently of Search album filters. Without this separate consent, configuration validation fails and no scheduled Archive request runs.

If an older configuration used `include_albums = []` for scheduled search
across all albums, that list now matches nothing. Leave it empty to keep
cleanup disabled, or replace it with named albums. To intentionally recover
the old all-album Search scope, remove that key and set `allow_all_albums = true`.

### Search completion and safe retry

A search-driven Trash or Archive command applies changes only after all required
keyword classes and utility collections finish their configured first pass. JSON
and TOON both report `status` alongside the existing counters: `complete`,
`deferred` (quota prevented every required search read), `partial` (quota
interrupted an unfinished scan after some reads), `unavailable` (a named
collection could not be found), `stalled` (required pagination could not advance), or
`stopped`. An unavailable collection is
named in `unavailable_collections`. `required_pages_read` records actual required
pages read, excluding optional deepening.

A blocked scan returns a nonzero exit status and makes no search-driven photo
changes, even if some candidates were observed. A dry run also reports the
observed count on incomplete scans but never promises that count is exhaustive.
Ordinary configured page limits and optional keyword deepening are not errors.
Retry after the rolling quota allows the required scan, or correct a missing
collection. If the required source set regularly exceeds a full quota window,
run smaller groups of sources. In scheduled `both` mode, the separately authorized Archive-to-Trash
sweep still runs if Search is incomplete, unless the run was stopped.

### Archive staging and manual archive cleanup

- **`search_and_archive_pass` (`weibo2gphotos search-and-archive`)** reuses the `[search_trash]` walk, album scopes, CLI `--album` / `--exclude-album` flags, and `.search_rpc_budget.json`. It archives matched `uploaded` items in `ARCHIVE_BATCH_SIZE` batches via `PhotosSetArchiveState`.
- Archived rows retain exact keyword and collection provenance in `photos.last_error` while keeping `status = 'uploaded'`. Search & Archive skips rows already carrying a local archive note, so manually unarchived false positives are not re-archived.
- **`archive_to_trash_pass` (`weibo2gphotos archive-to-trash`)** lists every item currently in Google Photos Archive via `PhotosGetUserItems` (`sourceCode = 2`), intersects with `uploaded` rows in `state.sqlite3`, trashes them in batches of `TRASH_BATCH_SIZE`, and transitions matching rows to `trashed`. It carries forward known source labels or records `archive` for manually archived items.
- `restore-trash --keyword archive` falls back to rows marked `"archive"` when no keyword or collection actually named `archive` is recorded.

### Recording trashed rows

- Remote trash runs before the `state.sqlite3` update so a remote failure leaves the row `uploaded`.
- `photos::mark_trashed_by_dedup_keys` marks matching `uploaded` rows `trashed`, recording the source in `last_error` and preserving `uploaded_at`. A structured source list is stored without truncation when a single note cannot represent exact labels.

### Recovery

- `maintenance::search_trash::restore_trash_sources_pass` (and single-source `restore_trash_pass`) reverses one or more keywords or utility collection labels (repeatable `--keyword`) while leaving unrelated matches trashed.
- Pass a label as written, or prefix it with `search:` or `collection:` to limit the source type. A photo matched by several sources can be restored by any one of them. Older comma-joined notes and legacy Archive notes with prefixes shared by keywords, collections, or manual actions can be ambiguous. Old manually entered notes that imitate a reserved source label cannot be distinguished from source records. If an older note is ambiguous, preview and use `photo restore --target UID:PID` instead of guessing a source.
- `w2g_gphotos::trash::list_trash_dedup_keys` enumerates the Google Photos bin once via `PhotosGetUserTrash` up to `MAX_TRASH_PAGES`, and `w2g_gphotos::trash::restore_trash_batch` restores eligible items in `RESTORE_BATCH_SIZE` batches via `PhotosDeleteItems` action `3`.
- `restore_trash_sources_pass` resets all trashed local rows sharing the exact key from a successful restore batch to `uploaded`, clearing `last_error` and preserving `uploaded_at`. A remote failure leaves those rows unchanged.
- `weibo2gphotos restore-trash --dry-run` reads `state.sqlite3` only without `GP_AUTH_DATA`. Live runs take the paired DB-then-maint locks, authenticate with `GP_AUTH_DATA`, and update `state.sqlite3`.

**Tuning.** Search RPC budget and retry defaults live in [Where limits and pacing are set](../reference/gphotos-rpc.md#where-limits-and-pacing-are-set) and [Pacing and session verification](./operations.md#pacing-and-session-verification).

| Key | Default | Effect |
| :--- | :--- | :--- |
| `search_trash.collections` | `[]` | Utility collection names (e.g. `"Identity"`, `"Screenshots & recordings"`) or `/documents/` URLs to search for matching uploads. |
| `search_trash.keywords` | `[]` | Free-text Google Photos searches whose matches get trashed (`"phrase"` for exact phrase; unquoted `-term` rejected). |
| `search_trash.include_albums` | Omitted | An explicit empty list matches nothing. Omission allows manual search across tracked uploads, subject to other filters. Scheduled searches also need explicit scope. |
| `search_trash.allow_all_albums` | `false` | Opts into scheduled Search without an include list. Cannot be combined with `include_albums`; per-keyword includes and exclusions still apply. |
| `search_trash.scheduled_cleanup` | `search_and_trash` | Selects Search only, `archive_to_trash`, or `both` on the existing cleanup clock. |
| `search_trash.scheduled_archive_allow_all_albums` | `false` | Explicitly authorizes the scheduled Archive step across tracked albums. Has no effect unless Archive is selected. |
| `search_trash.exclude_albums` | `[]` | Pass-wide album blocklist whose uploaded photos are skipped across all keywords and collections. |
| `search_trash.keyword_includes` | `{}` | Maps a keyword to album names eligible for that keyword (intersected with `include_albums`). An explicit empty entry disables its search. |
| `search_trash.keyword_excludes` | `{}` | Maps a keyword to album names skipped for that keyword (unioned with `exclude_albums`). |
| `search::DEFAULT_MAX_PAGES` | `1` | Initial pages per result class for an unscoped keyword, before [extra pages](#page-limits). |
| `SCOPED_KEYWORD_MAX_PAGES` | `5` | Initial pages per result class for an album-scoped keyword, before [extra pages](#page-limits). |
| `DEFAULT_COLLECTION_MAX_PAGES` | `1` | Upper bound on the non-empty pages one utility collection walk fetches. |
| `MAX_EMPTY_COLLECTION_PAGES` | `0` | Consecutive empty pages skipped before stopping; `0` stops at the first empty page. |
| `TRASH_BATCH_SIZE` | `50` | Items per `move_remote_media_to_trash` call. |
| `RESTORE_BATCH_SIZE` | `50` | Items per `PhotosDeleteItems` action `3` restore call. |
| `MAX_TRASH_PAGES` | `2000` | Upper bound on `PhotosGetUserTrash` pages walked when listing the Google Photos bin. |

**Consequences.**

- Without album filters, the pass runs library-wide across all uploaded Weibo items, while album include and exclude filters scope mutations via local `state.sqlite3` membership.
- Restoring an item from the bin places it back in its Google Photos album without re-uploading.
- `weibo2gphotos restore-trash` flips verified matching rows back to `uploaded` so pHash deduplication and cover candidates see them again.
- All search, trash, and bin-restore operations share the single `GP_AUTH_DATA` credential with uploads.

**Where it lives.**

- [`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs) — typed `SearchQuery`, `StructuredSearchQuery`, `SearchPredicate`, and `AutoCompleteItemsRequest` Protobuf/JSPB codecs.
- [`search.rs`](../../crates/w2g-gphotos/src/search.rs) — `RpcBudget`, `PhotosSearchItems` keyword and `/documents/` collection walks.
- [`archive.rs`](../../crates/w2g-gphotos/src/archive.rs) — Archive listing (`PhotosGetUserItems`, `sourceCode = 2`) and batch archive updates (`PhotosSetArchiveState`).
- [`trash.rs`](../../crates/w2g-gphotos/src/trash.rs) — bin listing (`PhotosGetUserTrash`) and batch restore (`PhotosDeleteItems` action `3`) helpers.
- [`search_trash.rs`](../../crates/w2g-sync/src/maint/search_trash.rs) and [`search_trash_restore.rs`](../../crates/w2g-sync/src/maint/search_trash_restore.rs) — `search_and_trash_pass`, `search_and_archive_pass`, `archive_to_trash_pass`, `restore_trash_pass`, `format_trash_note`, and `format_archive_note`.
- [`cli/mod.rs`](../../crates/weibo2gphotos/src/cli/mod.rs) and [`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs) — `search-and-trash`, `search-and-archive`, `archive-to-trash`, and `restore-trash` subcommands.
- [`desktop/scheduler.rs`](../../crates/weibo2gphotos/src/desktop/scheduler.rs) — independent recurring search-and-trash scheduling when `[desktop].auto_trash_enabled` is enabled.
- [`photos.rs`](../../crates/w2g-db/src/photos.rs) — `mark_trashed_by_dedup_keys`, `trashed_dedup_keys_with_note`, and `restore_trashed_by_dedup_keys`.
