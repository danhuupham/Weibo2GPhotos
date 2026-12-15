# Security policy

## Report a vulnerability privately

Use [GitHub private vulnerability reporting](https://github.com/danhuupham/Weibo2GPhotos/security/advisories/new).
Include the commit, Windows version, affected command or Studio screen, impact,
and the smallest steps that reproduce the problem with synthetic data.
Keep vulnerability details out of public issues and pull requests.

Never attach credentials, cookies, full logs, local configuration, lock files,
a database, or exports from your library. Replace private names, account IDs,
media links and file paths with examples. Check screenshots for identifying details.

## Protect your account and library

- Treat `GP_AUTH_DATA` and `WEIBO_COOKIE` like passwords. Store them in the OS
  keyring (via Desktop Studio **Settings → Connections** or `weibo2gphotos auth set`)
  on a trusted machine rather than plaintext files. If exposed, revoke the affected
  sessions at the provider and replace the credentials.
- Review changes from forks before approving CI or running local tools.
  Check workflows, build scripts, dependencies and agent or Git hooks.
  Test untrusted changes in an isolated environment without access to
  credentials, browser sessions or your library. Keep live checks separate.
- Keep independent backups of your photos and [local state](README.md#state-database).
  A live sync can move older copies to Google Photos Trash.
