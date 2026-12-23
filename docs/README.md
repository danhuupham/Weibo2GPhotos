# Documentation

[Project home](../README.md) · [User guide](user-guide.md) ·
[Codebase map](CODEBASE_MAP.md) · [Design decisions](#design-decisions) ·
[Reference](#reference) · [For agents](#for-agents) ·
[Writing rules](#writing-rules)

## Where to look

| I want to… | Start here |
| :--- | :--- |
| Set up the app | [Windows x64 Studio and CLI](../README.md#build) · [Linux x86_64 CLI](../README.md#headless-linux-x86_64) · [Linux Studio](../README.md#build-linux-studio) · [Check credentials](user-guide.md#check-your-settings) |
| Run a sync | [Preview on Windows](../README.md#preview-one-album) · [Preview on Linux](../README.md#set-up-linux-sync) · [Schedules](../README.md#configure-schedules-and-windows-startup-from-the-cli) |
| Fix a problem | [Check settings](user-guide.md#check-your-settings) · [Troubleshooting](user-guide.md#troubleshooting) |
| Manage a library | [Album commands](user-guide.md#inspect-albums-and-photos) · [Preview changes](user-guide.md#preview-album-and-photo-changes) · [State database](design/storage-and-run-safety.md#the-state-database) |
| Change the code | [Find the owning module](CODEBASE_MAP.md#task-map) · [Choose offline tests](CODEBASE_MAP.md#offline-tests) · [Run checks](../README.md#run-checks) |
| Work with an agent | [Agent workflow](#for-agents) · [Shared skills](#shared-agent-skills) |

## Design decisions

Each record explains a choice, the problem it solves and the rules that follow.
Use the page links to explore a topic or jump to a specific decision.

### Index of decisions

#### Sync pipeline

| Stage | Decisions |
| :--- | :--- |
| [Sync policy](design/sync-policy-boundaries.md) | [Proposed run policy](design/sync-policy-boundaries.md#run-policy) |
| [Configuration](design/configuration-and-profiles.md) | [Per-album profiles](design/configuration-and-profiles.md#per-album-profiles) · [Search-based trash](design/configuration-and-profiles.md#search-based-trash) · [Archive staging](design/configuration-and-profiles.md#archive-staging-and-manual-archive-cleanup) |
| [Discovery](design/discovery-and-queue.md) | [Resume a crawl](design/discovery-and-queue.md#incremental-catch-up-and-discovery-resumption) · [Feed triggers](design/discovery-and-queue.md#fast-feed-trigger-discovery-and-slow-reconciliation) · [Image wall](design/discovery-and-queue.md#desktop-image-wall-indexing) · [Pending queue](design/discovery-and-queue.md#index-first-discovery-and-the-durable-pending-queue) · [Prefetch](design/discovery-and-queue.md#the-prefetched-batch-pipeline) |
| [Screening](design/screening-and-deduplication.md) | [YuNet face detection](design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection) · [Visual duplicates](design/screening-and-deduplication.md#visual-deduplication-via-phash) · [Aspect ratios](design/screening-and-deduplication.md#photographic-aspect-ratio-filtering) · [GIFs](design/screening-and-deduplication.md#gif-filtering) |
| [Media formats](design/media-formats.md) | [File names](design/media-formats.md#file-names) · [EXIF and time zones](design/media-formats.md#exif-timestamps-and-the-display-time-zone) · [Photo order](design/media-formats.md#photo-order-inside-a-post) · [Live Photos](design/media-formats.md#live-photo-muxing) · [Clip sources](design/media-formats.md#companion-clip-sources) · [Clip failures](design/media-formats.md#companion-clip-failures) |
| [Uploads](design/uploading-and-albums.md) | [Album identity](design/uploading-and-albums.md#google-photos-album-deduplication) · [Batch commit](design/uploading-and-albums.md#batch-commit-and-in-memory-media) · [Sessions](design/uploading-and-albums.md#direct-uploads-and-session-pooling) · [Remote duplicates](design/uploading-and-albums.md#the-remote-duplicate-guard) · [Background work](design/uploading-and-albums.md#post-batch-background-work) · [Year shards](design/uploading-and-albums.md#year-sharded-overflow-albums) |
| [Metadata](design/metadata-and-covers.md) | [Photo score](design/metadata-and-covers.md#the-photo-score) · [Cover list](design/metadata-and-covers.md#the-cover-list) · [Cover review](design/metadata-and-covers.md#the-cover-review) · [Album order](design/metadata-and-covers.md#album-sort-order) · [Captions and favorites](design/metadata-and-covers.md#captions-and-favorites) |

#### Application and workspace

| Area | Decisions |
| :--- | :--- |
| [Desktop Studio](design/desktop-studio-ui.md) | [Architecture](design/desktop-studio-ui.md#studio-architecture) · [Shortcuts](design/desktop-studio-ui.md#shell-layout-and-shortcuts) · [Runtime and verification](design/desktop-studio-ui.md#runtime-and-verification) · [Workspaces](design/desktop-studio-ui.md#workspaces-and-modals) · [Fonts and workers](design/desktop-studio-ui.md#fonts-textures-and-background-workers) · [Window/tray safety](design/desktop-studio-ui.md#window-tray-and-loopback-ipc-safety) |
| [Operations](design/operations.md) | [Sessions and pacing](design/operations.md#pacing-and-session-verification) · [Logs](design/operations.md#logging-and-encoding) · [Shutdown](design/operations.md#graceful-shutdown) · [CDN](design/operations.md#sina-cdn-ingestion) · [Progress](design/operations.md#the-periodic-progress-report) · [Studio and IPC](design/operations.md#desktop-studio-lifecycle-and-ipc-control) · [Startup and schedules](design/operations.md#built-in-scheduler-and-windows-startup) |
| [Storage](design/storage-and-run-safety.md) | [State database](design/storage-and-run-safety.md#the-state-database) · [Run safety](design/storage-and-run-safety.md#run-safety) |
| [Architecture](design/architecture.md) | [Rust-first architecture](design/architecture.md#rust-first-architecture) · [Technology and version policy](design/architecture.md#technology-and-version-policy) · [Crate layers](design/architecture.md#four-layer-crate-topology) · [Lint policy](design/architecture.md#strict-lint-governance) |

## Reference

Use the guides for protocol details and the source files for exact flags, keys
and schema definitions.

| Topic | Look up |
| :--- | :--- |
| Google Photos | [Authentication](reference/gphotos-rpc.md#authentication-and-request-headers) · [RPC endpoints](reference/gphotos-rpc.md#endpoint-catalog) · [Rate limits](reference/gphotos-rpc.md#quota-buckets-and-rate-limits) · [Where limits are set](reference/gphotos-rpc.md#where-limits-and-pacing-are-set) · [Search schema](reference/gphotos-rpc.md#search-query-schema-and-server-behavior) |
| Sina CDN (`sinaimg.cn`) | [Image sizes](reference/sina-cdn.md#size-prefixes) · [URL format](reference/sina-cdn.md#request-shape) · [Where sizes are set](reference/sina-cdn.md#where-the-sizes-are-set) |
| CLI | [Commands and flags](../crates/weibo2gphotos/src/cli/mod.rs) |
| Global settings (`config.toml`) | [Example TOML](../config.example.toml) · [Loader](../crates/w2g-core/src/config.rs) · [Profiles](../crates/w2g-core/src/config_profiles.rs) · [Desktop preferences](../crates/weibo2gphotos/src/platform/desktop_config.rs) |
| SQLite (`state.sqlite3`) | [Schema and indexes](../crates/w2g-db/src/schema.rs) · [`SCHEMA_VERSION`](../crates/w2g-core/src/constants.rs) · [`require_current_schema`](../crates/w2g-db/src/readonly.rs) |

## For agents

1. Start with [`AGENTS.md`](../AGENTS.md) for project rules, state protection
   and verification. Select the [skill](#shared-agent-skills) that matches the
   task.
2. Find the task in [`docs/CODEBASE_MAP.md`](CODEBASE_MAP.md#task-map). Read the
   linked decision and its **Where it lives** section for implementation
   details.
3. Check exact names against the [source files](#reference). Use the
   [focused test commands](CODEBASE_MAP.md#focused-routes) or
   [offline suites](CODEBASE_MAP.md#offline-tests) for the affected crate.
4. For documentation changes, follow the [writing rules](#writing-rules) and run
   `cargo check-docs`.

## Shared agent skills

Antigravity, Codex and OpenCode discover these workflows in
[`.agents/skills/`](../.agents/skills/).

| Skill | Use it to |
| :--- | :--- |
| [auth-and-verify](../.agents/skills/auth-and-verify/SKILL.md) | Verify access and set up credentials in the Windows keyring or as mounted files on Linux. |
| [sync-ops](../.agents/skills/sync-ops/SKILL.md) | Run or scope a sync, inspect status and logs, and stop a run on Windows or Linux. |
| [library-ops](../.agents/skills/library-ops/SKILL.md) | Verify names, choose UIDs, curate covers, maintain the database and manage trash or restores. |
| [dev](../.agents/skills/dev/SKILL.md) | Run checks and hooks or change the CLI, settings, database queries, GPUI Studio or RPCs. |
| [w2g-impact-review](../.agents/skills/w2g-impact-review/SKILL.md) | Trace a proposed change through callers, mocks, tests and documentation. |
| [w2g-test-quality](../.agents/skills/w2g-test-quality/SKILL.md) | Assess test gaps, scope mutations and test pHash, Studio and CLI behavior offline. |
| [gpui-kit](../.agents/skills/gpui-kit/SKILL.md) | Build GPUI Kit Studio screens: components, state, theming, window overlays and UI tests. Vendored from `longbridge/gpui-kit`; see [`skills-lock.json`](../skills-lock.json). |
| [gpui-kit-design-guides](../.agents/skills/gpui-kit-design-guides/SKILL.md) | Apply the GPUI Kit design guides to Studio layout, spacing, hierarchy, color, density and interaction states. Vendored from `longbridge/gpui-kit`; see [`skills-lock.json`](../skills-lock.json). |

The [library workflow](../.agents/skills/library-ops/SKILL.md) also covers
`check-db`, `vacuum`, `reset-account`, `set-sort-order`, `search-and-trash`,
`search-and-archive`, `archive-to-trash` and `restore-trash`.

### Workspace Rust MCP servers

Open the repository root in each client. Install the servers once on PATH and
build the guard.

```powershell
rustup component add rust-analyzer
cargo install --locked rust-analyzer-mcp docsrs-mcp
cargo build --release -p w2g-guard-hook
```

| Client | Project files | Verify in a new session |
| :--- | :--- | :--- |
| Antigravity | [MCP](../.agents/mcp_config.json) and [hooks](../.agents/hooks.json) | Open `/mcp` for workspace connections and `/hooks` for the guard. The [docs.rs launcher](../.agents/docsrs.ps1) answers the initial discovery probe before forwarding the initialization handshake. |
| Codex | [MCP](../.codex/config.toml) and [hooks](../.codex/hooks.json) | In a trusted project, inspect `/mcp` and review the guard in `/hooks`. Codex skips untrusted hooks. Review again after a hook definition changes. |
| OpenCode V2 | [MCP and permissions](../opencode.json) and [guard plugin](../.opencode/plugins/w2g-guard/guard-logic.js) | Run `opencode reload` then `opencode mcp list` from the project. |

Check that `rust-dev_analyzer` resolves Rust references after indexing and that
`rust-dev_docsrs` returns the version from `Cargo.lock`. Use public crate names
only for remote lookups. The optional `ast-grep outline` command summarizes a
Rust file before reading its implementations. Personal skills can live under
`~/.agents/skills/`.

The guard checks patch targets, including rename destinations. If the executable
is unavailable, the fallback denies known sensitive targets and returns
`force_ask` for other patches. Codex and OpenCode block `force_ask` decisions.
Antigravity receives the native decision. These hooks cover specific tool calls
and cannot isolate other processes.

## How a decision is written

Use this outline for each decision. Omit sections that have no content.
For long rule lists, replace **Rules** with descriptive level-three headings.

```markdown

## Decision name

**Decision.** State what the pipeline does in one or two sentences.

**Context.** Explain the problem in one short paragraph.

**Rules.**

- State one invariant per bullet.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `key` | `value` | What the setting changes |

**Consequences.**

- Describe one trade-off or limitation per bullet.

**Where it lives.** Link to the source module and describe its responsibility.
```

## Writing rules

Follow the project rules below, then the
[Google developer documentation style guide](https://developers.google.com/style).
Use Merriam-Webster for spelling questions that neither covers.

Wrap prose at 80 columns; keep links, headings, tables and code intact. See the
[Google Markdown style guide](https://google.github.io/styleguide/docguide/style.html#80).

### Keep facts in one place

- **Link to the owner.** Keep the full default inventory on its canonical page:
  link to [`config.example.toml`](../config.example.toml) for global defaults,
  and keep crate lists and RPC constants on their owner pages. A decision-local
  **Tuning** table may restate the values that decision owns. Skills may restate
  operational constants only when standalone operability matters, each with a
  link to the canonical owner; verify restated values against the owner when
  editing.
- **Avoid hardcoded counts.** Link to [`default-members`](../Cargo.toml) or
  [CLI definitions](../crates/weibo2gphotos/src/cli/mod.rs) when describing what
  the workspace includes.
- **Explain decisions and contracts.** Put function details in Rustdoc (`///` or
  `//!`) so `cargo doc` checks them.

### Make pages easy to scan

- **Use [descriptive headings](https://developers.google.com/style/headings).**
  Start tasks with a verb and name concepts directly. Keep the heading levels in
  order.
- **Keep [lists](https://developers.google.com/style/lists) parallel.** Number
  steps when order matters. Give each bullet one idea and at most two sentences.
- **Use [tables](https://developers.google.com/style/tables) for comparisons.**
  Give thresholds, bounds, options and mappings short column names. Keep
  runnable examples in separate code blocks.
- **Highlight important warnings.** Reserve
  [GitHub alerts](https://docs.github.com/en/get-started/writing-on-github/getting-started-with-writing-and-formatting-on-github/basic-writing-and-formatting-syntax#alerts)
  for information that readers need before taking an action.
- **Write [plain sentences](https://developers.google.com/style/highlights).**
  Avoid chains of dashes, semicolons and historical asides.
- **Keep raw Markdown useful.** Explain
  [Mermaid diagrams](https://docs.github.com/en/get-started/writing-on-github/working-with-advanced-formatting/creating-diagrams)
  in nearby text. Keep command names, source paths and flags searchable in the
  section that uses them.
- **Check links and paths.** Use backticks for identifiers, keys and paths. Link
  to current modules with relative links such as
  [`config.rs`](../crates/w2g-core/src/config.rs).

### Automated drift checks (`cargo gate`)

The [quality gate](design/architecture.md#quality-gate) checks documentation
against the repository.

| What can drift | Check |
| :--- | :--- |
| Example settings and `ConfigDocument::default()` | [Configuration tests](../crates/w2g-core/tests/config_and_sort_tests.rs) |
| README subcommands and Clap's `Cli` | [CLI tests](../crates/weibo2gphotos/tests/progress_maintenance_cli.rs) |
| Markdown links, path separators, anchors, source paths, crate table and page indexes | [`cargo check-docs`](../crates/xtask/src/check_docs.rs) |
| Private album labels, UIDs, and media IDs in fixtures | [`cargo xtask check-fixtures`](../crates/xtask/src/check_fixtures.rs) |
| Links to Rust symbols | `cargo doc --workspace --no-deps` with `RUSTDOCFLAGS = "-D warnings"` |
