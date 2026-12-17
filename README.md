<h1 align="center">
  <img src="crates/weibo2gphotos/assets/w2g_logo.png" width="88" height="88" alt=""><br>
  Weibo2GPhotos
</h1>

<p align="center">
  <strong>Sync photos and Live Photos from Weibo to Google Photos albums.</strong><br>
  Desktop Studio and CLI for Windows x64. Headless CLI for Linux x86_64.
</p>

<p align="center">
  <a href="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="#build"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb"></a>
  <a href="#headless-linux-x86_64"><img alt="Linux x86_64 CLI" src="https://img.shields.io/badge/Linux-x86__64_CLI-166534"></a>
  <a href="Cargo.toml"><img alt="Rust edition 2024" src="https://img.shields.io/badge/Rust-2024-b94723?logo=rust&amp;logoColor=white"></a>
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> &nbsp;·&nbsp;
  <a href="#desktop-studio">Windows Studio</a> &nbsp;·&nbsp;
  <a href="#command-line">Windows CLI</a> &nbsp;·&nbsp;
  <a href="#headless-linux-x86_64">Linux CLI</a> &nbsp;·&nbsp;
  <a href="#manage-albums">Albums</a> &nbsp;·&nbsp;
  <a href="docs/README.md">Docs</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <img src="docs/assets/studio-light.png" width="100%" alt="Desktop Studio dashboard showing upload activity, pending photos, and a breakdown of photos by status">
</picture>
<p align="center">
  <sub>Windows Desktop Studio with sample data · <a href="docs/assets/studio-light.png">Light</a> / <a href="docs/assets/studio-dark.png">Dark</a></sub>
</p>

