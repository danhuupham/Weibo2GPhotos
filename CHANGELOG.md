# Changelog

Notable user-facing changes to Weibo2GPhotos. Versions follow Semantic
Versioning. Release notes are curated from the project's commits rather than
copying the full commit log.

## [Unreleased]

## [0.10.0]

### Added

- Open **Agent** in Studio to chat with OpenCode. Install native OpenCode
  2.7.0 separately; it is optional and not bundled. Confirm the provider and
  model before sending your first message, then allow or deny individual
  tool requests. Your provider may receive chat messages and tool results.
- Edit **Instructions** in Studio to save preferences such as Vietnamese
  album names. They stay in your app home across updates and are sent to
  your provider when you confirm a new chat. The CLI now includes five
  built-in guides covering sign-in, albums, sync, photo cleanup and
  operations; they update with the app.

### Changed

- The Windows compatibility ZIP contains the shared WebGPU/CPU executable
  and Studio launcher. Existing launcher shortcuts keep working.

## [0.9.1]

### Changed

- Settings keeps schedules beside cleanup rules and uses shorter page names.
  Appearance groups related controls and aligns dropdowns. The aspect-ratio
  list, feed group ID and update buttons no longer stretch beyond the space
  their contents need. Cleanup checkboxes stay aligned when a label wraps.

## [0.9.0]

### Changed

- In Studio, choose an interval’s local start time without entering a date.
  Existing schedules keep their timing. Numeric and choice fields in Settings
  now use widths suited to their values.
- Photo uploads always use Weibo post time and eligible captions. Removed the
  metadata picker and configuration key; older configurations still open.
  Existing uploads are not rewritten, and qualifying favorites still follow
  the screening and favorite rules.
