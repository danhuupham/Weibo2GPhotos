---
name: auth-and-verify
description: >-
  Configure or verify Google Photos mobile GP_AUTH_DATA and optional Weibo
  WEIBO_COOKIE credentials using the Windows keyring or Linux mounted files,
  or run offline/live checks. Use when credentials expire or auth checks fail.
---

# Authentication and verification

Prefer `--toon` when reading CLI reports as an agent, especially long lists. Use
`--json` when a script or tool parses JSON (for example, `ConvertFrom-Json`).
Choose one flag per command.

On Windows, use Windows Credential Manager via Desktop Studio (**Settings** →
**Accounts**) or the `weibo2gphotos auth` CLI. On Linux, use the
[read-only credential files](../../../docs/linux.md#set-up-linux-sync). Never
put credentials in `config.toml` or repository files.

| Service | Configuration | Used for |
| :--- | :--- | :--- |
| Weibo (Visitor mode) | Leave `WEIBO_COOKIE` unset | Public wall crawling (`sync`), media downloads and `find-uid` |
| Weibo (personal session) | Configured `WEIBO_COOKIE` | `weibo-follow`, Live Feed Watch and posts that require login |
| Google Photos | Configured `GP_AUTH_DATA` | Uploads, captions, favorites, `set-sort-order`, `set-covers`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, live `restore-trash`, live `photo trash`/`photo archive`/`photo unarchive`/`photo restore`, `album prune-shells`, `album remove-items`, live `album split` |

Never copy credentials into the repository or read/print secret values in shell
commands.

## Configure on Windows

- **Desktop Studio:** Open **Settings** → **Accounts**. For Weibo, choose
  **Sign in with QR…** to scan with the Weibo mobile app in an isolated session,
  or paste a cookie into the masked field and select **Save Cookie**. For Google
  Photos, choose **Connect Google Photos…** for the unofficial Google Embedded
  Setup compatibility flow (`oauth_token` cookie -> mobile `GP_AUTH_DATA`, not
  a registered Google OAuth grant), verify live access, confirm the account
  (permitting first-time setup on an untouched keyring + clean library or
  proven same-account refresh while idle; rejecting cross-account or post-Clear
  replacements across the shared Windows keyring namespace), and save
  atomically, or paste `GP_AUTH_DATA` into the masked field and select **Save
  Token** (or **Clear** to delete either keyring entry).
- **Windows CLI (reads from stdin so secrets stay out of command arguments):**

```powershell
# Inspect local credential status and source (never prints secrets)
cargo run --release -p weibo2gphotos -- auth status --toon

# Sign in to Weibo by scanning a QR code in the terminal (saves essential cookies to keyring)
cargo run --release -p weibo2gphotos -- auth qr-login --toon

# Exchange a Google Embedded Setup oauth_token cookie from stdin, verify access, and save to keyring
# Use --dry-run to verify without saving or --expect-email <addr> to guard identity
# Cross-account or post-Clear replacements are rejected while Windows Credential Manager shares one GP_AUTH_DATA entry across homes
cargo run --release -p weibo2gphotos -- auth google-login --toon

# Save credentials from stdin (normalizes essential cookies / required fields)
cargo run --release -p weibo2gphotos -- auth set gp-auth --toon
cargo run --release -p weibo2gphotos -- auth set weibo-cookie --toon

# Remove stored credentials from the OS keyring
cargo run --release -p weibo2gphotos -- auth clear weibo-cookie --toon
cargo run --release -p weibo2gphotos -- auth clear gp-auth --toon
cargo run --release -p weibo2gphotos -- auth clear all --toon
```

## Configure on Linux

Mount already-authorized values as
[owner-only files](../../../docs/linux.md#set-up-linux-sync) and run
`weibo2gphotos auth status --toon`. Rotate or remove mounted files at their
source, not with `auth set`, `auth qr-login`, `auth google-login` or `auth clear`.

## `GP_AUTH_DATA` format

Provide `GP_AUTH_DATA` as a single `application/x-www-form-urlencoded` string
joining the required `key=value` pairs with `&` and preserving percent encoding.
Studio and `auth set` keep only the
[required fields](../../../crates/w2g-gphotos/src/auth.rs). The
[token request](../../../crates/w2g-gphotos/src/rpc/transport/auth_cache.rs)
validates them before sending them to Google.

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

Leave `WEIBO_COOKIE` unset for public access. The app
[manages the visitor session](../../../docs/design/operations.md#visitor-cache-and-refresh)
automatically.

For a personal session on Windows, use **Sign in with QR…** in Studio or
`weibo2gphotos auth qr-login` to establish an isolated session, or enter the
`SUB` value or full Weibo `Cookie` header locally. Studio, `auth qr-login`, and
`auth set` keep only the
[essential cookies](../../../docs/design/operations.md#session-modes). Never
request or print cookie values in chat.

Use the current login status and service response to assess expiry.
[Automatic keyring updates and SSO renewal](../../../docs/design/operations.md#personal-cookie-updates)
keep QR-established Windows keyring sessions alive past the 7-day `.weibo.com`
`SUB` expiry using stored Weibo Passport / Sina SSO cookies (`SRT`, `SRF`,
`SCF`, `ALC`, `SUP`, `ALF`). A bare `SUB`-only paste lacks cross-domain SSO
cookies and should be upgraded once via **Sign in with QR…** (`auth qr-login`).
If Weibo revokes the SSO session or requires verification, ask the user to
[replace the cookie locally](../../../docs/user-guide.md#weibo-asks-me-to-sign-in-again).

## Check local configuration

Open **Settings** → **Accounts** in Desktop Studio or run
`weibo2gphotos auth status --toon`. These
[local checks](../../../crates/w2g-desktop/src/auth_probe.rs) do not
contact either service or confirm that credentials are still valid.

- **Google Photos** shows **Configured** for complete credentials, **Missing**
  for an empty value and **Invalid** for incomplete fields.
- **Weibo** shows **Visitor** for public access, **Configured** for a personal
  cookie that passes local checks, **Invalid Cookie** for malformed input and
  **Expired** for a known expired login.
- **Login Required** reflects a rejection observed in the running Studio
  process. **Read Error** means the credential could not be read. See
  [connection statuses](../../../docs/user-guide.md#check-your-settings).
- **Source** distinguishes Windows keyring and Linux credential files. A Linux
  credential file is read-only to the CLI; only Windows keyring sessions can
  save personal cookie updates across runs.

## Verify credentials

- Start with `auth status --toon`. For a running Studio session, check
  `status --toon` for login failures observed by that process.
- Use offline tests for credential handling. They cannot establish whether a
  service accepts the stored credentials.
- For a requested live Weibo check, use `find-uid --uid "<uid>" --toon` with a
  known account. A successful public lookup can use Visitor mode. Only a request
  that requires a personal session verifies personal access.
- Reserve live sync for authorized uploads. Even a
  [limited sync](../sync-ops/SKILL.md#scope-a-sync) can upload pending photos
  and [move older copies to Trash](../../../README.md#use-the-app).