> [!IMPORTANT]
> Weibo2GPhotos is an independent project. It uses unofficial Weibo and
> Google Photos interfaces that can change without notice. Use only accounts
> and media you have permission to access and copy. Review the
> [account and library precautions](SECURITY.md#protect-your-account-and-library)
> before connecting your accounts.

## What it does

Choose which Weibo accounts feed each Google Photos album. An event organizer
and a venue, for example, can both feed an album for the event. If the accounts
post different versions of a photo, Weibo2GPhotos can
[compare the copies](docs/design/screening-and-deduplication.md#visual-deduplication-via-phash),
favoring Live Photos and higher resolutions.

| Task | How it works |
| :--- | :--- |
| Filter photos | [YuNet](docs/design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection) checks for clear faces, not a person's identity. Review the [screening filters for each album](docs/design/configuration-and-profiles.md#per-album-profiles). |
| Find the source | [Captions](docs/design/metadata-and-covers.md#captions-and-favorites) can include the post text and a link back to Weibo. |
| Play Live Photos | The [still and its clip](docs/design/media-formats.md#live-photo-muxing) play as one item. |
| Resume a sync | A [local queue](docs/design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue) tracks pending photos across runs. Review retries in **Issues**. |
| Organize albums | Choose a [cover](docs/design/metadata-and-covers.md#the-cover-review), mark favorites by score, or split [large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums). |

## Get started

Choose a setup for your platform:

- **Windows x64:** [Build](#build) Studio and the CLI, add an album in
  Studio or PowerShell, then [preview the sync](#preview-one-album).
- **Linux x86_64:** Follow [the headless CLI setup](#headless-linux-x86_64)
  to install the CLI, then create an album and preview it from your shell.

The Build, Configure and first-album examples below are for Windows.

Before a live sync, preview one album and review [what sync changes](#run).
A preview leaves Google Photos unchanged but can save discovery progress
and pending photos locally. Cover selection and Search & Trash are separate
workflows, not prerequisites for syncing.

### Build

You'll need Windows x64, Git, the Rust MSVC toolchain (`x86_64-pc-windows-msvc`),
Visual Studio Build Tools for C++ and the Windows SDK.

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
Set-Location Weibo2GPhotos
cargo build --release --locked
```

The build puts `weibo2gphotos-studio.exe` and `weibo2gphotos.exe` in `target\release`.
Run the remaining PowerShell commands from the repository root.

### Configure

Create `config.toml` once if you want to customize global defaults. This command preserves existing settings.

```powershell
if (-not (Test-Path config.toml)) {
  Copy-Item config.example.toml config.toml
}
```

- **Credentials (OS keyring)** — Store credentials in **Settings** → **Connections** inside Desktop Studio (or via `weibo2gphotos auth set`), backed by Windows Credential Manager.
- **Weibo** — Leave `WEIBO_COOKIE` unset for public posts and account search (automatic Visitor mode). [Live Feed Watch](docs/design/discovery-and-queue.md#two-phase-live-feed-watch), `weibo-follow` and restricted posts require a personal session.
- **Personal session** — Expiry after about 7 days has been reported, but a fixed lifetime is unconfirmed. The app saves eligible updates from Weibo to the keyring automatically.
- **Google Photos** — You can preview a sync without `GP_AUTH_DATA`. Before uploading, [configure Google Photos](docs/user-guide.md#check-your-settings) in **Settings** → **Connections** or via `weibo2gphotos auth set gp-auth`.
- **Global settings** — Review [the defaults](config.example.toml) in `config.toml`. Album assignments live in the [state database](#state-database).

If Weibo asks you to sign in again, [replace the cookie](docs/user-guide.md#weibo-asks-me-to-sign-in-again).

### Create your first album

Choose a title and the Weibo accounts you want to copy. One album can have
several source accounts, but each Weibo account ID (UID) can belong to only one
configured album. Without a saved destination, live sync can
[reuse a Google Photos album with the same title](docs/design/uploading-and-albums.md#album-membership-and-creation)
and try to set it to newest-first. If several existing albums share the title,
make the intended title unique before syncing. For a separate destination,
pick a title that is not already in your library.

#### Open Desktop Studio

```powershell
.\target\release\weibo2gphotos-studio.exe
```

1. Open **Albums** → **+ New** and enter an album name.
2. In **Weibo UID Finder**, search by name or numeric UID. Check the account and select **+ Add UID**.
3. Review the chosen accounts and select **Create Album**. [Account order](docs/design/configuration-and-profiles.md#album-identity)
   breaks ties between copies of similar quality; list a preferred source first only if you have one.

<details>
<summary>PowerShell alternative</summary>

Search by Weibo name or pinyin. The first column shows the UID.

```powershell
$w2g = '.\target\release\weibo2gphotos.exe'
& $w2g find-uid "Account Name"
```

Replace the sample album title and UIDs with your choices. Using an existing
local title with `album set` replaces its UID list.

```powershell
& $w2g album set --name "Event Archive" `
    --uids "123456,789012"
& $w2g album list --limit 30
```

</details>

### Preview one album

In PowerShell, replace `Event Archive` with the name you saved in Studio or the CLI.

```powershell
$w2g = '.\target\release\weibo2gphotos.exe'
& $w2g sync --dry-run --wall-pages 1 `
    --album "Event Archive"
```

The preview contacts Weibo and reads up to one image-wall page per account.
**Keep `--dry-run` to leave Google Photos unchanged.** The preview still saves
discovery progress and [pending photos](docs/design/storage-and-run-safety.md#the-queue)
in `state.sqlite3`. A later live sync can upload them. In the preview summary,
`uploaded` counts photos that would be uploaded.

## Run

> [!IMPORTANT]
> A live sync is not a byte-for-byte backup. It uses
> [Weibo post time for uploaded JPEGs](docs/design/media-formats.md#exif-timestamps-and-the-display-time-zone)
> and can move an older copy to Google Photos Trash after uploading
> a [better copy](docs/design/screening-and-deduplication.md#quality-first-replacement).
> [Preview one album](#preview-one-album) first.

### Desktop Studio

1. [Open Studio](#open-desktop-studio) and check **Settings** → **Connections**. Look for **Visitor** or **Configured** for Weibo and **Configured** for Google Photos. [Check your settings](docs/user-guide.md#check-your-settings) explains each status.
2. Select **Sync Now** to sync **all configured albums**. To limit new uploads to one album, use the [command line](#command-line).
3. Follow progress in **Dashboard**, inspect photos in **Photos** and review retries in **Issues**.

In **Settings** → **Schedule & startup**, enable [Scheduled Sync](docs/design/operations.md#built-in-scheduler-and-windows-startup),
choose a time or interval and select **Save Schedule**. Leave Studio running in the tray.

> [!WARNING]
> **Scheduled Search & Trash** also [moves archived photos to Trash](docs/design/operations.md#scheduled-jobs)
> if the local database marks them as uploaded, even in albums excluded from search.

Press <kbd>Ctrl</kbd> + <kbd>K</kbd> to find an album or command. See [keyboard shortcuts](docs/design/desktop-studio-ui.md#shell-layout-and-shortcuts) for more.

<details>
<summary>Launch in the system tray</summary>

The launcher opens Studio or focuses the existing window. You can close PowerShell
after launch. To start minimized, run the following command.

```powershell
.\target\release\weibo2gphotos-studio.exe `
    --minimized
```

Use the launcher for shortcuts and [Windows startup](docs/design/operations.md#windows-startup).

</details>

### Command line

[Preview the album](#preview-one-album) first. `--album` limits discovery, new uploads,
and [startup repairs](docs/design/uploading-and-albums.md#post-batch-background-work)
to the selected albums. Startup captions, favorites, and older duplicate-to-Trash
retries also respect selected accounts and skip library items tracked outside
that scope. A full live sync can retry pending work across all albums.

```powershell
$w2g = '.\target\release\weibo2gphotos.exe'
& $w2g sync --album "Album Name"
```

Use the same PowerShell session for the commands below. Background sync
[starts Studio minimized](docs/design/operations.md#cli-ipc-control) if needed.
An existing Studio instance keeps its own database and settings. To use different
paths, run `sync` in the foreground.

| Action | PowerShell |
| :--- | :--- |
| Sync all albums in this terminal | `& $w2g sync` |
| Sync all albums in Studio | `& $w2g sync --background` |
| Inspect Studio, locks and runs | `& $w2g status --json` |
| Request a graceful stop in Studio | `& $w2g stop` |
| Shut down Studio gracefully | `& $w2g quit` |

If no sync is running, `stop` targets the most recent active maintenance job.

Use `--toon` for compact [TOON](https://toonformat.dev/) reports in AI prompts,
especially for lists such as `& $w2g photo list --toon`. Use `--json` for
scripts that parse JSON. Both flags return the same report fields and exit
codes. Choose one or omit both for the default output. The `app` launcher
accepts neither flag.
See [CLI definitions](crates/weibo2gphotos/src/cli/mod.rs) for flags or run a command with `--help`.

<details>
<summary>All commands and profile search</summary>

The executable `target\release\weibo2gphotos.exe` runs all subcommands directly (`app`, `album`, `auth`, `photo`, `sync`, `watch`, `schedule`, `startup`, `dashboard`, `issues`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

To search a profile's own posts in Visitor mode, use `find-uid --uid <uid> --search-posts <kw,...>`.
Use `--post-limit` to cap the number of posts scanned.

</details>

## Choose a photo screening mode

In the app home's `config.toml`, add `mode` to the existing
`[screening]` section, or create the section if it is missing:

```toml
[screening]
mode = "all_photos"
```

`all_photos` skips face and aspect-ratio screening and does not load YuNet or
automatically favorite photos. `portrait` retains the existing screening
rules. Omitting `mode` also retains portrait behavior; a copy of
[`config.example.toml`](config.example.toml) explicitly selects `all_photos`.

This applies to CLI, Studio, scheduled and Watch-triggered sync. It does not
enable GIFs or standalone video, turn off deduplication or Trash behavior, or
preserve original bytes. Old screening results stay in the database. To review
old exclusions, use `photo requeue --dry-run` with a specific status and album
before requeuing.

## Headless Linux (x86_64)

The CLI runs without a display server. Ubuntu 24.04 x86_64 is the CI-tested
target for the prebuilt archive. Other distributions and ARM64 are not
covered by that check. Desktop Studio, its tray/startup integration, and
`sync --background` remain Windows-only.

### Install or build the Linux CLI

Download the Linux x86_64 archive and SHA-256 checksum from
[GitHub Releases](https://github.com/danhuupham/Weibo2GPhotos/releases) if
available. To try a build from CI, sign in to GitHub, open a successful
[`main` CI run](https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml?query=branch%3Amain),
and download and unzip the `weibo2gphotos-linux-x86_64` artifact. CI artifacts
expire after 14 days. From the directory containing the tarball and checksum:

```bash
sha256sum -c weibo2gphotos-linux-x86_64.tar.gz.sha256 &&
  tar -xzf weibo2gphotos-linux-x86_64.tar.gz
w2g="$PWD/weibo2gphotos-linux-x86_64/weibo2gphotos"
```

Alternatively, install Git, `build-essential`, `pkg-config` and `libssl-dev`
on Debian or Ubuntu, plus the stable Rust toolchain, and build from source:

```bash
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --release --locked -p weibo2gphotos --bin weibo2gphotos
w2g="$PWD/target/release/weibo2gphotos"
```

Keep the database, configuration and logs in a writable directory that persists
between runs. Do not share one state directory between active Windows and Linux
processes. Commands such as help and local auth status do not load face screening.

```bash
export W2G_HOME="$HOME/.local/share/weibo2gphotos"
mkdir -p -- "$W2G_HOME"
"$w2g" --help
"$w2g" auth status
```

### Set up Linux sync

[Portrait mode](#choose-a-photo-screening-mode) requires ONNX Runtime 1.31 CPU
and the pinned YuNet model, including dry runs and syncs triggered by the
scheduler or watcher. `all_photos` requires neither. The Linux binary does
not bundle either dependency. In portrait mode, set `ORT_DYLIB_PATH` to the
absolute path to the shared library. With Python and pip installed, for example:

```bash
python3 -m pip install --no-deps --target "$HOME/.local/share/w2g-ort" onnxruntime==1.31.0
export ORT_DYLIB_PATH="$HOME/.local/share/w2g-ort/onnxruntime/capi/libonnxruntime.so.1.31.0"
```

The app downloads and verifies the pinned YuNet model on first use if it is
missing. If the host cannot reach the model source, put a copy that matches
the [pinned SHA-256](crates/w2g-media/src/yunet.rs) in the
[`models/` path under the app home](crates/w2g-core/src/paths.rs) before running
a sync.

For authenticated sync, mount already-authorized credentials as owner-only
regular files (mode `0400` or `0600`) named `GP_AUTH_DATA` and, optionally,
`WEIBO_COOKIE` in a private directory outside the checkout. Set
`W2G_CREDENTIALS_DIR` to its path or use systemd's `CREDENTIALS_DIRECTORY`.
The CLI reads these files without writing back. Check readiness with
`weibo2gphotos auth status`; rotate or remove the files through the service
that mounted them, not through `auth set` or `auth clear`. Never put the files
in the repository or the app configuration.

Create an album with your Weibo UID, then preview it without uploading:

```bash
"$w2g" album set --name "Album Name" --uids 123456
"$w2g" sync --dry-run --wall-pages 1 --album "Album Name"
```

Run live sync in the foreground or under a service manager. Stop it with
Ctrl+C or SIGTERM. For recurring jobs, use [the schedule CLI](#configure-schedules-and-windows-startup-from-the-cli).
Give the service the same app home and runtime environment as your shell.

### Use Studio workflows from the CLI

```bash
weibo2gphotos dashboard --hours 24 --json
weibo2gphotos issues --json
weibo2gphotos album cover-candidates --album "My album" --json
weibo2gphotos photo preview --uid 1000000001 --pid PHOTO_ID --file preview.jpg --json
weibo2gphotos watch check --json
weibo2gphotos watch run --apply --json
```

`watch check` reads the chronological Weibo feed without enqueuing, uploading,
or advancing its saved watermark. If the report says `seeded_only` or did not
reach the watermark, it is not a complete survey of unseen posts. It needs a
personal Weibo cookie and at least one configured account.

`watch run --apply` is a foreground service: it detects posts and can upload
them to Google Photos. It needs both credentials, uses the configured watch
interval unless `--interval-minutes` is given, and does not change your
configuration or start scheduled cleanup. Its JSON output is one object per
line. The watcher pauses on invalid settings until the configuration is fixed.
Stop it with Ctrl+C or SIGTERM. Do not launch it alongside Studio for the
same database.

`dashboard`, `issues`, and `album cover-candidates` read local SQLite state.
The shortlist returns ranked photo IDs for each album target, not credentials.
`photo preview` fetches one image from the Weibo CDN and never overwrites an
existing file. Use `photo set-cover` to record a choice, then `set-covers` to
apply it through Google Photos.

### Configure schedules and Windows startup from the CLI

```bash
weibo2gphotos schedule show --json
weibo2gphotos schedule set --sync on --sync-at 08:00,18:30 --dry-run --json
weibo2gphotos schedule set --sync on --sync-at 08:00,18:30 --json
weibo2gphotos schedule run --apply --json
weibo2gphotos startup status --json
```

Only the selected settings change; surrounding TOML comments are kept.
Enabling Sync or Search & Trash requires at least one fixed time or a nonzero
hourly interval, even in a dry run. If a saved schedule has neither, add a time
or turn it off with `schedule set --sync off` or `schedule set --trash off`.
Use an empty `--sync-at` or `--trash-at` to clear fixed times, and use `0`
to turn off an hourly interval. Times use the host's local time zone. On a cloud host, set the process time zone if
it should not use the host default. The next-run values from `schedule show`
are estimates for a fresh scheduler, not the state of an already-running one.

Run `schedule run --apply` in the foreground under your service manager.
`--allow-maintenance` only enables the separate Search & Trash and album
repair jobs. A [normal sync](#command-line) can retry moving older duplicates
to Trash **across all albums** even when that flag is omitted. The startup report
shows these separately (`allow_maintenance` and
`sync_may_retry_duplicate_trash_across_albums` in JSON and TOON).
Add `--with-watch` to run configured Live Feed Watch in the same process.
Do not run the scheduler, standalone watcher, and Studio simultaneously
against the same database.
The scheduler and standalone watcher report each failed background job in the
log and on the terminal (a `job_failed` record for JSON or TOON), without
printing raw job errors. A failed job does not stop the service.
With an initialized database, `status` shows the active foreground service and
its PID; structured output uses `foreground_service`. The `stop` command
controls Studio jobs only. For a graceful foreground stop, use Ctrl+C in its
terminal, SIGTERM on Linux, or stop it through your service manager.

On Windows, `startup enable` opens Studio minimized at login, and
`startup disable` removes the registration. Use `--home` to select its state
directory. This does not install a service on Linux.

## Manage albums

In Studio, use **Albums** to edit accounts and choose covers. Use **Photos** to
filter by status, inspect the source post or set an uploaded photo as the cover.

- [Inspect albums and preview changes](docs/user-guide.md#inspect-albums-and-photos)
- [Rename an album or remove items](docs/user-guide.md#apply-album-changes)
- [Troubleshoot your first sync](docs/user-guide.md#troubleshooting)

## State database

> [!WARNING]
> Keep a backup of `state.sqlite3`. Removing or archiving it loses the local upload
> history and album IDs. The photos remain in Google Photos, so a fresh sync can upload duplicates.

Studio and the CLI share `state.sqlite3`. It holds album assignments, upload history,
pending work and cover choices. Read [storage and run safety](docs/design/storage-and-run-safety.md#the-state-database)
before changing local state.

## Development

Use synthetic data for development and keep live accounts out of CI.
See the [Rust workspace architecture](docs/design/architecture.md) and [codebase map](docs/CODEBASE_MAP.md) to find the relevant source and tests.

### Run checks

Enable [Git hooks](CONTRIBUTING.md#development-tools) once per trusted checkout.

```powershell
git config core.hooksPath .githooks
```

Run `cargo check-docs` for Markdown or `cargo gate --fast` while developing.
Before pushing, run `cargo gate`.
See [development tools](CONTRIBUTING.md#development-tools) and the [quality gate](docs/design/architecture.md#quality-gate).

## Documentation

[User guide](docs/user-guide.md) · [Troubleshooting](docs/user-guide.md#troubleshooting) · [Design decisions](docs/README.md#design-decisions) · [Reference](docs/README.md#reference) · [For agents](docs/README.md#for-agents)

## Contributing and security

See [Contributing](CONTRIBUTING.md) for offline tests and pull requests.
See the [Code of Conduct](CODE_OF_CONDUCT.md) and [accessibility statement](ACCESSIBILITY.md).
[Report vulnerabilities privately](SECURITY.md). Never share account credentials,
session cookies, unredacted logs or your database in an issue.

## License

Weibo2GPhotos is available under the [MIT License](LICENSE).
See [third-party notices](THIRD_PARTY_NOTICES.md) for the IBM Plex fonts and YuNet model.