- Search & Trash now uses Google Photos matches, including untracked and restored
  items. After upgrading, review saved sources before running **Cleanup now** or
  re-enabling the paused clock. Old shared album limits no longer apply to Search,
  even during manual cleanup with the clock off. Timing and the Archive choice
  are retained; old Archive-only schedules resume Search + Archive.
  Use `archive-to-trash` for Archive only.
  See [cleanup rules](https://github.com/danhuupham/Weibo2GPhotos/blob/main/docs/user-guide.md#set-up-cleanup-rules).

### Fixed

- Photos with missing recorded dimensions adopt their decoded thumbnail shape,
  including GIFs and still images, instead of remaining cropped into squares.
- Opened GIFs recover complete animation from bounded proportional previews
  when available, with correct transparent-edge colors in both previews and
  gallery posters. A still fallback is clearly labeled.
- Cleanup refuses a scheduled run if the clock or search rules change before the
  worker starts. Confirmed remote trash updates also settle unambiguously
  identified tracked uploads and pending album attachments, without assigning
  conflicting photo identities.

## [0.8.0]

### Changed

- Live sync automatically moves eligible replaced duplicates to Google Photos
  Trash after the winning upload, with the existing ownership and retry
  safeguards. Removed the obsolete Settings toggle. Legacy configuration
  values are accepted but ignored; scheduled cleanup remains independent.

- In Photos, **Clear filters** clears album, account and status without
  changing sort order or selection. The note search and **Highest score**
  sort have been removed from the gallery; scores remain in Technical
  details. Text filters now have consistent clear buttons and empty states.
- To schedule Sync or Cleanup, type local times or choose them with the
  clock or calendar. Next-run times use local hours and minutes, with a UTC
  offset when needed to distinguish a repeated minute.
- History shows what each cleanup source found, skipped or changed, including
  partial results. Diagnostic logs distinguish completed and unfinished work
  and redact URL queries. Keywords and album names can still be personal.
- For source builds, `dev-check.py doctor --studio` checks prerequisites
  without installing tools or accessing application data.

### Fixed

- **Faces only** checks overlapping sections of long vertical photos, so
  small faces are not lost just because the whole strip was scaled down.
  Existing records are not rescanned and configured aspect limits still apply.
- Photo Loupe keeps very tall images at a readable width instead of stretching
  them across the window. It selects a suitable proportional preview when the
  native dimensions are known and uses cached pixels for smoother downscaling.
- Studio notifications no longer cover the Photos filters or cover picker
  controls. Settings warnings and errors reappear when you return to the tab
  and stay until dismissed.
- Typing a time in the schedule editor no longer triggers workspace shortcuts.

## [0.7.0]

### Changed

- Scheduled Sync and Cleanup use controlled daily-time or anchored interval
  editors. Choose fixed times or a start date and time with an hourly
  interval. The cadence persists across restarts, and Settings previews the
  next three nominal saved slots. Existing legacy schedules stay unchanged
  until explicitly converted.
- Sync now and confirmed Cleanup now run immediately without changing the
  cadence. Cleanup confirmation discloses the saved search scope and Archive
  sweep when applicable, even if the clock is off.
- The CLI supports anchored schedules with `--sync-start` and
  `--cleanup-start`. Setting the interval to zero clears its saved anchor;
  existing `--trash*` schedule options remain accepted aliases.
- The Photos gallery uses sharper proportional thumbnails and upgrades
  undersized tiles when the window or display scale increases. Photo Loupe
  requests larger full-frame previews for ordinary photos and uses the full
  dialog area in fullscreen.

### Fixed

- Long photos retain their scroll position as the full preview replaces the
  gallery thumbnail, instead of jumping while loading.
- Photos previews support older JPEG IDs ending in the literal `&690` suffix
  without rewriting stored IDs.

## [0.6.0]

### Changed

- Use a standard private `AGENTS.md` in an agent workspace. Run
  `workflow setup` once to create it. It includes the earlier
  `personal-workflow.md` text if present, leaving the original file and any
  existing `AGENTS.md` untouched. No library data is removed. Open a trusted
  local agent in that folder.
- The four arrow keys move focus between nearby photos on the continuous
  **Photos** wall. Press Enter to open the focused photo.
- Long photos open at full viewer width and scroll independently of the details.

### Removed

- The app's MCP server and AI Assistant Settings page. The installed CLI,
  public operational skills and private instructions remain available.

### Fixed

- Tall images fill taller gallery tiles without side bars. Photo Loupe accepts
  still previews up to 8 MiB and labels fallback thumbnails.
  **Technical details** now scrolls into view without clipping fields above
  the copy buttons.

## [0.5.0]

### Added

- **Settings → AI Assistant** imports and edits a private Markdown workflow
  shared across trusted agents using the same app home. Read it with
  `workflow show` or opt a client in with `mcp --share-workflow`. The existing
  `--personal-workflow FILE` option still works for a separate note.
- `album list --offset` and MCP `list_albums` support pagination. JSON and
  TOON include matched totals and the next offset. `skills guide --brief`
  provides a short task guide, and common database, missing-photo and invalid
  input errors include stable machine-readable codes.

### Changed

- Settings organizes related pages around tasks, with clearer English and
  Vietnamese labels and search that finds individual settings. Each page
  keeps its own draft, and inactive photo preferences retain their values.
- Settings shows **Check for updates** until a newer version is available,
  then offers **Update & restart** on supported Windows installations or a
  verified manual download elsewhere.
- Portable Windows updates keep the executable path and library. After a
  confirmed restart between compatible builds, the new updater attempts to
  remove only that update's previous executable, keeping its small result and
  diagnostic receipts. Older helpers, failed or unconfirmed restarts and
  incomplete cleanup may retain the recovery copy. Windows can still warn or
  refuse activation; Internet-origin markers remain protected.
- Studio uses consistent action icons, including distinct fullscreen and
  exit-fullscreen controls.
- Applying album covers defaults to **All albums**. Choose **Current album**
  to update only the displayed album and its saved shards. Both scopes
  require an explicit Apply review.

### Fixed

- Cover application blocks shared destinations before remote changes and
  prevents live cover operations from overlapping sync.
- Updated Linux D-Bus dependencies to address security advisories.

## [0.4.1]

### Added

- In Photos, enter fullscreen with F11 for a larger gallery while keeping
  search, filters and selection. Exit fullscreen or switch workspaces to
  return to the normal window.
- Drag across thumbnails to select a group. Actions appear only when needed,
  and the result count stays with the filters.

### Changed

- On supported portable Windows installations, **Update & restart** checks
  for a new release, verifies it, and restarts in one click. Other builds
  still offer a verified manual download.
- The Photos gallery crops ultra-wide landscapes to fill their tiles and
  fits tall portraits without further cropping. Fitted photos blend into
  the gallery background; open a photo for its full frame. The information
  panel no longer slides when moving between photos.
- The Dashboard photo status chart uses distinct colors for each status.
  Studio notifications use consistent cards in the top-right corner, with
  clear dismissal controls.
- Settings offers three 16:9 window sizes: Standard (1280 × 720), Large
  (1600 × 900, default) and Extra Large (1920 × 1080). Windows still fit
  smaller displays without replacing the saved size preference.
- Studio calls its face-screening mode **Faces only**; the existing
  `portrait` configuration and report value is unchanged.

### Fixed

- The photo viewer keeps the complete image within its available space,
  retains the current photo when a gallery refresh fails, and has safer
  fullscreen transition and exit controls.
- Updated the native keyboard acceptance test to open Technical details
  before checking photo ID copy actions.

## [0.4.0]

- Tagged release candidate only; the native Linux X11 acceptance gate failed
  and no distributions were published.

## [0.3.1]

### Changed

- Studio uses consistent dropdowns for portrait device, screening, metadata,
  and per-album screening and favorite overrides.
  Distinct GPU models have plain names; the session status reports the actual
  device when available, independently of the saved preference.

## [0.3.0]

### Added

- Eligible portable Windows installations can update and restart Studio in place,
  keeping the same EXE path and library. Installation requires an explicit
  confirmation; other distributions keep the verified manual download option.
- MCP can include an explicitly selected private workflow note when a trusted
  client connects. This supplies preferences only, not extra permissions.

### Changed

- Studio Photos now scrolls continuously through a masonry gallery. The
  default light and dark palettes use blue accents, and the six workspaces
  share simpler navigation and controls.
- The Photos gallery shows uncropped portraits and center-cropped ultra-wide
  previews in up to five columns, requests sharper
  previews, and includes a Back to top action. Open a GIF to watch it in the
  inspector; the gallery and reduced-motion mode show a still image.
- Photo cleanup applies to eligible selected photos across the feed, not
  just the current screen. A confirmation defaults to Cancel when eligible
  selections are offscreen.
- Dashboard metrics update during active jobs without reloading for every
  progress event. Refresh still reads new changes immediately.
- The built-in agent guide now describes a complete CLI-first workflow.
  Weibo lookup ranks exact screen names first and retries transient errors
  within a fixed limit. MCP reports provider backoff, including a server retry
  delay when supplied, and rejects concurrent calls with a retryable busy
  response without replaying writes.
- Album creation guidance distinguishes an unbound local album from a verified
  Google Photos destination; remote changes still require separate approval.
- **MCP compatibility:** `sync_plan` returns the first 10 excluded UIDs by
  default. Pass `exclusions_next_offset` back as `exclusions_offset` until
  null to read the rest; `exclusions_total` reports the full count. CLI
  reports and execution scope checks still use all exclusions.

## [0.2.0]

### Added

- Select Automatic, CPU or an identifiable GPU for portrait screening in
  Settings → Performance. Studio and CLI use the same saved preference;
  offline CLI diagnostics report the effective inference backend and device.
- Connect an AI assistant to the installed app using the local stdio MCP server,
  or list, read and export version-matched public operating skills. MCP is
  offline and read-only by default; network access and scoped local album
  writes are separate opt-ins.

### Changed

- The modern Windows single EXE and Linux packages use WebGPU or CPU for portrait
  inference. Windows stages its bundled GPU runtime only when needed; Linux
  ships the Dawn library with the package. The legacy Windows ZIP retains
  DirectML. CPU remains available when acceleration fails. The Windows GPU
  path has been tested on physical hardware; physical Linux GPU and selection
  across distinct hardware adapters are not yet verified.
- Studio calls its metadata modes **Original metadata** and **Weibo metadata**,
  and the guides explain upload filenames, JPEG timestamps and optional
  captions/favorites. Existing TOML and machine-readable mode values
  (`preserve` and `curate`) stay compatible.
- A shorter README prioritizes the download, first sync, CLI and AI setup.
  Detailed steps and safety guidance are in the linked guides.

### Fixed

- Settings confirmations clear when leaving Settings and expire only after
  becoming visible, not while obscured by a dialog or sheet. Notice layouts
  keep icons, messages and dismiss controls aligned without shifting content.
- First-row Photos hover borders remain visible. Filters use compact,
  text-scaled menus without shrinking their toolbar controls.

## [0.1.0]

### Added

- Artist-focused Weibo photo and motion-photo import into Google Photos, with album organization, photo screening, duplicate detection and persistent retry queues.
- Desktop Studio for Dashboard, Photos, Albums, Issues, History and Settings, with English and Vietnamese interfaces, keyboard navigation, theme and font choices, and screen-aware window sizes.
- On Windows, Watch and sync can renew a verified Weibo QR session for the
  same account. Revoked sessions and security challenges still require sign-in.
- CLI commands for managing albums, reviewing photos and inspecting sync plans; JSON and compact TOON output for automation.
- Offline synthetic celebrity-library demos, including a large-library scenario for testing without personal photos or credentials.
- Modern Windows x64: download one `weibo2gphotos.exe` for Studio and CLI.
  Portrait screening uses the system DirectML runtime when available and can
  fall back to CPU. The older-Windows ZIP keeps its launcher and pinned GPU
  runtime. Bundled license notices are available via `--licenses`.
- Downloadable Linux x86-64 Studio and headless CLI packages, with SHA-256 checksums and build provenance for every package.
- Studio update checks and user-initiated, verified downloads of newer stable releases. Installation remains manual; the app does not replace its running executable or library.

### Changed

- SQLite queries, pagination, thumbnail handling and Studio rendering have been optimized for large photo libraries.
- Photo Loupe navigation, album covers, selection, filtering, and accessible motion and focus behavior have been refined.
- Search & Trash shows pages read and completed trash batches during a run.
  History records the result and flags incomplete sources. Preview does not
  move any photos to Trash.
- Studio job summaries report queued work as queued until it starts.
- The Dashboard's Photo Status chart no longer restarts its opening animation
  when the pointer moves to the window title bar and back.
- Library storage, sync recovery and database state transitions are covered by regression and mutation tests. Back up an existing app home before installing a version that may migrate its database.

### Removed

- The optional Google Photos duplicate check before new uploads was removed.
  Existing configurations still load; `safety.check_remote_duplicates` is
  ignored and `config set` rejects it. Keep or restore your local sync history
  to avoid resending photos already in Google Photos.
- Studio reads version 7 appearance preferences. Preferences from pre-release
  version 6 are no longer converted; reselect those appearance settings if
  necessary. This does not change the library database or stored sign-ins.
