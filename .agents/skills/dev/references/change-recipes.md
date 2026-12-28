# Focused development recipes

For existing contracts, trace callers and tests; update affected guidance.

## CLI commands

1. Reuse [`OutputArgs`](../../../../crates/weibo2gphotos/src/cli.rs) for
   structured reports.
2. Include the command in `Commands::output_format` and route it in
   [`dispatch.rs`](../../../../crates/weibo2gphotos/src/cli/dispatch.rs).
   Reuse the [lock and logging helpers](../../../../crates/weibo2gphotos/src/cli/dispatch/locks.rs)
   in the handler. Skip `setup_logging` on read-only commands.
3. Use `OutputFormat::write` with the same serializable payload for both
   formats. Route handler errors through `CliIo::emit_failure`.
4. Test both encodings, stderr and exit codes offline with `run_with_args_io` in
   [`maintenance_cli.rs`](../../../../crates/weibo2gphotos/tests/it/maintenance_cli.rs)
   or [`cli_weibo.rs` tests](../../../../crates/weibo2gphotos/tests/it/cli_weibo.rs).

## Settings and album overrides

1. Define [defaults](../../../../crates/w2g-core/src/config_profiles/schema.rs)
   and [validation](../../../../crates/w2g-core/src/config_profiles/validation.rs).
   Add overrides in
   [`album_profile.rs`](../../../../crates/w2g-core/src/config_profiles/album_profile.rs).
   For global settings, update
   [`config.example.toml`](../../../../config.example.toml)
   and load the setting in [`config.rs`](../../../../crates/w2g-core/src/config.rs)
   or
   [`desktop_config.rs`](../../../../crates/w2g-platform/src/desktop_config.rs)
   for `[desktop]`.
2. Trace album overrides through
   [`StoredAlbum`](../../../../crates/w2g-db/src/rows.rs) and
   [`crud.rs`](../../../../crates/w2g-db/src/albums/crud.rs). The overrides use a
   JSON column, so a new field alone needs no schema change.
