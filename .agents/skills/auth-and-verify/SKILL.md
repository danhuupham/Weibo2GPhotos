---
name: auth-and-verify
description: >-
  Configure or verify Google Photos mobile GP_AUTH_DATA and optional Weibo
  WEIBO_COOKIE credentials in the OS keyring (Windows Credential Manager),
  or run offline/live checks. Use when credentials expire or auth checks fail.
---

# Authentication and verification

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use `--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`). Choose one flag per command.

Store credentials in the OS keyring (Windows Credential Manager) using Desktop
Studio (**Settings** → **Connections**) or the `weibo2gphotos auth` CLI.
Never put credentials in `config.toml` or repository files.

| Service | Configuration | Used for |
| :--- | :--- | :--- |
| Weibo (Visitor mode) | Leave `WEIBO_COOKIE` unset in the keyring | Public wall crawling (`sync`), media downloads and `find-uid` |
| Weibo (personal session) | `WEIBO_COOKIE` in the OS keyring | `weibo-follow`, Live Feed Watch and posts that require login |
| Google Photos | `GP_AUTH_DATA` in the OS keyring | Uploads, captions, favorites, `set-sort-order`, `set-covers`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, live `restore-trash`, live `photo trash`/`photo archive`/`photo unarchive`/`photo restore`, `album prune-shells`, `album remove-items`, live `album split` |

Never copy credentials into the repository or read/print secret values in shell commands.

## Configure via Studio or CLI

- **Desktop Studio:** Open **Settings** → **Connections**, paste into the **Weibo** or **Google Photos** masked field, and select **Save Cookie** / **Save Token** (or **Clear** to delete the keyring entry).
- **CLI (reads from stdin so secrets stay out of command arguments):**

```powershell
# Inspect local credential status and source (never prints secrets)
cargo run --release -p weibo2gphotos -- auth status --toon

# Save credentials from stdin (normalizes essential cookies / required fields)
cargo run --release -p weibo2gphotos -- auth set gp-auth --toon
cargo run --release -p weibo2gphotos -- auth set weibo-cookie --toon

# Remove stored credentials from the OS keyring
cargo run --release -p weibo2gphotos -- auth clear weibo-cookie --toon
cargo run --release -p weibo2gphotos -- auth clear gp-auth --toon
cargo run --release -p weibo2gphotos -- auth clear all --toon
```

## `GP_AUTH_DATA` format

Provide `GP_AUTH_DATA` as a single `application/x-www-form-urlencoded` string
joining the required `key=value` pairs with `&` and preserving percent encoding.
Saving via Studio or `auth set` retains only the 11 [`REQUIRED_AUTH_KEYS`](../../../crates/w2g-gphotos/src/auth.rs).

[`RpcApi::fetch_auth_token`](../../../crates/w2g-gphotos/src/rpc/transport.rs) validates the fields in [`REQUIRED_AUTH_KEYS`](../../../crates/w2g-gphotos/src/auth.rs) and forwards them to Google.

| Key | Purpose |
| :--- | :--- |
| `androidId` | Android device ID sent in form body and `device` header |
| `client_sig` | Android app signing certificate hash |
| `callerSig` | Caller signing certificate hash |
| `device_country` | Device country code (e.g. `us`) |
| `Email` | Google account email address |
| `google_play_services_version` | Play Services version integer string |
| `lang` | Locale string (e.g. `en_US`) |
| `oauth2_foreground` | Foreground token flag (`1`) |
| `sdk_version` | Android SDK version integer string |
| `service` | Requested OAuth2 scope string for Google Photos |
| `Token` | Long-lived Android master/refresh token (`aas_et/...`) |

## Weibo Visitor mode and optional `WEIBO_COOKIE`

- **Default Visitor mode (`WEIBO_COOKIE` unset):** `WeiboClient` automatically mints `SUB` and `SUBP` Visitor cookies via `genvisitor2` and caches them in `.weibo_visitor_cache.json` (`365`-day TTL, refreshed automatically on expiry). No browser login is required for `sync`, `find-uid`, or Desktop Studio (except live feed watch, below).
- **Optional personal cookie (`WEIBO_COOKIE` in the OS keyring):** Required for `weibo-follow` and live feed watch (or optional logged-in crawling). Paste either a bare `SUB` cookie value (`_2A25...`) or a full `Cookie` header copied from browser DevTools on `https://weibo.com`. Saving via Studio or `auth set` normalizes and retains only the essential auth cookies (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`), stripping tracking cookies so the entry stays compact within Windows Credential Manager's 2,560-byte blob limit. `XSRF-TOKEN` is warmed up automatically when `weibo-follow --follow` runs.

Personal `WEIBO_COOKIE` expiry after about 7 days has been reported, but a fixed
lifetime is unconfirmed. [Automatic keyring updates](../../../docs/design/operations.md#personal-cookie-updates)
depend on Weibo issuing persistent cookies. If login is required, ask the user
to [replace the cookie locally](../../../docs/user-guide.md#weibo-asks-me-to-sign-in-again).
Never request or print cookie values in chat.

## Check local configuration

Open **Settings** → **Connections** in Desktop Studio or run `weibo2gphotos auth status --toon`. These [local checks](../../../crates/weibo2gphotos/src/desktop/auth_probe.rs) do not contact either service or confirm that credentials are still valid.

- **Google Photos** shows **Configured** for complete credentials, **Missing** for an empty value and **Invalid** for incomplete fields.
- **Weibo** shows **Visitor** for public access, **Configured** for a personal cookie that passes local checks, **Invalid Cookie** for malformed input and **Expired** for a known expired login.
- **Login Required** reflects a rejection observed in the running Studio process. **Read Error** means the credential could not be read. See [connection statuses](../../../docs/user-guide.md#check-your-settings).
- **Source** shows `Keyring` (hidden when `Unset`). Only keyring sessions can save updates across runs; explicitly injected credentials never write back.

## Verify credentials

1. Check local database and credential status. If Desktop Studio is running, `status --toon` also includes its local connection checks.

```powershell
cargo run --release -p weibo2gphotos -- auth status --toon
cargo run --release -p weibo2gphotos -- status --toon
```

2. Run the offline Rust tests with `cargo nt` or `cargo gate --fast`. These tests do not verify live credentials and stay isolated from the machine's live OS keyring.

```powershell
cargo nt
```

3. For a live Weibo lookup without uploading, replace `<uid>` with a known account ID. This uses the active Weibo session.

```powershell
cargo run --release -p weibo2gphotos -- find-uid --uid "<uid>" --toon
```

4. Run a live sync only if you intend to modify Google Photos. The page limit applies to discovery per UID. The sync can still upload pending photos and [move older copies to Trash](../../../README.md#run).

```powershell
cargo run --release -p weibo2gphotos -- sync --wall-pages 1 --toon
```
