# Weibo2GPhotos agent guide

Rust-first sync app: Windows x64 (MSVC) Desktop Studio and CLI, plus a headless Linux x86_64 CLI (edition 2024, `rusqlite` bundled in `w2g-db`, YuNet ONNX via `ort` with DirectML or CPU on Windows and CPU on Linux, `prost` Google Photos RPCs, native GPUI Studio, with an opt-in `gpui-studio` feature on Linux). Do not add backward-compatibility config/DB migration guards, shims, or deprecation paths for other machines.

**Preserve `state.sqlite3`.** Never delete or mutate `state.sqlite3` externally, expose live credentials, or force-push git. Read [the state database](docs/design/storage-and-run-safety.md#the-state-database) before any reset.

**Follow [GitHub flow](CONTRIBUTING.md).** Branch from the latest public `main` and follow the [branch naming rules](CONTRIBUTING.md#branch-names). Keep archived history separate. Submit changes through pull requests.

**Use test data during development.** Use synthetic fixtures, mock services and temporary databases. Keep live operations separate from development and CI. Follow the [security policy](SECURITY.md) before running code or hooks from a fork.

Antigravity [hooks](.agents/hooks.json) and Codex [hooks](.codex/hooks.json) call the [PowerShell guard](.agents/hooks/guard_command.ps1). OpenCode uses [permissions](opencode.json) and the [guard plugin](.opencode/plugins/w2g-guard/guard-logic.js). Build the guard separately with `cargo build --release -p w2g-guard-hook`. The fallback is limited. See [agent setup](docs/README.md#workspace-rust-mcp-servers) for hook trust and Rust tools.

## Routing

Read the relevant design section when changing cross-crate contracts or invariants.

- **Workspace topology & lints**: [docs/design/architecture.md](docs/design/architecture.md) (Layer 0 `w2g-core` and `w2g-motion-photo` -> Layer 1 `w2g-db`, `w2g-media`, `w2g-weibo`, `w2g-gphotos` -> Layer 2 `w2g-sync` -> Layer 3 `weibo2gphotos`; dev crates `xtask`, `w2g-guard-hook`).
- **Task map & docs index**: [docs/CODEBASE_MAP.md](docs/CODEBASE_MAP.md) and [docs/README.md](docs/README.md).
- **Code authorities**: CLI in [`cli/mod.rs`](crates/weibo2gphotos/src/cli/mod.rs), global `config.toml` in [`config.rs`](crates/w2g-core/src/config.rs), [`config_profiles.rs`](crates/w2g-core/src/config_profiles.rs) & [`desktop_config.rs`](crates/weibo2gphotos/src/platform/desktop_config.rs), `state.sqlite3` schema (`SCHEMA_VERSION` in [`constants.rs`](crates/w2g-core/src/constants.rs)) in [`schema.rs`](crates/w2g-db/src/schema.rs) & [`readonly.rs`](crates/w2g-db/src/readonly.rs).
- **Skills**: [Shared workflows](docs/README.md#shared-agent-skills) in [`.agents/skills/`](.agents/skills/) include development, impact review, test quality and operations.

## Edit and verify

- **Technology and versions.** Follow the [upgrade policy](docs/design/architecture.md#technology-and-version-policy). Use current stable Rust and dependencies, handle breaking changes and document blockers.
- **Language & style**: Use English everywhere; prefer flat modules and LF line endings (except Windows scripts in [`.gitattributes`](.gitattributes)). In new code, prefer affirmative boolean names such as `is_ready` and avoid double negatives without renaming existing public names to match this convention.
- **Strict workspace lints** ([`Cargo.toml`](Cargo.toml), [`clippy.toml`](clippy.toml), [`rustfmt.toml`](rustfmt.toml)):
  - Never use `#[allow(...)]`; narrow suppressions must use `#[expect(lint_name, reason = "...")]`.
  - Ban `.unwrap()`, `.expect()`, `panic!()`, `unreachable!()`, raw `&s[..]` string slicing, and `map_err(|_| ...)` error discarding in production code.
  - Use `w2g_core::{lock_mutex, wait_condvar, wait_condvar_timeout, wait_condvar_while, compile_regex, compile_regex_set}` for fatal invariants (`clippy.toml` bans `PoisonError::into_inner`, `Regex::new`, and `RegexSet::new`).
  - Keep `#![forbid(unsafe_code)]` on every non-host crate and one op with `// SAFETY:` per `unsafe` block in `weibo2gphotos`.
  - Keep functions `<= 120` lines and cognitive complexity `<= 25`.
  - Keep lossy integer cast warnings enabled on data/protocol crates (`w2g-core`, `w2g-db`, `w2g-gphotos`, `w2g-weibo`).
  - Keep library crates plus `weibo2gphotos/src/desktop/` free of `println!`/`eprintln!` (exceptions: the guard hook's JSON stdout and the studio launcher's stderr, each under a narrow `#[expect(..., reason = "...")]`).
- **Albums & CLI**: Albums live in `state.sqlite3` (`1 UID = 1 Album`; `config.toml` holds global settings only). All operational subcommands accept either `--toon` or `--json`. The `app` launcher accepts neither. Prefer TOON for agent review and JSON for JSON parsers. Both formats use the same report fields and exit codes. A successful `reset-account` reports `ok: true` and an `accounts` list. Dispatch errors after parsing report `ok: false` and `error`. See the `library-ops` skill and [uploading-and-albums.md](docs/design/uploading-and-albums.md) for album/shard workflows.
- **Tests & logging**: Test CLI wiring via `run_with_args` / `run_with_args_io` with mocks (CLI-wire tests use mocks and no live calls; other offline suites may use short sleeps for thread/timing coordination). Log milestones and committed batches at `INFO`; per-account/per-photo detail at `DEBUG`.
- **Verification**: Iterate with `-p <crate>`, `cargo gate --fast`, or `cargo check-docs`. On Linux, follow the [headless build and test instructions](README.md#headless-linux-x86_64); validate the Studio shell in Windows CI. Run full `cargo gate` before pushing (steps: [quality gate](docs/design/architecture.md#quality-gate)). For deep test-quality audits after major refactors, run scoped `cargo mutants -p <crate>`. Use `auth status` to check the Windows keyring or Linux credential files before live checks; never treat mock IDs as live evidence.
- **Docs (same commit)**: For additions, removals, renames, default changes, or behavior changes, search old/new names and related concepts across `README.md`, `AGENTS.md`, `docs/`, and `.agents/skills/`; update affected documentation in the same commit per [`docs/README.md#writing-rules`](docs/README.md#writing-rules). Link to authoritative code/config instead of duplicating counts, defaults, or module inventories.

## Commit and publish

1. Enable [Git hooks](README.md#run-checks) in a trusted checkout. Use Conventional Commits.
2. **Before each commit**, inspect `git diff --cached` and ask an independent agent to review the same diff. Wait for the review and resolve confirmed issues before committing. Self-review alone is enough if the diff only fixes typos.
3. Follow the [publication checklist](CONTRIBUTING.md#publish-a-pull-request) before pushing. Inspect every outgoing commit for private data, including account IDs, album names, media links and local paths.
4. Push only the topic branch. Report checks and any impact on user data in the PR. When asked to merge, follow [review and merge](CONTRIBUTING.md#review-and-merge) and verify the resulting `main` build.
