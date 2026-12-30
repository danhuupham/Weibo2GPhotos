# Changelog

Notable user-facing changes to Weibo2GPhotos. Versions follow Semantic
Versioning. Release notes are curated from the project's commits rather than
copying the full commit log.

## [Unreleased]

### Removed

- Removed the optional Google Photos duplicate check before upload. Existing configurations still load, but `safety.check_remote_duplicates` is ignored and `config set` rejects it. Keep or restore your local sync history, or sync may resend photos already in Google Photos.

## [0.1.0]

### Added

- Artist-focused Weibo photo and motion-photo import into Google Photos, with album organization, photo screening, duplicate detection and persistent retry queues.
- Desktop Studio for Dashboard, Photos, Albums, Issues, History and Settings, with English and Vietnamese interfaces, keyboard navigation, theme and font choices, and screen-aware window sizes.
- CLI commands for managing albums, reviewing photos and inspecting sync plans; JSON and compact TOON output for automation.
- Offline synthetic celebrity-library demos, including a large-library scenario for testing without personal photos or credentials.
- Downloadable Windows x64 Studio and CLI together in one modern executable plus the DirectML runtime, with a compatibility package for older Windows and the legacy launcher.
- Downloadable Linux x86-64 Studio and headless CLI packages, with SHA-256 checksums and build provenance for every package.
- Studio update checks and user-initiated, verified downloads of newer stable releases. Installation remains manual; the app does not replace its running executable or library.

### Changed

- SQLite queries, pagination, thumbnail handling and Studio rendering have been optimized for large photo libraries.
- Photo Loupe navigation, album covers, selection, filtering, and accessible motion and focus behavior have been refined.
- Library storage, sync recovery and database state transitions are covered by regression and mutation tests. Back up an existing app home before installing a version that may migrate its database.
