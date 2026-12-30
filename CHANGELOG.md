# Changelog

Notable user-facing changes to Weibo2GPhotos. Versions follow Semantic
Versioning. Release notes are curated from the project's commits rather than
copying the full commit log.

## [Unreleased]

### Added

- Settings → Performance lets you select Auto, CPU or an available hardware GPU
  for portrait screening. CLI sync and Studio use the same saved preference.

### Changed

- Studio Photos now scrolls continuously through a masonry gallery. The
  default light and dark palettes use blue accents, and the six workspaces
  share simpler navigation and controls.
- Photo cleanup applies to eligible selected photos across the feed, not
  just the current screen. A confirmation defaults to Cancel when eligible
  selections are offscreen.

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
