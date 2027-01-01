# Sync policy boundaries

[Documentation](../README.md#design-decisions) · [Run policy](#run-policy)

## Run policy

The [sync run plan](../../crates/w2g-sync/src/run_plan.rs) describes the
sources, exact local and remote destinations, known backlog and permitted
operations of **one run**. The CLI, Studio, schedules and Live Feed Watch use
the same resolver. Inspection is a snapshot, not reusable authorization: the
worker resolves its own plan under the run lock against current state.

### What an inspection can tell you

Use [`sync --plan` or the Studio inspector](../cli-and-automation.md#inspect-one-album)
to read saved configuration and local SQLite state. Inspection does not open a
writer, resolve credentials, acquire a job slot, contact a
provider or advance discovery. Pending counts describe rows already present;
they are not forecasts of matches, successful uploads or future discoveries.
The requested image-wall page ceiling per UID is stated separately, including
an uncapped request or a run that does not discover.

The report distinguishes all configured accounts, selected local albums,
explicit UIDs, and a Watch retry window. It lists the participating UIDs and
excluded configured UIDs. A local album number is not its Google album ID.
Primary and year-shard IDs are listed separately. A saved binding still needs
a live check; a read check is not proof of permission to mutate. Missing or
conflicting **local** bindings are visible before execution. A remote denial
can only be established when the worker checks that destination.

A CLI `--dry-run` is different: it may contact Weibo, screen items, and update
local discovery checkpoints or pending work, but cannot write to Google Photos.
Studio's separate **Check Weibo photos** reads the first Weibo wall page per saved
source. Neither is required to inspect a run plan.

### How execution stays inside the plan

- An absent selector may request all configured accounts. A supplied empty or
  malformed selector is rejected rather than interpreted as “all”. An empty
  selection cannot start a run. With `--uids`, the existing explicit
  single-target convention still applies. Existing UIDs cannot be moved to a
  different album by this option; use their exact local owner, or separate
  commands for different owners. Do not infer a remote identity from a display
  title.
- A standalone Watch drain uses its selected UID, retry and post windows. A
  feed event cannot add accounts to an explicitly scoped job. A scheduled sync
  and a Watch gap catch-up retain their configured source policy.
- Live uploads and attachments require an eligible selected owner and an exact
  saved destination. The worker pins destination IDs for the run and checks
  provider access before using them. A missing, changed, conflicting or
  inaccessible target is not replaced by a title lookup. Other eligible albums
  may continue; the affected items do not become successful receipts.
- Previously uploaded media may still need attachment. Reuse its durable
  checkpoint on retry rather than uploading it again. Leave unrelated,
  unapproved or out-of-window backlog for the next eligible run.
- With Original metadata, automatic captions and favorites stay off. An explicitly
  scoped curate run or a run known locally to be partial defers new metadata.
  In a full curate run a later remote access denial on one album need not stop
  work on a verified, exclusively owned fresh item in another. A reused media
  key shared with an unverified or out-of-scope owner is not permission to
  change that item. Startup repair checks ownership independently.
- Live sync automatically retires eligible displaced duplicates after the
  winner upload; the plan still requires ownership and destination checks.
  Queuing local year-album repair after attachment is not
  permission for an arbitrary remote maintenance operation. The full-run drift
  scan is separate from per-attachment queueing; explicit album and photo
  maintenance commands keep their own scopes and consent requirements.

Action decisions are **allowed**, **conditional**, **deferred** or **blocked**.
A conditional action still depends on its stated checks and on work actually
being found. For controlled execution examples, see the
[offline policy tests](../../crates/w2g-sync/tests/it/sync_run_plan.rs) and
[attachment recovery](../../crates/w2g-sync/tests/it/first_sync_recovery.rs).
