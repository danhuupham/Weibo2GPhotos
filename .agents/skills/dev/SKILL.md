---
name: dev
description: >-
  Develop and verify Weibo2GPhotos. Use for offline regressions, CLI,
  settings, database queries, Studio features, IPC or Google Photos RPCs.
---

# Development workflow and change recipes

## Verification

Use [development checks](../../../CONTRIBUTING.md#development-tools) for the
affected package and [GPUI Kit](../gpui-kit/SKILL.md) for UI changes. Adapt its
examples to the separate `gpui` and `gpui_component` imports used here; do not
add the umbrella crate. For Linux UI analysis, select the
[Studio analyzer features](../../../docs/README.md#workspace-rust-mcp-servers).
Use synthetic data and real entry points; distinguish mock from native and
live evidence.

- For pHash, compare with exhaustive Hamming-distance search, generating
  nearby hashes to exercise cutoffs, owner scope, uniqueness and ordering.
- For CLI reports, compare strictly decoded TOON with JSON, preserve
  numeric-looking IDs as strings, and review any snapshot changes.
- For retries and RPCs, assert transport order, durable state after failure
  and recovery. Replay failing seeds from the
  [offline sync campaign](../../../docs/design/sync-recovery-tests.md).
- For async work, control completion order; the latest valid user action
  should win. For query performance, exercise representative synthetic data
  with production SQL and verify query results as well as work done.
- For Studio, drive the actual control and assert dispatched intent or
  refusal, focus and visible outcome. Reproduce the reported viewport or
  scale; use native verification for OS-specific behavior. A launch smoke
  or a helper's stand-ins are not end-to-end behavior evidence. For a failing
  UI test, use the [GPUI diagnosis guide](references/gpui-testing.md).

## Change recipes

Find existing owners in the [task map](../../../docs/CODEBASE_MAP.md#task-map).
Read only the matching recipe (follow the heading, not the entire reference):

- [CLI commands](references/change-recipes.md#cli-commands)
- [Settings and album overrides](references/change-recipes.md#settings-and-album-overrides)
- [Database queries and indexes](references/change-recipes.md#database-queries-and-indexes)
- [Studio UI and IPC](references/change-recipes.md#studio-ui-and-ipc)
- [Google Photos RPCs](references/change-recipes.md#google-photos-rpcs)
