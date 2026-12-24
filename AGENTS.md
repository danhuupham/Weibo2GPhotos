# Weibo2GPhotos agent guide

- Never delete or externally modify `state.sqlite3`, expose credentials or
  force-push. Read
  [state safety](docs/design/storage-and-run-safety.md#the-state-database)
  before any reset.
- Use synthetic data, mocks and temporary databases in development and CI. Run
  `auth status` before authorized live checks. Never present mock results as
  live evidence.
- Follow the [security policy](SECURITY.md) before running code or hooks from a
  fork.

## Edit and verify

- Choose the [task skill](docs/README.md#shared-agent-skills) and use the
  [codebase map](docs/CODEBASE_MAP.md).
- Before changing Studio UI, use the
  [GPUI Kit design guides](.agents/skills/gpui-kit-design-guides/SKILL.md) and
  [GPUI Kit coding skill](.agents/skills/gpui-kit/SKILL.md).
- Follow the [architecture and upgrade policy](docs/design/architecture.md). Do
  not add config compatibility shims. Schema upgrades are forward-only, one
  version at a time, per
  [the schema gate](docs/design/storage-and-run-safety.md#the-schema-gate).
- Write in English. Prefer flat modules and affirmative names for new booleans.
  Log milestones and commits at `INFO`, individual accounts and photos at
  `DEBUG`.
- Use the [scoped developer checks](CONTRIBUTING.md#development-tools) while
  iterating; run the full `cargo gate` before pushing and keep lint exceptions
  narrow. Update [affected docs and skills](docs/README.md#writing-rules) in the
  same commit.

## Commit and publish

- Follow [GitHub flow](CONTRIBUTING.md) from the latest public `main`. Keep
  archived history separate and enable [Git hooks](README.md#run-checks) in
  trusted checkouts.
- Before each commit, inspect `git diff --cached`. Except for typo-only fixes,
  have an independent agent review the same diff and resolve confirmed issues
  before committing.
- Follow the [publication checklist](CONTRIBUTING.md#publish-a-pull-request),
  including the privacy review of every outgoing commit. Push only the topic
  branch. After a requested merge, verify the `main` build.
