<h1 align="center">
  <img src="crates/weibo2gphotos/assets/w2g_logo.png" width="88" height="88" alt=""><br>
  Weibo2GPhotos
</h1>

<p align="center">
  <strong>Sync original photos and Live Photos from Weibo to Google Photos albums.</strong><br>
  Schedule syncs in Desktop Studio or run them from PowerShell.
</p>

<p align="center">
  <a href="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="#build"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb"></a>
  <a href="Cargo.toml"><img alt="Rust edition 2024" src="https://img.shields.io/badge/Rust-2024-b94723?logo=rust&amp;logoColor=white"></a>
</p>

<p align="center">
  <a href="#build"><strong>Get started</strong></a> &nbsp;·&nbsp;
  <a href="#run">Studio</a> &nbsp;·&nbsp;
  <a href="#start-a-sync">CLI</a> &nbsp;·&nbsp;
  <a href="#manage-albums">Albums</a> &nbsp;·&nbsp;
  <a href="docs/README.md">Docs</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <img src="docs/assets/studio-light.png" width="100%" alt="Desktop Studio dashboard showing upload activity, pending photos, and a breakdown of photos by status">
</picture>
<p align="center">
  <sub>Desktop Studio with sample data · <a href="docs/assets/studio-light.png">Light</a> / <a href="docs/assets/studio-dark.png">Dark</a></sub>
</p>

