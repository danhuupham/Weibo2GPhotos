# Weibo2GPhotos agent guide

Weibo2GPhotos ships Windows x64 MSVC Studio and CLI, and a headless Linux
x86_64 CLI. Linux can opt in to [native GPUI Studio](README.md#build-linux-studio).
See [workspace architecture](docs/design/architecture.md) for crate and platform
boundaries. Do not add backward-compatibility config or DB migration guards,
shims, or deprecation paths for other machines.

**Preserve `state.sqlite3`.** Never delete or mutate `state.sqlite3` externally, expose live credentials, or force-push git. Read [the state database](docs/design/storage-and-run-safety.md#the-state-database) before any reset.

**Follow [GitHub flow](CONTRIBUTING.md).** Branch from the latest public `main` and follow the [branch naming rules](CONTRIBUTING.md#branch-names). Keep archived history separate. Submit changes through pull requests.

**Use test data during development.** Use synthetic fixtures, mock services and temporary databases. Keep live operations separate from development and CI. Follow the [security policy](SECURITY.md) before running code or hooks from a fork.

For guard setup, hook trust and Rust tools, see [agent setup](docs/README.md#workspace-rust-mcp-servers).

## Routing

Use the [codebase map](docs/CODEBASE_MAP.md) to locate source and offline tests,
and the [design index](docs/README.md#design-decisions) for cross-crate contracts.
Choose a [shared skill](docs/README.md#shared-agent-skills) for the task.
For Studio interface changes, read the [Studio design guide](DESIGN.md) before editing.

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
- **Albums & CLI**: Albums live in `state.sqlite3` (one configured album per UID); `config.toml` holds global settings. Operational commands accept `--toon` or `--json` with the same fields and exit status; `app` accepts neither. Keep the error envelope (`ok: false` and `error`). See the [CLI recipe](.agents/skills/dev/SKILL.md#1-add-or-modify-a-cli-subcommand) and [library operations](.agents/skills/library-ops/SKILL.md).
- **Tests & logging**: Use offline mocks and temporary databases for CLI wiring. Log milestones and commits at `INFO`, individual accounts and photos at `DEBUG`.
- **Verification**: Follow the [development checks](CONTRIBUTING.md#development-tools). Use the [Linux headless instructions](README.md#headless-linux-x86_64) and Windows CI for Studio. Use `auth status` before authorized live checks; mock IDs are not live evidence.
- **Docs (same commit)**: For additions, removals, renames, default changes, or behavior changes, search old/new names and related concepts across `README.md`, `AGENTS.md`, `docs/`, and `.agents/skills/`; update affected documentation in the same commit per [`docs/README.md#writing-rules`](docs/README.md#writing-rules). Link to authoritative code/config instead of duplicating counts, defaults, or module inventories.

## Commit and publish

1. Enable [Git hooks](README.md#run-checks) in a trusted checkout. Use Conventional Commits.
2. **Before each commit**, inspect `git diff --cached` and ask an independent agent to review the same diff. Wait for the review and resolve confirmed issues before committing. Self-review alone is enough if the diff only fixes typos.
3. Follow the [publication checklist](CONTRIBUTING.md#publish-a-pull-request) before pushing. Inspect every outgoing commit for private data, including account IDs, album names, media links and local paths.
4. Push only the topic branch. Report checks and any impact on user data in the PR. When asked to merge, follow [review and merge](CONTRIBUTING.md#review-and-merge) and verify the resulting `main` build.
