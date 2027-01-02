---
name: photo-cleanup
description: Inspect photos and safely preview, apply or recover Google Photos Archive and Trash operations.
---

# Inspect photos and review cleanup

Use the same verified executable and library paths throughout. The examples
use placeholders: substitute the user's exact album, source ID or target.
Do not send private photos, search terms or notes to an external service just
to explain a command.

## One photo, one post or a filtered group

```text
weibo2gphotos photo list --album ALBUM --brief --page 1 --limit 20 --json
weibo2gphotos photo show --uid UID --pid PID --json
weibo2gphotos photo trash --target UID:PID --dry-run --json
weibo2gphotos photo restore --target UID:PID --dry-run --json
weibo2gphotos photo requeue --album ALBUM --status failed --dry-run --json
```

List and show report local records, not current Google Photos membership.
Use `photo preview --pid PID --file FILE` only when downloading a new local
preview is requested. Explicit `UID:PID` targets avoid ambiguity; a post
can contain more than one photo. `photo archive`, `photo unarchive`,
`photo trash` and `photo restore` change Google Photos when not previewing.
`photo requeue` changes local retry eligibility, not the remote item.

## Search across Google Photos

```text
weibo2gphotos search-and-trash --album ALBUM --dry-run --json
weibo2gphotos search-and-archive --album ALBUM --dry-run --json
weibo2gphotos archive-to-trash --dry-run --json
weibo2gphotos restore-trash --keyword search:LABEL --dry-run --json
```

- **Search & Trash is not limited to your imports.** Without a one-run album
  filter, collections and unrestricted keywords can include untracked or
  previously restored items. A stored keyword's `except` rule does not
  exclude unknown owners; `only` requires a known matching owner. One
  eligible source is enough. The shared Archive include/exclude lists do not
  restrict Trash. Explicit `--album` and `--exclude-album` are additional
  bounds: ownership must be known and all owners must pass. Never remove a
  filter to make a preview succeed. Trashing a shared photo affects it
  everywhere, not just in the selected album.
- **Search & Archive** acts only on tracked uploaded items under the saved
  album rules and one-run bounds. **Archive-to-Trash** is different: it
  scans the remote Archive for *all* tracked uploads there, including items
  archived manually. It has no album filter. Do not run it for an album-only
  request. Search and Archive scans contact Google Photos even on a dry run.
- Preview the exact operation. Report scope, sources, counts, incomplete
  or capped results, and ask for confirmation before applying the same scope.
  Never infer destructive permission from a naming rule, earlier search
  permission or a scheduled job. A preview is not a frozen list: a live
  search reads again, and new matches can appear. For a fixed approved set,
  prefer individually verified photo targets.
- Report `status`, `completed_sources`, `trashed` or `archived`, `failed`
  and any `not_completed` or `capped_collections`. An incomplete run or
  nonzero exit can follow successful writes. Do not present observed matches
  as applied. If the provider accepted a batch but the local checkpoint
  failed, reconcile before retrying; never repair by editing SQLite.
- `restore-trash --keyword` previews **local candidates** only. A live pass
  checks the remote Bin; absence is not proof of deletion. Use `search:` or
  `collection:` with the exact label, or `photo restore` for ambiguous old
  labels. Report accepted remote batches separately from local rows updated.
  Untracked search matches have no local recovery record; restore them
  directly in Google Photos.