> [!IMPORTANT]
> Weibo2GPhotos is an independent Windows project. It uses unofficial Weibo and
> Google Photos interfaces that can change without notice. Use only accounts
> and media you have permission to access and copy. Review the
> [account and library precautions](SECURITY.md#protect-your-account-and-library)
> before connecting your accounts.

## What it does

An artist and their studio might post different versions of the same photo.
Add both accounts to one album and Weibo2GPhotos will [compare the copies](docs/design/screening-and-deduplication.md#visual-deduplication-via-phash),
favoring Live Photos and higher resolutions.

| Task | How it works |
| :--- | :--- |
| Filter portraits | [YuNet](docs/design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection) checks for clear faces on your PC. Adjust the filters [per album](docs/design/configuration-and-profiles.md#per-album-profiles). |
| Find the source | Photos, captions and album years use [Weibo time (UTC+8)](docs/design/media-formats.md#exif-timestamps-and-the-display-time-zone). Studio shows app activity in your system time zone. [Descriptions](docs/design/metadata-and-covers.md#captions-and-favorites) can include the post text and a link back to Weibo. |
| Play Live Photos | Weibo2GPhotos [combines the still and its clip](docs/design/media-formats.md#live-photo-muxing) into one playable item. |
| Resume a sync | A [local queue](docs/design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue) tracks pending photos across runs. Review retries in **Issues**. |
| Organize albums | Choose a [cover](docs/design/metadata-and-covers.md#the-cover-review), mark favorites by score, or split [large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums). |

## Build

Use Windows x64 with the Rust MSVC toolchain (`x86_64-pc-windows-msvc`), Visual Studio
Build Tools for C++, and the Windows SDK. Clone the repository once.
Run subsequent PowerShell commands from its root.

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
Set-Location Weibo2GPhotos
cargo build --release --locked
```

The build puts `weibo2gphotos-studio.exe` (Desktop Studio) and `weibo2gphotos.exe` (CLI)
in `target\release`. Next, [configure your first album](#configure).

## Configure

Create the local files once and keep them private. These commands leave existing settings intact.

```powershell
if (-not (Test-Path .env)) { Copy-Item .env.example .env }
if (-not (Test-Path config.toml)) { Copy-Item config.example.toml config.toml }
```

1. Set `GP_AUTH_DATA` in `.env` for Google Photos. The [authentication guide](.agents/skills/auth-and-verify/SKILL.md#gp_auth_data-format) describes the format and required fields.
2. Leave `WEIBO_COOKIE` empty to sync public posts and run `find-uid` in Visitor mode. You need a personal session for `weibo-follow`, [Live Feed Watch](docs/design/discovery-and-queue.md#two-phase-live-feed-watch) and posts that require login.
3. Review [global settings](config.example.toml) in `config.toml`.
4. Add an album in [Desktop Studio](#run) or use PowerShell below. Each Weibo account ID (UID) belongs to one album. The [state database](#state-database) stores those assignments.

In Desktop Studio, [check both connections](.agents/skills/auth-and-verify/SKILL.md#check-local-configuration) under **Settings** > **Connections**.

Replace the example name and UIDs with your own. The Chinese name (`--han`) is optional.

```powershell
.\target\release\weibo2gphotos.exe album set --name "Album Name" --han "中文名" `
    --uids "123456,789012" --json
.\target\release\weibo2gphotos.exe album list --limit 30 --json
```

## Run

> [!IMPORTANT]
> After uploading a better copy, a live sync can move the older one to Google Photos Trash.
> You can [try one album without uploading](#start-a-sync) first.

### Open Desktop Studio

```powershell
Start-Process -FilePath .\target\release\weibo2gphotos-studio.exe
```

1. In **Albums**, select **+ New** if you haven't added an album yet. Enter its name and UIDs, then select **Create Album**.
2. Select **Sync Now** to sync all configured albums. Follow the run in **Dashboard** and inspect individual photos in **Photos**.
3. In **Settings**, [schedule recurring syncs](docs/design/operations.md#built-in-scheduler-and-windows-startup) by time of day or interval. Leave Studio running in the tray for scheduled jobs.

Press <kbd>Ctrl</kbd> + <kbd>K</kbd> to find an album or command. See [keyboard shortcuts](docs/design/desktop-studio-ui.md#shell-layout-and-shortcuts) for more.

[Live Feed Watch](docs/design/discovery-and-queue.md#two-phase-live-feed-watch) also retries temporary photo failures on later checks, even when there are no new posts.

<details>
<summary>Launch in the system tray</summary>

The launcher opens Studio or focuses the existing window. You can close PowerShell
after launch. To start minimized, use the following command.

```powershell
Start-Process -FilePath .\target\release\weibo2gphotos-studio.exe -ArgumentList '--minimized'
```

Use the launcher for shortcuts and [Windows startup](docs/design/operations.md#windows-startup).
It supplies the internal `--gui-host` flag automatically when forwarding to `weibo2gphotos.exe app`.

</details>

### Start a sync

For a first check, replace `Album Name` with a saved album. This command contacts
Weibo and limits discovery to one image-wall page per account. It leaves Google Photos unchanged.

```powershell
.\target\release\weibo2gphotos.exe sync --album "Album Name" --wall-pages 1 --dry-run
```

To upload that album, review [how sync handles duplicates](#run), then run without the page limit or preview flag.

```powershell
.\target\release\weibo2gphotos.exe sync --album "Album Name"
```

### Run and control a full sync

For full syncs, choose either the terminal or Studio. Background sync starts Studio minimized if needed.
Studio receives control commands over [loopback IPC](docs/design/operations.md#cli-ipc-control).

| Action | PowerShell command |
| :--- | :--- |
| Sync all albums in this terminal | `.\target\release\weibo2gphotos.exe sync` |
| Sync all albums in Studio | `.\target\release\weibo2gphotos.exe sync --background` |
| Inspect Studio, locks, counters and runs | `.\target\release\weibo2gphotos.exe status --json` |
| Request a graceful stop in Studio | `.\target\release\weibo2gphotos.exe stop` |
| Shut down Studio gracefully | `.\target\release\weibo2gphotos.exe quit` |

If no sync is running, `stop` targets the most recent active maintenance job.

### CLI commands and JSON output

Operational commands support `--json`. The `app` launcher is the exception.
See [CLI definitions](crates/weibo2gphotos/src/cli/mod.rs) for flags or run a command with `--help`.

<details>
<summary>All commands and profile search</summary>

The executable `target\release\weibo2gphotos.exe` runs all subcommands directly (`app`, `album`, `photo`, `sync`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

To search a profile's own posts in Visitor mode, use `find-uid --uid <uid> --search-posts <kw,...>`.
Use `--post-limit` to cap the number of posts scanned.

</details>

## Manage albums

In Studio, use **Albums** to edit accounts and choose covers. Use **Photos** to
filter by status, inspect the source post, or set an uploaded photo as the cover.
See the [library guide](.agents/skills/library-ops/SKILL.md) for naming, covers, and year shards.

<details>
<summary>Inspect albums, preview changes, or update a library in PowerShell</summary>

### Inspect albums, year counts and uploaded photos

```powershell
.\target\release\weibo2gphotos.exe album list --filter "Album" --json
.\target\release\weibo2gphotos.exe album shards --min-uploaded 10000 --by-year --json
.\target\release\weibo2gphotos.exe photo list --status uploaded --json
```

### Preview album and photo changes

Replace the sample album name, deduplication keys and photo PID with your own values.
`album split --dry-run` and `photo trash --dry-run` read only local state.
Without `--apply`, `album remove-items` previews changes using `GP_AUTH_DATA` to look up keys in Google Photos.

```powershell
.\target\release\weibo2gphotos.exe album split --dry-run --json
.\target\release\weibo2gphotos.exe photo trash --pid "PHOTO_PID" --dry-run --json
.\target\release\weibo2gphotos.exe album remove-items --album "Album Name" `
    --dedup-key "dk1,dk2" --json
```

### Apply album changes

**Remove items from an album.** After [reviewing the preview](#preview-album-and-photo-changes) above, run the same album name and
deduplication keys with `--apply`. The photos stay in the Google Photos library.

```powershell
.\target\release\weibo2gphotos.exe album remove-items --album "Album Name" `
    --dedup-key "dk1,dk2" --apply --json
```

**Rename an album.** Supply the complete UID list when renaming `"Album Name"` to `"New Name"`.

```powershell
.\target\release\weibo2gphotos.exe album set --name "New Name" --rename-from "Album Name" `
    --uids "123456,789012" --json
```

> **Warning** — `album remove` deletes the local album entry from `state.sqlite3`. Check the exact
> name before running this command (`"New Name"` after the rename above).

```powershell
.\target\release\weibo2gphotos.exe album remove --name "New Name" --json
```

</details>

## State database

> [!WARNING]
> Keep a backup of `state.sqlite3`. Removing or archiving it loses the local upload
> history and album IDs. The photos remain in Google Photos, so a fresh sync can upload duplicates.

Studio and the CLI share `state.sqlite3`. It holds album assignments, upload history,
pending work, and cover choices. See the [SQLite schema](crates/w2g-db/src/schema.rs)
and [schema version](crates/w2g-core/src/constants.rs) for details.
Read [storage and run safety](docs/design/storage-and-run-safety.md#the-state-database)
before changing local state.

## Development

Follow [GitHub flow](CONTRIBUTING.md) with a short-lived branch from `main` and a pull request.
Use synthetic data for development and keep live accounts out of CI.

### Rust-first architecture

The Rust workspace combines a native `egui`/`eframe` interface, bundled SQLite,
`prost` RPC codecs and YuNet inference through `ort` with DirectML and CPU fallback.
See [workspace architecture](docs/design/architecture.md), [crate boundaries](docs/design/architecture.md#four-layer-crate-topology)
and the [codebase map](docs/CODEBASE_MAP.md) to find the relevant source and tests.
Follow the [technology and version policy](docs/design/architecture.md#technology-and-version-policy) when choosing a library or upgrading Rust and dependencies.

### Run checks

Enable the [pre-commit](.githooks/pre-commit) and [commit-msg](.githooks/commit-msg)
hooks once per checkout. [`crates/xtask`](crates/xtask/src/main.rs) handles both via
`cargo xtask pre-commit` and `cargo xtask commit-msg`.

```powershell
git config core.hooksPath .githooks
```

| When | Command | Coverage |
| :--- | :--- | :--- |
| Editing Markdown | `cargo check-docs` | Links, anchors, paths, crate table and page index |
| Iterating locally | `cargo gate --fast` | Formatting, Clippy, tests, docs and fixture checks |
| Before pushing | `cargo check-versions` | [Online version check](docs/design/architecture.md#check-versions-in-ci) for stable Rust, direct dependencies and the committed lockfile |
| After the version check | `cargo gate` | Full [quality gate](docs/design/architecture.md#quality-gate), including Rustdoc and dependency checks |

[`.cargo/config.toml`](.cargo/config.toml) sets `RUSTDOCFLAGS = "-D warnings"` automatically.
The full `cargo gate` requires `cargo-machete` and `cargo-deny` for its dependency and supply-chain checks. With `cargo-binstall` installed, run the following command.

```powershell
cargo binstall -y cargo-machete cargo-deny
```

[CI](.github/workflows/ci.yml) runs on pull requests, pushes to `main` and manual runs.
It scans Git history for secrets and runs the [Windows quality gate](docs/design/architecture.md#quality-gate).
The maintainer [squash merges](CONTRIBUTING.md#review-and-merge) after the required checks pass.

<details>
<summary>Optional development tools</summary>

```powershell
rustup component add llvm-tools-preview
cargo binstall -y cargo-nextest cargo-mutants cargo-llvm-cov cargo-insta
scoop install llvm
```

`cargo-nextest` speeds up test runs (`cargo gate` falls back to `cargo test` when it is absent), and
`cargo-mutants` supports scoped mutation testing (`cargo mutants -p <crate>`) after major refactors.
For faster linking, set `linker = "lld-link"` under `[target.x86_64-pc-windows-msvc]`
in `~/.cargo/config.toml`. See [workspace Rust MCP servers](docs/README.md#workspace-rust-mcp-servers)
for Antigravity, Codex and OpenCode setup. Use the [test quality skill](.agents/skills/w2g-test-quality/SKILL.md)
for coverage reports, property tests, Studio interactions and JSON snapshots.

</details>

## Documentation

[Setup and operations](docs/README.md#where-to-look) · [Design decisions](docs/README.md#design-decisions) · [Reference](docs/README.md#reference) · [For agents](docs/README.md#for-agents)

## Contributing and security

See [Contributing](CONTRIBUTING.md) for offline tests and pull requests.
[Report vulnerabilities privately](SECURITY.md). Never share account credentials,
session cookies, unredacted logs or your database in an issue.

## License

Weibo2GPhotos is available under the [MIT License](LICENSE).
See [third-party notices](THIRD_PARTY_NOTICES.md) for the IBM Plex fonts and YuNet model.
