---
name: dev
description: >-
  Develop, test, and extend Weibo2GPhotos: fast crate-scoped Rust checks, the
  full cargo gate, cargo check-versions, cargo check-docs, cargo xtask check-fixtures, pure-Rust Git hooks, and exact cross-layer
  checklists for adding CLI commands, config.toml keys, state.sqlite3 queries,
  Desktop Studio features/IPC routes, or Google Photos RPCs.
---

# Development workflow and change recipes

## Work on a public change

Follow [the contribution workflow](../../../CONTRIBUTING.md), including the
[publication checklist](../../../CONTRIBUTING.md#publish-a-pull-request)
and [security precautions](../../../SECURITY.md#protect-your-account-and-library)
before running tools from a fork. Review the staged diff and all outgoing
commits before publishing.

## Checks and Git hooks

Use [development checks](../../../CONTRIBUTING.md#development-tools). Start
with the affected package and reproduce the full [quality gate](../../../docs/design/architecture.md#quality-gate)
before pushing. Use [`cargo check-versions`](../../../docs/design/architecture.md#local-version-check)
only when its online diagnostics are useful, and follow the
[version policy](../../../docs/design/architecture.md#technology-and-version-policy).

```powershell
$crate = 'weibo2gphotos' # replace with the affected package
cargo clippy -p $crate --all-targets -- -D warnings
cargo test -p $crate
cargo gate --json
```

The [Git hooks](../../../README.md#run-checks) reject staged runtime files
such as `state.sqlite3*`, `config.toml`, locks and caches. They normalize LF,
run the applicable checks and validate the Conventional Commits subject.
For manual verification, check the active build and data paths. Check for
active work before restarting and verify application state afterward.

## Change recipes

Follow the Rust-first architecture and four-layer crate rules in [`architecture.md`](../../../docs/design/architecture.md#rust-first-architecture) and the strict lint rules in [`AGENTS.md`](../../../AGENTS.md#edit-and-verify). Apply the same-commit documentation rule in [`AGENTS.md`](../../../AGENTS.md#edit-and-verify) to every recipe before finishing. Verify every change with `cargo gate`.

**Semantic review at change time.** For contract-bearing changes, check affected documentation claims against behavior and tests before finishing; escalate consequential or ambiguous changes for independent review.

When updating a skill, keep the decisions and safeguards that apply across tasks. Put specific reproductions in tests and link to the owning documentation for implementation details.

### 1. Add or modify a CLI subcommand

1. Flatten `OutputArgs` into each operational command for mutually exclusive `--json` and `--toon` flags in [`cli/mod.rs`](../../../crates/weibo2gphotos/src/cli/mod.rs).
2. Include the command in `Commands::output_format` and wire locks, logging and dispatch in [`dispatch.rs`](../../../crates/weibo2gphotos/src/cli/dispatch.rs). Skip `setup_logging` on read-only commands.
3. Use `OutputFormat::write` with the same serializable payload for both formats. Route handler errors through `CliIo::emit_failure`.
4. Test both encodings, stderr and exit codes offline with `run_with_args_io` in [`progress_maintenance_cli.rs`](../../../crates/weibo2gphotos/tests/progress_maintenance_cli.rs) or [`cli_weibo.rs` tests](../../../crates/weibo2gphotos/tests/cli_weibo.rs).
5. Update the subcommand list in [`README.md`](../../../README.md#run) and any affected workflows.

### 2. Add a global `config.toml` key or DB-native album override

1. Define defaults and validation in [`config_profiles.rs`](../../../crates/w2g-core/src/config_profiles.rs). For global settings, update [`config.example.toml`](../../../config.example.toml) and load the setting in [`config.rs`](../../../crates/w2g-core/src/config.rs) or [`desktop_config.rs`](../../../crates/weibo2gphotos/src/platform/desktop_config.rs) for `[desktop]`.
2. Trace album overrides through [`StoredAlbum`](../../../crates/w2g-db/src/rows.rs) and [`albums.rs`](../../../crates/w2g-db/src/albums.rs). The overrides use a JSON column, so a new field alone needs no schema change.
3. For settings editable in Studio, update the [draft](../../../crates/weibo2gphotos/src/desktop/ui/state.rs), [editor](../../../crates/weibo2gphotos/src/desktop/ui/curate_tools.rs), [DTOs](../../../crates/weibo2gphotos/src/desktop/types.rs) and [persistence](../../../crates/weibo2gphotos/src/desktop/config_service.rs) as needed.
4. Keep [profile documentation](../../../docs/design/configuration-and-profiles.md#per-album-profiles) aligned with setting ownership. Link to the [canonical defaults](../../../config.example.toml).
5. Add round-trip and validation tests in [`config_and_sort_tests.rs`](../../../crates/w2g-core/tests/config_and_sort_tests.rs) and [`db_tests.rs`](../../../crates/w2g-db/tests/db_tests.rs).

### 3. Add a `state.sqlite3` query or secondary index

1. Keep all SQLite table definitions, indexes ([`schema.rs`](../../../crates/w2g-db/src/schema.rs)), row types ([`rows.rs`](../../../crates/w2g-db/src/rows.rs)), and transactions inside `w2g-db`. Add read queries under [`queries/mod.rs`](../../../crates/w2g-db/src/queries/mod.rs) or write methods in the owning store module (store list lives in [`lib.rs`](../../../crates/w2g-db/src/lib.rs) exports).
2. Never full-scan `photos` for routine queries: add any needed index in [`schema.rs`](../../../crates/w2g-db/src/schema.rs) (SQLite maintains it transactionally); bump `PRAGMA user_version` handling only via `SCHEMA_VERSION`.
3. Re-export public types and methods from [`crates/w2g-db/src/lib.rs`](../../../crates/w2g-db/src/lib.rs) and add offline `TempDir` tests in [`db_tests.rs`](../../../crates/w2g-db/tests/db_tests.rs).

### 4. Change the native `egui` Desktop Studio UI or IPC

For layout or interaction fixes, use [w2g-test-quality](../w2g-test-quality/SKILL.md#test-studio-layout-and-interactions) to reproduce the bug with Studio's style before changing the UI. Follow the backend steps below only when the feature needs them.

1. Define DTOs in [`desktop/types.rs`](../../../crates/weibo2gphotos/src/desktop/types.rs) and add any CLI-facing `AppBackend` trait method + pure-`std` loopback IPC command in [`desktop/ipc_server.rs`](../../../crates/weibo2gphotos/src/desktop/ipc_server.rs) (or a version-cached `*_blocking` helper on `DashboardState` in [`desktop/dashboard_cache.rs`](../../../crates/weibo2gphotos/src/desktop/dashboard_cache.rs) for read-only telemetry). Every loopback IPC command requires the per-launch `session_token`.
2. Implement synchronous `*_sync` methods (and `impl AppBackend` delegation) on `DesktopRuntime` in [`desktop/runtime.rs`](../../../crates/weibo2gphotos/src/desktop/runtime.rs) (plus [`desktop/jobs.rs`](../../../crates/weibo2gphotos/src/desktop/jobs.rs) / [`desktop/jobs_maintenance.rs`](../../../crates/weibo2gphotos/src/desktop/jobs_maintenance.rs) for background jobs).
3. Run blocking DB, network, or config operations on background worker threads in [`desktop/ui/worker.rs`](../../../crates/weibo2gphotos/src/desktop/ui/worker.rs) communicating back to `egui` via `mpsc` channels and `egui::Context::request_repaint()` to keep blocking work off the GUI thread.
4. Render the UI in the owning native `egui` workspace (`Dashboard`, `Issues`, `Photos`, `Albums`, `Settings`, or `Ctrl+K` Quick Launcher) under [`desktop/ui/mod.rs`](../../../crates/weibo2gphotos/src/desktop/ui/mod.rs) and [`desktop/ui/state.rs`](../../../crates/weibo2gphotos/src/desktop/ui/state.rs), respecting `is_dirty` confirmation guards, `<= 120` lines per function, and zero `println!`/`eprintln!`.
5. Test UI interactions in the owning module without opening live OS windows. For backend changes, extend the relevant offline suite, such as [`dashboard_cache_tests.rs`](../../../crates/weibo2gphotos/tests/dashboard_cache_tests.rs), [`cover_picker_tests.rs`](../../../crates/w2g-sync/tests/cover_picker_tests.rs) or [`desktop_tests.rs`](../../../crates/weibo2gphotos/tests/desktop_tests.rs).

### 5. Add a Google Photos first-party RPC

1. Add typed Protobuf or JSPB codecs in [`rpc/protocol.rs`](../../../crates/w2g-gphotos/src/rpc/protocol.rs). Reuse [`proto.rs`](../../../crates/w2g-gphotos/src/proto.rs) for field-driven Protobuf.
2. Add the endpoint URL constant and transport call in [`rpc/transport.rs`](../../../crates/w2g-gphotos/src/rpc/transport.rs) and [`rpc/backend.rs`](../../../crates/w2g-gphotos/src/rpc/backend.rs), choosing the right `PriorityGate` tier (`rpc/gate.rs`) and retry policy.
3. Expose the domain helper in [`rpc/client.rs`](../../../crates/w2g-gphotos/src/rpc/client.rs) or the owning module at the crate root ([`collections.rs`](../../../crates/w2g-gphotos/src/collections.rs), [`search.rs`](../../../crates/w2g-gphotos/src/search.rs), [`archive.rs`](../../../crates/w2g-gphotos/src/archive.rs), [`trash.rs`](../../../crates/w2g-gphotos/src/trash.rs)).
4. Add wire-format tests in [`rpc_protocol_test.rs`](../../../crates/w2g-gphotos/tests/rpc_protocol_test.rs) and mocked transport tests in [`rpc_transport_test.rs`](../../../crates/w2g-gphotos/tests/rpc_transport_test.rs) or [`fe_maintenance_rpc_test.rs`](../../../crates/w2g-gphotos/tests/fe_maintenance_rpc_test.rs).
5. Document endpoint, wire format, and quota bucket in [`gphotos-rpc.md`](../../../docs/reference/gphotos-rpc.md).
