# Weibo2GPhotos agent guide

- Use synthetic fixtures and mocks. Point CLI tests at a temporary `--home`,
  not the checkout or your library. Never delete or externally modify a live
  database or its sidecars, or expose credentials or personal media. Follow
  [storage and run safety](docs/design/storage-and-run-safety.md); check
  `auth status` before authorized live checks.
- Find the owner in the [task map](docs/CODEBASE_MAP.md#task-map), read only the
  matching source/design section, and keep [crate boundaries](docs/design/architecture.md#crate-layer-topology).
- Load only the relevant [skill](docs/README.md#shared-agent-skills):
  [development](.agents/skills/dev/SKILL.md) for code;
  [GPUI Kit coding](.agents/skills/gpui-kit/SKILL.md) and
  [design](.agents/skills/gpui-kit-design-guides/SKILL.md) for Studio UI.
- Use [scoped checks](CONTRIBUTING.md#development-tools), add regression tests
  and update affected docs. Require selected hosted CI and independent review
  before merging; full local gates are optional. Check automatic main validation.
- Follow [GitHub flow and Conventional Commits](CONTRIBUTING.md#publish-a-pull-request).
  Never force-push or publish [private data](SECURITY.md).
- Review the outgoing diff once. Rely on hooks and CI for routine checks;
  inspect Git identity, history or file metadata only for a specific concern.
