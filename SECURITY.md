# Security policy

## Report a vulnerability privately

Use
[GitHub private vulnerability reporting](https://github.com/danhuupham/Weibo2GPhotos/security/advisories/new).
Include the commit, operating system version, affected CLI command or Studio
screen, impact, and the smallest steps that reproduce the problem with synthetic
data. Keep vulnerability details out of public issues and pull requests.

Never attach credentials, cookies, full logs, local configuration, lock files, a
database, or exports from your library. Replace private names, account IDs,
media links and file paths with examples. Check screenshots for identifying
details.

## Protect your account and library

- Treat `GP_AUTH_DATA` and `WEIBO_COOKIE` like passwords. Store them in the OS
  keyring on Windows (Desktop Studio **Settings → Accounts** or
  `weibo2gphotos auth set`). On Linux, mount them as
  [owner-only credential files](docs/linux.md#set-up-linux-sync) outside the
  checkout. If they are exposed, revoke the affected sessions at the provider
  and replace the credentials.
- Keep [personal workflows](docs/agent-integration.md#use-a-personal-workflow)
  free of secrets. `workflow show` prints the entire note; MCP sends it to
  clients configured with `--share-workflow` or `--personal-workflow FILE`.
  Use only trusted clients and model providers. Protect the app home and
  backups from other users; the note is stored as plain text.
- Review changes from forks before approving CI or running local tools.
  Check workflows, build scripts, dependencies and agent or Git hooks.
  Test untrusted changes in an isolated environment without access to
  credentials, browser sessions or your library. Keep live checks separate.
- Keep independent backups of your photos and
  [local state](README.md#keep-your-library-safe). A live sync can move older copies to
  Google Photos Trash.
