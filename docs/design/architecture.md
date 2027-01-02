# Workspace architecture and verification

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
background sync. Studio and CLI share a configurable inference device for face screening.

### Runtime boundaries

| Subsystem | Boundary |
| :--- | :--- |
| Storage | Only `w2g-db` uses bundled `rusqlite`. Other crates use its Rust API for the current `state.sqlite3` schema in WAL mode. |
| Google Photos | `w2g-gphotos` handles the first-party RPCs. It uses `prost` derives and encoding helpers for Protobuf and encodes JSPB directly in Rust. |
| Inference | `w2g-media` runs YuNet through `ort` using selectable WebGPU hardware or CPU in the accelerator-enabled build, shared by both Windows distributions. |
| Desktop Studio | Native GPUI works with in-process Rust types. Blocking work runs off the UI thread. |

### Developer tooling

`crates/xtask` owns the quality gate, Markdown checker and
pre-commit checks, independently of the application crates.

**Consequences.**

- Windows distributions share one host; the compatibility ZIP also carries
  a console-free Studio launcher. The Linux Studio and headless CLI archives
  include native dependencies. See the
  [distribution guide](../distributions.md) for the packaging and runtime
  requirements of each build.
- Production selection and CPU fallback belong to `w2g-media`. The native
  leaf enumerates Dawn adapters and owns native handles; it never selects a
  GPU by its position in an OS list.

## Technology and version policy

Production code is Rust; Studio uses GPUI. Prefer the standard library and
stable, compatible dependencies. Developer scripts may use Python or
native shell tools. Use the workspace dependencies in
[`Cargo.toml`](../../Cargo.toml), commit [`Cargo.lock`](../../Cargo.lock),
and use the exact stable toolchain pinned in
[`rust-toolchain.toml`](../../rust-toolchain.toml).

[Dependabot](../../.github/dependabot.yml) proposes routine Cargo and GitHub
Actions updates. Review actual compatibility, security, and lockfile changes;
different parent requirements can legitimately select different versions of a
crate. A prerelease needs a concrete reason, such as the `ort` release
candidate for ONNX Runtime accelerator support. Upgrade blockers belong next to the requirement.

