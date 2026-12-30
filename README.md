<h1 align="center">
  <img src="crates/w2g-studio-core/assets/w2g_logo.png" width="88" height="88" alt=""><br>
  Weibo2GPhotos
</h1>

<p align="center">
  <strong>Organize celebrity photos and Live Photos from Weibo in Google Photos albums.</strong><br>
  Group artist and press accounts by album, filter visual duplicates and resume interrupted syncs in Desktop Studio or the Rust CLI.
</p>

<p align="center">
  <a href="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="docs/distributions.md"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb"></a>
  <a href="docs/linux.md"><img alt="Linux x86_64" src="https://img.shields.io/badge/Linux-x86__64-166534"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/License-MIT-555555"></a>
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> &nbsp;·&nbsp;
  <a href="#try-studio-offline">Offline demo</a> &nbsp;·&nbsp;
  <a href="#set-up-in-desktop-studio">First sync</a> &nbsp;·&nbsp;
  <a href="docs/user-guide.md">User guide</a> &nbsp;·&nbsp;
  <a href="docs/cli-and-automation.md">CLI &amp; automation</a> &nbsp;·&nbsp;
  <a href="docs/agent-integration.md">AI assistants</a> &nbsp;·&nbsp;
  <a href="docs/README.md">All docs</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <img src="docs/assets/studio-light.png" width="100%" alt="Studio dashboard with an upload timeline and a status breakdown for 500 sample photos across 20 albums">
</picture>
<p align="center">
  <sub>Desktop Studio on Windows · Offline sample library · <a href="docs/assets/studio-light.png">Light</a> / <a href="docs/assets/studio-dark.png">Dark</a></sub>
</p>

