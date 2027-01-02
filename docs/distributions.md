# Download, install and update

Get the file for your platform and its matching `.sha256` from the
[latest stable release](https://github.com/danhuupham/Weibo2GPhotos/releases/latest).
You do not need Rust, Git or a local build.
The table lists **stable release** assets. To try a build from before or between
releases, follow the separate [CI snapshot instructions](#use-a-ci-snapshot).
The stable release page lists the changes for that version.

| Platform | File | Run |
| --- | --- | --- |
| Windows 11 24H2+ / Server 2025+ x64 (build ≥26100) | `weibo2gphotos.exe` | Run the download directly. Double-click for Studio, or use the same EXE from a terminal. |
| Older supported Windows x64, or existing shortcuts to the legacy launcher | `weibo2gphotos-windows-legacy-x86_64.zip` | Open `weibo2gphotos-studio.exe` for Studio; use `weibo2gphotos.exe` for CLI. |
| Desktop Linux x86_64 | `weibo2gphotos-studio-linux-x86_64.tar.gz` | `./weibo2gphotos app` for Studio; same binary for CLI. |
| Headless Linux x86_64 | `weibo2gphotos-linux-x86_64.tar.gz` | `./weibo2gphotos --help`; no desktop dependencies. |

Both Windows downloads contain the **same program**. On Windows 11 24H2+
or Server 2025+, its [console allocation policy](https://learn.microsoft.com/windows/console/console-allocation-policy)
lets Explorer open Studio without a console while terminal commands keep
their output and exit codes. Older Windows ignores that policy. The
compatibility ZIP adds just `weibo2gphotos-studio.exe`, a console-free launcher
for the same host. Keep the two EXEs together for existing shortcuts and
login entries. Neither distribution needs adjacent runtime DLLs. Run
`weibo2gphotos.exe --licenses` for the full offline notices. If you're using
the v0.9.1 compatibility ZIP or an earlier release, keep its supplied runtime
files with that version; upgrade rather than removing its DLLs.

**Face screening:** Both packages offer CPU and native WebGPU. The host embeds
Dawn and its shader compiler. GPU discovery or inference stages verified
copies in `%LOCALAPPDATA%/Weibo2GPhotos-WebGPU`; selecting CPU for inference
does not require them. The 24H2 cutoff concerns console behavior, not
GPU support. [Pinned Dawn’s D3D12 requirements](https://github.com/google/dawn/blob/202b044ac73a82216bf1e8e706138bb7aedd3a15/docs/support.md#microsofts-d3d12)
include feature level 11.1 (or 11.0 with resource binding tier 2) and shader
model 5.1+. The adapter and driver must also run the ONNX workload; otherwise
screening uses CPU. The hosted checks do not certify every older Windows
build or driver. If the GPU cache is damaged, quit the app and
remove only that directory; it contains no library data. Faces only still
obtains the verified YuNet model separately on first use.

Linux packages are built on **Ubuntu 24.04** for x86-64-v2 processors. A Linux
Studio session needs X11 or Wayland, Fontconfig, xkbcommon/XCB, a Vulkan loader and
a working graphics driver; it is not a statically linked AppImage. Keep the full
extracted directory: device-picker builds include `lib/libwebgpu_dawn.so`. See the
[Linux setup guide](linux.md) for the different v0.1.0 face inference runtime. Older glibc,
ARM and other distributions are not verified by these builds. Windows builds target
x64-v2 and may require the Microsoft Visual C++ x64 runtime.

## Install a verified download

Download the file **and checksum for the same release** into a new program
directory. For archive downloads, extract into a new empty directory, never
over an app home or live installation.
Use only this project's Releases or CI: a matching hash detects damaged downloads,
not a compromised publisher.

The v0.1.0 Windows EXE is unsigned, so SmartScreen may warn about an unknown
publisher. Leave SmartScreen enabled. Check that the download came from
`danhuupham/Weibo2GPhotos` on GitHub and verify it before opening it. A
matching checksum is not a publisher signature.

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
then extract the entire ZIP.

Linux, from the download folder:

```bash
archive=weibo2gphotos-studio-linux-x86_64.tar.gz
stage=$(mktemp -d)
sha256sum --check "$archive.sha256" && tar -xzf "$archive" -C "$stage"
```

Keep the verified program in a stable, user-writable location separate from
your data. For archives, retain the complete extracted directory and check the
program's `--version` there before starting.

### Use a CI snapshot

PR checks do not build downloads. [Main validation](../.github/workflows/main-snapshot.yml)
automatically builds snapshots after code and build-input changes. Maintainers
can also dispatch [Distribution snapshot](../.github/workflows/snapshot.yml)
on `main` for diagnostics. Open a successful
[main validation run](https://github.com/danhuupham/Weibo2GPhotos/actions/workflows/main-snapshot.yml)
and require **Accept main distribution snapshot** (inside `snapshot`) before
downloading its artifacts. A docs-only main run has no new packages.
For modern Windows, download the **Actions artifact**
`weibo2gphotos-windows-x86_64`. Unzip the **outer Actions download** to a new
empty folder, then open PowerShell **in that folder**. Unlike the stable
release, the snapshot contains an inner `weibo2gphotos-windows-x86_64.zip`
and its `.zip.sha256`, not a separate EXE checksum. Verify the inner ZIP
before extracting or running anything:

```powershell
$archive = "weibo2gphotos-windows-x86_64.zip"
$expected = (Get-Content -LiteralPath "$archive.sha256" -Raw).Split(' ')[0]
if ($expected -notmatch '^[0-9a-f]{64}$' -or
    (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash -ne $expected) {
  throw "Snapshot checksum mismatch; do not extract."
}
Expand-Archive -LiteralPath $archive -DestinationPath .\snapshot
.\snapshot\weibo2gphotos-windows-x86_64\weibo2gphotos.exe --version
```

For legacy Windows or Linux, choose the artifact named after the package in
the table (without `.zip` or `.tar.gz`). Extract the outer Actions download,
then verify the inner archive against its accompanying checksum as above.
Snapshots expire after 14 days. The modern Windows and Linux inner archives
include `BUILD-INFO.txt` and `CHANGELOG.md`. The two-EXE Windows compatibility
ZIP carries its build identity in the ZIP comment; use the source commit of
the accepted snapshot to read its changelog. Snapshots between releases can
report the same version.

## Update an existing installation

Open **Settings → Files & diagnostics** and choose
**Check for updates**.
Studio checks for a newer stable release without downloading or installing it.
If an update is available on a supported portable Windows installation, save
edits and finish active jobs, then choose **Update & restart** once. Studio
verifies the installed EXE and the download before restarting. You can cancel
before the handoff; leaving the page also cancels the restart. Opening Settings
never starts a request, and the offline demo makes none.

The replacement keeps the same executable path, launch settings and app home.
Both automatic restart and manual EXE downloads require a Windows
Internet-origin marker. The updater adds one if absent and preserves an
existing valid marker without overwriting it; missing or invalid markers at
handoff cause refusal. The download hash verifies release bytes, not publisher
identity. A retained recovery copy also keeps the previous executable's
marker. Windows can independently warn or refuse activation. Follow any
Windows security prompt yourself. The updater never requests administrator
privileges or replaces your database, settings or credentials. Run Studio
normally, not as administrator.

If Studio does not reopen, look beside the installed EXE for the newest
`.w2g-update-…` folder. It holds the previous program (`previous.exe`) and a
short outcome in `update-result.txt` after the attempt finishes. An optional
`update-diagnostics.txt` identifies the step and Windows error code without
recording paths or launch arguments. If Windows is waiting for your approval,
Studio does not click the prompt for you. A `restart-unconfirmed` result means
the updater could not confirm startup, not that installation rolled back.
Check whether the new Studio is already running before opening it again.
Do not restore a previous program against a database that
the newer app may already have opened; follow the
[rollback guidance](design/storage-and-run-safety.md#rollback-to-a-previous-build).
After a confirmed restart, Studio attempts to remove only that update's
previous executable once its authenticated helper exits successfully. It retains the
small result and diagnostics receipts. If startup, provenance, file identity,
or cleanup cannot be confirmed, the previous executable stays available.
Older helpers or unsupported receivers also keep recovery copies; Studio
does not scan or delete older backups. After verifying the new installation
and retaining your backups, you can remove that update's recovery folder.

If an older version shows **Update & restart** before checking, it checks and
restarts in a single action. If it shows **Check for updates** followed by
**Prepare update**,
use those two actions first. Then choose **Update & restart** to install.

**Don't see an in-place update after checking?** The v0.2.0 release and
earlier cannot install an update in place. Legacy Windows packages, Linux,
developer builds and snapshots also use the manual path. Choose **Download update**, select a folder, then
**Show downloaded package**. Studio verifies the size and SHA-256 before saving
the file. For builds without that button, download and verify the file as above.
Then:

1. In **Settings → Files & diagnostics**, note your existing app home and
   database path. If your old source build found a library relative to your
   checkout or executable, use that existing path via `--home` or `W2G_HOME`
   after moving. Do not run first-time setup.
2. Stage the new verified download outside your live install. In Studio use
   **Quit** (on Windows, closing the window can leave the tray running).
   Stop active CLI, watcher and scheduled jobs normally before replacing files.
3. Back up the existing app home and any resolved external config/database paths,
   including sidecars. Follow [storage and rollback guidance](design/storage-and-run-safety.md#rollback-to-a-previous-build).
   Keep a copy of the current program.
   Copy only the shipped program files and notices into the original program
   directory. Retain the existing program path if shortcuts, services or login
   entries use it. **Never replace** `config.toml`, `state.sqlite3` and its sidecars,
   credentials, models or your photo library with files from an archive.
   Old Windows ZIPs may also contain `DirectML.dll` and example files: the new
   host doesn't use them. Don't remove shared or system files. Where provided,
   `config.example.toml` is a template, not an update.
4. Reopen Studio with the same home, confirm its version and storage path, then
   resume jobs. Keeping an old binary is not a database downgrade strategy:
   newer versions can migrate the schema.

### Windows update and restart acceptance (developers)

The full distribution snapshot opens the finalized modern Windows single EXE
from its actual package in an isolated synthetic home, checks the owned native
window and authenticated IPC, quits cleanly and verifies that the executable
and fixture are unchanged. It also exercises the compatibility launcher's
handoff to that same host. These hosted checks prove neither pre-24H2 console
behavior nor an Internet-marked update. To validate an older Windows build,
use its own clean session: open the extracted launcher in Explorer, confirm
Studio opens without a console flash, then run the sibling host's `--version`
from PowerShell and confirm output and exit status.

The [native Windows preflight](../.github/workflows/windows-desktop-preflight.yml)
runs the eight native updater safety cases and the independent, fresh local
Shell activation control using `--hosted-safety-controls`. Real file
restoration tests after a simulated prelaunch refusal also run in the Windows
unit tests. Hosted safety success does not establish a full Internet-marked
restart. The independent local Shell control is not an update. The runner
cannot reliably complete ordinary Windows security decisions.

For changes to the in-place updater, handoff or applicable packaging, also
run the full acceptance fixture from an isolated checkout on a normal,
non-elevated interactive Windows x64 session on NTFS:

```powershell
cargo build --locked -p w2g-desktop --features test-support --example windows-update-fixture --example windows-update-local-shell-control
.\target\debug\examples\windows-update-fixture.exe
```

The no-argument invocation requires all fifteen cases, including actual marked
loader refusal, early exit, successful marked restart, and recovery cleanup
success/refusal controls, plus the independent local Shell control. The debug
fixture's test-only verifier uses the synthetic old executable digest instead
of GitHub release metadata. It creates disposable synthetic EXEs and app homes
under TEMP; never substitute an installed Studio binary or a personal library.
Only the operator may make normal Windows security decisions. Do not alter protections,
remove Internet-zone marks or bypass security prompts. Record the reviewed
source commit, Windows build, exit code and all case results (including the
distinct old/new PID receipt for a successful restart) in the PR before merge.
A refusal or timeout in any expected successful-restart case fails acceptance.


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
Bump `workspace.package.version`, refresh the lockfile and merge normally.
Push a stable `vMAJOR.MINOR.PATCH` tag at the intended commit on `main`.
That is sufficient: the tag workflow checks the version, changelog and main
ancestry, then requires the full Windows/Linux test, native smoke, package and
Extended CodeQL evidence **before** publishing. CodeQL scans Rust, C/C++ and
GitHub Actions on the actual release tag or exact main preflight. A separate
weekly scan of main does not replace release evidence.
A failed scan or High/Critical security finding blocks publication. A green scan
is not proof that CodeQL modeled all source files or found every vulnerability.

The tag workflow reuses a completed, accepted first-attempt automatic or
manual snapshot for the **same main commit** only if all four release artifact
carriers are present and unexpired. Each carrier is pinned by immutable ID
and SHA-256 digest, checked before and after downloading. A successful docs-only wrapper, ordinary CI/PR run,
unfinished, cancelled, failed or expired snapshot is not release evidence;
the tag automatically runs the complete matrix instead. Promotion verifies the
build identity, tagged changelog (its digest in the compatibility ZIP) and
checksum of each distribution. The standalone Windows release is the verified
modern carrier’s host EXE and its SHA-256, not that carrier ZIP. The
compatibility ZIP must contain that byte-identical host and only its launcher. The matching changelog section becomes the release notes;
there is no rebuild or publication of PR artifacts. A rerun never overwrites a release or draft with different notes or
assets.
No manual preflight is required. Repository owners should restrict creation
and updates of release tags to their release maintainers.
