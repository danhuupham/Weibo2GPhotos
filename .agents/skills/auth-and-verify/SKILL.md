---
name: auth-and-verify
description: >-
  Configure or verify Google Photos mobile GP_AUTH_DATA and optional Weibo
  WEIBO_COOKIE credentials in .env, or run offline/live checks. Use when
  credentials expire or auth checks fail.
---

# Authentication and verification

Keep credentials in a private `.env` file in the application home directory.
[Process environment variables](../../../crates/w2g-core/src/paths.rs) take precedence over `.env`, even when their values are empty.
Never put credentials in `.env.example` or `config.toml`.

| Service | Configuration | Used for |
| :--- | :--- | :--- |
| Weibo (Visitor mode) | Leave `WEIBO_COOKIE` empty or unset | Public wall crawling (`sync`), media downloads and `find-uid` |
| Weibo (personal session) | `WEIBO_COOKIE` in `.env` | `weibo-follow`, Live Feed Watch and posts that require login |
| Google Photos | `GP_AUTH_DATA` in `.env` | Uploads, captions, favorites, `set-sort-order`, `set-covers`, `search-and-trash`, `search-and-archive`, `archive-to-trash`, live `restore-trash`, live `photo trash`/`photo archive`/`photo unarchive`/`photo restore`, `album prune-shells`, `album remove-items`, live `album split` |

Never copy credentials into the repository or read/print secret files in shell commands.

## `GP_AUTH_DATA` format

Store `GP_AUTH_DATA` as a single `application/x-www-form-urlencoded` string
in your private `.env` file. Join the required `key=value` pairs with `&`
and preserve the percent encoding of each value.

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

- **Default Visitor mode (`WEIBO_COOKIE` omitted or empty in `.env`):** `WeiboClient` automatically mints `SUB` and `SUBP` Visitor cookies via `genvisitor2` and caches them in `.weibo_visitor_cache.json` (`365`-day TTL, refreshed automatically on expiry). No browser login is required for `sync`, `find-uid`, or Desktop Studio (except live feed watch, below).
- **Optional personal cookie (`WEIBO_COOKIE` in `.env`):** Required for `weibo-follow` and live feed watch (or optional logged-in crawling). Set either a bare `SUB` cookie value (`WEIBO_COOKIE=_2A25...`) or a full `Cookie` header (`WEIBO_COOKIE="SUB=_2A25...; SUBP=0033...;"`) copied from browser DevTools on `https://weibo.com`. `XSRF-TOKEN` is warmed up automatically when `weibo-follow --follow` runs.

## Check local configuration

Open **Settings** > **Connections** in Desktop Studio. These [local checks](../../../crates/weibo2gphotos/src/desktop/auth_probe.rs) do not contact either service or confirm that credentials are still valid.

- **Google Photos** shows **Configured** when every required field has a nonempty value.
- **Weibo** shows **Ready** for both Visitor mode and a correctly formatted personal cookie. Read the detail below the badge to see which [session mode](../../../docs/design/operations.md#session-modes) is active. **Invalid Cookie** means the local parser rejected the value.

## Verify credentials

1. Check local database status. If Desktop Studio is running, the output also includes its local connection checks.

```powershell
cargo run --release -p weibo2gphotos -- status --json
```

2. Run the offline Rust tests with `cargo nt` or `cargo gate --fast`. These tests do not verify live credentials.

```powershell
cargo nt
```

3. For a live Weibo lookup without uploading, replace `<uid>` with a known account ID. This uses the active Weibo session.

```powershell
cargo run --release -p weibo2gphotos -- find-uid --uid "<uid>" --json
```

4. Run a live sync only if you intend to modify Google Photos. The page limit applies to discovery per UID. The sync can still upload pending photos and [move older copies to Trash](../../../README.md#run).

```powershell
cargo run --release -p weibo2gphotos -- sync --wall-pages 1
```
