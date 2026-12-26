<h1 align="center">
  <img src="crates/weibo2gphotos/assets/w2g_logo.png" width="88" height="88" alt=""><br>
  Weibo2GPhotos
</h1>

<p align="center">
  <strong>Sync photos and Live Photos from Weibo to Google Photos albums.</strong><br>
  Desktop Studio and CLI for Windows x64. Linux x86_64 CLI and an optional native Studio build.
</p>

<p align="center">
  <a href="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="#build"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb"></a>
  <a href="#headless-linux-x86_64"><img alt="Linux x86_64 CLI" src="https://img.shields.io/badge/Linux-x86__64_CLI-166534"></a>
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> &nbsp;·&nbsp;
  <a href="#desktop-studio">Desktop Studio</a> &nbsp;·&nbsp;
  <a href="#command-line">Windows CLI</a> &nbsp;·&nbsp;
  <a href="#headless-linux-x86_64">Linux CLI</a> &nbsp;·&nbsp;
  <a href="#build-linux-studio">Linux Studio</a> &nbsp;·&nbsp;
  <a href="#manage-albums">Albums</a> &nbsp;·&nbsp;
  <a href="docs/README.md">Docs</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <img src="docs/assets/studio-light.png" width="100%" alt="Desktop Studio dashboard showing upload activity, pending photos, and a breakdown of photos by status">
</picture>
<p align="center">
  <sub>GPUI Studio on Windows with sample data · <a href="docs/assets/studio-light.png">Light</a> / <a href="docs/assets/studio-dark.png">Dark</a></sub>
</p>