3. For global library pages, follow the [draft, view and persistence map](../../../../docs/CODEBASE_MAP.md#task-map).
   For per-album or desktop settings, update the
   [album draft](../../../../crates/w2g-studio-albums/src/draft.rs),
   [settings drafts](../../../../crates/w2g-studio-settings/src/state.rs),
   [settings views](../../../../crates/w2g-studio-settings/src/view),
   [settings DTOs](../../../../crates/w2g-desktop/src/types/settings.rs) and
   [persistence](../../../../crates/w2g-desktop/src/config_service.rs) as
   needed.
4. Keep
   [profile documentation](../../../../docs/design/configuration-and-profiles.md#per-album-profiles)
   aligned with setting ownership. Link to the
   [canonical defaults](../../../../config.example.toml).
5. Add round-trip and validation tests in
   [`config_and_sort.rs`](../../../../crates/w2g-core/tests/it/config_and_sort.rs)
   and [`it/main.rs`](../../../../crates/w2g-db/tests/it/main.rs).

## Database queries and indexes

1. Keep all SQLite table definitions, indexes
   ([`schema.rs`](../../../../crates/w2g-db/src/schema.rs)), row types
   ([`rows.rs`](../../../../crates/w2g-db/src/rows.rs)), and transactions inside
   `w2g-db`. Add read queries under
   [`queries.rs`](../../../../crates/w2g-db/src/queries.rs) or write
   methods in the owning store module (store list lives in
   [`lib.rs`](../../../../crates/w2g-db/src/lib.rs) exports).
2. Never full-scan `photos` for routine queries: add any needed index in
   [`schema.rs`](../../../../crates/w2g-db/src/schema.rs) (SQLite maintains it
   transactionally); bump `PRAGMA user_version` handling only via
   `SCHEMA_VERSION`.
3. Re-export public types and methods from
   [`crates/w2g-db/src/lib.rs`](../../../../crates/w2g-db/src/lib.rs) and add
   offline `TempDir` tests in
   [`it/main.rs`](../../../../crates/w2g-db/tests/it/main.rs).
4. Hold the DB run lock for `SyncDatabase::open` on shared libraries. Use
   `open_existing` for writes that must never create a file. Test that both
   reject incompatible databases without changing them.

## Studio UI and IPC

For UI changes, start with the affected control and preserve native behavior.
Follow the backend steps only when the feature needs them.

1. Define DTOs in the owning [types module](../../../../crates/w2g-desktop/src/types),
   re-export them from [`types.rs`](../../../../crates/w2g-desktop/src/types.rs) and
   add any CLI-facing `AppBackend` trait method + pure-`std` loopback IPC
   command in
   [`ipc_server.rs`](../../../../crates/w2g-desktop/src/ipc_server.rs)
   (or a version-cached `*_blocking` helper on `DashboardState` in
   [`dashboard_cache.rs`](../../../../crates/w2g-desktop/src/dashboard_cache.rs)
   for read-only telemetry). Every loopback IPC command requires the per-launch
   `session_token`.
2. Implement synchronous `DesktopRuntime` methods in the owning
   [runtime module](../../../../crates/w2g-desktop/src/runtime) and delegate from
   [`impl AppBackend`](../../../../crates/w2g-desktop/src/runtime.rs).
   Check [worker slots](../../../../crates/w2g-desktop/src/jobs/slots.rs) and
   [maintenance lanes](../../../../crates/w2g-desktop/src/jobs/maintenance_lane.rs)
   for background jobs.
3. Run blocking DB, network or config operations through GPUI's background
   executor. Apply results through the owning UI entity; do not block the window
   thread or publish stale results.
4. Update the owning workspace crate (`w2g-studio-albums`, `w2g-studio-photos`,
   `w2g-studio-settings`, `w2g-studio-monitor`) or shell
   ([`w2g-studio`](../../../../crates/w2g-studio/src/root.rs)).
   Preserve typed routes, unsaved-edit confirmation and keyboard focus.
5. Test UI interactions in the owning module with synthetic data.
   For backend changes, extend the relevant offline suite, such as
   [`dashboard_cache.rs`](../../../../crates/w2g-desktop/tests/it/dashboard_cache.rs),
   [`cover_picker.rs`](../../../../crates/w2g-sync/tests/it/cover_picker.rs)
   or
   [`desktop.rs`](../../../../crates/w2g-desktop/tests/it/desktop.rs).

## Google Photos RPCs

1. Add typed Protobuf or JSPB codecs in the relevant
   [protocol module](../../../../crates/w2g-gphotos/src/rpc/protocol). Export them
   from [`rpc/protocol.rs`](../../../../crates/w2g-gphotos/src/rpc/protocol.rs).
   Reuse [`proto.rs`](../../../../crates/w2g-gphotos/src/proto.rs) for
   field-driven Protobuf.
2. Add the endpoint URL constant and transport call in
   [`endpoints.rs`](../../../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs).
   Re-export the constant from
   [`transport.rs`](../../../../crates/w2g-gphotos/src/rpc/transport.rs) and wire
   [`rpc/backend.rs`](../../../../crates/w2g-gphotos/src/rpc/backend.rs). Choose
   the right `PriorityGate` tier (`rpc/gate.rs`) and retry policy.
3. Expose the domain helper in
   [`rpc/client/`](../../../../crates/w2g-gphotos/src/rpc/client) or the
   owning module at the crate root
   ([`collections.rs`](../../../../crates/w2g-gphotos/src/collections.rs),
   [`search.rs`](../../../../crates/w2g-gphotos/src/search.rs),
   [`archive.rs`](../../../../crates/w2g-gphotos/src/archive.rs),
   [`trash.rs`](../../../../crates/w2g-gphotos/src/trash.rs)).
4. Add wire-format tests in
   [`rpc_protocol.rs`](../../../../crates/w2g-gphotos/tests/it/rpc_protocol.rs)
   and mocked transport tests in
   [`rpc_transport.rs`](../../../../crates/w2g-gphotos/tests/it/rpc_transport.rs)
   or
   [`fe_maintenance_rpc.rs`](../../../../crates/w2g-gphotos/tests/it/fe_maintenance_rpc.rs).
5. Document endpoint, wire format, and quota bucket in
   [`gphotos-rpc.md`](../../../../docs/reference/gphotos-rpc.md).
