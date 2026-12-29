<h1 align="center">
  <img src="crates/w2g-studio-core/assets/w2g_logo.png" width="88" height="88" alt=""><br>
  Weibo2GPhotos
</h1>

<p align="center">
  <strong>Sync photos and Live Photos from Weibo to Google Photos albums.</strong><br>
  Desktop Studio and CLI for Windows x64, plus Linux x86_64 CLI and an optional native Studio build.
</p>

<p align="center">
  <a href="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml"><img alt="CI on main" src="https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="#build"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb"></a>
  <a href="docs/linux.md"><img alt="Linux x86_64 CLI" src="https://img.shields.io/badge/Linux-x86__64_CLI-166534"></a>
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> &nbsp;·&nbsp;
  <a href="#run">Run</a> &nbsp;·&nbsp;
  <a href="docs/cli-and-automation.md">CLI &amp; automation</a> &nbsp;·&nbsp;
  <a href="docs/linux.md">Linux</a> &nbsp;·&nbsp;
  <a href="docs/user-guide.md">User guide</a> &nbsp;·&nbsp;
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
> Weibo2GPhotos is an independent project using unofficial Weibo and Google
> Photos interfaces that can change without notice. Use only accounts and media
> you have permission to access and copy, and review the
> [account and library precautions](SECURITY.md#protect-your-account-and-library)
> before connecting accounts.

## What it does

- **Combine accounts and deduplicate:** Fill one Google Photos album from
  multiple Weibo accounts while
  [comparing visual duplicates](docs/design/screening-and-deduplication.md#visual-deduplication-via-phash)
  to keep Live Photos or higher-resolution copies.
- **Keep everything or screen portraits:** Import all supported photos by
  default in the example config, or switch to
  [portrait screening](docs/cli-and-automation.md#choose-a-photo-screening-mode)
  to keep clear faces without identifying people.
- **Preserve Live Photos and metadata:** Mux
  [Motion / Live Photos](docs/design/media-formats.md#live-photo-muxing)
  together and choose between
  [preserving source metadata or adding Weibo captions and favorites](docs/cli-and-automation.md#choose-a-photo-metadata-mode).
- **Resume safely and curate in Studio:** Track progress in SQLite, review
  retries in **Issues**, pick
  [album covers](docs/design/metadata-and-covers.md#the-cover-review), and
  [split large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums).

## Get started

On **Linux x86_64**, follow the [Linux setup guide](docs/linux.md) for the
prebuilt headless CLI or native Studio source build.

### Build

Windows x64 requires Git, the Rust MSVC toolchain (`x86_64-pc-windows-msvc`),
Visual Studio Build Tools for C++ and the Windows SDK.

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
Set-Location Weibo2GPhotos
cargo build --release --locked
```

This builds `target/release/weibo2gphotos-studio.exe` and
`target/release/weibo2gphotos.exe`.

For a **new Windows library**, keep the database, settings, logs and models in
`%LOCALAPPDATA%\Weibo2GPhotos` so they survive replacing the checkout. Run this
once from the repository root. It respects a custom `W2G_HOME`.

```powershell
$appHome = Join-Path $env:LOCALAPPDATA 'Weibo2GPhotos'
if ($env:W2G_HOME -match '\S') { $appHome = $env:W2G_HOME.Trim() }
if (-not (Test-Path config.toml) -and -not (Test-Path state.sqlite3) -and
    -not (Test-Path -LiteralPath "$appHome\config.toml") -and
    -not (Test-Path -LiteralPath "$appHome\state.sqlite3")) {
  New-Item -ItemType Directory -Path $appHome -Force -ErrorAction Stop | Out-Null
  Copy-Item config.example.toml -Destination "$appHome\config.toml"
}
```

For an **existing library**, skip this step and keep its current app home.
Without `--home` or `W2G_HOME`, Studio and the CLI look for `config.toml` or
`state.sqlite3` in the working directory and
[near the executable](docs/design/operations.md#window-tray-and-job-lanes)
before falling back to Local AppData. Check both paths in **Settings** →
**Storage & diagnostics** before syncing.

### Set up in Desktop Studio

> [!NOTE]
> Reusing an existing library? Back up `state.sqlite3` first (see
> [State database](#state-database)) and review
> [keeping your existing curation setup](docs/cli-and-automation.md#keep-your-existing-curation-setup).

Launch Studio from the repository root:

```powershell
./target/release/weibo2gphotos-studio.exe
```

1. **Connect accounts** — Open **Settings** → **Accounts** (or click
   **Connections** in the sidebar footer). Leave Weibo empty for public Visitor
   mode or choose **Sign in with QR…** for a personal session. Choose **Connect
   Google Photos…** (or paste `GP_AUTH_DATA`) to enable uploads; see
   [account setup details](docs/user-guide.md#check-your-settings). Credentials
   are stored in Windows Credential Manager.
2. **Create an album** — Open **Albums** → **New**, enter a title (Vietnamese
   accents are preserved) and one or more Weibo UIDs (or look them up with
   `weibo2gphotos find-uid`), and save.
3. **Link a Google Photos destination** — In **Albums** → **Profile**, paste an
   existing Google Photos album ID and choose **Review destination…** to verify
   and save it. To discover candidates, create a new remote album, or replace a
   saved ID, use
   [`album bind`](docs/cli-and-automation.md#bind-a-google-photos-destination).
4. **Sync the selected album** — Check its saved sources and destination in
   **Albums**, then choose **Sync Album** to start uploading. **Check Weibo
   photos** is optional.

- Want portrait filtering or Weibo captions? See
  [screening](docs/cli-and-automation.md#choose-a-photo-screening-mode) and
  [metadata modes](docs/cli-and-automation.md#choose-a-photo-metadata-mode).

## Run

> [!IMPORTANT]
> A live sync is not a byte-for-byte backup.
> Sync moves displaced copies to Trash only when
> `[safety].trash_displaced_duplicates` is enabled. Review
> [scheduled cleanup rules](docs/design/operations.md#scheduled-jobs) before
> enabling automatic cleanup.

### Desktop Studio

- Use the [Dashboard](docs/user-guide.md#read-the-dashboard) to check upload
  activity or open photos by status without starting a sync.
- Click **Sync all albums** in the toolbar, or **Sync Album** inside **Albums**
  for a single saved profile.
- Press <kbd>Ctrl</kbd> + <kbd>K</kbd> for **Quick launcher**, <kbd>Ctrl</kbd> +
  <kbd>J</kbd> for **Activity**, and `1`–`6` to switch workspaces (see
  [all shortcuts](docs/design/desktop-studio-ui.md#shell-layout-and-shortcuts)).
- Configure English/Vietnamese language, themes, fonts, Windows login startup,
  close-to-tray, and built-in schedules in **Settings** (see
  [Customize Studio](docs/user-guide.md#customize-studio)). Keep Studio running
  (or minimized to the Windows tray via `weibo2gphotos-studio.exe --minimized`)
  for built-in schedules and Live Feed Watch.

### Command line

Use PowerShell from the repository root
(`$w2g = './target/release/weibo2gphotos.exe'`). Pass `--toon` for compact
[TOON](https://toonformat.dev/) output or `--json` for scripts.

| Action | PowerShell |
| :--- | :--- |
| Sync one album | `& $w2g sync --album "Album Name"` |
| Sync all albums in this terminal | `& $w2g sync` |
| Sync all albums in Studio | `& $w2g sync --background` |
| Inspect Studio, locks and runs | `& $w2g status --json` |
| Request a graceful stop / quit Studio | `& $w2g stop` / `& $w2g quit` |

See the [CLI & automation guide](docs/cli-and-automation.md) for `config`, `album bind`,
dry runs, `watch`, `schedule`, `dashboard`, `issues`, and Windows `startup`. See
the [User guide](docs/user-guide.md) for album management, photo recovery, and
troubleshooting.

<details>
<summary>All CLI subcommands</summary>

The executable `target/release/weibo2gphotos.exe` runs all subcommands directly (`app`, `album`, `auth`, `config`, `photo`, `sync`, `watch`, `schedule`, `startup`, `dashboard`, `issues`, `stop`, `quit`, `status`, `stats`, `check-db`, `vacuum`, `rebuild-indexes`, `reset-account`, `find-uid`, `weibo-follow`, `sino-vietnamese`, `set-covers`, `set-sort-order`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, `restore-trash`).

</details>

## State database

> [!WARNING]
> Studio and the CLI require schema v21. If the version differs, keep the file
> and use a compatible build or restore a compatible backup.
> Deleting `state.sqlite3` loses local upload history and
> album IDs, which can cause duplicates on a fresh sync.

Studio and the CLI share `state.sqlite3`. Read
[storage and run safety](docs/design/storage-and-run-safety.md#the-state-database)
before modifying local state, and follow the
[rollback procedure](docs/design/storage-and-run-safety.md#rollback-to-a-previous-build)
before downgrading.

## Development

Use synthetic data for development and keep live accounts out of CI. Run
`cargo xtask demo normal` to explore Studio with an
[offline sample library](CONTRIBUTING.md#offline-studio-demo), and see the
[codebase map](docs/CODEBASE_MAP.md) to locate modules and offline tests.

### Run checks

Enable Git hooks once per trusted checkout (check
`git config --get core.hooksPath` first, and keep any existing delegating
wrapper intact):

```powershell
git config core.hooksPath .githooks
```

Use `cargo check-docs` for Markdown, scoped checks from
[development tools](CONTRIBUTING.md#development-tools) while iterating, and the
full `cargo gate` before pushing (see
[quality gate](docs/design/architecture.md#quality-gate)).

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
[third-party notices](THIRD_PARTY_NOTICES.md) for the bundled Studio fonts, theme palettes and YuNet model.