> [!IMPORTANT]
> Weibo2GPhotos is an independent project using unofficial Weibo and Google
> Photos interfaces that can change without notice. Use only accounts and media
> you have permission to access and copy, and review the
> [account and library precautions](SECURITY.md#protect-your-account-and-library)
> before connecting accounts.

## What it does

- **Google Photos Unlimited.** The maintainer reports unlimited uploads in
  Original quality through the unofficial Google Photos mobile API.
  [Check how Google counts uploads on your account](docs/user-guide.md#does-google-photos-count-uploads-against-my-storage).
- **Organize by artist.** Collect a performer’s publicity and concert photos
  from several authorized Weibo sources in one
  Google Photos album, pick a [cover](docs/design/metadata-and-covers.md#the-cover-review)
  and [split large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums).
- **Keep the better copy.** When accounts post similar images, Studio and the
  CLI [compare them within the album](docs/design/screening-and-deduplication.md#visual-deduplication-via-phash),
  preferring Live Photos and then higher resolutions.
- **Keep motion with the photo.** When a Weibo Live Photo has a companion clip,
  the app [embeds it in the still](docs/design/media-formats.md#live-photo-muxing)
  so Google Photos can play it as one item.
- **Choose what to import.** Import all supported photos or
  [screen for portraits](docs/cli-and-automation.md#choose-a-photo-screening-mode).
  [Keep camera timestamps or add Weibo captions and favorites](docs/cli-and-automation.md#choose-a-photo-metadata-mode).
- **Pick up where you left off.** A [local queue](docs/design/storage-and-run-safety.md#the-queue)
  keeps pending photos across restarts. Review failures in **Issues** or
  [schedule a sync](docs/cli-and-automation.md#configure-schedules-and-windows-startup-from-the-cli).

## Upload performance

In December 2026, one Windows library tracked **1,710,720 uploaded photos
(6.04 TB)**, including **150,843 Live Photos** with embedded video. Its
fastest minute averaged **12.5 photos per second**.

| Rolling window | Most photos uploaded | Average in that window |
| :--- | ---: | ---: |
| 60 seconds | 750 | 12.5 photos/s |
| 5 minutes | 2,400 | 8.0 photos/s |
| 1 hour | 12,840 | 3.57 photos/s |

The busiest minute by size was a different window: **3.65 GB in 60 seconds
(60.8 MB/s)** across 539 photos. These [peaks from local upload history](docs/design/operations.md#measuring-peak-upload-rates)
measure completed batches, not network bandwidth or Google storage usage.

## Get started

[Download the latest stable release](https://github.com/danhuupham/Weibo2GPhotos/releases/latest).
You do not need Rust or Git.

**Already have a library?** Before opening a new build, stop running jobs,
quit Studio and [back up your library and update in place](docs/distributions.md#update-an-existing-installation).
Reopen the same app home; skip first-time setup.

- **Windows 11 24H2+ or Server 2025+ (x64):** Download
  `weibo2gphotos.exe` and its `.sha256` file.
  [Verify the download](docs/distributions.md#install-a-verified-download),
  then double-click the EXE for Studio. Use that same EXE for the CLI.
- **Older supported Windows x64:** Choose the
  `weibo2gphotos-windows-legacy-x86_64.zip` and its checksum. After
  verification, extract the whole ZIP and open `weibo2gphotos-studio.exe`.
- **Linux x86_64:** Choose [Studio or the headless CLI](docs/distributions.md)
  and follow the [Linux setup](docs/linux.md).

### Choose a Windows library

**New library:** There is no `config.example.toml` beside the single EXE,
and you do not need to download one. Open Studio. Under **Settings** →
**Storage & diagnostics**, confirm the app home before setting up accounts.
Windows normally uses `%LOCALAPPDATA%\Weibo2GPhotos`. An explicit `--home`
or `W2G_HOME` takes precedence; otherwise an existing `config.toml` or
`state.sqlite3` in the working directory or
[near the executable](docs/design/operations.md#window-tray-and-job-lanes)
can select a different home.

To use the settings recommended in the [example](config.example.toml), open
**Settings** → **Photo defaults**, choose **All photos** and **Preserve
original metadata**, then press **Ctrl+S**. Studio saves the choices to
`config.toml` in your app home. Without explicit settings, the app uses
`portrait` and `curate`; moving displaced duplicates to Trash is off by
default.

### Set up in Desktop Studio

> [!IMPORTANT]
> A sync is not a byte-for-byte backup. Sync moves displaced duplicates to
> Google Photos Trash only if `[safety].trash_displaced_duplicates` is enabled.
> [Scheduled cleanup](docs/design/operations.md#scheduled-jobs) has separate rules.

For Linux, follow [Linux account setup](docs/linux.md#set-up-linux-sync).
On modern Windows, double-click the downloaded `weibo2gphotos.exe`;
on older Windows, use `weibo2gphotos-studio.exe` from the compatibility ZIP.
From a Windows source build, both are in `target/release`.

1. **Connect accounts.** Open **Settings** → **Accounts** or click the service
   statuses at the bottom of any workspace. Leave Weibo blank for public posts
   in Visitor mode, or choose **Sign in with QR…**. Select **Connect Google
   Photos…** and confirm the destination account. Windows Credential Manager
   shares the Google credential across app homes for the same Windows user.
   [Configured](docs/user-guide.md#check-your-settings) means the credentials
   passed local checks, not that the session is still valid.
2. **Save a local profile.** Open **Albums** → **New**, enter a title and one
   or more Weibo user IDs (UIDs), then choose **Save profile**. Each UID belongs
   to one profile. [Look up a UID by name](docs/user-guide.md#i-cant-find-an-account).
3. **Link the destination.** Under **Albums** → **Profile**, paste an existing
   Google Photos album ID. Choose **Review destination…** to check access
   online, verify the title and ID, then confirm. To find, create or replace a
   destination, use [`album bind`](docs/cli-and-automation.md#bind-a-google-photos-destination).
4. **Inspect the plan.** Select **Inspect plan** to review the saved sources,
   destination and queue locally. It does not contact either service. The
   optional **Check Weibo photos** action reads the first page of each source
   online without uploading anything.
5. **Sync one album.** Choose **Sync Album** to upload from the selected profile.
   Open **Activity** to follow the job and **Issues** to review failures.

## Run

### Desktop Studio

- Open a status on the [Dashboard](docs/user-guide.md#read-the-dashboard) to
  browse matching photos. **Sync all albums** in the toolbar starts a live
  sync across profiles, even when you are viewing just one album.
- Use **Ctrl+K** for Quick Launcher, **Ctrl+J** for Activity and **Alt+1**
  through **Alt+6** to switch workspaces. [All shortcuts](docs/design/desktop-studio-ui.md#shell-layout-and-shortcuts)
- [Customize Studio](docs/user-guide.md#customize-studio) in English or
  Vietnamese. Under **Settings** → **Appearance & accessibility**, choose
  light and dark themes, adjust text size or enable **Reduce motion**.
- Keep Studio running for built-in schedules and Live Feed Watch. On Windows,
  you can [start Studio in the tray at sign-in](docs/cli-and-automation.md#configure-schedules-and-windows-startup-from-the-cli).

### Command line

Open PowerShell in the folder containing the verified EXE. Replace
`Aster Vale` with your saved album title. For Bash, see [Linux setup](docs/linux.md#install-or-build-the-linux-cli).

```powershell
$w2g = '.\weibo2gphotos.exe'
& $w2g sync --plan --album "Aster Vale"
```

**`sync --plan` reads local state only.** [`sync --dry-run`](docs/cli-and-automation.md#inspect-one-album)
contacts Weibo and can queue photos for a later upload. The sync commands below
start **live uploads**.

| Action | PowerShell |
| :--- | :--- |
| Sync one album | `& $w2g sync --album "Aster Vale"` |
| Sync all albums in this terminal | `& $w2g sync` |
| Sync all albums in Studio (Windows only) | `& $w2g sync --background` |
| Inspect Studio, locks and runs | `& $w2g status` |
| Start Studio in the tray (Windows only) | `& $w2g app --minimized` |
| Stop the active Studio job | `& $w2g stop` |
| Quit Studio | `& $w2g quit` |

Use **Ctrl+C** to stop a foreground job in its terminal. Run `& $w2g --help`
to list commands or `& $w2g sync --help` for sync options. See
[CLI & automation](docs/cli-and-automation.md) for structured reports, album
management and schedules.

<details>
<summary>All CLI subcommands</summary>

The executable `weibo2gphotos.exe` runs all subcommands directly (`app`, `mcp`, `skills`, `album`, `auth`, `config`, `inference`, `photo`, `sync`, `watch`, `schedule`, `startup`, `dashboard`, `issues`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

</details>

## State database

> [!WARNING]
> Studio and the CLI require schema v21. If the version differs, keep the file
> and use a compatible build or restore a compatible backup.
> Deleting `state.sqlite3` loses local upload history and
> album IDs, which can cause duplicates on a fresh sync.

Before changing builds, stop all jobs, quit Studio and pause scheduled starts.
Back up the entire app home, including `state.sqlite3` and any SQLite WAL/SHM
sidecars. Include any files stored elsewhere through custom paths. Keep the
backup private. See [storage and run safety](docs/design/storage-and-run-safety.md#the-state-database)
and the [rollback procedure](docs/design/storage-and-run-safety.md#rollback-to-a-previous-build).

## Development

Studio uses Rust and GPUI Kit. Use the [offline demo](#try-studio-offline) and
synthetic fixtures for development. The [codebase map](docs/CODEBASE_MAP.md)
links features to their owning crates and tests.

### Build

Building is optional. On **Windows**, install Git, Rust with the
`x86_64-pc-windows-msvc` toolchain, Visual Studio Build Tools for C++ and the
Windows SDK. In PowerShell:

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
```

You can [try the demo](#try-studio-offline) now. To build the modern
Windows host with the same WebGPU/CPU choices as the distribution:

```powershell
cargo build --release --locked -p weibo2gphotos --features native-webgpu --bin weibo2gphotos
```

The executable is in `target/release`. Omit `--features native-webgpu` for a
CPU-only developer build. See [distributions](docs/distributions.md) for the
separate legacy Windows build and [Linux](docs/linux.md) for Linux build options.

### Try Studio offline

From the repository root, run:

```sh
cargo xtask demo
```

Open **Albums** → **Aster Vale** → **View Photos** to browse a fictional
artist’s stage portraits. The demo creates a temporary library with 20 artist
albums and 500 locally illustrated photos, not photos of real celebrities. It skips
the credential store, blocks online actions and discards changes when you
close the window. The first build may download dependencies.
[More demo scenarios](CONTRIBUTING.md#offline-studio-demo).

If you already have a separate CLI home seeded with the normal demo, these
read-only examples find **Aster Vale** and list the artist’s 19 uploaded photos.
Use the [CLI setup](docs/cli-and-automation.md#run-the-examples) and point
`$fixture` at that synthetic home, not your personal library:

```powershell
& $w2g --home "$fixture" album list --filter "Aster" --json
& $w2g --home "$fixture" photo list --album "Aster Vale" --status uploaded --toon
```

### Run checks

Enable Git hooks once per trusted checkout (check
`git config --get core.hooksPath` first, and keep any existing delegating
wrapper intact):

```powershell
git config core.hooksPath .githooks
```

Use [scoped checks](CONTRIBUTING.md#development-tools) while editing.
Before pushing, run `cargo gate` for code changes or `cargo gate --docs-only`
for documentation alone.

## Documentation

[User guide](docs/user-guide.md) ·
[CLI & automation](docs/cli-and-automation.md) ·
[Linux setup](docs/linux.md) ·
[Troubleshooting](docs/user-guide.md#troubleshooting) ·
[Design decisions](docs/README.md#design-decisions) ·
[Reference](docs/README.md#reference) ·
[For agents](docs/README.md#for-agents)

## Contributing and security

See [Contributing](CONTRIBUTING.md), [Code of Conduct](CODE_OF_CONDUCT.md), and
[accessibility statement](ACCESSIBILITY.md).
[Report vulnerabilities privately](SECURITY.md) — never share credentials,
session cookies, unredacted logs, or `state.sqlite3` in issues.

## License

Weibo2GPhotos is available under the [MIT License](LICENSE). See
[third-party notices](THIRD_PARTY_NOTICES.md) for the bundled Studio fonts,
theme palettes and YuNet model.