Review each stable Rust release (roughly every six weeks), including patch
releases, and upgrade the workspace pin and matching workflow toolchain
inputs together in a tested PR. The fuzz workflow keeps its separate nightly
pin. Use `cargo update --dry-run -v` to investigate dependency updates;
change version requirements and run `cargo update` when justified, then
test the result. A newer release by itself need not block unrelated work.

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
    adapters --> nativeGpu["Native leaf · Dawn GPU (media only)"]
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
  `net` feature; `w2g-platform` owns general OS FFI (locks, keyring,
  Win32 EcoQoS and narrow window/session helpers). The media adapter alone
  uses the native WebGPU leaf; no UI crate handles native GPU pointers.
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
| Native leaf | [`w2g-native-webgpu`](../../crates/w2g-native-webgpu/Cargo.toml) | None | Discover and bind the same native Dawn adapter used by face inference |
| 0 | [`w2g-core`](../../crates/w2g-core/Cargo.toml) | Native leaf on Windows only | [Domain types and shared primitives](../../crates/w2g-core/src/lib.rs), configuration, credentials, pacing and shared helpers |
| 0 | [`w2g-motion-photo`](../../crates/w2g-motion-photo/Cargo.toml) | None | Dependency-free [JPEG Motion Photo muxing](media-formats.md#live-photo-muxing) |
| 1 | [`w2g-db`](../../crates/w2g-db/Cargo.toml) | 0 | [SQLite stores](../../crates/w2g-db/src/lib.rs), schema, queries and transactions |
| 1 | [`w2g-media`](../../crates/w2g-media/Cargo.toml) | 0, native GPU leaf in accelerator builds | [Image processing](../../crates/w2g-media/src/lib.rs), YuNet, screening, EXIF and perceptual hashes |
| 1 | [`w2g-weibo`](../../crates/w2g-weibo/Cargo.toml) | 0 with `net` | [Weibo client](../../crates/w2g-weibo/src/lib.rs), sessions, discovery and media fetch |
| 1 | [`w2g-gphotos`](../../crates/w2g-gphotos/Cargo.toml) | 0 with `net` | [Google Photos RPCs](../../crates/w2g-gphotos/src/lib.rs), authentication, uploads and library operations |
| 1 | [`w2g-platform`](../../crates/w2g-platform/Cargo.toml) | 0 | [OS platform adapter](../../crates/w2g-platform/src/lib.rs): process locks, keyring, startup registry, signals, session-end handling and narrow Win32 FFI wrappers |
| 2 | [`w2g-sync`](../../crates/w2g-sync/Cargo.toml) | 0–1 | [Headless pipeline](../../crates/w2g-sync/src/lib.rs), discovery, screening, commits and maintenance |
| 3 | [`w2g-desktop`](../../crates/w2g-desktop/Cargo.toml) | 0–2 with `net` | [Headless desktop backend](../../crates/w2g-desktop/src/lib.rs): runtime, jobs, scheduler, live watcher, loopback IPC, dashboard cache and shared services |
| 4a | [`w2g-studio-core`](../../crates/w2g-studio-core/Cargo.toml) | 0–3 | [Shared Studio foundation](../../crates/w2g-studio-core/src/lib.rs): i18n catalogs, bundled assets, theme, preferences, routes, notices, sync-plan dialog, diagnostics, inputs and thumbnails |
| 4b | [`w2g-studio-albums`](../../crates/w2g-studio-albums/Cargo.toml) | 0–3, 4a | [Albums workspace](../../crates/w2g-studio-albums/src/lib.rs): profile editor, draft validation, virtual roster, binding and cover curation sheet |
| 4b | [`w2g-studio-photos`](../../crates/w2g-studio-photos/Cargo.toml) | 0–3, 4a | [Photos workspace](../../crates/w2g-studio-photos/src/lib.rs): continuous masonry gallery, filters, aspect-aware previews and Loupe; all four cleanup actions include eligible selections across the feed, with explicit confirmation for offscreen selections |
| 4b | [`w2g-studio-settings`](../../crates/w2g-studio-settings/Cargo.toml) | 0–3, 4a | [Settings workspace](../../crates/w2g-studio-settings/src/lib.rs): global library settings, schedules, appearance, accounts, Weibo QR and embedded Google Photos sign-in |
| 4b | [`w2g-studio-monitor`](../../crates/w2g-studio-monitor/Cargo.toml) | 0–3, 4a | [Monitoring workspaces](../../crates/w2g-studio-monitor/src/lib.rs): Dashboard, Album Status, History, Issues and Activity presentation |
| 4c | [`w2g-studio`](../../crates/w2g-studio/Cargo.toml) | 0–3, 4a–4b | [Desktop Studio shell](../../crates/w2g-studio/src/lib.rs): `StudioRoot`, Activity Sheet, Quick Launcher, native window/tray host, offline demo and cross-workspace UI tests |
| 5 | [`weibo2gphotos`](../../crates/weibo2gphotos/Cargo.toml) | 0–3, 4c (optional on Linux) | [CLI and binary host](../../crates/weibo2gphotos/src/lib.rs), headless CLI commands and launcher binaries |

The developer crates sit outside `default-members`.

| Crate | Depends on | Responsibility |
| :--- | :--- | :--- |
| [`xtask`](../../crates/xtask/Cargo.toml) | None | [Quality gate and hooks](#quality-gate) |
| [`w2g-guard-hook`](../../crates/w2g-guard-hook/Cargo.toml) | Layer 0 | The [`guard_hook` module](../../crates/w2g-guard-hook/src/guard_hook.rs) implements `w2g-guard-hook.exe`. The [client integrations](../README.md#workspace-rust-mcp-servers) use it to guard commands, file edits and patch targets. [guard_command.ps1](../../.agents/hooks/guard_command.ps1) supplies a minimal fallback when the binary is unavailable. |

### Modules and tests

Organize Rust modules and tests by responsibility. Keep public interfaces
stable when moving implementation. Existing integration suites consolidate
related tests into one binary to reduce linking work (for example
[`w2g-sync`](../../crates/w2g-sync/tests/it/main.rs) and the
[Studio UI suite](../../crates/w2g-studio/tests/ui/main.rs)). Cargo can filter
their individual cases by module or test name.

Large private unit-test modules live beside the module they test (for
example, [scheduler tests](../../crates/w2g-desktop/src/scheduler/tests.rs)).
Some older suites use named `.inc.rs` groups to keep their existing test
names and filters within a single harness. For example, the
[maintenance suite](../../crates/w2g-sync/tests/it/maintenance.rs) groups
cover selection, search, restore, and shard repair separately.

### Cross-cutting invariants

- Every crate builds on Rust edition 2024 with `cargo`; SQLite (`rusqlite`) is
  bundled in `w2g-db`. The prebuilt `ort` runtime is bundled only on Windows.
- All `state.sqlite3` schema checks, SQL queries, and transactions stay inside
  `w2g-db`. Read-only consumers use `ReadOnlyDb` or `ReadOnlyPool`, while
  writers use `SyncDatabase`.
- Application crates forbid unsafe code. The reviewed FFI boundaries are
  [`w2g-platform`](../../crates/w2g-platform/Cargo.toml) for general OS calls,
  the single-call Windows time leaf, and the native WebGPU leaf's private FFI
  module for owned Dawn handles and verified runtime loading. Callers use safe APIs.
- GPUI crates (`gpui`, `gpui-base`, `gpui-component`, `gpui_platform`, `gpui-kit-assets`)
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

Crates inherit [workspace lints](../../Cargo.toml). Use
[`clippy.toml`](../../clippy.toml) and [`rustfmt.toml`](../../rustfmt.toml)
for configuration. The
[dependency tests](../../crates/xtask/src/layer_deps.rs) enforce layer
boundaries; [workspace tests](../../crates/xtask/src/workspace_guards.rs)
check remaining safety constraints.

### Quality gate

Use [development tools](../../CONTRIBUTING.md#development-tools) for scoped
checks while editing. A full local `cargo gate` is optional; hosted validation
runs automatically. The exact steps are defined in
[`xtask`](../../crates/xtask/src/main.rs). Pre-commit checks staged paths,
formatting, documentation and synthetic fixtures.

[Fast CI](../../.github/workflows/ci.yml) and Betterleaks run on PRs and main.
PRs require selected Linux workspace/Studio and focused Windows checks.
[Main validation](../../.github/workflows/main-snapshot.yml) automatically runs
full [snapshots](../../.github/workflows/snapshot.yml) with Windows/Linux
workspace tests, native journeys, Extended CodeQL and packages after meaningful
changes. Docs-only pushes skip the heavy matrix only if their predecessor has
accepted validation. Stable tags require complete exact snapshot evidence or
run it themselves; CodeQL also runs weekly. See [hosted checks](../../CONTRIBUTING.md#hosted-checks).

A green launch is not evidence that a sync or maintenance operation works:

| Layer | Evidence |
| :--- | :--- |
| Native smoke | Real OS window, IPC, input or shutdown using a disposable fixture; no live account or remote changes. |
| GPUI interaction | Actual control dispatch, selected scope, blocked actions and visible result in the test window. |
| Workflow behavior | Real command or job entry point, temporary SQLite and stateful fake providers; assert untouched items, persisted state, side effects and bounded retry behavior. |

For risky behavior, use valid and invalid controls; reproduce the defect
before fixing it when practical. Do not retry failed assertions just to make
CI green. Report unverified native or live paths separately.

To reproduce a gate job locally:

```sh
cargo gate --checks-only
cargo gate --tests-only
cargo gate --docs-only
```

Tests, Linux CLI and coverage use the same
[YuNet setup script](../../.github/scripts/ensure-yunet.sh) with digest
verification. Nextest is optional; it runs workspace tests, with doctests run
separately. Without it, `cargo test --workspace` includes doctests.

The full gate includes formatting, Clippy, workspace tests, Rustdoc, local
Markdown and fixture checks, and dependency checks
(`cargo-machete` and [`cargo-deny`](../../deny.toml)).
Use `CARGO_NET_OFFLINE=true` for cached dependency-check inputs.

The default dependency gate audits Windows MSVC. Linux Studio CI checks
licenses with the Linux x86_64 target and `gpui-studio` feature using the same
license policy. The version-specific `tiny-keccak` 2.0.2 exception covers
X11's `zed-xim` dependency via `ahash`, `const-random` and
`const-random-macro` ([#65](https://github.com/danhuupham/Weibo2GPhotos/issues/65)).
It does not globally allow CC0-1.0.

### Deeper diagnostics

These are optional focused investigations, not routine manual merge gates.
The [weekly coverage job](../../.github/workflows/coverage.yml) publishes
headless Linux coverage to Codecov.

#### Album shard property fuzzing

The [weekly fuzz job](../../.github/workflows/fuzz.yml) checks that generated
album shard names preserve their parent and year range with synthetic
labels. It needs no account and is not a release gate. From a Linux checkout,
run the two shell steps in that workflow to use the same pinned tools and
60-second budget as CI. Generated inputs stay in the ignored `fuzz/corpus/`
directory; only synthetic seeds belong in `fuzz/seeds/`.

#### Opt-in mutation audit

The [mutation audit](../../.github/workflows/mutation-audit.yml) is a manual
workflow on `main`. Select the `focus`, `remaining` or `all` candidate cohort.
It runs package tests against a fixed revision with synthetic data and
reports survivors, timeouts and missed candidates. Compare identical
candidates between runs; a mutant that never executed is not a survivor.

For a local preview with cargo-mutants, use a clean disposable checkout:

```sh
bash .github/scripts/mutation-focus.sh w2g-core 0/4 /tmp/w2g-audit --list
```

Omit `--list` to execute. For media and sync, use the workflow’s verified YuNet
model. GNU/Linux x86_64 links ONNX Runtime at build time.
