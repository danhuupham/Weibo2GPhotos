# Workspace architecture and lint governance

[Documentation](../README.md#design-decisions) · [Rust](#rust-first-architecture) · [Upgrades](#technology-and-version-policy) · [Layers](#four-layer-crate-topology) · [Crate ownership](#crate-ownership-and-boundaries) · [Lints](#strict-lint-governance) · [Quality gate](#quality-gate)

Use this guide to choose a crate, check which dependencies it can take and find the checks that enforce the workspace rules.

## Rust-first architecture

**Decision.** Implement the application, CLI and developer tooling in Rust. Keep SQLite
behind the database API and run YuNet through ONNX Runtime.

**Context.** CPU-only face detection can saturate several cores during a background
sync. Windows DirectML handles inference on the GPU when available.

### Runtime boundaries

| Subsystem | Boundary |
| :--- | :--- |
| Storage | Only `w2g-db` uses bundled `rusqlite`. Other crates use its Rust API for the current `state.sqlite3` schema in WAL mode. |
| Google Photos | `w2g-gphotos` handles the first-party RPCs. It uses `prost` derives and encoding helpers for Protobuf and encodes JSPB directly in Rust. |
| Inference | `w2g-media` runs YuNet through `ort` with DirectML acceleration and CPU fallback on Windows, or a separately installed CPU runtime on Linux. |
| Desktop Studio | GPUI works with in-process Rust types. The UI prioritizes feature completeness, responsive input, fast startup and bounded memory. |

### Developer tooling

`crates/xtask` owns the quality gate, Markdown checker and Git hooks (`pre-commit`
and `commit-msg`). It runs independently of the application crates.

- Prefer the standard library. Inherit external dependencies from the workspace and justify them with a correctness benefit or substantial maintenance savings.
- Document the architectural reason for any new workspace dependency introduced solely for `xtask`.

**Consequences.**

- On Windows, `cargo build --release` builds the CLI and Desktop Studio.
  On the first build, `ort-sys` downloads and statically links a SHA-256-verified
  ONNX Runtime archive. The `copy-dylibs` feature puts `DirectML.dll` beside
  the executable, with the Windows system DLL as fallback.
- The [headless Linux build](../../README.md#headless-linux-x86_64) builds the
  CLI and loads the system's ONNX Runtime CPU library only when needed. A
  [Linux Studio source build](../../README.md#build-linux-studio) opts in to GPUI.

**Where it lives.**

- [`Cargo.toml`](../../Cargo.toml) — workspace dependency graph and `[workspace.lints]`.
- [`crates/xtask/src/main.rs`](../../crates/xtask/src/main.rs) — `std`-first quality gate, docs validator, and Git hooks (only workspace-inherited dependencies).

## Technology and version policy

**Decision.** Use current stable Rust and the latest stable releases of direct dependencies, including major releases. Adopt a new technology when it clearly improves correctness, performance or maintainability.

**Context.** The app targets Windows x64 MSVC and Linux x86_64, with a headless Linux CLI by default. We can adapt callers to new APIs while keeping builds reproducible and protecting [local state](storage-and-run-safety.md#the-state-database).

**Rules.**

- Prefer the standard library when it meets the need. Explain what a new dependency improves and keep its feature set small.
- Track the stable channel in [`rust-toolchain.toml`](../../rust-toolchain.toml). Use workspace version ranges in [`Cargo.toml`](../../Cargo.toml) and commit the resolved versions in [`Cargo.lock`](../../Cargo.lock).
- Check direct dependencies for newer releases outside those ranges. Keep transitive dependencies at the latest versions Cargo can resolve together. Different parent requirements can legitimately select multiple versions of one crate.
- Handle breaking changes in the same upgrade. Update callers and tests, replace deprecated APIs and remove obsolete compatibility code.
- Use a prerelease only when a required capability lacks a stable release. Document the reason and exit condition beside the requirement. The only current exception is the `ort` release candidate for DirectML. It must still track updates and move to stable when available.
- If an upgrade is blocked, document the blocker and retry condition beside the constraint.
- Run the full [`cargo gate`](#quality-gate) before pushing.

[Dependabot](../../.github/dependabot.yml) is the primary way to propose routine Cargo and GitHub Actions version updates. Its configuration groups minor and patch updates by ecosystem and leaves major updates outside the groups. Review update PRs with the existing CI, tests and dependency security checks. CI tests committed versions, so a new release alone does not block an unrelated pull request.

### Local version check

[`cargo check-versions`](../../crates/xtask/src/check_versions.rs) is an optional diagnostic for checking a newly installed stable toolchain, investigating a direct dependency version, or troubleshooting a stale or blocked lockfile. It checks whether rustup can confirm the current stable toolchain, whether Cargo can keep the lockfile unchanged, and whether Cargo reports a newer direct dependency. It is not required for Dependabot PRs or manual upgrades.

The check needs network access and leaves the lockfile untouched. Keep it separate from local offline tests and Git hooks.

If the toolchain is behind, run `rustup update stable`. To investigate dependencies, inspect `cargo update --dry-run -v`; if you choose to upgrade, adjust workspace requirements as needed, run `cargo update` and review the lockfile diff. Then run the full quality gate. An unavailable registry or rustup server need not block unrelated work.

## Four-layer crate topology

**Decision.** Organize the workspace into four acyclic application layers (`default-members` in [`Cargo.toml`](../../Cargo.toml)) plus standalone dev crates (`xtask` and `w2g-guard-hook`) under [`crates/`](../../crates/), isolating leaf primitives, single-purpose adapters, headless orchestration, and the Windows desktop host.

**Context.** Clear dependency direction keeps compile times small, allows offline unit tests without network stacks, and prevents GUI, database, HTTP, and Windows API concerns from leaking into shared core code.

### Layer rules

Arrows point from each layer to the layers it can depend on. Application dependencies always flow downward.

```mermaid
flowchart TD
    host["3 · CLI and Desktop Studio"] --> sync["2 · Sync and maintenance"]
    sync --> adapters["1 · Data, media and network"]
    adapters --> core["0 · Shared types and utilities"]
    host --> adapters
    host --> core
    sync --> core
```

- **Layer 3** is the sole composition root. It combines the CLI, native Studio, Windows tray shell and platform hooks such as Win32 EcoQoS thread priority.
- **Layer 2** coordinates headless sync, maintenance, cover curation and album sharding.
- **Layer 1** isolates adapters from one another. The network clients enable the core `net` feature for DNS and CDN primitives.
- **Layer 0** has no internal workspace dependencies.

### Crate ownership and boundaries

Each crate name links to its manifest. The responsibility links open the module inventories.

| Layer | Crate | Depends on | Responsibility |
| :--- | :--- | :--- | :--- |
| 0 | [`w2g-core`](../../crates/w2g-core/Cargo.toml) | None | [Domain types and shared primitives](../../crates/w2g-core/src/lib.rs), constants, atomic configuration, credential store abstraction, `media_magic`, `sina_cdn`, network helpers, pacing, paths, shutdown, logging and fatal invariants |
| 0 | [`w2g-motion-photo`](../../crates/w2g-motion-photo/Cargo.toml) | None | Dependency-free [JPEG Motion Photo muxing](media-formats.md#live-photo-muxing) |
| 1 | [`w2g-db`](../../crates/w2g-db/Cargo.toml) | 0 | [SQLite stores](../../crates/w2g-db/src/lib.rs), schema, indexes, `rows`, `tx_mutations`, `DbAccess`, read pools, `db_version_token` and dashboard queries |
| 1 | [`w2g-media`](../../crates/w2g-media/Cargo.toml) | 0 | [Image processing](../../crates/w2g-media/src/lib.rs), cover crops, YuNet, scoring, screening, EXIF, Motion Photos and perceptual hashes |
| 1 | [`w2g-weibo`](../../crates/w2g-weibo/Cargo.toml) | 0 with `net` | [Weibo client](../../crates/w2g-weibo/src/lib.rs), `cookie_store` Visitor cache, `WEIBO_COOKIE` parser, Sina CDN downloads, `LiveClipGate` and page or follow parsing |
| 1 | [`w2g-gphotos`](../../crates/w2g-gphotos/Cargo.toml) | 0 with `net` | [Google Photos RPCs](../../crates/w2g-gphotos/src/lib.rs), authentication, SHA-1 deduplication, two-stage uploads, metadata, search, archive, trash and collections |
| 2 | [`w2g-sync`](../../crates/w2g-sync/Cargo.toml) | 0–1 | [Headless pipeline](../../crates/w2g-sync/src/lib.rs), discovery, screening, deduplication, batch commit, scheduling, post-batch work, progress and `maint/` |
| 3 | [`weibo2gphotos`](../../crates/weibo2gphotos/Cargo.toml) | 0–2 with `net` | [Application host](../../crates/weibo2gphotos/src/lib.rs), Clap CLI and shared operations, GPUI Studio, Windows tray and keyring, Linux credential files |

The developer crates sit outside `default-members`.

| Crate | Depends on | Responsibility |
| :--- | :--- | :--- |
| [`xtask`](../../crates/xtask/Cargo.toml) | None | [Quality gate and hooks](#quality-gate) |
| [`w2g-guard-hook`](../../crates/w2g-guard-hook/Cargo.toml) | Layer 0 | The [`guard_hook` module](../../crates/w2g-guard-hook/src/lib.rs) implements `w2g-guard-hook.exe`. The [client integrations](../README.md#workspace-rust-mcp-servers) use it to guard commands, file edits and patch targets. [guard_command.ps1](../../.agents/hooks/guard_command.ps1) supplies a minimal fallback when the binary is unavailable. |

### Cross-cutting invariants

- Every crate builds on Rust edition 2024 with `cargo`; SQLite (`rusqlite`) is bundled in `w2g-db`. The prebuilt `ort` runtime is bundled only on Windows.
- All `state.sqlite3` schema checks, SQL queries, and transactions stay inside `w2g-db`. Read-only consumers use `ReadOnlyDb` or `ReadOnlyPool`, while writers use `SyncDatabase`.
- `w2g-core` exposes `media_magic` so `w2g-media` and `w2g-weibo` share magic-byte sniffers and filename parsers without cross-layer dependencies.

**Where it lives.**

- [`Cargo.toml`](../../Cargo.toml) — workspace membership (`members = ["crates/*"]`), shared dependency versions, and `[workspace.lints]`.
- [`crates/`](../../crates/) — the application crates (`default-members`) plus dev crates (`xtask`, `w2g-guard-hook`) listed above.

## Strict lint governance

**Decision.** Inherit one strict `[workspace.lints]` policy across all workspace crates, enforce formatting with [`rustfmt.toml`](../../rustfmt.toml), and forbid silent panic/poisoning workarounds or unreasoned lint suppressions.

**Context.** Centralized lint rules catch lock poisoning misuse, accidental stdout/stderr prints in library crates, undocumented `unsafe` blocks, oversized functions, broken rustdoc links, and unused dependencies before code lands.

### Configuration and rules

- Every `crates/*/Cargo.toml` sets `[lints] workspace = true` to inherit `[workspace.lints.rust]` and `[workspace.lints.clippy]` from [`Cargo.toml`](../../Cargo.toml) (enforced by [`workspace_guards.rs`](../../crates/xtask/src/workspace_guards.rs)).
- [`rustfmt.toml`](../../rustfmt.toml) pins `edition = "2024"`, `newline_style = "Unix"`, `use_field_init_shorthand = true`, and `use_try_shorthand = true`.
- [`clippy.toml`](../../clippy.toml) caps functions at `too-many-lines-threshold = 120` and `cognitive-complexity-threshold = 25`, enables `allow-{dbg,expect,panic,print,unwrap}-in-tests = true` inside `#[test]` functions only, and enforces `disallowed-methods` for `std::sync::PoisonError::into_inner`, `regex::Regex::new`, and `regex::RegexSet::new`.
- `clippy::allow_attributes` and `clippy::allow_attributes_without_reason` forbid `#[allow(...)]`. Any rare narrow suppression must use `#[expect(lint_name, reason = "...")]` so stale suppressions fail the build.
- `clippy::expect_used`, `clippy::unwrap_used`, `clippy::panic`, `clippy::unreachable`, `clippy::string_slice`, and `clippy::map_err_ignore` apply across production code; fallible operations return typed `Result` errors via `thiserror`, string boundaries use checked `.get(..)` / splitting helpers, and error chains preserve root causes.
- Fatal mutex locks, condvar waits, and compile-time static regexes go through [`invariants.rs`](../../crates/w2g-core/src/invariants.rs) re-exported at the `w2g_core` root. `clippy.toml` forbids `PoisonError::into_inner` and direct `Regex::new` / `RegexSet::new` calls outside `invariants.rs`.
- `clippy::print_stdout` and `clippy::print_stderr` keep all library crates (Layers 0–2) and `weibo2gphotos/src/desktop/` print-free. The only production print sites are the guard hook binary's JSON stdout and the studio launcher's stderr, each under a narrow `#[expect(..., reason = "...")]`.
- Every non-host crate declares `#![forbid(unsafe_code)]`; only Layer 3 (`weibo2gphotos`) permits Win32/IPC `unsafe` under `clippy::undocumented_unsafe_blocks` and `clippy::multiple_unsafe_ops_per_block` (one op per block with a `// SAFETY:` comment).
- Data and protocol crates (`w2g-core`, `w2g-db`, `w2g-gphotos`, `w2g-weibo`) re-enable `clippy::cast_possible_truncation`, `clippy::cast_sign_loss`, and `clippy::cast_possible_wrap` at the crate root, while pixel-processing (`w2g-media`) and UI layout (`weibo2gphotos`) keep the workspace allows.
- [`workspace_guards.rs`](../../crates/xtask/src/workspace_guards.rs) verifies `[lints] workspace = true`, `#![forbid(unsafe_code)]` on non-host crates, data/protocol cast lints, and an explicit allowlist of reasoned `#[ignore = "..."]` tests during every test run.

### Quality gate

Run the full quality gate with `cargo gate` (or `cargo gate --fast` while iterating). [`.cargo/config.toml`](../../.cargo/config.toml) sets `RUSTDOCFLAGS = "-D warnings"` across all shells. [`.config/nextest.toml`](../../.config/nextest.toml) sets test timeouts and starts `xtask` tests early so Git subprocesses run alongside the rest of the suite. `.githooks/pre-commit` calls `cargo xtask pre-commit` and `.githooks/commit-msg` calls `cargo xtask commit-msg`.

[CI](../../.github/workflows/ci.yml) always scans Git history with Betterleaks,
including the new squash commit on `main`. The [docs classifier](../../.github/scripts/classify-ci.sh)
uses the PR merge base or the pre-push commit to verify additions and edits
to allowlisted Markdown. Unknown diffs, deletions, renames, and manual runs
take the full path. Docs-only runs always check Markdown and fixture data;
PRs skip binary builds and tests. Other PRs and manual runs use the full gate,
the Linux CLI job, and a separate native Linux Studio smoke under Xvfb and
software Vulkan. Windows runs the GPUI interaction tests with synthetic state;
the release job checks the release profile on full PRs and builds on manual
runs. Windows interaction tests use a test window, not the native tray/login
startup path. The Linux smoke checks X11, not Wayland or macOS.

Every push to `main` still builds the release binaries and packages the Linux CLI.
The branch requires an up-to-date pull request with passing checks, so CI skips
the Windows gate after merging, and docs-only pushes skip Linux lint, test
and Studio smoke steps. A manual run on `main` can refresh the separate Cargo caches.

The [merge workflow](../../CONTRIBUTING.md#review-and-merge) relies on the GitHub
ruleset for `main`. Keep required check names in sync with the workflow when
renaming jobs. The `Lints, docs and dependencies (Windows MSVC)` check reports
the selected validation path, including Linux failures on the full path. On
PRs, the required Windows test and release checks skip only the docs-only path.

A green launch is not evidence that a sync or maintenance workflow behaves
correctly. Keep these checks distinct:

| Layer | What the fixture must prove |
| :--- | :--- |
| CLI and native smoke | The packaged headless CLI runs independently of the GUI. [Native Linux smoke](../../.github/scripts/smoke-linux-studio.sh) shows a mapped X11 window from the launched PID, reads a synthetic album through authenticated IPC, and shuts down cleanly. Neither signs in or syncs. |
| GPUI interaction | Drive a real control (click, key, edit, or confirm) in the test window. Assert the exact request and selected scope or the blocked action, not just a title, a widget, or a success toast. Capture the typed intent at an injected edge; never send it to a live service. |
| Workflow behavior | Invoke the real CLI command handler or job entry point against temporary SQLite and a stateful fake for external calls. Assert the selected and untouched items, stored database state, number and order of side effects, and the result of a safe retry after a partial failure. [Destination binding](../../crates/w2g-sync/tests/destination_bindings.rs) and [repair fencing](../../crates/w2g-sync/tests/repair_fencing.rs) are examples of workflow fixtures, not startup checks. |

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
```

| Command | Checks |
| :--- | :--- |
| `cargo fmt --all -- --check` | Uniform edition 2024 formatting and Unix LF newlines. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Zero Rust/Clippy pedantic, nursery, and restriction warnings across all crates and tests. |
| `cargo clippy -p w2g-core --no-default-features --all-targets -- -D warnings` | Verifies `w2g-core` builds and lints cleanly without the unified `net` feature. |
| `cargo doc --workspace --no-deps` | Zero broken intra-doc links or rustdoc warnings (`RUSTDOCFLAGS = "-D warnings"` via `.cargo/config.toml`). |
| `cargo machete` | Zero unused dependencies across all workspace `Cargo.toml` manifests. |
| `cargo deny check --hide-inclusion-graph` | Supply-chain policy in [`deny.toml`](../../deny.toml): RustSec advisories, license allowlist, external wildcard bans, and sources. Runs last in full `cargo gate` (passes `--offline` when `CARGO_NET_OFFLINE=true`). |
| `cargo nextest run --workspace` (plus `--doc` / `cargo test --workspace`) | Full parallel offline unit, integration, and doc test suite (including [`layer_deps.rs`](../../crates/xtask/src/layer_deps.rs) and [`workspace_guards.rs`](../../crates/xtask/src/workspace_guards.rs)). |
| `cargo mutants -p <crate>` (optional, manual) | Periodic mutation testing to verify test suites catch injected logic defects after major refactors. |
| `cargo check-docs` | Local Markdown links, heading anchors, source paths, workspace crate sync, and `docs/README.md` page-index completeness. |
| `cargo xtask check-fixtures` | Private album labels, non-synthetic UIDs, and media-ID shapes in tests, docs, and skills (denylist plus synthetic allowlist); runs in `cargo gate` and `cargo xtask pre-commit`; scans the working tree like check-docs, not staged blobs. |
| `cargo xtask pre-commit` | Blocks forbidden staged files (`state.sqlite3*`), normalizes CRLF to LF, and runs fast staged checks (fmt+clippy when Rust files are staged; check-docs + check-fixtures when docs or Rust files are staged). |
| `cargo xtask commit-msg <file>` | Validates Conventional Commits subject format in pure `std` Rust. |

**Where it lives.**

- [`Cargo.toml`](../../Cargo.toml) — `members = ["crates/*"]`, `default-members`, `[workspace.lints.rust]`, and `[workspace.lints.clippy]`.
- [`.cargo/config.toml`](../../.cargo/config.toml) and [`.config/nextest.toml`](../../.config/nextest.toml) — `RUSTDOCFLAGS`, Cargo aliases and `nextest` settings.
- [`crates/xtask/src/main.rs`](../../crates/xtask/src/main.rs) and [`crates/xtask/src/hooks.rs`](../../crates/xtask/src/hooks.rs) — cross-shell quality gate, pure-Rust `pre-commit` and `commit-msg` hooks, `check-docs` verifier, and [`check_fixtures.rs`](../../crates/xtask/src/check_fixtures.rs) de-identification guard.
- [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) — Windows and Linux GitHub Actions workflow running the quality gate, workflow tests, release checks, and separate Linux CLI and Studio smoke.
- [`clippy.toml`](../../clippy.toml) — function-line/complexity thresholds, `disallowed-methods`, and test-only allowances.
- [`workspace_guards.rs`](../../crates/xtask/src/workspace_guards.rs) — workspace manifest, `#![forbid(unsafe_code)]`, numeric-cast, and `#[ignore]` allowlist guards.
- [`rustfmt.toml`](../../rustfmt.toml) — formatter edition, LF line endings, and shorthand settings.
- [`invariants.rs`](../../crates/w2g-core/src/invariants.rs) — fatal-invariant helpers re-exported at the `w2g_core` root.
