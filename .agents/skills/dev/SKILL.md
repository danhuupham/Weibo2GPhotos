---
name: dev
description: >-
  Develop, test, and extend Weibo2GPhotos: fast crate-scoped Rust checks, the
  full cargo gate, cargo check-versions, cargo check-docs, cargo xtask check-fixtures, pure-Rust Git hooks, and exact cross-layer
  checklists for adding CLI commands, config.toml keys, state.sqlite3 queries,
  Desktop Studio features/IPC routes, or Google Photos RPCs.
---

# Development workflow and change recipes

All cross-shell developer commands run through std-first pure-Rust `crates/xtask` aliases (only workspace-inherited dependencies; see the crate table in [`architecture.md`](../../../docs/design/architecture.md)) configured in [`.cargo/config.toml`](../../../.cargo/config.toml) (`RUSTDOCFLAGS = "-D warnings"` is set automatically).

## Work on a public change

Follow the [branch and publication rules](../../../AGENTS.md#commit-and-publish) and [contribution workflow](../../../CONTRIBUTING.md). Start from the public `main` on a topic branch. For a fork, review the [isolation precautions](../../../SECURITY.md#protect-your-account-and-library) before running tools.

Review `git diff --cached` before committing. In the maintainer checkout, fetch `origin/main` and inspect `git log -p origin/main..HEAD` before publishing. Check attachments separately. Use the [PR template](../../../.github/pull_request_template.md) and squash only the revision that passed CI.

## Checks and Git hooks

Run the full `cargo gate` before pushing.

When upgrading Rust or Cargo dependencies locally, run [`cargo check-versions`](../../../docs/design/architecture.md#local-version-check) online. For outdated crates, review `cargo update --dry-run -v`, adjust workspace requirements for breaking releases, run `cargo update` and review the lockfile diff. Rerun the version check and full `cargo gate` after the upgrade.

Scope checks to the crate you edited before running the workspace gate:

```powershell
cargo clippy -p w2g-sync --all-targets -- -D warnings
cargo nextest run -p w2g-sync
cargo gate --fast          # fmt + clippy + nextest/test + check-docs + check-fixtures
cargo gate --checks-only   # reproduce the CI job for all non-test gate steps
cargo gate --tests-only    # reproduce the CI job for workspace tests and doctests
cargo gate                 # fmt, clippy, clippy-core-no-default, rustdoc, machete, nextest/test (+ doctests when cargo-nextest is installed), check-docs, check-fixtures, deny (honors CARGO_NET_OFFLINE=true)
cargo gate --json          # structured per-step timing and pass/fail JSON summary
cargo check-docs           # verify links, anchors, source paths, crate table, and page index
cargo xtask check-fixtures # flag private album labels/UIDs/media IDs in tests, docs, and skills (also runs in gate + pre-commit)
cargo mutants -p <crate>   # optional periodic mutation testing for core logic crates
cargo xtask pre-commit     # block forbidden staged files, normalize CRLF -> LF, run fast staged checks
cargo xtask commit-msg <f> # validate Conventional Commits message subject
```

`.githooks/pre-commit` and `.githooks/commit-msg` are minimal POSIX trampolines delegating to `cargo xtask pre-commit` (which rejects `state.sqlite3*`, `config.toml`, locks, and runtime caches, normalizes LF line endings, and runs fast staged checks (fmt+clippy when Rust files are staged; check-docs + check-fixtures when docs or Rust files are staged)) and `cargo xtask commit-msg`.

Optional fast Windows linking: install LLVM via Scoop (`scoop install llvm`) and configure `[target.x86_64-pc-windows-msvc]` `linker = "lld-link"` in `%USERPROFILE%\.cargo\config.toml`.

## Change recipes

Follow the Rust-first architecture and four-layer crate rules in [`architecture.md`](../../../docs/design/architecture.md#rust-first-architecture) and the strict lint rules in [`AGENTS.md`](../../../AGENTS.md#edit-and-verify). Apply the same-commit documentation rule in [`AGENTS.md`](../../../AGENTS.md#edit-and-verify) to every recipe before finishing. Verify every change with `cargo gate`.

**Semantic review at change time.** For contract-bearing changes, check affected documentation claims against behavior and tests before finishing; escalate consequential or ambiguous changes for independent review.

### 1. Add or modify a CLI subcommand

1. Define Clap args and `--json` flag in [`cli/mod.rs`](../../../crates/weibo2gphotos/src/cli/mod.rs).
2. Wire lock policy, logging policy (skip `setup_logging` on read-only commands), and dispatch in [`dispatch.rs`](../../../crates/weibo2gphotos/src/cli/dispatch.rs); emit `{"ok": false, "error": "..."}` on `Err` when `--json` is set.
3. Implement handler taking `&mut dyn Write` (avoiding `println!`) in the owning commands module under [`cli/mod.rs`](../../../crates/weibo2gphotos/src/cli/mod.rs) (dispatch wiring lives in [`dispatch.rs`](../../../crates/weibo2gphotos/src/cli/dispatch.rs)).
4. Add offline `run_with_args` tests parsing the JSON output in [`progress_maintenance_cli.rs`](../../../crates/weibo2gphotos/tests/progress_maintenance_cli.rs) or [`cli_weibo.rs` tests](../../../crates/weibo2gphotos/tests/cli_weibo.rs).
5. Update the subcommand list in [`README.md`](../../../README.md#run) (enforced by offline CLI sync test) and affected skills under `.agents/skills/`.

### 2. Add a global `config.toml` key or DB-native album override

1. For global settings, add the typed field, default, and bounds validation in [`config_profiles.rs`](../../../crates/w2g-core/src/config_profiles.rs) (the `ConfigDocument` section structs use `#[serde(default, deny_unknown_fields)]`; `AlbumOverrides` itself uses only `#[serde(default)]`, denied via `RawAlbumEntry`), thread loading in [`config.rs`](../../../crates/w2g-core/src/config.rs) (or [`desktop_config.rs`](../../../crates/weibo2gphotos/src/platform/desktop_config.rs) for `[desktop]`), and update [`config.example.toml`](../../../config.example.toml) (verified against `ConfigDocument::default()` by `config_and_sort_tests.rs`).
2. For per-album overrides (`AlbumOverrides`), update [`config_profiles.rs`](../../../crates/w2g-core/src/config_profiles.rs), [`rows.rs`](../../../crates/w2g-db/src/rows.rs) (`StoredAlbum` JSON columns in `schema.rs`), and [`albums.rs`](../../../crates/w2g-db/src/albums.rs). Inspecting the JSON persistence (`StoredAlbum.overrides` serialized into the `overrides` TEXT column) is separate from changing the DB schema: only a column/table/version change touches [`schema.rs`](../../../crates/w2g-db/src/schema.rs) and `SCHEMA_VERSION` in [`constants.rs`](../../../crates/w2g-core/src/constants.rs); a new JSON field needs no schema change.
3. Update the single-owner config section table in [`configuration-and-profiles.md`](../../../docs/design/configuration-and-profiles.md#per-album-profiles). Keep the full default inventory in `config.example.toml` (that table owns section purposes only); decision-local Tuning tables may restate owned values, and any restated value must link its canonical owner (see [writing rules](../../../docs/README.md#writing-rules)).
4. Per-album overrides are editable in Desktop Studio via [`AlbumDraft`](../../../crates/weibo2gphotos/src/desktop/ui/state.rs) (the editable draft state) rendered by [`render_overrides_fields`](../../../crates/weibo2gphotos/src/desktop/ui/curate_tools.rs) (with DTOs in [`desktop/types.rs`](../../../crates/weibo2gphotos/src/desktop/types.rs) and [`desktop/config_service.rs`](../../../crates/weibo2gphotos/src/desktop/config_service.rs)); global `config.toml` settings are edited directly as a file, not in the Studio — except `[desktop]` preferences, which the Studio edits and saves via `desktop/config_service.rs`.
5. Add round-trip and validation tests in [`config_and_sort_tests.rs`](../../../crates/w2g-core/tests/config_and_sort_tests.rs) and [`db_tests.rs`](../../../crates/w2g-db/tests/db_tests.rs).

### 3. Add a `state.sqlite3` query or secondary index

1. Keep all SQLite table definitions, indexes ([`schema.rs`](../../../crates/w2g-db/src/schema.rs)), row types ([`rows.rs`](../../../crates/w2g-db/src/rows.rs)), and transactions inside `w2g-db`. Add read queries under [`queries/mod.rs`](../../../crates/w2g-db/src/queries/mod.rs) or write methods in the owning store module (store list lives in [`lib.rs`](../../../crates/w2g-db/src/lib.rs) exports).
2. Never full-scan `photos` for routine queries: add any needed index in [`schema.rs`](../../../crates/w2g-db/src/schema.rs) (SQLite maintains it transactionally); bump `PRAGMA user_version` handling only via `SCHEMA_VERSION`.
3. Re-export public types and methods from [`crates/w2g-db/src/lib.rs`](../../../crates/w2g-db/src/lib.rs) and add offline `TempDir` tests in [`db_tests.rs`](../../../crates/w2g-db/tests/db_tests.rs).

### 4. Change the native `egui` Desktop Studio UI or IPC

For layout or interaction fixes, use [w2g-test-quality](../w2g-test-quality/SKILL.md#test-studio-layout-and-interactions) to reproduce the bug with Studio's style before changing the UI. Follow the backend steps below only when the feature needs them.

1. Define DTOs in [`desktop/types.rs`](../../../crates/weibo2gphotos/src/desktop/types.rs) and add any CLI-facing `AppBackend` trait method + pure-`std` loopback IPC command in [`desktop/ipc_server.rs`](../../../crates/weibo2gphotos/src/desktop/ipc_server.rs) (or a version-cached `*_blocking` helper on `DashboardState` in [`desktop/dashboard_cache.rs`](../../../crates/weibo2gphotos/src/desktop/dashboard_cache.rs) for read-only telemetry). Every loopback IPC command requires the per-launch `session_token`.
2. Implement synchronous `*_sync` methods (and `impl AppBackend` delegation) on `DesktopRuntime` in [`desktop/runtime.rs`](../../../crates/weibo2gphotos/src/desktop/runtime.rs) (plus [`desktop/jobs.rs`](../../../crates/weibo2gphotos/src/desktop/jobs.rs) / [`desktop/jobs_maintenance.rs`](../../../crates/weibo2gphotos/src/desktop/jobs_maintenance.rs) for background jobs).
3. Run blocking DB, network, or config operations on background worker threads in [`desktop/ui/worker.rs`](../../../crates/weibo2gphotos/src/desktop/ui/worker.rs) communicating back to `egui` via `mpsc` channels and `egui::Context::request_repaint()` so the 60 fps GUI thread never stalls.
4. Render the UI in the owning native `egui` workspace (`Dashboard`, `Issues`, `Photos`, `Albums`, `Settings`, or `Ctrl+K` Quick Launcher) under [`desktop/ui/mod.rs`](../../../crates/weibo2gphotos/src/desktop/ui/mod.rs) and [`desktop/ui/state.rs`](../../../crates/weibo2gphotos/src/desktop/ui/state.rs), respecting `is_dirty` confirmation guards, `<= 120` lines per function, and zero `println!`/`eprintln!`.
5. Test UI interactions in the owning module without opening live OS windows. For backend changes, extend the relevant offline suite, such as [`dashboard_cache_tests.rs`](../../../crates/weibo2gphotos/tests/dashboard_cache_tests.rs), [`cover_picker_tests.rs`](../../../crates/w2g-sync/tests/cover_picker_tests.rs) or [`desktop_tests.rs`](../../../crates/weibo2gphotos/tests/desktop_tests.rs).

### 5. Add a Google Photos first-party RPC

1. Encode/decode binary Protobuf payloads in [`rpc/protocol.rs`](../../../crates/w2g-gphotos/src/rpc/protocol.rs) using `#[derive(prost::Message)]` (or `prost::encoding`-backed `ProtoWriter`/`ProtoReader` and `SpecNode` in [`proto.rs`](../../../crates/w2g-gphotos/src/proto.rs)), and JSPB payloads with `serde_json`.
2. Add the endpoint URL constant and transport call in [`rpc/transport.rs`](../../../crates/w2g-gphotos/src/rpc/transport.rs) and [`rpc/backend.rs`](../../../crates/w2g-gphotos/src/rpc/backend.rs), choosing the right `PriorityGate` tier (`rpc/gate.rs`) and retry policy.
3. Expose the domain helper in [`rpc/client.rs`](../../../crates/w2g-gphotos/src/rpc/client.rs) or the owning module at the crate root ([`collections.rs`](../../../crates/w2g-gphotos/src/collections.rs), [`search.rs`](../../../crates/w2g-gphotos/src/search.rs), [`archive.rs`](../../../crates/w2g-gphotos/src/archive.rs), [`trash.rs`](../../../crates/w2g-gphotos/src/trash.rs)).
4. Add wire-format tests in [`rpc_protocol_test.rs`](../../../crates/w2g-gphotos/tests/rpc_protocol_test.rs) and mocked transport tests in [`rpc_transport_test.rs`](../../../crates/w2g-gphotos/tests/rpc_transport_test.rs) or [`fe_maintenance_rpc_test.rs`](../../../crates/w2g-gphotos/tests/fe_maintenance_rpc_test.rs).
5. Document endpoint, wire format, and quota bucket in [`gphotos-rpc.md`](../../../docs/reference/gphotos-rpc.md).
