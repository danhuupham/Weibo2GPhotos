# Weibo2GPhotos agent guide

- Never delete or externally modify a real library's database or sidecars,
  or expose credentials and personal media. Use synthetic fixtures, mocks
  and isolated temporary databases for development. Follow [storage and run safety](docs/design/storage-and-run-safety.md)
  for schema checks, resets, locking and recovery. Check `auth status` before
  authorized live checks.
- Find the owner in the [codebase map](docs/CODEBASE_MAP.md) and follow the
  [architecture boundaries](docs/design/architecture.md). Use the
  [task-specific skills](docs/README.md#shared-agent-skills) for live operations.
- For Studio UI, follow the
  [GPUI Kit coding skill](.agents/skills/gpui-kit/SKILL.md) and
  [design guides](.agents/skills/gpui-kit-design-guides/SKILL.md).
- Use [scoped checks](CONTRIBUTING.md#development-tools) while iterating,
  add relevant regression tests, and update affected documentation.
- Follow [GitHub flow](CONTRIBUTING.md), run `cargo gate` before pushing,
  and require applicable CI to pass before merging. Never force-push or
  publish private data. Follow [SECURITY.md](SECURITY.md) for untrusted code
  and vulnerability reporting.
