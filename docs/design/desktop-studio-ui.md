# Native Desktop Studio interface

[Documentation](../README.md#design-decisions) · [Design system](#desktop-studio-design-system) · [Shortcuts](#shell-layout-and-shortcuts) · [Design rules](#design-rules) · [Workspaces](#workspaces-and-modals) · [Rendering](#fonts-textures-and-background-workers) · [Window and tray](#window-tray-and-loopback-ipc-safety)

Use the keyboard map to find a workspace, then check its controls and the rules for layout, keyboard focus and background work.

## Desktop Studio design system

**Decision.** Render Desktop Studio natively in pure Rust with `eframe` and `egui` (`glow` backend), calling `DesktopRuntime`, `DashboardState`, and `PickerState` directly in-process inside `weibo2gphotos.exe`.

**Context.** Native immediate-mode rendering keeps UI views in-process with direct Rust types, delivering instant startup, low RAM usage, and full functional parity across telemetry, photo inspection, cover curation, and system controls.

### Shell layout and shortcuts

The resizable [Studio window](../../crates/weibo2gphotos/src/desktop/shell/window.rs)
opens centered at `1600×900` with a minimum size of `960×560`
and uses the embedded `W2G_LOGO_PNG` icon. The [sidebar](../../crates/weibo2gphotos/src/desktop/ui/sidebar.rs)
collapses to icons in narrow windows. Hover over an icon to see its label, shortcut
and any outstanding count. The workspace title and actions stay above the content.

| Area | Controls |
| :--- | :--- |
| Workspace sidebar | **Dashboard**, **Issues**, **Photos**, **Albums** and **Settings**. **Issues** counts retrying and failed photos. **Albums** counts outstanding covers. |
| Connections | Weibo and Google Photos [connection statuses](../user-guide.md#check-your-settings) and database size. Select the group or its compact database icon to open **Settings**. |
| Header | **Quick Search**, theme switcher, **Refresh** and **Sync Now**. Studio starts in Dark and cycles through Light and System. The header also shows unsaved edits and external locks. |

Number keys switch workspaces when no text input or modal holds focus. If a form has
unsaved edits (`is_dirty`), Studio asks before discarding them.

| Shortcut | Destination |
| :--- | :--- |
| <kbd>1</kbd> | [Dashboard](#dashboard) |
| <kbd>2</kbd> | [Issues](#issues) |
| <kbd>3</kbd> | [Photos](#photos) |
| <kbd>4</kbd> | [Albums](#albums) |
| <kbd>5</kbd> | [Settings](#settings) |
| <kbd>Ctrl</kbd> + <kbd>K</kbd> | Quick Search. Filter workspaces, jump to an album in **Albums** or **Photos**, or start or stop a sync. |
| <kbd>Ctrl</kbd> + <kbd>R</kbd> | Refresh statistics, settings and covers, including the current results in Photos. |
| <kbd>Ctrl</kbd> + <kbd>F</kbd> | Focus search in Photos or Albums. |
| <kbd>Ctrl</kbd> + <kbd>S</kbd> | Save an edited schedule or album. |

#### Active jobs

- **Sync.** **Stop Sync** replaces **Sync Now** during a sync. It requests a graceful stop and then changes to **Force Stop**, which requires confirmation. Quick Search and the tray menu also offer graceful stop.
- **Maintenance.** Each stop button names its job. The maintenance button becomes disabled while stopping. Sync start controls stay visible during maintenance.
- **Progress.** Hover over a stop button for its job phase and progress. A change to `last_outcome` triggers a completion banner.

Rare, destructive and developer maintenance commands such as `weibo2gphotos search-and-trash`,
`check-db`, `vacuum`, `reset-account` and `set-sort-order` remain CLI-only.

Both palettes (`Palette::dark()` and `Palette::light()`) in [`theme.rs`](../../crates/weibo2gphotos/src/desktop/ui/theme.rs)
target the [design rules](#design-rules). They share `Visuals` widget states, equal-height paired cards, segmented controls and vector status dots.

### Design rules

All workspaces and dialogs use the same [type scale](../../crates/weibo2gphotos/src/desktop/ui/fonts.rs).
Use Plex Sans for controls and labels, Plex Mono for aligned figures, shortcuts and IDs,
and Plex Serif SemiBold for headings and prominent totals. Use the same font for
measuring and drawing a label. When space runs out, switch to a smaller size from
the scale or truncate the label and keep the full text available.

Use the [palette](../../crates/weibo2gphotos/src/desktop/ui/theme.rs) for both themes.
Reserve violet for primary actions, links and highlights. Use green for success,
amber for warnings, red for errors and destructive actions, and blue for information.
Chart segments can use additional colors to distinguish categories.
Text over a dark photo background uses the dark palette even in Light mode.

| Rule | Source | Studio threshold |
| :--- | :--- | :--- |
| Usability heuristics | [Nielsen's 10 heuristics](https://www.nngroup.com/articles/ten-usability-heuristics/) | Visible status, cancel or stop for long jobs, confirmation before destructive actions |
| Contrast (Minimum) | [WCAG 2.2 SC 1.4.3](https://www.w3.org/TR/WCAG22/#contrast-minimum) | `4.5:1` normal text, `3:1` large text |
| Non-text Contrast | [WCAG 2.2 SC 1.4.11](https://www.w3.org/TR/WCAG22/#non-text-contrast) | `3:1` for control boundaries and state indicators |
| Focus Visible | [WCAG 2.2 SC 2.4.7](https://www.w3.org/TR/WCAG22/#focus-visible) | Every keyboard target shows a visible focus ring |
| Use of Color | [WCAG 2.2 SC 1.4.1](https://www.w3.org/TR/WCAG22/#use-of-color) | Status uses text or shape besides color |
| Target Size (Minimum) | [WCAG 2.2 SC 2.5.8](https://www.w3.org/TR/WCAG22/#target-size-minimum) | `24x24` px minimum, `CONTROL_H` `30px` app standard |
| Fitts's law | [Interaction design guidance](https://learn.microsoft.com/en-us/power-platform/well-architected/experience-optimization/interaction-design) | Large primary actions placed near related content |
| Hick's law and Miller's law | [Interaction design guidance](https://learn.microsoft.com/en-us/power-platform/well-architected/experience-optimization/interaction-design) | Progressive disclosure and chunked groups for dense settings |
| Gestalt proximity and alignment | [Gestalt principles](https://www.figma.com/resource-library/gestalt-principles/) | Related controls share a frame and a common baseline |

- In `Photo Loupe`, **Taken (UTC+8)** uses [Weibo time](media-formats.md#exif-timestamps-and-the-display-time-zone) and **Uploaded (local)** uses the system time zone.
- `format_db_stamp` converts uploads, issues and sync activity to system time at the event date. It treats database timestamps without an offset as UTC.
- Schedule previews keep machine-local wall time through `format_stamp`.

### Workspaces and modals

#### Dashboard

Select **Uploaded** or **Pending** to open Photos filtered by that status.
**Filtered & errors** opens Issues, and **Library** opens Albums. Hover over
a summary card to read its full details at compact widths.

- **Upload activity** stacks uploads and filtered photos. Choose a [time range](../../crates/weibo2gphotos/src/desktop/ui/state.rs), toggle either series in the legend or hover over a bar to inspect its time slot. The average, peak and active slot count follow the visible series.
- **Photo status** shows the total and a breakdown by status. The ring becomes a horizontal bar on short windows. Hover over a row to highlight its share in the ring, or select it to open the matching photos. The dashboard scrolls as one page when needed.

#### Issues

Retrying and failed photo classes have expandable example links. Recent sync history
lists the most recent runs first (see `RECENT_RUNS_LIMIT`) alongside them in a second
equal-height column. Each column scrolls independently.

#### Photos

The [photo grid](../../crates/weibo2gphotos/src/desktop/ui/photos.rs) fits seven columns and three rows at the default window size.
Resizing adjusts the page size to fit whole rows above the page controls and keeps the first visible photo in view.
Selecting photos leaves the page size unchanged. Each square preview [centers on the primary face](metadata-and-covers.md#photos-grid-crops) when available. Older photos can start with a center crop and shift into place as Studio saves the missing face coordinates.
Click a tile to see the full frame in **Photo Loupe**. The loupe immediately shows the uncropped grid thumbnail
when available, then replaces it in place with the [larger preview](../reference/sina-cdn.md#sizes-requested-by-the-app).
If the larger preview fails, **Thumbnail only** identifies the lower-resolution image.

The [thumbnail queue](../../crates/weibo2gphotos/src/desktop/ui/thumb_loader.rs) prioritizes the open loupe,
then the first row of Photos, other visible tiles and finally prefetches. Closing the loupe or stepping to another
photo drops any pending preview for the previous photo. Skeleton placeholders reserve space for missing images in
Photos, the Cover Sheet and the loupe while they load.

The `w2g-ui-photos` worker [caches pages, counts and page boundaries](../../crates/weibo2gphotos/src/desktop/dashboard_cache.rs)
for the current database version. When a page is missing from the cache, [SQLite](../../crates/w2g-db/src/queries/photos.rs)
can use a neighboring page's boundary to find the preceding or following rows.
Automatic refreshes during sync leave navigation and queued thumbnails in progress.

Once each thumbnail on the current page has loaded or failed, Studio prefetches the first row of the next page
using the same filters, sort order and grid width.
Changing pages or filters drops queued grid requests. Downloads already in progress finish and can be reused.
If a prefetched thumbnail fails, Studio retries it when it comes into view.

| Task | Controls |
| :--- | :--- |
| Filter | Status chips, album, account and `note:` search. Account options follow the album. |
| Sort across the database | **Newest Taken**, **Latest Uploaded**, **Oldest Taken** or **Highest Score** |
| Select | Tile checkbox, **Shift+Click** for a range, **Ctrl/Cmd+Click** to toggle, **Select Page** or **Esc** to clear |
| Act on a selection | **Trash** asks for confirmation. **Archive**, **Unarchive** and **Restore** show toast feedback. |
| Inspect | Click a tile for **Photo Loupe**, its original-aspect preview, **Previous** and **Next**, `PhotoDetail` fields and the Weibo link. |

The selection action bar calls `DesktopRuntime::apply_photo_action_sync`.
**Set as cover** requires an uploaded photo with a media key. Studio resolves it in
`state.sqlite3`, selects the main album or year shard through `PickerState::pick_cover_blocking`,
keeps the result in the header and starts `SetCovers` for that album.

#### Albums

The searchable roster uses Vietnamese collation and offers **All**, **Needs Cover**,
**Overrides** and **+ New**. The selected album opens these tabs.

- **Covers** shows square, center-cropped previews. The full [shortlist](../../crates/w2g-sync/src/maint/cover_picker.rs) fits in eight columns and five rows at the default window size. Smaller windows scroll when needed. Studio loads visible tiles first and prefetches thumbnails for the next [cover review](metadata-and-covers.md#the-cover-review) target. `PickerState::pick_cover_blocking` saves the selection in `state.sqlite3` before the sheet advances.
- **Status** shows counts, discovery state, account cursors, covers and overrides.
- **Edit Album** supports `name`, `han`, `uids`, `AlbumOverrides`, O(1) database renames, **Sino-Vietnamese Lookup** and **Weibo UID Finder**.

#### Settings

The `config.toml` path sits above two equal-height cards. **Connections** shows
Weibo and `GP_AUTH_DATA` status, source badge (`Keyring`; hidden when `Unset`), masked
editors with Show/Hide, Save and Clear actions backed by the OS keyring (stripping
non-essential Weibo cookies and extra auth fields), and the `state.sqlite3` path.
Both credential fields stay aligned when you switch either one between Show and Hide.
**Schedule & startup** manages schedules, close-to-tray behavior and Windows startup;
unsaved drafts in either card are guarded by `is_dirty`.
**Save Schedule** and **Revert** stay below the scrolling preferences.
Edit global settings beyond these `[desktop]` preferences directly in `config.toml`.

### Fonts, textures, and background workers

- Typography is bundled in the binary from `crates/weibo2gphotos/assets/fonts/` (OFL 1.1): IBM Plex Sans for UI text, IBM Plex Serif in the named `Display` family for headings and KPI hero values, and IBM Plex Mono for numbers and IDs. Font initialization validates the Windows fallback files with `read_fonts::FileRef::new` and loads the first available of `msyh.ttc`, `msyh.ttf`, `simsun.ttc`, `simhei.ttf`, `malgun.ttf` from `%WINDIR%\Fonts` for Simplified/Traditional Chinese and `seguisym.ttf` for symbols into `egui::FontDefinitions`.
- [Studio fonts](../../crates/weibo2gphotos/src/desktop/ui/fonts.rs) enlarge Plex Sans and Mono and align their glyphs to whole pixels for clearer labels and numbers. Display headings, icons and fallback fonts keep their default rendering.
- Background worker threads run blocking database queries (`DashboardState::*_blocking`), cover picks, Sino-Vietnamese lookups, Weibo UID searches, and Sina CDN downloads. They send results over `mpsc` channels with `egui::Context::request_repaint()` so the 60 fps GUI thread never blocks.
- The [Photos grid](../../crates/weibo2gphotos/src/desktop/ui/photos.rs) sends one batch of visible previews at a time to the [face worker](../../crates/weibo2gphotos/src/desktop/ui/worker.rs). The worker shares the sync detector and returns committed crops by account and photo ID. Changing pages leaves at most the current batch running.
- `Photos` fetches [proportional thumbnails](../reference/sina-cdn.md#sizes-requested-by-the-app) through the shared `DashboardState::cdn` (`desktop::dashboard_cache::CdnFetcher`) with `Referer: https://weibo.com/` and `wx1` to `wx4` shard rotation. Decoded images live in a bounded LRU GPU texture cache (`<= 2048` textures) to keep browsing fluid without unbounded VRAM growth.

### Window, tray, and loopback IPC safety

- `TrayController` (`tray-icon` and `muda`) initializes inside `eframe::run_native` on the main GUI thread so `winit` pumps Win32 tray messages. Launching with `--minimized` starts hidden via `ViewportBuilder::with_visible(false)`.
- Close-to-tray, Quit shutdown, the loopback IPC server, and missing-`state.sqlite3` day-one behavior live in [Desktop Studio lifecycle and IPC control](operations.md#desktop-studio-lifecycle-and-ipc-control).
- When Studio quits, all [thumbnail workers](../../crates/weibo2gphotos/src/desktop/ui/thumb_loader.rs) share a single timeout so stalled downloads cannot multiply the shutdown delay.

**Tuning.**

| Setting | Value | Role |
| :--- | :--- | :--- |
| Workspace shortcuts | `1`..`5`, `Ctrl+K` | Direct workspace switching (when unfocused) and Quick Launcher modal |
| Thumbnail LRU capacity | `<= 2048` textures | Bounded GPU texture cache for `Photos` previews |
| Primary UI fonts | Bundled IBM Plex Sans + Plex Serif (`Display`) + Plex Mono + CJK fallback fonts | Role-based typography with Vietnamese, CJK, and symbol fallbacks |

**Where it lives.**

- [`desktop/ui/mod.rs`](../../crates/weibo2gphotos/src/desktop/ui/mod.rs), [`desktop/ui/sidebar.rs`](../../crates/weibo2gphotos/src/desktop/ui/sidebar.rs), [`desktop/ui/command_bar.rs`](../../crates/weibo2gphotos/src/desktop/ui/command_bar.rs), [`desktop/ui/quick_launcher.rs`](../../crates/weibo2gphotos/src/desktop/ui/quick_launcher.rs), [`desktop/ui/state.rs`](../../crates/weibo2gphotos/src/desktop/ui/state.rs), and [`desktop/ui/worker.rs`](../../crates/weibo2gphotos/src/desktop/ui/worker.rs) — workspace navigation, header actions, `Ctrl+K` Quick Launcher, `is_dirty` state guards, and background `mpsc` worker dispatch.
- [`desktop/ui/dashboard.rs`](../../crates/weibo2gphotos/src/desktop/ui/dashboard.rs), [`desktop/ui/issues.rs`](../../crates/weibo2gphotos/src/desktop/ui/issues.rs), [`desktop/ui/pulse_chart.rs`](../../crates/weibo2gphotos/src/desktop/ui/pulse_chart.rs), [`desktop/ui/photos.rs`](../../crates/weibo2gphotos/src/desktop/ui/photos.rs), [`desktop/ui/photo_loupe.rs`](../../crates/weibo2gphotos/src/desktop/ui/photo_loupe.rs), [`desktop/ui/albums.rs`](../../crates/weibo2gphotos/src/desktop/ui/albums.rs), [`desktop/ui/curate_tools.rs`](../../crates/weibo2gphotos/src/desktop/ui/curate_tools.rs), and [`desktop/ui/settings.rs`](../../crates/weibo2gphotos/src/desktop/ui/settings.rs) — the Studio workspaces and modals.
- [`desktop/ui/fonts.rs`](../../crates/weibo2gphotos/src/desktop/ui/fonts.rs), [`desktop/ui/theme.rs`](../../crates/weibo2gphotos/src/desktop/ui/theme.rs), [`desktop/ui/texture_cache.rs`](../../crates/weibo2gphotos/src/desktop/ui/texture_cache.rs), [`desktop/ui/thumb_loader.rs`](../../crates/weibo2gphotos/src/desktop/ui/thumb_loader.rs), and [`desktop/ui/formatters.rs`](../../crates/weibo2gphotos/src/desktop/ui/formatters.rs) — bundled Plex typography and CJK fallback loading, theme styling, bounded LRU thumbnail texture cache, Sina CDN thumbnail fetching, and display formatters.
- [`desktop/runtime.rs`](../../crates/weibo2gphotos/src/desktop/runtime.rs) — synchronous `DesktopRuntime` methods and `AppBackend` implementation.
- [`desktop/shell/window.rs`](../../crates/weibo2gphotos/src/desktop/shell/window.rs) and [`desktop/shell/tray.rs`](../../crates/weibo2gphotos/src/desktop/shell/tray.rs) — `eframe` native window host, close-to-tray lifecycle, loopback server startup, and Win32 system tray.
- [`desktop/dashboard_cache.rs`](../../crates/weibo2gphotos/src/desktop/dashboard_cache.rs) and [`cover_picker.rs`](../../crates/w2g-sync/src/maint/cover_picker.rs) — synchronous `DashboardState::*_blocking` and DB-backed `PickerState::{albums,pick_cover}_blocking` helpers.
- [`desktop/ipc_server.rs`](../../crates/weibo2gphotos/src/desktop/ipc_server.rs) — pure-`std` authenticated loopback NDJSON server (`IpcServer`, `AppBackend`).