> [!IMPORTANT]
> Weibo2GPhotos is an independent project. It uses unofficial Weibo and Google
> Photos interfaces that can change without notice. Use only accounts and media
> you have permission to access and copy. Review the
> [account and library precautions](SECURITY.md#protect-your-account-and-library)
> before connecting your accounts.

## What it does

Fill one Google Photos album from several Weibo accounts, such as an event
organizer and a venue. When they post copies of the same photo, the app can
[compare them](docs/design/screening-and-deduplication.md#visual-deduplication-via-phash)
and favor Live Photos or higher resolution.

- Import supported photos without face or aspect-ratio filtering, or use
  [screening](docs/design/configuration-and-profiles.md#per-album-profiles)
  to select photos with clear faces. It does not identify people.
- Keep [Live Photos](docs/design/media-formats.md#live-photo-muxing) together
  and optionally add
  [captions with links to Weibo](docs/design/metadata-and-covers.md#captions-and-favorites).
- [Resume pending uploads](docs/design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue)
  across runs and review retries in **Issues**.
- Choose [covers](docs/design/metadata-and-covers.md#the-cover-review), mark
  favorites by score, or split
  [large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums).

## Get started

Choose a setup for your platform:

- **Windows x64:** [Build](#build) Studio and the CLI. The setup examples
  below use PowerShell.
- **Linux x86_64:**
  [Install and configure the headless CLI](#headless-linux-x86_64) or
  [build Desktop Studio](#build-linux-studio) for a graphical session.

For a first import, choose [screening](#choose-a-photo-screening-mode) and
[metadata](#choose-a-photo-metadata-mode),
[save the Weibo sources](#create-your-first-album),
[bind a Google Photos destination](#bind-a-google-photos-destination), and
[preview one album](#preview-one-album). Covers and cleanup are optional.

### Keep your existing curation setup

Keep your `config.toml` and [state database](#state-database). Existing titles,
source order and valid Google Photos IDs are retained. Leave the mode keys
unset, or choose `portrait` screening and `curate` metadata explicitly, to keep
the existing curation behavior. Nothing requires changing how you name albums.

One safety default changes: ordinary sync will not move displaced duplicates
to Trash without an explicit setting. Older queued moves stay pending.

Set each
[search query and its album scope](docs/design/configuration-and-profiles.md#trash-targets-and-scoping)
in `[search_trash.keywords]`. Run `weibo2gphotos schedule show` to verify the
[cleanup mode and scope](docs/design/operations.md#scheduled-jobs).

### Build

You'll need Windows x64, Git, the Rust MSVC toolchain
(`x86_64-pc-windows-msvc`), Visual Studio Build Tools for C++ and the Windows
SDK.

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
Set-Location Weibo2GPhotos
cargo build --release --locked
```

The build puts `weibo2gphotos-studio.exe` and `weibo2gphotos.exe` in
`target/release`. Run the remaining PowerShell commands from the repository
root.

### Configure

For a new library, the [example config](config.example.toml) selects
`all_photos` and `preserve`. Keep an existing app home's config and database
in place; review and edit the config rather than replacing it.

```powershell
if (-not (Test-Path config.toml) -and -not (Test-Path state.sqlite3)) {
  Copy-Item config.example.toml config.toml
}
```

On Windows, save credentials in **Settings** → **Accounts** or with
`weibo2gphotos auth`. Both use Windows Credential Manager.

- **Weibo:** Leave `WEIBO_COOKIE` unset for public posts and account search in
  Visitor mode.
  [Live Feed Watch](docs/design/discovery-and-queue.md#two-phase-live-feed-watch),
  `weibo-follow` and restricted posts need a personal session: choose **Sign in
  with QR…** in Studio, run `weibo2gphotos auth qr-login`, or paste a browser
  cookie. If Weibo rejects the session,
  [sign in again](docs/user-guide.md#weibo-asks-me-to-sign-in-again).
- **Google Photos:** A screening preview does not need `GP_AUTH_DATA`. To
  inspect or bind a destination and upload, choose **Connect Google Photos…**
  in Studio **Settings** → **Accounts** (or run
  `weibo2gphotos auth google-login`) for an unofficial Embedded Setup
  compatibility flow that produces the same mobile `GP_AUTH_DATA` payload as
  manual setup (not a registered Google OAuth app grant), or paste
  `GP_AUTH_DATA` manually via Studio or `weibo2gphotos auth set gp-auth`. See
  [configure Google Photos](docs/user-guide.md#check-your-settings).

### Create your first album

Choose a local title and the Weibo accounts you want to copy. One local album
can have several source accounts, but each account ID (UID) can belong to only
one configured album. Saving sources in Studio or with `album set` does not
choose a Google Photos destination.

#### Open Desktop Studio

```powershell
./target/release/weibo2gphotos-studio.exe
```

1. Open **Albums** → **+ New** and enter an album name.
2. In **Weibo UID Finder**, search by name or numeric UID. Check the account and
   select **+ Add UID**.
3. Review the chosen accounts and select **Create Album**.
   [Account order](docs/design/configuration-and-profiles.md#album-identity)
   breaks ties between copies of similar quality; list a preferred source first
   only if you have one.

<details>
<summary>PowerShell alternative</summary>

Search by Weibo name or pinyin. The first column shows the UID.

```powershell
$w2g = './target/release/weibo2gphotos.exe'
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

Vietnamese titles keep their accents. For example, use `Ảnh sự kiện` in place of
`Event Archive`. Search `anh su kien` in Studio's **Albums** view or run
`weibo2gphotos album list --filter "anh su kien"` to find it without typing the
accents. Use the exact saved title when changing a specific album.
**Sino-Vietnamese Lookup** (Hán–Việt) and the optional `--han` field can help
when you want to look up or record Chinese names. If you use an AI agent, see
[setting up an album with an agent](docs/user-guide.md#set-up-an-album-with-an-agent).

### Bind a Google Photos destination

For a saved profile without a primary destination, open **Albums** → **Profile**
in Studio. Paste the ID of an existing Google Photos album, choose **Review
destination…**, check the ID and title, then confirm. Studio checks access
online before saving the link locally. Use the CLI below to find an ID, create
an album or replace an existing binding.

Keep the same app home and album name for the following steps. In PowerShell,
`$w2g` points to `weibo2gphotos.exe`; on Linux, use `"$w2g"` in place of
`& $w2g`.

1. Inspect the saved binding and exact-title candidates in Google Photos
   without changing them:

   ```powershell
   $w2g = './target/release/weibo2gphotos.exe'
   & $w2g album bind --name "Event Archive" --json
   ```

   To verify a saved ID without saving anything, pass that ID with `--id`
   and omit `--apply`.

2. Choose **one** action. To use an existing album, replace the placeholder
   with its exact ID. Run the command without `--apply` first to check that
   the ID is readable. Add `--apply` to save the binding:

   ```powershell
   & $w2g album bind --name "Event Archive" --id "GOOGLE_ALBUM_ID" --apply
   ```

   To create and bind a new empty Google Photos album instead:

   ```powershell
   & $w2g album bind --name "Event Archive" --create --apply
   ```

   Creation uses the local title and refuses an existing exact-title match.
   After saving the new ID, the command sets **Newest first**. If sorting fails,
   the binding stays saved. Preview the
   [sort retry](docs/design/metadata-and-covers.md#album-sort-order) with
   `set-sort-order --album "Event Archive" --dry-run`. Check every target before
   removing `--dry-run` because the command includes all year shards. Binding an
   existing ID preserves its order. An existing remote album can have a
   different title if you know its exact ID. Keep any valid saved ID; changing
   it requires `--replace` and an explicit choice of where future uploads should
   go. A successful read check does not grant write access.

### Preview one album

In Studio, select the saved profile under **Albums** and choose **Preview
sync…**. Check the saved sources and destination, then confirm. Studio reads the
first Weibo wall page per saved source. It counts untracked photo IDs, IDs
tracked for this or another source, and entries without a photo ID. It does not
screen photos, save pending items, or contact Google Photos. The Weibo session
can refresh as usual.

To test screening in the CLI instead, replace `Event Archive` with the saved
album name in this PowerShell example.

```powershell
$w2g = './target/release/weibo2gphotos.exe'
& $w2g sync --dry-run --wall-pages 1 `
    --album "Event Archive"
```

The CLI dry run contacts Weibo, reads up to one image-wall page per account and
checks which photos pass the selected screening mode. It does not check Google
Photos write access or change the remote library. It can save discovery progress
and [pending photos](docs/design/storage-and-run-safety.md#the-queue) in
`state.sqlite3`. A later live sync can upload those photos. In the preview
summary, `uploaded` counts photos that would be uploaded.

## Run

> [!IMPORTANT]
> A live sync is not a byte-for-byte backup, even in
> [metadata preserve mode](#choose-a-photo-metadata-mode). Review
> [one album](#preview-one-album) before uploading. Sync moves displaced copies
> to Trash only when `[safety].trash_displaced_duplicates` is enabled. Separate
> [cleanup operations](docs/design/configuration-and-profiles.md#search-based-trash)
> can also move items to Trash.

### Desktop Studio

1. Open Studio on [Windows](#open-desktop-studio) or
   [Linux](#build-linux-studio) and check **Settings** → **Accounts**. Look
   for **Visitor** or **Configured** for Weibo and **Configured** for Google
   Photos. [Check your settings](docs/user-guide.md#check-your-settings)
   explains each status.
2. Use the [one-album preview](#preview-one-album) before your first upload.
   Select **Sync all albums** in the Studio toolbar, or **Sync Album** in
   **Albums** to sync only the selected saved album.
3. Press **Ctrl+J** for **Activity**, inspect photos in **Photos** and review
   retries in **Issues**.

In **Settings**, preview English or Vietnamese under **Language**. Choose a
theme, a font and a text size under **Appearance & accessibility**.
[Customize Studio](docs/user-guide.md#customize-studio) explains how to save or
share your choices.

In **Settings** → **Sync & schedules**, enable
[Scheduled Sync](docs/design/operations.md#built-in-scheduler-and-windows-startup),
choose a time or interval and select **Save Schedule**. Keep Studio running for
its schedules and Watch. On Windows, configure login startup and close-to-tray
in **Settings** → **General**. On Linux, closing its window exits Studio.

> [!WARNING]
> Scheduled cleanup defaults to Search & Trash only. Searching all tracked
> albums or sweeping Archive requires separate explicit permission. Review
> [the schedule rules](docs/design/operations.md#scheduled-jobs) before enabling
> it.

Press <kbd>Ctrl</kbd> + <kbd>K</kbd> to find an album or command. See
[keyboard shortcuts](docs/design/desktop-studio-ui.md#shell-layout-and-shortcuts)
for more.

<details>
<summary>Launch in the Windows system tray</summary>

The launcher opens Studio or focuses the existing window. You can close
PowerShell after launch. To start minimized, run the following command.

```powershell
./target/release/weibo2gphotos-studio.exe `
    --minimized
```

Use the launcher for shortcuts and
[Windows startup](docs/design/operations.md#windows-startup).

</details>

### Command line

[Bind the destination](#bind-a-google-photos-destination) and
[preview the album](#preview-one-album) first. During live sync, the app checks
a saved destination when that album first has uploads and reuses the result for
the run. A missing or unreadable binding blocks that album; sync does not
silently pick another ID by title.

`--album` limits discovery, new uploads, and
[startup repairs](docs/design/uploading-and-albums.md#post-batch-background-work)
to the selected albums. Startup maintenance also respects selected accounts and
skips items tracked outside that scope. Displaced-copy cleanup defaults to off
even in older configs that omit the key. Enable it only to permit eligible new
moves and retained retries in the selected scope.

```powershell
$w2g = './target/release/weibo2gphotos.exe'
& $w2g sync --album "Album Name"
```

Use the same PowerShell session for the commands below. Background sync
[starts Studio minimized](docs/design/operations.md#cli-ipc-control) if needed.
An existing Studio instance keeps its own database and settings. To use
different paths, run `sync` in the foreground.

| Action | PowerShell |
| :--- | :--- |
| Sync all albums in this terminal | `& $w2g sync` |
| Sync all albums in Studio | `& $w2g sync --background` |
| Inspect Studio, locks and runs | `& $w2g status --json` |
| Request a graceful stop in Studio | `& $w2g stop` |
| Shut down Studio gracefully | `& $w2g quit` |

If no sync is running, `stop` targets the most recent active maintenance job.

Use `--toon` for compact [TOON](https://toonformat.dev/) reports or `--json` for
scripts that parse JSON. See
[CLI help and output](docs/user-guide.md#inspect-albums-and-photos) or run a
command with `--help`.

<details>
<summary>All commands and profile search</summary>

The executable `target/release/weibo2gphotos.exe` runs all subcommands directly (`app`, `album`, `auth`, `photo`, `sync`, `watch`, `schedule`, `startup`, `dashboard`, `issues`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

To search a profile's own posts in Visitor mode, use
`find-uid --uid <uid> --search-posts <kw,...>`. Use `--post-limit` to cap the
number of posts scanned.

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

## Choose a photo metadata mode

The example config selects `[metadata].mode = "preserve"`. It leaves camera
timestamps in the source JPEG, does not automatically add Google Photos
captions or favorites, and keeps post information in the local state. The
upload still carries Weibo post time as a fallback when Google Photos has no
camera time to display.

Missing `mode` retains the previous behavior, `"curate"`: normalize the JPEG
time to the post, add descriptions and qualifying favorites, and retry pending
metadata edits on tracked items. Switching modes does not revisit old uploads
or consume pending caption/favorite work while in preserve mode. It does not
disable Motion Photo muxing, deduplication or other library policies and is
not a byte-for-byte archival guarantee. A scoped curate run leaves new caption
and favorite edits pending, as does an item whose album destination cannot be
verified. A later curate run can apply them; a later scoped run checks that
every tracked owner of each item is in scope.

## Headless Linux (x86_64)

The CLI runs without a display server. Ubuntu 24.04 x86_64 is the CI-tested
target for the prebuilt archive. Other distributions and ARM64 are not
covered by that check. The archive does not contain Studio. Windows tray,
login startup and `sync --background` are not available on Linux.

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
ort_setup="$PWD/weibo2gphotos-linux-x86_64/support/install-linux-ort.py"
```

Alternatively, install Git, `build-essential`, `pkg-config` and `libssl-dev`
on Debian or Ubuntu, plus the stable Rust toolchain, and build from source:

```bash
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --release --locked -p weibo2gphotos --bin weibo2gphotos
w2g="$PWD/target/release/weibo2gphotos"
ort_setup="$PWD/.github/requirements/install-linux-ort.py"
```

Keep the database, configuration and logs in a writable directory that persists
between runs. Do not share one state directory between active Windows and Linux
processes. Commands such as help and local auth status do not load face
screening. For a new library, run the block below from the source checkout or
the directory where you extracted the archive. If you already have a library,
use its app home and leave its config in place.

```bash
export W2G_HOME="$HOME/.local/share/weibo2gphotos"
mkdir -p -- "$W2G_HOME"
if [ ! -e "$W2G_HOME/config.toml" ] && [ ! -e "$W2G_HOME/state.sqlite3" ]; then
  example="$(dirname -- "$w2g")/config.example.toml"
  [ -f "$example" ] || example="./config.example.toml"
  cp -- "$example" "$W2G_HOME/config.toml"
fi
"$w2g" --help
"$w2g" auth status
```

### Set up Linux sync

[Portrait mode](#choose-a-photo-screening-mode) requires ONNX Runtime 1.31 CPU
and the pinned YuNet model, including dry runs and syncs triggered by the
scheduler or watcher. `all_photos` requires neither. The Linux binary does
not bundle either dependency. In portrait mode, set `ORT_DYLIB_PATH` to the
absolute path to the shared library. On Ubuntu 24.04 x86_64 with CPython 3.12
and pip, install once into a new or empty directory. The helper verifies the
wheel against the shipped requirements file, then prints the absolute path.
Keep that path for later sessions; they do not need to reinstall the wheel.

```bash
ORT_DYLIB_PATH=$(python3 "$ort_setup" "$HOME/.local/share/w2g-ort") && export ORT_DYLIB_PATH
```

The app downloads and verifies the pinned YuNet model on first use if it is
missing. If the host cannot reach the model source, put a copy that matches
the [pinned SHA-256](crates/w2g-media/src/yunet.rs) in the
[`models/` path under the app home](crates/w2g-core/src/paths.rs) before running
a sync.

For authenticated sync, mount already-authorized credentials as owner-only
regular files (mode `0400` or `0600`) named `GP_AUTH_DATA` and, optionally,
`WEIBO_COOKIE` in a private directory outside the checkout. Set
`W2G_CREDENTIALS_DIR` to its path or use systemd's `CREDENTIALS_DIRECTORY`. The
CLI reads these files without writing back. Check readiness with
`"$w2g" auth status`; rotate or remove the files through the service that
mounted them, not through `auth set`, `auth qr-login`, `auth google-login` or
`auth clear`. Never put
the files in the repository or the app configuration.

Choose [screening](#choose-a-photo-screening-mode) and
[metadata](#choose-a-photo-metadata-mode) in the app home's `config.toml`.
Save the source accounts, inspect the Google Photos destination, then
[explicitly bind the destination](#bind-a-google-photos-destination) before
starting a live sync:

```bash
"$w2g" album set --name "Event Archive" --uids 123456
"$w2g" album bind --name "Event Archive" --json
"$w2g" sync --dry-run --wall-pages 1 --album "Event Archive"
```

Run live sync in the foreground or under a service manager. Stop it with Ctrl+C
or SIGTERM. For recurring jobs, use
[the schedule CLI](#configure-schedules-and-windows-startup-from-the-cli). Give
the service the same app home and runtime environment as your shell.

### Build Linux Studio

Linux Studio is a separate source build with the `gpui-studio` feature. It
needs a graphical session and a working Vulkan driver. On Ubuntu 24.04
x86_64, install a stable Rust toolchain and these packages:

```bash
sudo apt-get install git build-essential pkg-config libssl-dev libfontconfig1-dev \
  libwayland-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libvulkan1 mesa-vulkan-drivers
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --locked -p weibo2gphotos --features gpui-studio
```

Use the same app home, configuration and
[read-only credential files](#set-up-linux-sync) as the Linux CLI. Set
`W2G_HOME` to the existing app home, or follow the
[new library setup](#install-or-build-the-linux-cli) with
`w2g="$PWD/target/debug/weibo2gphotos"`. Run Studio in the foreground:

```bash
./target/debug/weibo2gphotos --home "$W2G_HOME" app
```

The sibling `weibo2gphotos-studio` takes the same `--home` option without
`app`. **Settings** → **Accounts** shows mounted credential status; rotate
the files outside the app and restart. Do not run Studio, the foreground
scheduler and a standalone watcher on the same state at the same time.

From a second terminal, with the same app-home path, `status --json` (after
the database has been initialized) shows Studio state and `quit --json`
closes Studio. There is no Linux tray, `--minimized`, Windows login
startup, or `sync --background`; use the foreground CLI on headless hosts.

The [native Linux smoke](.github/scripts/smoke-linux-studio.sh) checks a
visible X11 window under Xvfb with software Vulkan, authenticated local
status, and clean shutdown. That smoke does not verify Wayland, every
Studio operation, or native Windows behavior. There is no macOS build.

### Use Studio workflows from the CLI

```bash
"$w2g" dashboard --hours 24 --json
"$w2g" issues --json
"$w2g" album cover-candidates --album "My album" --json
"$w2g" photo preview --uid 1000000001 --pid PHOTO_ID --file preview.jpg --json
"$w2g" watch check --json
"$w2g" watch run --apply --json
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
"$w2g" schedule show --json
"$w2g" schedule set --sync on --sync-at 08:00,18:30 --dry-run --json
"$w2g" schedule set --sync on --sync-at 08:00,18:30 --json
"$w2g" schedule run --apply --json
```

Only the selected settings change; surrounding TOML comments are kept. Enabling
Sync or scheduled cleanup requires at least one fixed time or a nonzero hourly
interval, even in a dry run. If a saved schedule has neither, add a time or turn
it off with `schedule set --sync off` or `schedule set --trash off`. Use an
empty `--sync-at` or `--trash-at` to clear fixed times, use `0` to turn off an
hourly interval, and use `--cleanup-mode` (`search-and-trash`,
`archive-to-trash`, or `both`) to choose which passes the cleanup clock may run.
The [scope rules](docs/design/operations.md#scheduled-jobs) still apply. Times
use the host's local time zone. On a cloud host, set the process time zone if it
should not use the host default. The next-run values from `schedule show` are
estimates for a fresh scheduler, not the state of an already-running one.

Run `schedule run --apply` in the foreground under your service manager.
`--allow-maintenance` allows the configured
[scheduled cleanup](docs/design/operations.md#scheduled-jobs) and album repair
jobs. It does not opt sync in to moving displaced duplicates to Trash; that
requires `[safety].trash_displaced_duplicates = true` and can act across all
albums on an unscoped run. The startup report shows these separately
(`allow_maintenance` and `sync_may_retry_duplicate_trash_across_albums` in JSON
and TOON). Add `--with-watch` to run configured Live Feed Watch in the same
process. Do not run the scheduler, standalone watcher, and Studio simultaneously
against the same database. The scheduler and standalone watcher report each
failed background job in the log and on the terminal (a `job_failed` record for
JSON or TOON), without printing raw job errors. A failed job does not stop the
service. With an initialized database, `status` shows the active foreground
service and its PID; structured output uses `foreground_service`. The `stop`
command controls Studio jobs only. For a graceful foreground stop, use Ctrl+C in
its terminal, SIGTERM on Linux, or stop it through your service manager.

On Windows only, inspect login startup from PowerShell:

```powershell
$w2g = './target/release/weibo2gphotos.exe'
& $w2g startup status --json
```

`startup enable` opens Studio minimized at login; `startup disable` removes the
registration. Use `--home` to select the state directory. Linux uses its own
service manager, not these commands.

## Manage albums

In Studio, use **Albums** to edit accounts and choose covers. Use **Photos** to
filter by status, inspect the source post or set an uploaded photo as the cover.

- [Inspect albums and preview changes](docs/user-guide.md#inspect-albums-and-photos)
- [Rename an album or remove items](docs/user-guide.md#apply-album-changes)
- [Troubleshoot your first sync](docs/user-guide.md#troubleshooting)

## State database

> [!WARNING]
> Back up `state.sqlite3` before opening Studio or starting a sync, including
> a dry run, with a new release. A schema upgrade is one-way. Older builds
> cannot open the upgraded file. Removing or archiving it loses the local
> upload history and album IDs. The photos remain in Google Photos, so a fresh
> sync can upload duplicates.

Studio and the CLI share `state.sqlite3`. It holds album assignments, upload
history, pending work and cover choices. Read
[storage and run safety](docs/design/storage-and-run-safety.md#the-state-database)
before changing local state. Follow the
[rollback procedure](docs/design/storage-and-run-safety.md#rollback-to-a-previous-build)
before switching back to an older release.

## Development

Use synthetic data for development and keep live accounts out of CI. Run
`cargo xtask demo normal` to explore Studio with an
[offline sample library](CONTRIBUTING.md#offline-studio-demo). Use the
[codebase map](docs/CODEBASE_MAP.md) to find source and offline tests.

### Run checks

Enable Git hooks once per trusted checkout. Check the current
`git config --get core.hooksPath` first. If no hooks path is configured:

```powershell
git config core.hooksPath .githooks
```

Keep an existing local hook wrapper that delegates to the repository's hooks;
do not replace or bypass it while developing.

Run `cargo check-docs` for Markdown or use the scoped developer checks for
the Rust package or Studio feature you are editing. `cargo gate --fast` is a
broader workspace check. Before pushing, run the full `cargo gate`. See
[development tools](CONTRIBUTING.md#development-tools) and the
[quality gate](docs/design/architecture.md#quality-gate).

## Documentation

[User guide](docs/user-guide.md) ·
[Troubleshooting](docs/user-guide.md#troubleshooting) ·
[Design decisions](docs/README.md#design-decisions) ·
[Reference](docs/README.md#reference) · [For agents](docs/README.md#for-agents)

## Contributing and security

See [Contributing](CONTRIBUTING.md) for offline tests and pull requests. See the
[Code of Conduct](CODE_OF_CONDUCT.md) and
[accessibility statement](ACCESSIBILITY.md).
[Report vulnerabilities privately](SECURITY.md). Never share account
credentials, session cookies, unredacted logs or your database in an issue.

## License

Weibo2GPhotos is available under the [MIT License](LICENSE). See
[third-party notices](THIRD_PARTY_NOTICES.md) for the IBM Plex fonts and YuNet
model.
