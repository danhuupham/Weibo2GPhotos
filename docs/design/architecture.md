# Workspace architecture and lint governance

[Documentation](../README.md#design-decisions) ·
[Rust](#rust-first-architecture) · [Upgrades](#technology-and-version-policy) ·
[Layers](#crate-layer-topology) ·
[Crate ownership](#crate-ownership-and-boundaries) ·
[Lints](#strict-lint-governance) · [Quality gate](#quality-gate)

Use this guide to choose a crate, check which dependencies it can take and find
the checks that enforce the workspace rules.

## Rust-first architecture

**Decision.** Implement the application, CLI and developer tooling in Rust. Keep
SQLite behind the database API and run YuNet through ONNX Runtime.

**Context.** CPU-only face detection can saturate several cores during a
background sync. Windows DirectML handles inference on the GPU when available.

### Runtime boundaries

| Subsystem | Boundary |
| :--- | :--- |
| Storage | Only `w2g-db` uses bundled `rusqlite`. Other crates use its Rust API for the current `state.sqlite3` schema in WAL mode. |
| Google Photos | `w2g-gphotos` handles the first-party RPCs. It uses `prost` derives and encoding helpers for Protobuf and encodes JSPB directly in Rust. |
| Inference | `w2g-media` runs YuNet through `ort` with DirectML acceleration and CPU fallback on Windows, or a separately installed CPU runtime on Linux. |
| Desktop Studio | Native GPUI works with in-process Rust types. Blocking work runs off the UI thread. |

### Developer tooling

`crates/xtask` owns the quality gate, Markdown checker and Git hooks
(`pre-commit` and `commit-msg`). It runs independently of the application
crates.

- Prefer the standard library. Inherit external dependencies from the workspace
  and justify them with a correctness benefit or substantial maintenance
  savings.
- Document the architectural reason for any new workspace dependency introduced
  solely for `xtask`.

**Consequences.**

- On Windows, `cargo build --release` builds the CLI and Desktop Studio. On the
  first build, `ort-sys` downloads and statically links a SHA-256-verified ONNX
  Runtime archive. The `copy-dylibs` feature puts `DirectML.dll` beside the
  executable, with the Windows system DLL as fallback.
- The [headless Linux build](../linux.md#headless-linux-x86_64) builds the
  CLI and loads the system's ONNX Runtime CPU library only when needed. A
  [Linux Studio source build](../linux.md#build-linux-studio) opts in to
  GPUI.

## Technology and version policy

**Decision.** Use current stable Rust and the latest stable releases of direct
dependencies, including major releases. Adopt a new technology when it clearly
improves correctness, performance or maintainability.

**Context.** The app targets Windows x64 MSVC and Linux x86_64, with a headless
Linux CLI by default. We can adapt callers to new APIs while keeping builds
reproducible and protecting
[local state](storage-and-run-safety.md#the-state-database).

**Rules.**

- Keep production in Rust and native Studio in GPUI. Use standard-library
  Python when it simplifies development automation, synthetic fixtures, or
  measurements. A TypeScript prototype can explore an interface when needed;
  it is not a production dependency or a substitute for testing the real Studio.
- Prefer the standard library when it meets the need. Explain what a new
  dependency improves and keep its feature set small.
- Track the stable channel in
  [`rust-toolchain.toml`](../../rust-toolchain.toml). Use workspace version
  ranges in [`Cargo.toml`](../../Cargo.toml) and commit the resolved versions in
  [`Cargo.lock`](../../Cargo.lock).
- Check direct dependencies for newer releases outside those ranges. Keep
  transitive dependencies at the latest versions Cargo can resolve together.
  Different parent requirements can legitimately select multiple versions of one
  crate.
- Handle breaking changes in the same upgrade. Update callers and tests, replace
  deprecated APIs and remove obsolete compatibility code.
- Reject deprecated APIs and future-incompatible Rust code during ordinary
  Cargo builds, not just CI Clippy checks. The standalone
  [fuzz workspace](../../fuzz/Cargo.toml) repeats these lints without changing
  its isolated nightly toolchain.
- Use a prerelease only when a required capability lacks a stable release.
  Document the reason and exit condition beside the requirement. The only
  current exception is the `ort` release candidate for DirectML. It must still
  track updates and move to stable when available.
- If an upgrade is blocked, document the blocker and retry condition beside the
  constraint.
- Run the full [`cargo gate`](#quality-gate) before pushing.

[Dependabot](../../.github/dependabot.yml) is the primary way to propose routine
Cargo and GitHub Actions version updates. Its configuration groups minor and
patch updates by ecosystem and leaves major updates outside the groups. Review
update PRs with the existing CI, tests and dependency security checks. CI tests
committed versions, so a new release alone does not block an unrelated pull
request.

### Local version check

[`cargo check-versions`](../../crates/xtask/src/check_versions.rs) is an
optional diagnostic for checking a newly installed stable toolchain,
investigating a direct dependency version, or troubleshooting a stale or blocked
lockfile. It checks whether rustup can confirm the current stable toolchain,
whether Cargo can keep the lockfile unchanged, and whether Cargo reports a newer
direct dependency. It is not required for Dependabot PRs or manual upgrades.

The check needs network access and leaves the lockfile untouched. Keep it
separate from local offline tests and Git hooks.

If the toolchain is behind, run `rustup update stable`. To investigate
dependencies, inspect `cargo update --dry-run -v`; if you choose to upgrade,
adjust workspace requirements as needed, run `cargo update` and review the
lockfile diff. Then run the full quality gate. An unavailable registry or rustup
server need not block unrelated work.

## Crate layer topology

**Decision.** Organize the workspace into strictly acyclic application layers
(`default-members` in [`Cargo.toml`](../../Cargo.toml)), a Windows-only native
information leaf below layer 0, and standalone dev crates (`xtask` and
`w2g-guard-hook`) under [`crates/`](../../crates/), isolating leaf primitives,
single-purpose adapters, headless orchestration, headless desktop backend,
shared GPUI Studio foundation, independent GPUI workspace crates, Studio shell,
and the CLI/binary host.

**Context.** This keeps GUI, SQLite, HTTP and OS FFI out of shared core and
headless backend code, keeps Studio workspaces isolated from each other, and
lets each layer be tested independently.

### Layer rules

Arrows point from each layer to the layers it can depend on. Application
dependencies always flow downward, and GPUI crates are confined strictly to the
Studio layers (`w2g-studio*`).

```mermaid
flowchart TD
    host["5 · CLI and binary host (weibo2gphotos)"] --> studio["4c · Studio shell (w2g-studio)"]
    studio --> features["4b · Independent Studio workspaces"]
    features --> studioCore["4a · Studio core (w2g-studio-core)"]
    studioCore --> desktop["3 · Headless desktop backend (w2g-desktop)"]
    desktop --> sync["2 · Sync and maintenance (w2g-sync)"]
    sync --> adapters["1 · Data, media, network and OS platform"]
    adapters --> core["0 · Shared types and utilities"]
    host --> desktop
    host --> sync
    host --> adapters
    host --> core
    studio --> studioCore
    studio --> desktop
    studio --> adapters
    studio --> core
    features --> desktop
    features --> sync
    features --> adapters
    features --> core
    studioCore --> sync
    studioCore --> core
    desktop --> adapters
    desktop --> core
    sync --> core
    core --> native["Native leaf · Windows time"]
```

- **Layer 5** is the application composition root (`weibo2gphotos`). It owns
  the CLI, binary entry points (`weibo2gphotos`, `weibo2gphotos-studio`), and
  demo examples, delegating native Studio startup to `w2g-studio` (optional on
  Linux so headless installs link zero GPUI).
- **Layer 4c** (`w2g-studio`) is the GPUI Desktop Studio shell: `StudioRoot`,
  Activity Sheet, Quick Launcher, native window/tray integration, offline demo
  harness, and cross-workspace GPUI UI tests.
- **Layer 4b** isolates the four GPUI Studio workspaces from one another with
  zero cross-dependencies: `w2g-studio-albums`, `w2g-studio-photos`,
  `w2g-studio-settings`, and `w2g-studio-monitor`.
- **Layer 4a** (`w2g-studio-core`) owns shared Studio UI primitives: `locales/`
  and `rust-i18n`, bundled fonts/themes/logo assets, theme/appearance,
  preferences, typed routes, notices, sync-plan dialog, diagnostics, shared
  inputs, and thumbnail helpers.
- **Layer 3** (`w2g-desktop`) is the headless desktop backend runtime: jobs,
  scheduler, live feed watcher, loopback IPC, dashboard cache and shared
  services, with zero GPUI dependencies.
- **Layer 2** (`w2g-sync`) coordinates headless sync, maintenance, cover
  curation and album sharding.
- **Layer 1** isolates adapters from one another (`w2g-db`, `w2g-media`,
  `w2g-weibo`, `w2g-gphotos`, `w2g-platform`). Network adapters enable the core
  `net` feature; `w2g-platform` owns all non-time OS FFI (locks, keyring,
  Win32 EcoQoS and narrow window/session helpers).
- **Layer 0** has no internal application dependencies. The core's sole
  lower-level exception is the Windows-only native time information leaf;
  no other crate may depend directly on it. The leaf depends only on
  `windows-sys` on Windows and is guarded to one read-only WinAPI call.

### Crate ownership and boundaries

Each crate name links to its manifest. The responsibility links open the module
inventories.

| Layer | Crate | Depends on | Responsibility |
| :--- | :--- | :--- | :--- |
| Native leaf | [`w2g-native-time`](../../crates/w2g-native-time/Cargo.toml) | None | [Read-only Windows zone flags and biases](../../crates/w2g-native-time/src/lib.rs), guarded to one read-only WinAPI call alongside [`w2g-platform`](../../crates/w2g-platform/Cargo.toml) |
| 0 | [`w2g-core`](../../crates/w2g-core/Cargo.toml) | Native leaf on Windows only | [Domain types and shared primitives](../../crates/w2g-core/src/lib.rs), configuration, credentials, pacing and shared helpers |
| 0 | [`w2g-motion-photo`](../../crates/w2g-motion-photo/Cargo.toml) | None | Dependency-free [JPEG Motion Photo muxing](media-formats.md#live-photo-muxing) |
| 1 | [`w2g-db`](../../crates/w2g-db/Cargo.toml) | 0 | [SQLite stores](../../crates/w2g-db/src/lib.rs), schema, queries and transactions |
| 1 | [`w2g-media`](../../crates/w2g-media/Cargo.toml) | 0 | [Image processing](../../crates/w2g-media/src/lib.rs), YuNet, screening, EXIF and perceptual hashes |
| 1 | [`w2g-weibo`](../../crates/w2g-weibo/Cargo.toml) | 0 with `net` | [Weibo client](../../crates/w2g-weibo/src/lib.rs), sessions, discovery and media fetch |
| 1 | [`w2g-gphotos`](../../crates/w2g-gphotos/Cargo.toml) | 0 with `net` | [Google Photos RPCs](../../crates/w2g-gphotos/src/lib.rs), authentication, uploads and library operations |
| 1 | [`w2g-platform`](../../crates/w2g-platform/Cargo.toml) | 0 | [OS platform adapter](../../crates/w2g-platform/src/lib.rs): process locks, keyring, startup registry, signals, session-end handling and narrow Win32 FFI wrappers |
| 2 | [`w2g-sync`](../../crates/w2g-sync/Cargo.toml) | 0–1 | [Headless pipeline](../../crates/w2g-sync/src/lib.rs), discovery, screening, commits and maintenance |
| 3 | [`w2g-desktop`](../../crates/w2g-desktop/Cargo.toml) | 0–2 with `net` | [Headless desktop backend](../../crates/w2g-desktop/src/lib.rs): runtime, jobs, scheduler, live watcher, loopback IPC, dashboard cache and shared services |
| 4a | [`w2g-studio-core`](../../crates/w2g-studio-core/Cargo.toml) | 0–3 | [Shared Studio foundation](../../crates/w2g-studio-core/src/lib.rs): i18n catalogs, bundled assets, theme, preferences, routes, notices, sync-plan dialog, diagnostics, inputs and thumbnails |
| 4b | [`w2g-studio-albums`](../../crates/w2g-studio-albums/Cargo.toml) | 0–3, 4a | [Albums workspace](../../crates/w2g-studio-albums/src/lib.rs): profile editor, draft validation, virtual roster, binding and cover curation sheet |
| 4b | [`w2g-studio-photos`](../../crates/w2g-studio-photos/Cargo.toml) | 0–3, 4a | [Photos workspace](../../crates/w2g-studio-photos/src/lib.rs): photo grid, filters, face crops, Loupe and page-scoped cleanup |
| 4b | [`w2g-studio-settings`](../../crates/w2g-studio-settings/Cargo.toml) | 0–3, 4a | [Settings workspace](../../crates/w2g-studio-settings/src/lib.rs): schedules, appearance, accounts, Weibo QR and embedded Google Photos sign-in |
| 4b | [`w2g-studio-monitor`](../../crates/w2g-studio-monitor/Cargo.toml) | 0–3, 4a | [Monitoring workspaces](../../crates/w2g-studio-monitor/src/lib.rs): Dashboard, Album Status, History, Issues and Activity presentation |
| 4c | [`w2g-studio`](../../crates/w2g-studio/Cargo.toml) | 0–3, 4a–4b | [Desktop Studio shell](../../crates/w2g-studio/src/lib.rs): `StudioRoot`, Activity Sheet, Quick Launcher, native window/tray host, offline demo and cross-workspace UI tests |
| 5 | [`weibo2gphotos`](../../crates/weibo2gphotos/Cargo.toml) | 0–3, 4c (optional on Linux) | [CLI and binary host](../../crates/weibo2gphotos/src/lib.rs), headless CLI commands and launcher binaries |

The developer crates sit outside `default-members`.

| Crate | Depends on | Responsibility |
| :--- | :--- | :--- |
| [`xtask`](../../crates/xtask/Cargo.toml) | None | [Quality gate and hooks](#quality-gate) |
| [`w2g-guard-hook`](../../crates/w2g-guard-hook/Cargo.toml) | Layer 0 | The [`guard_hook` module](../../crates/w2g-guard-hook/src/guard_hook.rs) implements `w2g-guard-hook.exe`. The [client integrations](../README.md#workspace-rust-mcp-servers) use it to guard commands, file edits and patch targets. [guard_command.ps1](../../.agents/hooks/guard_command.ps1) supplies a minimal fallback when the binary is unavailable. |

### Modules and tests

- All crates use Rust 2024 self-named module files (a parent source file next
  to its child directory, such as
  [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) and
  [`album_split.rs`](../../crates/w2g-sync/src/maint/album_split.rs)),
  enforced workspace-wide by `clippy::mod_module_files` and
  [`workspace_guards.rs`](../../crates/xtask/src/workspace_guards.rs) with no
  `mod.rs` files under `crates/*/src` or `crates/*/tests`.
- Keep public imports stable when splitting a module. For example,
  [desktop types](../../crates/w2g-desktop/src/types.rs) re-export the job,
  library, settings and error types. The
  [CLI router](../../crates/weibo2gphotos/src/cli/dispatch.rs) delegates to
  [command handlers](../../crates/weibo2gphotos/src/cli/dispatch) that share
  the same `CliIo` and lock helpers.
- Keep short unit tests inline (`#[cfg(test)] mod tests { ... }`). Extract a
  sibling test module (such as
  [`cdn/tests.rs`](../../crates/w2g-weibo/src/cdn/tests.rs)) only when a test
  suite grows large or the module already uses a child directory.
- Consolidate each crate's Cargo integration tests into a single `it` binary
  (such as [`w2g-sync` integration tests](../../crates/w2g-sync/tests/it/main.rs),
  plus a feature-gated [`ui` binary](../../crates/w2g-studio/tests/ui/main.rs)
  for `w2g-studio*` crates) so Cargo links each
  crate's integration suite once while keeping per-domain submodules filterable
  (`cargo test -p <crate> --test it <mod>::`).

### Cross-cutting invariants

- Every crate builds on Rust edition 2024 with `cargo`; SQLite (`rusqlite`) is
  bundled in `w2g-db`. The prebuilt `ort` runtime is bundled only on Windows.
- All `state.sqlite3` schema checks, SQL queries, and transactions stay inside
  `w2g-db`. Read-only consumers use `ReadOnlyDb` or `ReadOnlyPool`, while
  writers use `SyncDatabase`.
- Every crate except [`w2g-platform`](../../crates/w2g-platform/Cargo.toml) and
  the guarded single-call Windows time leaf forbids unsafe code (`#![forbid(unsafe_code)]`).
  `w2g-platform` owns all non-time OS FFI behind safe Rust APIs.
- GPUI crates (`gpui`, `gpui-component`, `gpui_platform`, `gpui-kit-assets`)
  are confined to the Studio layers (`w2g-studio*`). Headless layers (`0`
  through `3`, including `w2g-desktop`) and the CLI host (`weibo2gphotos`)
  never depend directly on GPUI crates.
- Layer 4b Studio workspaces (`w2g-studio-albums`, `w2g-studio-photos`,
  `w2g-studio-settings`, `w2g-studio-monitor`) never depend on one another;
  shared Studio primitives live in `w2g-studio-core` and cross-workspace
  coordination lives in `w2g-studio`.
- `w2g-core` exposes `media_magic` so `w2g-media` and `w2g-weibo` share
  magic-byte sniffers and filename parsers without cross-layer dependencies.

## Strict lint governance

### Configuration and rules

All crates inherit [workspace lints](../../Cargo.toml).
[`clippy.toml`](../../clippy.toml) sets thresholds and disallowed methods. Use
the [shared invariant helpers](../../crates/w2g-core/src/invariants.rs) for
fatal lock and condition variable failures and static regexes. See
[`rustfmt.toml`](../../rustfmt.toml) for formatting,
[workspace tests](../../crates/xtask/src/workspace_guards.rs) for crate policies
and [dependency tests](../../crates/xtask/src/layer_deps.rs) for layer
boundaries.

### Quality gate

Run `cargo gate`; see
[development tools](../../CONTRIBUTING.md#development-tools) for faster local
checks. [`.cargo/config.toml`](../../.cargo/config.toml) sets
`RUSTDOCFLAGS = "-D warnings"`. [`xtask`](../../crates/xtask/src/main.rs)
defines the gate, and [`hooks.rs`](../../crates/xtask/src/hooks.rs) defines the
staged-file checks and commit-message hook.

Pre-commit guards private paths and normalizes line endings. It runs formatting
for Rust source, manifest and formatter changes, and checks docs and fixtures
for those changes, Markdown and the example config. Clippy runs in the gate
and CI.

[CI](../../.github/workflows/ci.yml) always scans Git history with Betterleaks,
including the new squash commit on `main`. The
[docs classifier](../../.github/scripts/classify-ci.sh) uses the PR merge base
or the pre-push commit to verify additions and edits to allowlisted Markdown.
CI always tests the classifier. Verified Rust changes, including those mixed
with allowlisted Markdown, skip Node setup, script linting and report tests.
They still run the native checks.
Unknown diffs, deletions, renames, and manual runs take the full path. Docs-only
runs always check Markdown and fixture data; PRs skip binary builds and tests.
Other PRs and manual runs use the full gate, the Linux CLI job and a separate
Linux Studio job that checks dependency licenses, runs Clippy and smoke-tests
the native app under Xvfb with software Vulkan. Windows runs the GPUI
interaction tests with synthetic state.
The release job checks the release profile on full PRs and builds on manual
runs. Windows interaction tests use a test window, not the native tray/login
startup path. The Linux smoke checks X11, not Wayland or macOS.

Every push to `main` still builds the release binaries and packages the Linux
CLI. The branch requires an up-to-date pull request with passing checks, so CI
skips the Windows gate after merging, and docs-only pushes skip Linux lint, test
and Studio smoke steps. A manual run on `main` can refresh the separate Cargo
caches.

The [merge workflow](../../CONTRIBUTING.md#review-and-merge) relies on the
GitHub ruleset for `main`. Keep required check names in sync with the workflow
when renaming jobs. The `Lints, docs and dependencies (Windows MSVC)` check
reports the selected validation path, including Linux failures on the full path.
On PRs, the required Windows test and release checks skip only the docs-only
path.

A green launch is not evidence that a sync or maintenance workflow behaves
correctly. Keep these checks distinct:

| Layer | What the fixture must prove |
| :--- | :--- |
| CLI and native smoke | The packaged headless CLI runs independently of the GUI. [Native Linux smoke](../../.github/scripts/smoke-linux-studio.sh) shows a mapped X11 window from the launched PID, reads a synthetic album through authenticated IPC, and checks two clean shutdown paths: authenticated IPC and a window-manager Close with no unsaved edits. Both leave the fixture config unchanged. Neither signs in or syncs. |
| GPUI interaction | Drive a real control (click, key, edit, or confirm) in the test window. Assert the exact request and selected scope or the blocked action, not just a title, a widget, or a success toast. Capture the typed intent at an injected edge; never send it to a live service. |
| Workflow behavior | Invoke the real CLI command handler or job entry point against temporary SQLite and a stateful fake for external calls. Assert the selected and untouched items, stored database state, number and order of side effects, and the result of a safe retry after a partial failure. [Destination binding](../../crates/w2g-sync/tests/it/destination_bindings.rs) and [repair fencing](../../crates/w2g-sync/tests/it/repair_fencing.rs) are examples of workflow fixtures, not startup checks. |

For risky rules, pair the blocked outcome with a valid action that must
succeed. For example, a conflicting album must send no writes while a valid
bound album may proceed. A correctly formed negative test fails on the
wrong behavior, not on a compile error, missing driver, or unrelated setup
fault. Prove that by temporarily removing the guard or injecting the
wrong outcome in an isolated test copy, observing the assertion fail, then
restoring the source and rerunning. Do not retry failed assertions in CI
to make a flaky result green.

To reproduce a single gate job locally, run the matching command.

```powershell
cargo gate --checks-only   # All gate steps except tests and doctests
cargo gate --tests-only    # Workspace tests and doctests
cargo gate --docs-only     # Markdown and fixture checks
```

The checks resolve the workspace at runtime so a cached `xtask` binary can
run in another worktree. Both scans fail if they find no files.

Windows tests, Linux CLI tests and coverage use the same
[YuNet setup script](../../.github/scripts/ensure-yunet.sh). It verifies the
pinned SHA-256 digest even on a cache hit.

Nextest does not run doctests, so the gate pairs it with
`cargo test --workspace --doc`. Without nextest, `cargo test --workspace`
already runs doctests; no second run is needed.

The full gate includes workspace tests and docs, a no-default-feature lint
for `w2g-core`, Markdown and fixture checks, and dependency checks
(`cargo-machete` and [`cargo-deny`](../../deny.toml)).
Use `CARGO_NET_OFFLINE=true` to keep the dependency check offline when its
inputs are already cached.

The default dependency gate audits Windows MSVC. Linux Studio CI selects the
Linux x86_64 target with the `gpui-studio` feature and uses the same license
policy. The approved exception for `tiny-keccak` 2.0.2 is version-specific:
X11 support depends on `zed-xim`, which enables `ahash`'s compile-time RNG
through `const-random` and `const-random-macro`. No compatible released update
removes this CC0-1.0 dependency ([#65](https://github.com/danhuupham/Weibo2GPhotos/issues/65)).
CC0-1.0 is not globally allowed. The exception is unused in the Windows and
Linux headless graphs; keep the target-specific warning visible.
