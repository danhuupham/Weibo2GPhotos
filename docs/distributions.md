# Download, install and update

You do not need Rust, Git or a local build. Use the file for your platform and its matching
`.sha256` from the [official GitHub Releases](https://github.com/danhuupham/Weibo2GPhotos/releases).
If no stable version has been published yet, sign in to GitHub, open a successful
[CI run on main](https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/ci.yml?query=branch%3Amain),
choose the artifact with the matching name and unzip the **outer Actions download**
first. Snapshot artifacts expire after 14 days. The CI archive's `BUILD-INFO.txt`
identifies its exact source commit; snapshots between releases can share a version.
Each archive includes the project's `CHANGELOG.md`; the stable release page
contains the changes for that version.

| Platform | File | Run |
| --- | --- | --- |
| Windows 11 24H2+ / Server 2025+ x64 (build ≥26100) | `weibo2gphotos.exe` | Run the download directly. Double-click for Studio, or use the same EXE from a terminal. |
| Older supported Windows x64, or existing shortcuts to the legacy launcher | `weibo2gphotos-windows-legacy-x86_64.zip` | Open `weibo2gphotos-studio.exe` for Studio; use `weibo2gphotos.exe` for CLI. |
| Desktop Linux x86_64 | `weibo2gphotos-studio-linux-x86_64.tar.gz` | `./weibo2gphotos app` for Studio; same binary for CLI. |
| Headless Linux x86_64 | `weibo2gphotos-linux-x86_64.tar.gz` | `./weibo2gphotos --help`; no desktop dependencies. |

The modern Windows **release** is one EXE. It needs no extraction or adjacent
`DirectML.dll`. Run `weibo2gphotos.exe --licenses` to read its notices offline.
Portrait mode still obtains the verified YuNet model on first use; the model,
your library and settings are not part of the executable. GPU inference depends
on the DirectML runtime included with Windows and a compatible graphics driver.
If the required API or adapter is unavailable, face screening uses the CPU.
Older Windows uses the compatibility ZIP and its included DirectML runtime.

The modern EXE uses Microsoft's
[console allocation policy](https://learn.microsoft.com/windows/console/console-allocation-policy):
Explorer can open Studio without a console window, while terminal commands retain
their output and exit codes. The packaged host is finalized after linking; a
plain `cargo build` retains GPUI's original manifest. Older Windows does not
implement that policy.
Use the compatibility ZIP if you depend on a shortcut or login entry pointing
to `weibo2gphotos-studio.exe`; it contains both the program and its small launcher.

Linux packages are built on **Ubuntu 24.04** for x86-64-v2 processors. A Linux
Studio session needs X11 or Wayland, Fontconfig, xkbcommon/XCB, a Vulkan loader and
a working graphics driver; it is not a statically linked AppImage. Use the
[Linux setup guide](linux.md) for the optional portrait runtime. Older glibc,
ARM and other distributions are not verified by these builds. Windows builds target
x64-v2 and may require the Microsoft Visual C++ x64 runtime.

## Install a verified download

Download the file **and checksum for the same release** into a new program
directory. For archive downloads, extract into a new empty directory, never
over an app home or live installation.
Use only this project's Releases or CI: a matching hash detects damaged downloads,
not a compromised publisher.

Windows PowerShell, from the download folder:

```powershell
$file = "weibo2gphotos.exe"
$expected = (Get-Content -LiteralPath "$file.sha256" -Raw).Split(' ')[0]
if ($expected -notmatch '^[0-9a-f]{64}$' -or
    (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $expected) {
  throw "Checksum mismatch; do not install."
}
.\weibo2gphotos.exe --version
```

For the Windows compatibility ZIP, check its matching `.sha256` the same way,
then extract the entire ZIP. An Actions snapshot is also an archive; its modern
`weibo2gphotos.exe` is the same portable binary that can be promoted for release.

Linux, from the download folder:

```bash
archive=weibo2gphotos-studio-linux-x86_64.tar.gz
stage=$(mktemp -d)
sha256sum --check "$archive.sha256" && tar -xzf "$archive" -C "$stage"
```

Keep the verified program in a stable, user-writable location separate from
your data. For archives, retain the complete extracted directory and check the
program's `--version` there before starting.

## Update an existing installation

In Studio, open **Settings → Storage & diagnostics → Check for updates**. If
a newer stable release is available, select **Download update**, choose a
folder, then **Show downloaded package**. Studio checks the size and SHA-256
against the official release metadata before saving the file. It does not
install or execute the download, and it does not update silently. The offline
demo makes no update requests. For an older app without this button or for a
main-branch snapshot, download and verify the file manually as above.

1. In **Settings → Storage & diagnostics**, note your existing app home and
   database path. If your old source build found a library relative to your
   checkout or executable, use that existing path via `--home` or `W2G_HOME`
   after moving. Do not run first-time setup.
2. Stage the new verified download outside your live install. In Studio use
   **Quit** (on Windows, closing the window can leave the tray running).
   Stop active CLI, watcher and scheduled jobs normally before replacing files.
3. Back up the existing app home separately and keep a copy of the current program.
   Copy only the shipped program files and notices into the original program
   directory. Retain the existing program path if shortcuts, services or login
   entries use it. **Never replace** `config.toml`, `state.sqlite3` and its sidecars,
   credentials, models or your photo library with files from an archive.
   `config.example.toml` is a template, not an update.
4. Reopen Studio with the same home, confirm its version and storage path, then
   resume jobs. Keeping an old binary is not a database downgrade strategy:
   newer versions can migrate the schema.

## Publish a stable version (maintainers)

Windows CI jobs, including the native desktop preflight and minimized check, use
the explicit `windows-2025-vs2026` runner label: the same Server 2025/Visual Studio
2026 image family as the previously used `windows-latest`, without automatically
changing families later. Linux production packages use `ubuntu-24.04` to avoid
inadvertently raising their glibc requirement. Image patches still update.

Keep user-visible changes under `[Unreleased]` in [CHANGELOG.md](../CHANGELOG.md),
using the Conventional Commits history as a guide. Before a stable release, move
those notes into one nonempty `## [MAJOR.MINOR.PATCH]` section (an optional
` - YYYY-MM-DD` date is allowed), leaving `[Unreleased]` for future changes.
Do not include internal-only commit noise or claim a publish date in advance.
Bump `workspace.package.version` and refresh the lockfile, then merge normally
and wait for the **main push** CI on that exact commit to finish building all four
packages. Tag that commit `vMAJOR.MINOR.PATCH` matching the workspace version.
The tag workflow verifies the workspace and lockfile versions, unique changelog
section, main ancestry, CI provenance, embedded version/commit, included
changelog and checksums. It promotes the exact packages to a GitHub Release. For modern Windows it
publishes only the verified archive's EXE and that EXE's SHA-256 checksum,
not the carrier ZIP. The matching changelog section becomes the release notes;
there is no rebuild or publication of PR artifacts. A rerun never overwrites a release or draft with different notes or
assets.
If tagged before CI completes, rerun the release workflow after CI succeeds.
Do not tag a commit with expired artifacts. Repository owners should restrict
creation and updates of release tags to their release maintainers.
