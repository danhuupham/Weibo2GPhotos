---
name: library-ops
description: Use for Weibo account research, album adding, naming, renaming or binding with the installed CLI.
---

# Manage an album with the installed CLI

Use the installed CLI throughout an authorized local task. Keep the same
`--home` and any database or configuration overrides. Run the commands and
verify each result yourself. Use `--toon` for compact output or `--json` when
parsing. Stop before writing if the request is for research only.

Before choosing an album name, read the user's current trusted AGENTS.md
using the exact workspace, executable and library paths they supplied.
If you need to reload the selected file, use `workflow show ABSOLUTE_WORKSPACE`.
Do not search unrelated files for preferences; stop if the selected note
cannot be read. Preferences do not authorize extra actions.

1. **Check and identify.** Before authorized online work, run `auth status`.
   Use `find-uid "NAME"` or `find-uid --uid UID` and verify the exact account;
   an exact screen name ranks first but does not prove identity. Use `--org`
   for a separate studio search. Apply the user's naming preferences.
   `sino-vietnamese` sends text to a public dictionary. A reading does not
   establish a name. Never infer `--han`.
2. **Check ownership.** Use `album list --filter TEXT --limit 20 --json` for
   the title and each UID. Follow `next_offset` with `--offset NEXT`, keeping
   the same filter and limit, until null. Do not infer absence from the first
   page; restart if albums change. Keep UIDs as strings. Stop for an ownership
   conflict or ambiguous identity. Never replace an existing source list by accident.
3. **Save and verify.** For a new profile use
   `album set --create-only --name NAME --uids UIDS`. This rejects names and
   UIDs reserved even by historical albums hidden from `album list`. On a
   conflict or missing flag, stop; never fall back to plain `album set`.
   For an authorized edit, use `album set` with the complete ordered UID list
   and `--rename-from OLD` only for a rename. Edits can reconcile bound remote
   titles. Check `remote_rename` and warnings. Verify the saved title and
   ordered UIDs with `album list`.
4. **Check the destination.** With permission to read Google Photos, run
   `album bind --name NAME --json`. Verify a saved or explicitly chosen ID with
   `album bind --name NAME --id ID` before applying. Keep a valid binding.
   Never select an exact-title match by title alone or replace a binding
   without approval. If there is no saved ID or match and creation is authorized,
   use `album bind --name NAME --create --apply --json`. Check the returned
   ID and `sort_warning`. After an uncertain outcome, inspect before retrying.
5. **Confirm locally.** Run `sync --plan --album NAME --json` and report the
   selected sources, saved destination, blockers and any partial results.
   Do not start sync, upload or follow unless separately requested.

Follow checks and changes also use the CLI. Check a personal session with
`weibo-follow --uid UID --toon`, add `--follow` only with explicit approval,
and stop at 9 attempts, `limit_reached` or the first follow error.

## Covers and album maintenance

```text
weibo2gphotos album cover-candidates --album ALBUM --json
weibo2gphotos set-covers --album ALBUM --dry-run --json
weibo2gphotos set-sort-order --album ALBUM --dry-run --json
weibo2gphotos album shards --album ALBUM --by-year --json
weibo2gphotos album repair-shards --album ALBUM --json
weibo2gphotos album split --album ALBUM --dry-run --json
weibo2gphotos album prune-shells --album ALBUM --json
weibo2gphotos album remove-items --album ALBUM --dedup-key KEY --json
```

Use the requested album, not an empty scope. `photo set-cover --pid PID`
saves a local pick; `set-covers` applies saved picks to Google Photos.
`set-sort-order` changes ordering and can include year shards. Review the
exact targets before applying. `album shards` reports local distribution;
`album repair-shards` previews membership online. Split can create or
remove remote albums; preview before changing anything. Prune-shells and
remove-items default to preview; `--apply` deletes superseded albums or
detaches photos from an album, respectively. Neither trashes the photos.
Do not escalate a normal repair to a rebuild or rebalance. After any partial
result, preview again before retrying. `album remove --name NAME` removes a
configured profile; confirm that change and check affected cleanup rules.
