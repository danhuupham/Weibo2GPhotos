# Sync policy boundaries

[Documentation](../README.md#design-decisions) · [Run policy](#run-policy)

**Status: Proposed.** This note does not add commands, settings, or providers.

## Run policy

**Context.** Weibo supplies the posts and Google Photos stores the imports.
Windows Studio and the Windows/Linux CLI share the same local state and sync
engine. Today, a [local album](configuration-and-profiles.md#per-album-profiles)
owns its UIDs, and upload retries depend on saved
[Google album IDs](uploading-and-albums.md#google-photos-album-deduplication) and
[photo checkpoints](storage-and-run-safety.md#the-queue). A dry run leaves Google
Photos unchanged but may update local discovery and its queue. A live sync can
also perform work from the [existing backlog](uploading-and-albums.md#post-batch-background-work).

**Decision.** Resolve one set of source accounts, destination albums, and
permitted actions before starting a run. Apply it in the existing sync engine
whether the run starts from the CLI, Studio, a schedule, or Live Feed Watch.
Keep Weibo and Google Photos as the only providers.

| Boundary | Proposed behavior |
| :--- | :--- |
| Sources | Distinguish all configured accounts, a named local album, and selected UIDs. An empty scope is not all accounts. A feed event can trigger a run but cannot widen the selected scope. Keep one configured album per UID. |
| Destinations | Keep the local album number and its verified Google album ID distinct from the display title. Before uploading, stop on an ambiguous or inaccessible destination. Do not silently rebind by title. Require an explicit choice to create, adopt, or replace a binding. |
| Writes | A normal import can upload and attach its selected items and apply their own captions. Repairs to previously synced items, changes to existing album settings, and moving items to Trash are separate actions. Check permissions and scope at the write itself. Empty cleanup scopes never widen to the whole library; leave unapproved backlog entries pending. |

**Rollout.**

1. Keep existing configuration defaults and destination bindings. Offer a neutral
   import preset for new setups that choose it explicitly. A missing config
   file alone does not make a library new. Do not enable scheduled cleanup or
   replay previously skipped photos when changing a preset.
2. Enforce the shared policy using the existing
   [sync entry point](../../crates/w2g-sync/src/sync_run.rs) and
   [test interfaces](../../crates/w2g-sync/src/ports.rs). In offline tests,
   verify that ambiguous or inaccessible destinations do not upload and that
   scoped runs do not write outside their selection. Test interrupted runs too:
   if an upload succeeds but album attachment fails, the retry must attach
   the existing item without uploading another copy.
3. Keep `state.sqlite3`, album and shard IDs, discovery cursors, and pending
   work intact. Test a synthetic existing library on Windows and Linux before
   changing defaults or exposing new binding controls. This proposal requires
   no schema change or automatic rewrite of existing configuration.
