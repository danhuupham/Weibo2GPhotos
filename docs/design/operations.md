# Operations

[Documentation](../README.md#design-decisions) ·
[Sessions](#pacing-and-session-verification) · [Logs](#logging-and-encoding) ·
[Shutdown](#graceful-shutdown) · [CDN](#sina-cdn-ingestion) ·
[Progress](#the-periodic-progress-report) ·
[Studio and IPC](#desktop-studio-lifecycle-and-ipc-control) ·
[Schedules](#built-in-scheduler-and-windows-startup)

Use this page to trace a running sync, interpret its logs or understand how
Studio schedules and stops jobs.

## Pacing and session verification

Use paced requests and automatic Visitor sessions for public posts. The host
reads personal `WEIBO_COOKIE` and `GP_AUTH_DATA` through its
[credential backend](#session-modes).

**Context.** Weibo throttles aggressive callers and gates desktop AJAX endpoints
behind `SUB` cookies. Minting Visitor cookies automatically removes interactive
browser setup for public crawls, while an expired personal `WEIBO_COOKIE` must
still abort the run instead of silently skipping accounts.

### Request pacing

- Wall page fetches are paced by `AdaptivePacer` using
  `Settings.discovery.wall_page_delay`, decoupled from download and upload time.
- `ReqwestTransport` fetches previews, `/large` originals, and Live Photo clips
  over one shared Tokio runtime (`w2g-cdn-io`) and async `reqwest::Client`
  (`.no_gzip()`, bypassing `http2_adaptive_window`). Studio cover thumbnails use
  the blocking `CdnClient` instead (see
  [Desktop Studio lifecycle and IPC control](#desktop-studio-lifecycle-and-ipc-control)).
- A no-redirect sibling client splits `video.weibo.com` 302 signing (under
  `LiveClipGate`) from redirected `.mov` streaming (outside the gate), while
  discovery uses `WeiboClient`. Non-throttle routed image/preview errors retry
  rapidly with shard rotation, whereas HTTP `418`/`429` on those fetches enforce
  a linear backoff floor (or larger `Retry-After`). Live-clip fetches use paced
  retries instead and do not rotate shards.
- `WeiboClient` runs with bounded connect and request timeouts and attaches
  parsed `Retry-After` delays to `WeiboError::Network`, while discovery and
  media callers wrap requests in `pacing::retry`.
- `WeiboClient` and `ReqwestTransport` send `DESKTOP_USER_AGENT` for every Weibo
  desktop endpoint (`weibo.com`, `s.weibo.com`) and every Sina CDN fetch.
- `pacing::retry` is the shared retry helper used by the sync pipeline, and a
  `StopEvent` aborts its backoff. It honors clamped `Retry-After` delays
  (numeric seconds or HTTP-date) when they exceed policy backoff.

### Session modes

`WeiboClient` selects the session from `WEIBO_COOKIE` in the host credential
backend (Windows Credential Manager via
[`keyring.rs`](../../crates/w2g-platform/src/keyring.rs), or an
[owner-only mounted file on Linux](../linux.md#set-up-linux-sync)). The host
binary installs the backend, so offline tests never touch live credentials. On
Windows, Studio **Sign in with QR…** and `weibo2gphotos auth qr-login`
([`qr_login.rs`](../../crates/w2g-weibo/src/qr_login.rs)) can establish an
isolated personal Weibo session directly via Weibo's QR sign-in endpoints
without sharing cookies with a desktop browser. QR sign-in executes Weibo's
cross-domain SSO handoffs (`crossDomainUrlList`) and retains essential Weibo and
Sina SSO cookies (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`, `ALF`, `SCF`, `SRT`,
`SRF`, `ALC`, `SUP`, `SSOLoginState`) across `weibo.com`, `passport.weibo.com`,
`login.sina.com.cn`, and `passport.weibo.cn` as compact UTF-8 JSON within the
2,560-byte OS keyring limit (`weibo2gphotos auth set` / manual paste retains the
same essential names on `.weibo.com`).
[`WeiboCookieJar`](../../crates/w2g-weibo/src/session.rs) marks imported and
server-issued cookies as `Secure`. Use HTTPS for remote endpoints. The cookie
store also accepts loopback HTTP for offline tests.

| `WEIBO_COOKIE` | Mode | On login challenge |
| :--- | :--- | :--- |
| Empty or unset | Visitor | Refresh once; persistent blocks stay scoped to the post or UID. |
| Valid `SUB` or `Cookie` header | Personal | Attempt SSO recovery once on Windows keyring sessions; abort discovery if rejected. |
| Malformed value | Startup error | Fail without echoing the token. |

Mode variants and error types in
[`session.rs`](../../crates/w2g-weibo/src/session.rs) and
[`models.rs`](../../crates/w2g-weibo/src/models.rs):

- **Visitor (`WeiboSessionMode::Visitor`).** Used when `WEIBO_COOKIE` is missing
  or empty; refreshes the Visitor session and retries once.
- **Personal (`WeiboSessionMode::PersonalCookie`).** Accepts a bare `SUB` token
  or a quoted or unquoted `Cookie` header containing `SUB`; raises
  `WeiboError::LoginRequired` on a login challenge.

Both modes recognize HTTP 401/403, `ok: -100` and `Sina Visitor System` HTML.
Personal mode also treats login redirects and the known guest timeline in an
`allGroups` response as `WeiboError::LoginRequired`, even with `ok: 1`. The
single retry must identify the same personal account before Watch can use it.
Callers check this error with `WeiboError::is_login_required`.

#### Personal cookie updates

Studio and `auth status` show **Configured** for a personal cookie that passes
local checks. An expired desktop `SUB` is **Expired** unless a verified UID
and an unexpired SSO cookie allow keyring recovery. If Weibo challenges the
session, Studio shows **Login Required** and directs the
user to [replace the cookie](../user-guide.md#weibo-asks-me-to-sign-in-again).

The [credential module](../../crates/w2g-core/src/credentials.rs) tracks
rejected logins in memory by service and a process-local fingerprint of the
effective credential. For Weibo, the fingerprint uses the personal desktop `SUB`
while present, or a domain-scoped Passport/Sina SSO cookie while it is expired.
The same cookies qualify for recovery and identify its cooldown. A late result
for an older value cannot change a new login's status. Reading the personal feed
confirms a Weibo login. A public page cannot confirm it. For Google Photos, the
token exchange and final authenticated RPC responses update the status.
Transient failures leave it unchanged. The
[status probe](../../crates/w2g-desktop/src/auth_probe.rs) refreshes
on these changes without starting a network request or restarting the watcher.
Structured `auth status` output (`--json` or `--toon`) includes a `status` field
for each service, using the
[connection status names](../../crates/w2g-desktop/src/types/settings.rs) in
`snake_case`. The top-level `writable` flag identifies a backend that supports
credential writes. On Linux,
[mounted credentials](../linux.md#headless-linux-x86_64) are reported as
`source: "credential_file"`, and `writable` is `false`. The `keyring_configured`
field identifies entries in an actual keyring only. Update or remove Linux
credential files at their source; `auth set`, `auth qr-login`,
`auth google-login` and `auth clear` cannot change them.

For keyring sessions,
[personal cookie handling](../../crates/w2g-weibo/src/personal_session.rs) saves
persistent, root-path companion updates and same-value `SUB` expiry changes from
successful `https://weibo.com` JSON responses (`ok: 1`). A passive response
cannot replace the active `SUB` with an unverified value. It preserves the server's domain
and expiry in the same keyring entry and checks that the stored entry still
matches the one loaded by this client before writing. A failed save leaves the
current session running. Session-only updates stay in memory. Mounted files and
explicitly injected credentials never receive write-back.

Studio and the CLI serialize keyring writes using an empty lock file in
`%LOCALAPPDATA%` so an old session cannot overwrite a manual change. Before each
Set or Clear, the app advances a separate nonsecret revision for that credential
in the keyring. Clear keeps the revision even when no login exists. A pending QR
sign-in checks both the revision and stored value under the lock; a newer Clear
or replacement in either Studio or the CLI wins. At startup, a writable client
checks its resolved cookie against the value and revision read together under
the lock. A changed or cleared entry or an unreadable revision fails setup so
the caller can reload and retry without marking the login expired. Mounted
files and the `watch check` preview remain read-only.

Automatic writes carry the first and current revisions of
that login, including companion updates before the first UID confirmation.
Another client can adopt the session after a challenge only once its UID has
been verified. A manual sign-in starts a new sequence; Clear or restoring an older
entry breaks the sequence.

**Active SSO renewal and 7-day auto-recovery (Windows keyring only).** Weibo
limits a static `.weibo.com` `SUB` session to roughly 7 days while long-lived
Passport (`SRT`, `SRF`, `SCF`) and Sina SSO (`SUP`, `ALC`, `ALF`) cookies allow
silent ticket exchange. After a confirmed personal feed or `followContent` read,
[the client](../../crates/w2g-weibo/src/client/renewal.rs) runs a rolling check
at most once every 12 hours per process (shared between Watch and sync),
refreshing Sina SSO (`updatetgt.php` / `sso/login.php` -> `wbsso/login`),
Weibo Passport identity restore (`visitor?a=restore` / `genvisitor2` `data.alt`
-> `sso/v2/login`), and desktop home cookies. If a personal `SUB` expires after
7 days while the PC was offline or mid-run (`ok: -100`), the client
attempts one serialized SSO restoration per read (with a per-login cooldown)
and retries the read once. A failed recovery can be retried after cooldown.
Follow mutations are never automatically recovered, redirected or replayed.
Local status checks, custom origins, Visitor sessions and read-only credentials
never trigger renewal.

The keyring stores the account UID verified during QR sign-in, or learned from
an authenticated `ajax/feed/allGroups` read with the original desktop `SUB`.
Old cookie arrays and pasted headers remain readable, but SSO cannot establish
the original identity after that `SUB` has expired. The staged feed must report
the same unambiguous, non-guest UID. If its response replaces `SUB`, the client
checks the new value once more and discards the proposal if it changes again.
A failed optional renewal leaves the successful read and active login intact;
only a verified replacement can recover an already rejected session. Both paths
check the keyring value and revision before committing.

`weibo_session_renewal` records the check or recovery outcome (`saved`,
`recovered`, `unchanged`, `superseded`, `deferred`, `login_required`,
`canceled`). `weibo_cookie_updated` records `sub_rotated` and `expiry_extended`
on successful keyring changes, including passive updates. Neither event contains
cookie values, response bodies or account IDs.

#### Visitor cache and refresh

- Load `{app_home}/.weibo_visitor_cache.json` or mint `SUB` and `SUBP` at
  `visitor.passport.weibo.cn/visitor/genvisitor2`, falling back to
  `passport.weibo.com/visitor/genvisitor2`.
- Save the cache atomically with `w2g_core::paths::write_json_atomic`.
- Serialize refreshes with a generation mutex and limit them to one per
  `DEFAULT_VISITOR_REMINT_COOLDOWN`.
- A persistent challenge returns `WeiboError::VisitorRestricted`. Discovery
  defers the post to `discovery_failures` and withholds `full_sync_completed`
  for personal-cookie recovery, or fails only that UID's wall.

#### Retry exceptions and follows

- In Visitor mode, `find-uid` can still use HTML search results when the
  side API requires login. If HTML also fails, HTTP 418/429 or a parsed
  `Retry-After` takes precedence over the visitor restriction. The CLI reports
  the status and any parsed delay in seconds instead of a login hint. An
  ordinary HTML 503 preserves the restriction. Neither case replays the search.
- Post details stop retrying missing or visitor-restricted posts
  (`WeiboError::Parse`, `WeiboError::VisitorRestricted`, HTTP 404/410), while
  statuses 418, 429, and 5xx still back off.
- `weibo-follow` requires a personal `WEIBO_COOKIE` from the configured
  credential backend (`require_personal_cookie`) and warms up `XSRF-TOKEN` via
  `followContent` (falling back to desktop `GET /`) before `friendships/create`.
  It caps `friendships/create` at `MAX_FOLLOWS_PER_RUN` per invocation, spaces
  profile checks by `FOLLOW_PROFILE_PACE`, and follow POSTs by jittered delays,
  and reports deferred UIDs so a later run can continue.
- The uploader's album creation and attachment, its newest-first sort
  application, caption retries, favorite retries, displaced-photo trash, and
  bounded shell deletion in album repair pass
  `first_attempt_always_runs = true`, so work already inside the retry still
  starts its first attempt after a stop. Caption and single-favorite entry
  points check the stop event before invoking their retry. Standalone
  `set-sort-order` and the split shard-sort use the non-finalizing retry helper
  and do not set the flag.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `WEIBO_COOKIE` (host credential backend) | `""` (Visitor mode) | Optional personal `SUB` value, `Cookie` header, or QR multi-domain SSO cookie set (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`, `ALF`, `SCF`, `SRT`, `SRF`, `ALC`, `SUP`, `SSOLoginState`) for `weibo-follow`, Live Feed Watch and logged-in crawling |
| `VISITOR_CACHE_TTL_SECS` | `31536000` (`365` d) | Lifetime of cached Visitor `SUB`/`SUBP` tokens in `.weibo_visitor_cache.json` |
| `DEFAULT_VISITOR_REMINT_COOLDOWN` | `300` s | Minimum interval between automatic `genvisitor2` refreshes |
| `wall_page_delay` | `3.0` s | Base delay for `AdaptivePacer` wall page fetches (±10% jitter) |
| `RETRY_WEIBO_WALL` | 3 × 5 s, ×2, max 20 s, ±10% | Wall page fetch |
| `RETRY_WEIBO_POST` | 3 × 5 s, ×1.5, max 15 s, ±10% | Post detail fetch |
| `RETRY_MEDIA` | 3 × 0.5 s, ×2, max 4 s, ±20% | Media download (418/429 adds ≥ 5s floor) |
| `RETRY_LIVE_CLIP_PACED` | 3 × 4 s, ×2, max 12 s, ±25% | Live Photo companion clip fetch |
| `RETRY_PREVIEW` | 3 × 0.4 s, ×2, max 3 s, ±20% | Preview fetch (418/429 adds ≥ 5s floor) |
| `RETRY_UPLOAD` | 2 × 5 s, ×2, max 15 s | Google Photos upload |
| `RETRY_MUTATION` | 3 × 3 s, ×2, max 8 s | Caption, favorite, album create/attach, trash |
| `RETRY_SEARCH` | 3 × 30 s, ×2, max 120 s, ±10% | Google Photos search RPC |
| `RETRY_COVER` | 3 × 15 s, ×2, max 30 s | Album cover update |

**Where it lives.**

- [`pacing.rs`](../../crates/w2g-core/src/pacing.rs) owns `AdaptivePacer`,
  `httpdate`-backed `Retry-After` parsing, the `RetryPolicy` presets, and the
  `retry` loop.
- [`client.rs`](../../crates/w2g-weibo/src/client.rs) owns `WeiboClient`,
  with [visitor session refresh](../../crates/w2g-weibo/src/client/visitor.rs),
  [request throttling](../../crates/w2g-weibo/src/client/throttle.rs) and
  [desktop requests](../../crates/w2g-weibo/src/client/request.rs).
- [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) owns `ReqwestTransport` and
  media retry policies.
- [`models.rs`](../../crates/w2g-weibo/src/models.rs) owns
  `WeiboError::VisitorRestricted`, `WeiboError::is_login_required`,
  `WeiboError::is_permanent_post_error`, and
  `WeiboError::is_permanent_wall_error`.
- [`session.rs`](../../crates/w2g-weibo/src/session.rs) owns `WeiboSessionMode`,
  `cookie_store::CookieStore`-backed `WeiboCookieJar`, `parse_weibo_cookie_str`,
  `normalize_weibo_cookie`, `parse_visitor_jsonp`, and
  `.weibo_visitor_cache.json` persistence.
- [`qr_login.rs`](../../crates/w2g-weibo/src/qr_login.rs) owns `WeiboQrSession`,
  `QrPollOutcome` and `QrLoginResult`. The session isolates
  [polling](../../crates/w2g-weibo/src/qr_login/polling.rs),
  [URL validation](../../crates/w2g-weibo/src/qr_login/url_validation.rs) and
  [cookie handoff](../../crates/w2g-weibo/src/qr_login/handoff.rs).
- [`embedded_auth.rs`](../../crates/w2g-gphotos/src/embedded_auth.rs) owns
  unofficial Option 1 Embedded Setup `oauth_token` exchange into canonical
  mobile `GP_AUTH_DATA` and live verification (`VerifiedGooglePhotosAuth`)
  before active-job, shared-keyring-revision, and library-state guards,
  explicit confirmation, and baseline-checked keyring persistence (rejecting
  cross-account and post-Clear replacements while Windows Credential Manager
  shares one global `GP_AUTH_DATA` entry across app homes).
- [`credentials.rs`](../../crates/w2g-core/src/credentials.rs) resolves
  `WEIBO_COOKIE` and `GP_AUTH_DATA` through `CredentialStore`. The
  [Windows adapter](../../crates/w2g-platform/src/keyring.rs) reads
  Windows Credential Manager. The app ignores environment variables with these
  names.

## Logging and encoding

**Decision.** Write one rotating file log stamped with the run id and the
machine's own clock in a structured format, echo to the parent console only for
foreground CLI commands, and keep every text path UTF-8 safe.

**Context.** A run lasts hours and touches multiple concurrent worker threads.
The operator reads the log from disk or the Desktop Studio log viewer, so there
is one file and one timestamp format.

### Log destinations

`w2g_core::logging::setup_logging` writes one structured record per line to
`logs/weibo2gphotos.log`. Sync, search-and-trash, restore-trash and Studio jobs
share this file.

- Read-only CLI commands skip `setup_logging` so status probes never attach a
  write handle to `logs/weibo2gphotos.log` (`status` reads the file tail in
  read-only mode). Commands dispatched without `with_job_logging` skip it too.
- The CLI (`weibo2gphotos.exe`, `SUBSYSTEM:CONSOLE`) echoes foreground records
  at `INFO` or higher to `stderr`.
- Studio writes only to the log file. Its windowless launcher
  (`weibo2gphotos-studio.exe`, `#![windows_subsystem = "windows"]`) forwards
  `app --gui-host` to `weibo2gphotos.exe` with `CREATE_NO_WINDOW`.

### Events and log levels

- `sync_run` logs `event=startup_metadata`, `event=run_summary`,
  `event=missing_captions`, and `event=run_failed` on abort, while
  `scheduler::run` logs `event=scheduler_done`.
- A committed batch logs one `INFO` confirmation (`event=batch_committed`) with
  `uid`, `album`, `batch`, and `uploaded` counts.
- Discovery binds thread-local fields (`uid`, `album`, `post`) via
  `with_log_context` during per-account walks, and structured batch/scheduler
  events carry explicit `uid`, `album`, and `batch` fields so worker warnings
  and errors stay attributable.
- `ProgressReporter` logs `event=progress` periodically when active or changed,
  skipping duplicate idle lines. Discovery logs `event=discovery_done` when a
  walk completes, and accounts log `event=uid_done` when active or incomplete.
- Routine setup, known posts, normal pacing, per-candidate rejections, upload
  timings, zero-match walks, retry internals, duplicate replacements, and
  successful metadata updates stay at `DEBUG`.

### Record format and rotation

The default level is `INFO`. Each line follows the format
`<local stamp> <LEVEL> <key=value ...> [| <message>]`. The `log_tail` in both
`status --json` and `status --toon` excludes `DEBUG` and continuation lines.

- Record fields put `run=<id>` or `job=<name>`, `src=<module>`, optional
  `thread=<name>` (omitted for configured singleton threads via
  `LoggerInitOptions::singleton_threads`), and `event=<name>` ahead of bound
  context and extras. Values with whitespace or quotes are quoted to remain one
  token.
- `redact_url_query` and Scotty path redaction strip `?upload_id=...` and
  session path segments before errors reach logs. Setting `W2G_LOG_LEVEL=DEBUG`
  enables debug records.
- The logger rotates at local midnight, compresses the rolled file atomically
  via a random temp file (`tempfile` + `persist_noclobber`) into gzip, and keeps
  backups up to `LOG_BACKUP_COUNT`. When another live Windows process holds
  `logs/weibo2gphotos.log` open and `unlink` hits a sharing violation, the
  rotator truncates the active file instead of losing the rollover.
- `load_settings_with_albums` and `parse_config_doc_str` strip UTF-8 BOMs
  (`\u{feff}`) before parsing `config.toml`.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `W2G_LOG_LEVEL` | `INFO` | Set `DEBUG` to include debug records in `logs/weibo2gphotos.log` |

**Where it lives.**

- [`logging.rs`](../../crates/w2g-core/src/logging.rs) owns `setup_logging`,
  `LoggerInitOptions` and `DEFAULT_LOG_FILE`. See the
  [writer](../../crates/w2g-core/src/logging/writer.rs) for `with_log_context`,
  [rotation](../../crates/w2g-core/src/logging/rotation.rs) for midnight gzip
  backups, [redaction](../../crates/w2g-core/src/logging/redact.rs) for URL
  filtering and the [parser](../../crates/w2g-core/src/logging/parser.rs) for
  `tail_log`, `parse_log_line` and `read_parsed_log_entries`.
- [`cli.rs`](../../crates/weibo2gphotos/src/cli.rs) and
  [`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs) skip logger
  setup for read-only commands.
- [`config.rs`](../../crates/w2g-core/src/config.rs) owns BOM-safe `config.toml`
  loading and credential resolution via
  [`credentials.rs`](../../crates/w2g-core/src/credentials.rs).

## Graceful shutdown

**Decision.** Treat the first interrupt as a graceful stop that commits the
batch in flight, and the second as an immediate abort.

**Context.** A sync uploads photos that must not be lost or half-recorded. An
interrupt has to leave the database and the album consistent.

### Stop requests

The foreground CLI intercepts SIGINT and SIGTERM through
[`signal.rs`](../../crates/w2g-platform/src/signal.rs) (`ctrlc` and
`SignalGuard`). Studio reaches the same `GracefulShutdown` state through the
`sync_stop` loopback command or tray menu.

| Request | Signal | Effect |
| :--- | :--- | :--- |
| First interrupt or graceful stop | `stop_event` | Stop scheduling work and let the active commit finish. |
| Second interrupt, `stop --force` or **Force Stop Sync** | `force_event` | Cut short remaining post-detail requests and displaced-photo trash calls; a second foreground signal exits with code `130`. |

**Windows shutdown/logoff.** The
[session handler](../../crates/w2g-platform/src/session.rs) requests
graceful shutdown on an actual session end, not a canceled sign-out. It replies
to Windows without waiting for the drain. Windows may terminate the process
before a commit finishes; restart with
[the same database](#completion-and-recovery). The handler does not guarantee a
drain interval.

### In-flight work on stop

- **Discovery and prefetch.** Stop fetching wall pages and starting candidates.
  Unstarted or interrupted batches return their photos to `pending`.
- **Uploads.** Upload RPCs already started and groups whose Stage 2 commit
  completed finish attaching and commit records to `state.sqlite3`. Workers stop
  claiming new items on stop, Phase A discards unstarted groups, and unstaged
  items are skipped without failure recording. Uncommitted items in the
  [`ReadyPool`](./discovery-and-queue.md#the-prefetched-batch-pipeline) and
  staged queues return to `pending`.
- **Metadata.** `PostBatchWorker` and `apply_metadata_entries` halt pending
  caption and favorite RPCs, leaving unapplied entries in the database. The
  scheduler defers unstarted displaced-photo Trash to the next eligible run;
  a stopped final retirement drain preserves unresolved receipts.
- **Waits.** Retry loops, `read_capped`, `AdaptivePacer::wait()`,
  `ReadyPool::pop_for_upload` and `upload_batch_to_album` watch `stop_event` to
  interrupt delays.

### Completion and recovery

A halted run leaves `full_sync_completed` unset. `commit_batch` logs each
committed count, and `upload_batch_to_album` warns about partial batches. A
forced abort reports how many uploaded photos still lack captions.

After a forced abort or mid-upload `GoogleAuthExpired`, resume with the same
`state.sqlite3`. The next sync
[recovers pending uploads](./uploading-and-albums.md#upload-failures) by media
key or stored SHA-1. A lookup failure leaves the hash available for another
attempt.

**Where it lives.**

- [`shutdown.rs`](../../crates/w2g-core/src/shutdown.rs) owns pure
  `GracefulShutdown`, `SignalStage`, `stop_event`, and `force_event`.
- [`signal.rs`](../../crates/w2g-platform/src/signal.rs) owns `ctrlc`
  registration, `SignalGuard`, and SIGINT exit code 130.
- [`session.rs`](../../crates/w2g-platform/src/session.rs) owns the
  hidden Windows session-end window and pump thread; Studio and foreground jobs
  install it next to their existing stop paths.
- [`commit.rs`](../../crates/w2g-gphotos/src/uploader/commit.rs) owns
  `upload_batch_to_album`.
- [`batch.rs`](../../crates/w2g-sync/src/commit/batch.rs) owns `commit_batch`.

## Sina CDN ingestion

**Decision.** Send every Sina CDN request with a desktop referer, and spread
image requests over the Sina edge shards.

**Context.** Sina CDN rejects browser `User-Agent` requests that omit `Referer`
or carry a foreign `Referer` with HTTP 403. A single edge node also throttles or
serves transient 404s under burst load.

**Rules.**

- Every media request in `ReqwestTransport` and `CdnClient` carries
  `Referer: https://weibo.com/` (`SINA_REFERER`) and `DESKTOP_USER_AGENT`.
- Only the Sina CDN and the official Weibo video host may serve media
  (`is_weibo_media_url`). A photo or clip URL on another host is refused both by
  the parser and at the fetch boundary.
- Image and preview fetches verify image magic bytes (JPEG, PNG, WebP, GIF)
  after the capped read instead of trusting `Content-Type`. When preview
  fetching is configured to reject GIFs (`PreviewFetch::Gif`), `read_all_capped`
  aborts immediately without retrying as soon as `Content-Type: image/gif`
  arrives or the opening chunk matches `GIF87a`/`GIF89a`. Non-image bodies
  rotate across Sina shards as retryable failures.
- `next_sina_url` rotates round-robin across `wx1` to `wx4` by default, while
  routed image and preview fetches use `SinaShardSelector` to prioritize
  healthy, low-latency shards, penalize failing or throttled shards with
  cooldowns, and rotate without shard penalty on `400`/`404`/`410`.
- `ReqwestTransport`, `WeiboClient`, and `CdnClient` resolve `*.sinaimg.cn`,
  `video.weibo.com`, and `weibo.com` through dual-stack
  `FastestIpResolver`/`FastestIpCache`, each client owning its own resolver
  instance (each factory builds a new cache; only callers passing a shared `Arc`
  resolver share one)
  ([`fastest_ip.rs`](../../crates/w2g-core/src/net/fastest_ip.rs),
  [`dns.rs`](../../crates/w2g-core/src/net/dns.rs)).
- DNS resolution probes IPv4 and IPv6 candidates concurrently on a bounded
  worker pool with an IP-literal fast path and a bounded-TTL cache, preferring
  the lowest-RTT POP while keeping slower candidates as fallbacks.
- `tvax1`–`tvax4` and `ww1`–`ww4` URLs are folded into `wx` and never requested
  directly.
- `rotate_sina_host` / `rewrite_to_sina_shard` steps across remaining shards on
  retries, bypassing single-node throttling and per-shard 404s. Companion Live
  Photo fetches acquire `LiveClipGate` only around `video.weibo.com` 302 signing
  and release the gate permit immediately before streaming the redirected `.mov`
  from `livephoto.us.sinaimg.cn` (validating `is_weibo_media_url` on
  `Location`), treating HTTP 404 and 410 on either hop as permanent
  `LiveClipGone` errors.
- `read_all_capped` / `read_capped_checked` pre-allocate the exact declared
  `Content-Length` (clamped by cap) when available, eliminating vector
  reallocation copies on large `/large` downloads and `.mov` clips.
- The preview fetch spends one GET per retry attempt, stepping shards per
  attempt, so `RETRY_PREVIEW` bounds the attempts before the `/large` fallback
  (while `PreviewFetch::Gif` exits on attempt 1 without fallback).

**Where it lives.**

- [`fastest_ip.rs`](../../crates/w2g-core/src/net/fastest_ip.rs) and
  [`dns.rs`](../../crates/w2g-core/src/net/dns.rs) — pure-`std` `FastestIpCache`
  dual-stack TCP RTT probing, bounded worker pool, TTL caching, and shared
  `FastestIpResolver` (`reqwest::dns::Resolve`) across upload and download HTTP
  clients.
- [`sina_cdn.rs`](../../crates/w2g-core/src/sina_cdn.rs) owns `SINA_REFERER`,
  `DESKTOP_USER_AGENT`, `sina_url`, `to_weibo_size`, `next_sina_url`,
  `rotate_sina_host`, `extract_sina_shard`, `rewrite_to_sina_shard`,
  `parse_sina_pid_dimensions`, `is_sina_gif_pid`, and `is_weibo_media_url`.
- [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) and
  [`shard_selector.rs`](../../crates/w2g-weibo/src/shard_selector.rs) own
  async-backed preview (with `PreviewFetch` early GIF abort), original image,
  cover-thumbnail, and 302-split gated live-clip fetches (`ReqwestTransport`)
  plus EWMA/penalty shard health routing (`SinaShardSelector`).
- [`sina_cdn.rs`](../../crates/w2g-core/src/net/sina_cdn.rs) owns redirect-safe
  blocking Studio thumbnail fetches (`CdnClient`), shared
  `sina_redirect_policy`, and `ThumbSize`.
- [`parser.rs`](../../crates/w2g-weibo/src/parser.rs) owns the host check of
  parsed photo and clip URLs.

## The periodic progress report

**Decision.** Report the progress of a run as an ordinary log line, once a
minute.

**Context.** A live run logs a line per batch, so the terminal scrolls without
saying how much is left, and a percentage stays near zero for days on a large
backlog. A line that rewrites itself cannot be piped or scrolled back, and it
hides the records it draws over.

**Rules.**

- The progress report emits a plain log record without ANSI colors, spinners, or
  carriage returns. It reaches the console and log file alongside ordinary run
  events.
- `ProgressReporter` writes one line every `REPORT_INTERVAL_SECONDS` from a
  background thread while active, skipping duplicate lines when idle and
  unchanged.
- The report opens `state.sqlite3` via `ReadOnlyDb`, staying silent if the file
  is missing. Counters query
  [the state database](./storage-and-run-safety.md#the-state-database).
- The uploads of the run are the rows whose `uploaded_at` is at or after the
  start of the report, so a rejected row never counts as an upload. Trashing or
  displacing an uploaded photo keeps its `uploaded_at`, so the run upload
  counter never moves backwards.
- The stamps carry the offset of the machine that wrote them, so they are
  compared as instants and not as text. The queue depth is the current pending
  count.
- The rate counts uploads per second since the report started. The queue spans
  all accounts and includes photos that screening will reject.
- `BatchProgress` tracks only the active batch (`album`, `number`, and `total`
  upload candidates), and `ProgressReporter` logs `album`, `batch`, and
  `batch_total` without per-item progress callbacks.
- `RunActivity` holds discovery counters in memory without a second query. Caps
  prevent duplicate events from pushing `done` past `total`.
- The report prints only the uploading batch and its album, because durable
  state updates on batch commit. Batch numbers count inside one account, so the
  album identifies the source.
- The file records the counts as `uploaded` and `queued`. A positive upload rate
  adds `rate`, and newly indexed posts add `posts` once discovery succeeds.
- `run_sync_with_deps` starts the report when the sync run opens and stops it
  before `event=run_summary`, and `ProgressReporter::stop()` is idempotent.

**Where it lives.**

- [`report.rs`](../../crates/w2g-sync/src/progress/report.rs) owns
  `ProgressReporter`.
- [`counters.rs`](../../crates/w2g-sync/src/progress/counters.rs) owns
  `BatchProgress` and `RunActivity`.
- [`snapshot.rs`](../../crates/w2g-sync/src/progress/snapshot.rs) owns
  `format_duration` and the snapshot shapes the report renders.

### Measuring peak upload rates

In December 2026, one Windows library tracked **1,710,720 uploaded photos
(6.04 TB)**, including **150,843 Live Photos** with embedded video. Its
fastest minute averaged **12.5 photos per second**.

| Rolling window | Most photos uploaded | Average in that window |
| :--- | ---: | ---: |
| 60 seconds | 750 | 12.5 photos/s |
| 5 minutes | 2,400 | 8.0 photos/s |
| 1 hour | 12,840 | 3.57 photos/s |

The busiest minute by size was a different window: **3.65 GB in 60 seconds
(60.8 MB/s)** across 539 photos. These peaks from local upload history
measure completed batches, not network bandwidth or Google storage usage.

These are rolling peaks, not the running average in the progress log. For each distinct
`photos.uploaded_ms` timestamp, count rows in the window ending at that time,
excluding the start and including the end. Keep the largest count for each
window length and divide by its duration in seconds. For the peak by size,
maximize the sum of `final_bytes` independently. Units are decimal (1 MB =
1,000,000 bytes).

Like **Upload activity**, the calculation includes photos later displaced or
trashed if they retain an upload timestamp. In contrast, `stats` counts only
rows still marked `uploaded` for the library's uploaded total, byte size and
embedded Live Photos. A batch can share one timestamp, and [recovery](uploading-and-albums.md#upload-failures)
can finish an attachment without sending the bytes again. A one-second spike
is not a reliable measure of transfer speed.

## Desktop Studio lifecycle and IPC control

Windows ships native GPUI Studio and a windowless launcher. The Linux CLI is
headless by default; the [opt-in GPUI build](../linux.md#build-linux-studio)
runs Studio in a graphical session. The CLI controls the resident Studio over
authenticated loopback IPC, not a separate worker service.

### Runtime, telemetry caches, and loopback IPC

[`IpcServer`](../../crates/w2g-desktop/src/ipc_server.rs) binds a
dynamic port on `127.0.0.1` and verifies the per-launch token. Studio workers
call the in-process runtime directly.
[Dashboard telemetry](../../crates/w2g-desktop/src/dashboard_cache.rs)
caches results by database version and uses a bounded read-only WAL pool. A
missing database yields empty telemetry without creating it. A Windows
`--minimized` launch defers the first dashboard read until the window is shown;
IPC and scheduled jobs can still start.

### Window, tray, and job lanes

- `resolve_app_home` ([`paths.rs`](../../crates/w2g-core/src/paths.rs)) resolves
  workspace home in strict precedence: `--home`, `W2G_HOME`, CWD (if containing
  `config.toml` or `state.sqlite3`), up to 3 ancestors of `current_exe()` (only
  ancestors that themselves contain `config.toml` or `state.sqlite3` count),
  then `%LOCALAPPDATA%/Weibo2GPhotos` when `LOCALAPPDATA` is set, otherwise the
  CWD.
- On Windows, `weibo2gphotos-studio.exe` or
  `weibo2gphotos.exe app [--minimized]` starts the native host with
  `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` and null stdio. Closing the
  terminal does not kill that Windows host. When the tray initializes and
  `[desktop].close_to_tray` is true, closing the window hides it to the tray.
- On Linux with `gpui-studio`, `weibo2gphotos app` and `weibo2gphotos-studio`
  run in the foreground. Linux has no tray, minimized launch, or login launcher.
  Close the window or send authenticated `quit` with the same app home to stop
  Studio.
- The single-instance `.weibo2gphotos.app.lock` stores the local IPC endpoint
  and token next to the database while Studio runs. Linux creates it owner-only
  and rejects an insecure or linked lock; do not print or share its contents. A
  second interactive launch asks the existing window to show rather than
  starting another Studio.
- Quit shuts down `DesktopRuntime`, stops IPC and releases the app lock. On
  Windows the tray icon is dropped too.
- `DesktopRuntime` runs a dedicated sync lane (`active_job`) plus independent
  per-operation maintenance lanes, each with its own `GracefulShutdown`.
- Long-held OS `ProcessLock` guards stay scoped to `.weibo2gphotos.lock`
  (foreground `sync`, `vacuum`, `rebuild-indexes`, live `album split`, live
  `reset-account --mode wipe`, and the paired CLI maintenance passes) and
  `.gphotos_maint.lock` (the paired passes plus live Google Photos maintenance
  lanes); see the lock table in
  [Run safety](storage-and-run-safety.md#run-safety). Some Studio maintenance
  lanes hold only `.gphotos_maint.lock`. Studio shard repair and live search
  actions take both locks, always taking the run lock first. This prevents a
  shard binding from changing while Sync or Watch is attaching photos. The CLI
  exits `2` while another run holds that lock.

### CLI IPC control

> [!WARNING]
> `sync --background` looks for
> [Studio's lock](../../crates/w2g-desktop/src/ipc.rs) in the database
> directory. Two database filenames in that directory share the same lock. A
> running Studio keeps its own home, config and database paths. Use foreground
> `sync` if you need different paths.

- On Windows only, `weibo2gphotos sync --background` sends authenticated
  `sync_start` over loopback IPC, spawning internal
  `current_exe() app --gui-host --minimized` with
  `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` and waiting for
  `.weibo2gphotos.app.lock` if no Desktop Studio is active. Never pass
  `--gui-host` directly from a terminal, as doing so keeps the console attached.
- The [sync handler](../../crates/weibo2gphotos/src/cli/dispatch/sync_handlers.rs)
  validates settings locally. The
  [launcher](../../crates/weibo2gphotos/src/cli/dispatch/ipc_control.rs) passes
  `--home`, `--config` and `--db` to Studio. The
  [`sync_start` request](../../crates/w2g-desktop/src/types/jobs.rs)
  carries only `album`, `uids`, `wall_pages` and `dry_run`.
- `weibo2gphotos stop [--force]` skips config validation and file logging, reads
  `.weibo2gphotos.app.lock`, and sends authenticated `sync_stop`
  (`{ "force": true|false }`, plus optional `"job_id"` for Studio maintenance
  stops) to trigger `GracefulShutdown`.
- `stop` polls until the job finishes, the app lock clears, or
  `STOP_WAIT_TIMEOUT` expires. For a foreground scheduler or watcher, it exits
  with guidance to use Ctrl+C, SIGTERM on Linux, or a service manager; it sends
  no signal.
- `weibo2gphotos status` with `--json` or `--toon` queries authenticated `state`
  when Studio holds `.weibo2gphotos.app.lock` and reports `desktop_app`
  alongside `state.sqlite3` lock state, counters, recent runs, and trailing log
  lines. A foreground scheduler or watcher holds the same app lock without
  opening an IPC server; while held, `foreground_service` shows the mode and
  PID. The database opens before the app probe, so with a missing or
  stale-schema database the command returns only the error envelope.

**Consequences.**

- `stop` exits with code `1` when no Desktop Studio is running, or when an
  active run is still draining. Without a `job_id`, `stop` targets the active
  sync job, or the newest maintenance job when no sync is running, so exit `0`
  can mean a maintenance job was stopped. Callers chaining
  `weibo2gphotos stop && <next step>` must respect a non-zero exit.

See [CLI control](../../crates/weibo2gphotos/src/cli/dispatch/ipc_control.rs),
[IPC client](../../crates/w2g-desktop/src/ipc.rs),
[DesktopRuntime](../../crates/w2g-desktop/src/runtime.rs) and the
[GPUI shell](../../crates/w2g-studio/src/shell/window.rs) for the
implementation.

## Built-in scheduler and Windows startup

Studio and the foreground `schedule run` service run recurring sync and
cleanup on separate clocks. Windows login startup can launch Studio in the
tray. The standalone `watch run` service does not start scheduled cleanup.

### Schedule settings

Scheduled Sync, scheduled cleanup and Live Feed Watch start disabled. Setting
a time or interval alone does not enable them. An enabled sync or cleanup
needs at least one local `HH:MM` time or a nonzero whole-hour interval. An
empty list clears fixed times; zero clears the hour interval. In Studio, choose
a frequency per rule. For **Daily times**, type local 24-hour times separated by
commas (for example, `08:30, 21:00`), or use the time picker and **Add time**.
For **Repeating interval**, type the local start as `YYYY-MM-DD HH:mm` or
choose it from the calendar. A new start cannot be an ambiguous or nonexistent
local time. Studio saves its absolute timestamp; reopening the app does not
reset the interval and missed minutes are not replayed. Existing unanchored
or combined schedules keep their behavior until you explicitly choose a new
frequency. Saving these settings preserves unrelated TOML and comments. See
[`config.example.toml`](../../config.example.toml) and
[`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs) for keys
and bounds, including the Watch interval (60 minutes when omitted; explicit
values stay unchanged).

### Scheduled jobs

The existing cleanup clock uses `[desktop].auto_trash_enabled` and its times or
interval. Choose what that clock runs via **Settings** → **Sync & schedules** →
**Cleanup mode**, `weibo2gphotos schedule set --cleanup-mode`, or
`[search_trash].scheduled_cleanup`:

| Mode | What runs |
| :--- | :--- |
| `search_and_trash` (default) | Search & Trash only. It does not sweep Archive. |
| `archive_to_trash` | Archive cleanup only. |
| `both` | Search & Trash, then Archive cleanup. |

The Search & Trash pass of scheduled cleanup uses the same sources and album filters as manual
Search, with a separate authorization for sources without an effective include
list. Those sources are skipped unless
`[search_trash].scheduled_search_allow_all_albums = true`. Changing the cleanup
mode does not widen Search. An explicit `include_albums = []` always matches
nothing, even after opting in. Studio **Settings** and `schedule show`
distinguish missing scopes from active sources, including any that search across
all tracked albums without filters.

`archive_to_trash` reads the existing Google Photos Archive without querying
keywords or Collections, so it can process a deliberately designated personal
Archive queue. Archive runs only with mode `archive_to_trash` or `both` and
`[search_trash].scheduled_archive_allow_all_albums = true`. It can move tracked
uploads in Archive to Trash across all albums, independently of Search album
filters. Preview with `archive-to-trash --dry-run`. The
[manual command](configuration-and-profiles.md#archive-staging-and-manual-archive-cleanup)
remains separate.

The foreground scheduler's `--allow-maintenance` allows scheduled cleanup and
album repair. Automatic retirement of eligible displaced copies is part of
live sync and independent of that setting. Existing `trash-pending` rows
remain durable until an eligible, verified sync can settle them.

- The [scheduler](../../crates/w2g-desktop/src/scheduler.rs) runs a
  legacy daily time at most once per minute slot within the running scheduler
  and resets legacy interval timing on fire or skip. Legacy next-run previews
  combine fixed times and active intervals. For anchored intervals, each job
  kind's most recent occurrence is recorded before dispatch in a locked
  `<database>.schedule-claims.json` sidecar beside the database. Preserve this
  small file: restart, toggling a rule and clock rollback cannot replay a
  claimed slot. A crash after claiming may skip that occurrence; a claim is
  not a successful job. Unreadable, invalid or unwritable claims skip anchored
  occurrences rather than allowing a duplicate.
  The three upcoming saved slots are nominal future schedule times, not a
  guarantee of job start. A due current-minute slot can still run, a busy
  other lane may defer it, and same-kind work skips it. Anchored interval
  previews use local `YYYY-MM-DD HH:mm`; a known anchored instant includes the
  UTC offset only when needed to distinguish a repeated local minute.
- [Live Watch](discovery-and-queue.md#two-phase-live-feed-watch) checks for new
  posts and retries pending photos. Studio can request an immediate poll only
  while Watch is enabled.
- Scheduled cleanup uses the DB run lock before the Google Photos maintenance
  lock and waits for Sync or Watch using the same DB. When both are due while
  idle, Sync goes first. Cleanup skips a missing database or empty cleanup
  targets. A waiting cleanup keeps the scope it saw when due, including
  keyword order. Studio and `schedule run` recheck it before dispatch and at
  worker start. Changing the scope skips that occurrence, including after a
  lock race. History and the log explain the skip and give the next nominal
  time. The old occurrence is not replayed. Use **Cleanup now** to review
  and confirm the saved scope if needed. Unrelated preferences do not cancel
  waiting work. These locks do not prevent changes made directly in Google Photos.

### Windows startup

- In **Settings** → **General**, select **Start in the tray when I sign in to
  Windows** or **Keep Studio in the tray when I close the window**, then
  **Save changes**. Saving these preferences does not save schedule drafts.
- `startup::set_run_at_login_with_home` manages the `Weibo2GPhotos` value under
  `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`. It
  registers `"<exe>" --home "<app_home>" --minimized`, preferring the sibling
  `weibo2gphotos-studio.exe` when present.
- Tray icons reflect live engine state and expose `Live Feed Watch` and
  `Launch at Windows Login` check states directly in the tray menu.

Windows login startup keeps the Studio scheduler available after sign-in. A
foreground scheduler must be running separately to trigger schedules without
Studio. See
[schedule settings persistence](../../crates/w2g-platform/src/desktop_config.rs)
and
[Windows startup registration](../../crates/w2g-platform/src/startup.rs).
