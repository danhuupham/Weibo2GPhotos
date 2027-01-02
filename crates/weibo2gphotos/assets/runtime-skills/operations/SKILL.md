---
name: operations
description: Inspect schedules, Watch, saved settings and device or database health before authorizing any changes.
---

# Schedules, settings and diagnostics

Keep the verified executable, home, configuration and database fixed. Never
edit SQLite or delete lock files to bypass a running job. Summarize reports
rather than forwarding private log tails, rules or album rosters.

## Recurring work

```text
weibo2gphotos schedule show --json
weibo2gphotos config collections --json
weibo2gphotos startup status --json
```

- `schedule show` reads saved settings and estimated times; it does not run
  a job. `config show` can include personal rules. Use `config collections`
  for accepted titles. Before `schedule set` or `config set`, confirm the
  exact change, including whether recurring writes are intended. Re-read
  saved settings afterwards. A change of clock is not permission to broaden
  cleanup. Local daily times and interval anchors are different settings.
- `watch check` previews the live feed online without moving its watermark
  or starting uploads. `watch run --apply` starts foreground Watch.
  `schedule run --apply` runs configured sync and can upload and retire
  eligible replaced duplicates. Add `--allow-maintenance` only for
  separately approved queued repairs and configured cleanup; `--with-watch`
  opts into configured Watch. Cleanup mode `both` can also move tracked
  uploads in the whole remote Archive to Trash; consult the photo-cleanup
  skill before allowing it.
- Run at most one scheduler, standalone watcher or Studio on the same
  library. `app` opens Studio and may start configured work. `stop` requests
  cancellation of a Studio job; `quit` closes Studio. Stop foreground
  services from their own terminal or service manager. `startup status`,
  `startup enable` and `startup disable` manage Windows run at login, not
  a Linux service; changing login behavior requires a request.

## Diagnose before repairing

```text
weibo2gphotos dashboard --days 7 --json
weibo2gphotos issues --json
weibo2gphotos stats --json
weibo2gphotos check-db --json
weibo2gphotos inference list --json
weibo2gphotos reset-account --uid UID --mode discovery --dry-run --json
```

Use `dashboard` for local totals over a period, `issues` for grouped retry
or failure details, `stats` for database counts, and `status` for active
work, recent receipts and logs. These are not live provider verification.
`check-db` reports integrity and consistency. `inference list` reports
usable GPU choices; `inference check --model FILE --device cpu` runs a
synthetic portrait with a verified local model instead of a personal photo.
Do not call a GPU tested just because it is listed.

`vacuum` compacts the database; `rebuild-indexes` changes its indexes.
Neither is a read-only probe or a remedy for every failed check. For a
requested `reset-account`, preview the exact UIDs and mode. Discovery mode
retains local photo history; wipe removes local history without deleting
remote photos and can lead to duplicate uploads on a future sync. Do not
apply a reset, repair or maintenance write without explicit scope and intent.
