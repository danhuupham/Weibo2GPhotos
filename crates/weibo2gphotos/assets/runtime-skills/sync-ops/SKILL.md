---
name: sync-ops
description: Inspect scope and backlog, then run or monitor an authorized Weibo2GPhotos sync with the installed CLI.
---

# Plan and run a scoped sync with the CLI

Use `weibo2gphotos sync --plan --album "Aster Vale" --json` with the actual
selected local album. To narrow further, keep that album and add `--uids UID`.
With only UIDs the target is the default Weibo Photos album, not the account's
saved album. For sources across albums, select their albums or plan separately.
Never drop an empty or unrecognized selection and fall back to all accounts.

Report the plan's selected sources, saved destination identities, eligible
backlog and blocked or deferred actions. The plan uses local records. It does
not verify present access to either provider and cannot predict the next
discovery results. Distinguish observed counts from estimates.

Inspect `config show --json` to report the chosen screening mode: `portrait`
is Faces only (face filters and the optional aspect-ratio filter), while
`all_photos` skips those gates. An inspection does not change the mode.

`sync --plan` reads local state without starting a job. `sync --dry-run` is
**not** a substitute: it can contact Weibo and persist discovery progress and
pending items for later upload. A normal sync can change Google Photos and the
local database. An inspection request authorizes neither operation.

For a requested live run, check `auth status`, confirm the saved destination
and use the same installed CLI, home and scope without `--plan`. Never widen
the scope. Monitor with `status --toon`. Use `--background` only for a Windows
Studio job on the same library; a running instance keeps its own paths.

If a user asks about an interrupted run, inspect local status and history
before proposing another run. A network failure is not evidence of deletion,
and an unknown provider result is not proof that a write failed.
