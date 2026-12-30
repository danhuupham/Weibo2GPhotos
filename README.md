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
  <a href="https://github.com/danhuupham/Weibo2GPhotos/releases/latest"><strong>Download</strong></a> &nbsp;·&nbsp;
  <a href="#get-started">Get started</a> &nbsp;·&nbsp;
  <a href="docs/user-guide.md">User guide</a> &nbsp;·&nbsp;
  <a href="docs/cli-and-automation.md">CLI</a> &nbsp;·&nbsp;
  <a href="docs/agent-integration.md">AI assistants</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <img src="docs/assets/studio-light.png" width="100%" alt="Studio dashboard with an upload timeline and a status breakdown for 500 sample photos across 20 albums">
</picture>
<p align="center">
  <sub>Desktop Studio on Windows · Offline sample library · <a href="docs/assets/studio-light.png">Light</a> / <a href="docs/assets/studio-dark.png">Dark</a></sub>
</p>

## What it does

- **Original-quality uploads.** The app requests Original quality through an
  unofficial mobile API. The maintainer reports uploads not counting toward
  Google storage quota; Google decides what qualifies.
  [Check your account](docs/user-guide.md#does-google-photos-count-uploads-against-my-storage).
- **Organize by artist.** Group multiple Weibo accounts into one Google Photos
  album, choose covers and [split large albums by year](docs/design/uploading-and-albums.md#year-sharded-overflow-albums).
- **Keep the best photos.** Import all supported photos or screen for portraits,
  prefer better copies of visual duplicates, preserve Live Photos as motion
  photos and choose whether to curate metadata.
- **Sync automatically.** Keep Studio running for schedules and Live Feed Watch.
  The durable local queue resumes interrupted work; review failures in Issues.
- **Use Studio, the CLI or an AI assistant.** English and Vietnamese interface,
  structured CLI reports, and built-in MCP and public agent skills in newer
  builds.

[Measured upload history](docs/design/operations.md#measuring-peak-upload-rates):
one library tracked over 1.7 million uploads; its fastest minute averaged
12.5 photos/s. That is a reported result, not a performance or quota guarantee.

> [!IMPORTANT]
> This independent app uses unofficial Weibo and Google Photos interfaces.
> They can change without notice. Only access accounts and media you have
> permission to use. Read the [account and library precautions](SECURITY.md)
> before connecting.

## Get started

[**Download the latest stable release**](https://github.com/danhuupham/Weibo2GPhotos/releases/latest).
No Git, Rust or source checkout required.

**Updating?** Stop jobs and quit Studio, [back up and update](docs/distributions.md#update-an-existing-installation)
before opening a different build. Keep the same library.

| Platform | What to download |
| --- | --- |
| Windows 11 24H2+ / Server 2025+ x64 (build ≥26100) | `weibo2gphotos.exe` |
| Older supported Windows x64 | `weibo2gphotos-windows-legacy-x86_64.zip` |
| Linux x86_64 | Studio or headless CLI archive |

[Verify your download and install](docs/distributions.md#install-a-verified-download).
Modern Windows runs the single EXE directly; the legacy ZIP includes a separate
Studio launcher. For Linux, follow the [Linux setup guide](docs/linux.md).

The documentation tracks main. **v0.1.0** predates the WebGPU device
picker, standalone MCP and public skill export. To try unreleased features,
use a [verified main-branch CI snapshot](docs/distributions.md#use-a-ci-snapshot)
or wait for the next stable release.

### Set up in Desktop Studio

On Linux, [mount credentials before starting](docs/linux.md#set-up-linux-sync).

1. Check **Settings → Storage & diagnostics** for the app home. For a new
   library, choose All photos and Preserve original metadata in **Photo
   defaults** if desired, then save.
2. Open **Settings → Accounts**. On Windows, connect the correct Google Photos
   account; Weibo sign-in is optional for public posts. On Linux, check your
   mounted credentials there.
3. Under **Albums → New**, save a local profile with its Weibo UIDs.
   Review and confirm the exact Google Photos destination.
4. Select **Inspect plan** to check the saved scope and queue without network
   access. Then choose **Sync Album** to start a live upload.

See the full [first-sync guide](docs/user-guide.md#set-up-in-desktop-studio)
for the Windows library, credential isolation, exact destination verification
and default modes.

## Run

Use **Dashboard**, **Photos**, **Albums**, **Issues** and **History** to inspect
your library; **Ctrl+J** opens Activity. Find more in the
[Studio user guide](docs/user-guide.md).

### Command line

Open PowerShell in the folder containing the verified EXE, or use the
[Linux CLI](docs/linux.md#install-or-build-the-linux-cli):

```powershell
$w2g = '.\weibo2gphotos.exe'
& $w2g --help
& $w2g sync --plan --album "Aster Vale" --json
```

Replace Aster Vale with a saved album. The plan reads local data only.
`sync --dry-run` can contact Weibo and queue photos. A live sync can move
displaced duplicates to Google Photos Trash only if explicitly enabled;
scheduled cleanup has separate permissions. See the
[CLI and automation guide](docs/cli-and-automation.md).

### AI assistants

With a build that includes MCP (`weibo2gphotos mcp --help`), connect the
installed app to your own AI client using stdio. It starts offline and
read-only. Public skills describe how to verify credentials, manage albums
and inspect syncs; use `weibo2gphotos skills list` to see them.
No separate server executable or source checkout is needed.

[Connect an assistant or export skills](docs/agent-integration.md).

## State database

A sync is not a byte-for-byte backup. Deleting `state.sqlite3` loses upload
history and album identities and can cause duplicate uploads. Keep private
backups of the entire app home and any custom paths, including SQLite sidecars,
before updating; never delete or modify a database to fix an incompatible schema.
[Storage and rollback guidance](docs/design/storage-and-run-safety.md).

## Development

### Build

[Build from source](CONTRIBUTING.md#build-on-windows) on Windows or follow
[Linux build instructions](docs/linux.md). Use only synthetic fixtures.

### Try Studio offline

From the repository root, `cargo xtask demo` opens a synthetic library
without credentials or online actions.
[More demo scenarios](CONTRIBUTING.md#offline-studio-demo).

### Run checks

Follow [development checks](CONTRIBUTING.md#development-tools) and
[Git hooks](CONTRIBUTING.md#prepare-a-change) before publishing a change.

## Documentation

[User guide](docs/user-guide.md) · [Downloads and updates](docs/distributions.md) ·
[CLI and automation](docs/cli-and-automation.md) · [AI assistants](docs/agent-integration.md) ·
[All documentation](docs/README.md)

[Contributing](CONTRIBUTING.md) · [Code of Conduct](CODE_OF_CONDUCT.md) ·
[Accessibility](ACCESSIBILITY.md) · [Security reporting](SECURITY.md)

Never share credentials, cookies, unredacted logs or your database in issues.

## License

[MIT License](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md).
