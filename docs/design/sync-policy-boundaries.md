# Sync policy boundaries

[Documentation](../README.md#design-decisions) · [Run policy](#run-policy)

**Status: Partially implemented.** The table records the intended design.
The rollout below distinguishes shipped safeguards from remaining work.

## Run policy

**Context.** Weibo supplies the posts and Google Photos stores the imports.
Desktop Studio and the Windows/Linux CLI share the same local state and sync
engine. Today, a [local album](configuration-and-profiles.md#per-album-profiles)
owns its UIDs, and upload retries depend on saved
[Google album IDs](uploading-and-albums.md#google-photos-album-deduplication)
and [photo checkpoints](storage-and-run-safety.md#the-queue). A dry run leaves
Google Photos unchanged but may update local discovery and its queue. A live
sync can also perform work from the
[existing backlog](uploading-and-albums.md#post-batch-background-work).

**Decision.** Resolve one set of source accounts, destination albums, and
permitted actions before starting a run. Apply it in the existing sync engine
whether the run starts from the CLI, Studio, a schedule, or Live Feed Watch.
Keep Weibo and Google Photos as the only providers.

| Boundary | Proposed behavior |
| :--- | :--- |
| Sources | Distinguish all configured accounts, a named local album, and selected UIDs. An empty scope is not all accounts. A feed event can trigger a run but cannot widen the selected scope. Keep one configured album per UID. |
| Destinations | Keep the local album number and its verified Google album ID distinct from the display title. Before uploading, stop on an ambiguous or inaccessible destination. Do not silently rebind by title. Require an explicit choice to create, adopt, or replace a binding. |
| Writes | A normal import can upload and attach its selected items. A full curate run can also add captions as it uploads. A scoped curate run leaves caption and favorite work for newly attached items pending for a later ownership check, including when an unverified destination forces partial scope. Repairs to previously synced items, changes to existing album settings, and moving items to Trash are separate actions. Check permissions and scope at the write itself. Empty cleanup scopes never widen to the whole library; leave unapproved backlog entries pending. |

**Implemented safeguards.**

- Existing libraries keep configured sources, saved album IDs and discovery
  state. An omitted screening or metadata mode keeps its previous behavior;
  the example config explicitly selects the broader, metadata-preserving modes.
  Changing modes does not replay previously skipped photos.
- [Album binding](../cli-and-automation.md#bind-a-google-photos-destination)
  identifies a destination by ID, and a live run checks it before that album's
  uploads. The read check is not a guarantee of mutation permission. Replacing a
  saved ID is explicit.
- Scoped sync limits startup repair work to the selected owners. Moving
  displaced duplicates to Trash now requires a separate setting, even for
  older configs that omit it. Unapproved retries stay pending.
  [Scheduled cleanup](operations.md#scheduled-jobs) defaults to Search & Trash.
  Scheduled sources without an include list and the all-albums Archive pass
  each require separate consent.

**Remaining work.** Keep working toward one run plan that reports every
requested action, scope, and destination before it runs. Preserve existing
checkpoints, including interrupted album attachment, and validate changes
with [offline test interfaces](../../crates/w2g-sync/src/ports.rs) before
testing live libraries. Other album or photo mutations still have their
existing controls; this is not a general write-authorization interface.
