# Operations

[Documentation](../README.md#design-decisions) · [Sessions](#pacing-and-session-verification) · [Logs](#logging-and-encoding) · [Shutdown](#graceful-shutdown) · [CDN](#sina-cdn-ingestion) · [Progress](#the-periodic-progress-report) · [Studio and IPC](#desktop-studio-lifecycle-and-ipc-control) · [Schedules](#built-in-scheduler-and-windows-startup)

Use this page to trace a running sync, interpret its logs or understand how Studio schedules and stops jobs.

## Pacing and session verification

**Decision.** Pace every Weibo request through a named retry policy, mint Sina Visitor cookies automatically by default, and store optional personal `WEIBO_COOKIE` (normalized to essential auth cookies) and `GP_AUTH_DATA` credentials in the OS keyring.

**Context.** Weibo throttles aggressive callers and gates desktop AJAX endpoints behind `SUB` cookies. Minting Visitor cookies automatically removes interactive browser setup for public crawls, while an expired personal `WEIBO_COOKIE` must still abort the run instead of silently skipping accounts.

### Request pacing

- Wall page fetches are paced by `AdaptivePacer` using `Settings.discovery.wall_page_delay`, decoupled from download and upload time.
- `ReqwestTransport` fetches previews, `/large` originals, and Live Photo clips over one shared Tokio runtime (`w2g-cdn-io`) and async `reqwest::Client` (`.no_gzip()`, bypassing `http2_adaptive_window`). Studio cover thumbnails use the blocking `CdnClient` instead (see [Desktop Studio lifecycle and IPC control](#desktop-studio-lifecycle-and-ipc-control)).
- A no-redirect sibling client splits `video.weibo.com` 302 signing (under `LiveClipGate`) from redirected `.mov` streaming (outside the gate), while discovery uses `WeiboClient`. Non-throttle routed image/preview errors retry rapidly with shard rotation, whereas HTTP `418`/`429` on those fetches enforce a linear backoff floor (or larger `Retry-After`). Live-clip fetches use paced retries instead and do not rotate shards.
- `WeiboClient` runs with bounded connect and request timeouts and attaches parsed `Retry-After` delays to `WeiboError::Network`, while discovery and media callers wrap requests in `pacing::retry`.
- `WeiboClient` and `ReqwestTransport` send `DESKTOP_USER_AGENT` for every Weibo desktop endpoint (`weibo.com`, `s.weibo.com`) and every Sina CDN fetch.
- `pacing::retry` is the shared retry helper used by the sync pipeline, and a `StopEvent` aborts its backoff. It honors clamped `Retry-After` delays (numeric seconds or HTTP-date) when they exceed policy backoff.

### Session modes

`WeiboClient` selects the session from `WEIBO_COOKIE` in the host credential backend (Windows Credential Manager via [`keyring.rs`](../../crates/weibo2gphotos/src/platform/keyring.rs), or a mounted file on Linux). The host binary installs the backend, so offline tests never touch live credentials. On Windows, saving via Studio or `weibo2gphotos auth set` retains only the essential Weibo auth cookies (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`) as raw UTF-8 secret blobs within the 2,560-byte OS keyring limit.
[`WeiboCookieJar`](../../crates/w2g-weibo/src/session.rs) marks imported and server-issued
cookies as `Secure`. Use HTTPS for remote endpoints. The cookie store also accepts
loopback HTTP for offline tests.

| `WEIBO_COOKIE` | Mode | On login challenge |
| :--- | :--- | :--- |
| Empty or unset | Visitor | Refresh once; persistent blocks stay scoped to the post or UID. |
| Valid `SUB` or `Cookie` header | Personal | Abort discovery for the remaining UIDs. |
| Malformed value | Startup error | Fail without echoing the token. |

Mode variants and error types in [`session.rs`](../../crates/w2g-weibo/src/session.rs) and [`models.rs`](../../crates/w2g-weibo/src/models.rs):

- **Visitor (`WeiboSessionMode::Visitor`).** Used when `WEIBO_COOKIE` is missing or empty; refreshes the Visitor session and retries once.
- **Personal (`WeiboSessionMode::PersonalCookie`).** Accepts a bare `SUB` token or a quoted or unquoted `Cookie` header containing `SUB`; raises `WeiboError::LoginRequired` on a login challenge.

Both modes recognize HTTP 401/403, `ok: -100` and `Sina Visitor System` HTML.
Personal mode also treats login redirects as `WeiboError::LoginRequired`.
Callers check this error with `WeiboError::is_login_required`.

#### Personal cookie updates

[Issue #10](https://github.com/danhuupham/Weibo2GPhotos/issues/10) reports that a personal
`WEIBO_COOKIE` stopped working after about 7 days. A fixed lifetime is unconfirmed.
Studio and `auth status` show **Configured** for a personal cookie that passes
local checks and **Expired** when the stored login has a known past expiry.
If Weibo challenges the session, Studio shows **Login Required** and directs
the user to [replace the cookie](../user-guide.md#weibo-asks-me-to-sign-in-again).

The [credential module](../../crates/w2g-core/src/credentials.rs) tracks rejected
logins in memory by service and a process-local fingerprint of the effective
credential. For Weibo, the fingerprint uses only the personal `SUB` value so
companion cookie updates cannot dismiss a login failure.
A late result for an older value cannot change a new login's status.
Reading the personal feed confirms a Weibo login. A public page cannot confirm it.
For Google Photos, the token exchange and final authenticated RPC responses
update the status. Transient failures leave it unchanged. The
[status probe](../../crates/weibo2gphotos/src/desktop/auth_probe.rs) refreshes
on these changes without starting a network request or restarting the watcher.
Structured `auth status` output (`--json` or `--toon`) includes a `status` field for each service, using the
[connection status names](../../crates/weibo2gphotos/src/desktop/types.rs) in `snake_case`.
The top-level `writable` flag identifies a backend that supports credential
writes. On Linux, [mounted credentials](../../README.md#headless-linux-x86_64)
are reported as `source: "credential_file"`, and `writable` is `false`. The
`keyring_configured` field identifies entries in an actual keyring
only. Update or remove Linux credential files at their source; `auth set` and
`auth clear` cannot change them.

For keyring sessions, [personal cookie handling](../../crates/w2g-weibo/src/personal_session.rs)
saves persistent, root-path updates to essential cookies from successful
`https://weibo.com` JSON responses (`ok: 1`). It preserves the server's domain and
expiry in the same keyring entry and checks that the stored entry still matches
the one loaded by this client before writing. A failed save leaves the current
session running. Session-only updates stay in memory. Explicitly injected
credentials never write back to the keyring.

Studio and the CLI serialize keyring writes using an empty lock file in
`%LOCALAPPDATA%` so an old session cannot overwrite a manual change.
The app makes no extra requests to keep a session alive. A known expired `SUB`
stops new requests. Weibo may also reject a session earlier.

#### Visitor cache and refresh

- Load `{app_home}/.weibo_visitor_cache.json` or mint `SUB` and `SUBP` at `visitor.passport.weibo.cn/visitor/genvisitor2`, falling back to `passport.weibo.com/visitor/genvisitor2`.
- Save the cache atomically with `w2g_core::paths::write_json_atomic`.
- Serialize refreshes with a generation mutex and limit them to one per `DEFAULT_VISITOR_REMINT_COOLDOWN`.
- A persistent challenge returns `WeiboError::VisitorRestricted`. Discovery defers the post to `discovery_failures` and withholds `full_sync_completed` for personal-cookie recovery, or fails only that UID's wall.

#### Retry exceptions and follows

- Post details stop retrying missing or visitor-restricted posts (`WeiboError::Parse`, `WeiboError::VisitorRestricted`, HTTP 404/410), while statuses 418, 429, and 5xx still back off.
- `weibo-follow` requires a personal `WEIBO_COOKIE` in the OS keyring (`require_personal_cookie`) and warms up `XSRF-TOKEN` via `followContent` (falling back to desktop `GET /`) before `friendships/create`. It caps `friendships/create` at `MAX_FOLLOWS_PER_RUN` per invocation, spaces profile checks by `FOLLOW_PROFILE_PACE`, and follow POSTs by jittered delays, and reports deferred UIDs so a later run can continue.
- The uploader's album creation and attachment, its newest-first sort application, caption retries, favorite retries, displaced-photo trash, and bounded shell deletion in album repair pass `first_attempt_always_runs = true`, so work already inside the retry still starts its first attempt after a stop. Caption and single-favorite entry points check the stop event before invoking their retry. Standalone `set-sort-order` and the split shard-sort use the non-finalizing retry helper and do not set the flag.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `WEIBO_COOKIE` (OS keyring) | `""` (Visitor mode) | Optional personal `SUB` value or full `Cookie` header (stored as essential `SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`) for `weibo-follow`, Live Feed Watch and logged-in crawling |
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

- [`pacing.rs`](../../crates/w2g-core/src/pacing.rs) owns `AdaptivePacer`, `httpdate`-backed `Retry-After` parsing, the `RetryPolicy` presets, and the `retry` loop.
- [`client.rs`](../../crates/w2g-weibo/src/client.rs) owns `WeiboClient`, `genvisitor2` minting and refresh, and `DESKTOP_USER_AGENT` desktop endpoints.
- [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) owns `ReqwestTransport` and media retry policies.
- [`models.rs`](../../crates/w2g-weibo/src/models.rs) owns `WeiboError::VisitorRestricted`, `WeiboError::is_login_required`, `WeiboError::is_permanent_post_error`, and `WeiboError::is_permanent_wall_error`.
- [`session.rs`](../../crates/w2g-weibo/src/session.rs) owns `WeiboSessionMode`, `cookie_store::CookieStore`-backed `WeiboCookieJar`, `parse_weibo_cookie_str`, `normalize_weibo_cookie`, `parse_visitor_jsonp`, and `.weibo_visitor_cache.json` persistence.
- [`credentials.rs`](../../crates/w2g-core/src/credentials.rs) resolves `WEIBO_COOKIE` and `GP_AUTH_DATA` through `CredentialStore`. The [Windows adapter](../../crates/weibo2gphotos/src/platform/keyring.rs) reads Windows Credential Manager. The app ignores environment variables with these names.

## Logging and encoding

**Decision.** Write one rotating file log stamped with the run id and the machine's own clock in a structured format, echo to the parent console only for foreground CLI commands, and keep every text path UTF-8 safe.

**Context.** A run lasts hours and touches multiple concurrent worker threads. The operator reads the log from disk or the Desktop Studio log viewer, so there is one file and one timestamp format.

### Log destinations

`w2g_core::logging::setup_logging` writes one structured record per line to
`logs/weibo2gphotos.log`. Sync, search-and-trash, restore-trash and Studio jobs share this file.

- Read-only CLI commands skip `setup_logging` so status probes never attach a write handle to `logs/weibo2gphotos.log` (`status` reads the file tail in read-only mode). Commands dispatched without `with_job_logging` skip it too.
- The CLI (`weibo2gphotos.exe`, `SUBSYSTEM:CONSOLE`) echoes foreground records at `INFO` or higher to `stderr`.
- Studio writes only to the log file. Its windowless launcher (`weibo2gphotos-studio.exe`, `#![windows_subsystem = "windows"]`) forwards `app --gui-host` to `weibo2gphotos.exe` with `CREATE_NO_WINDOW`.

### Events and log levels

- `sync_run` logs `event=startup_metadata`, `event=run_summary`, `event=missing_captions`, and `event=run_failed` on abort, while `scheduler::run` logs `event=scheduler_done`.
- A committed batch logs one `INFO` confirmation (`event=batch_committed`) with `uid`, `album`, `batch`, and `uploaded` counts.
- Discovery binds thread-local fields (`uid`, `album`, `post`) via `with_log_context` during per-account walks, and structured batch/scheduler events carry explicit `uid`, `album`, and `batch` fields so worker warnings and errors stay attributable.
- `ProgressReporter` logs `event=progress` periodically when active or changed, skipping duplicate idle lines. Discovery logs `event=discovery_done` when a walk completes, and accounts log `event=uid_done` when active or incomplete.
- Routine setup, known posts, normal pacing, per-candidate rejections, upload timings, zero-match walks, retry internals, duplicate replacements, and successful metadata updates stay at `DEBUG`.

### Record format and rotation

The default level is `INFO`. Each line follows the format
`<local stamp> <LEVEL> <key=value ...> [| <message>]`.
The `log_tail` in both `status --json` and `status --toon` excludes `DEBUG` and continuation lines.

- Record fields put `run=<id>` or `job=<name>`, `src=<module>`, optional `thread=<name>` (omitted for configured singleton threads via `LoggerInitOptions::singleton_threads`), and `event=<name>` ahead of bound context and extras. Values with whitespace or quotes are quoted to remain one token.
- `redact_url_query` and Scotty path redaction strip `?upload_id=...` and session path segments before errors reach logs. Setting `W2G_LOG_LEVEL=DEBUG` enables debug records.
- The logger rotates at local midnight, compresses the rolled file atomically via a random temp file (`tempfile` + `persist_noclobber`) into gzip, and keeps backups up to `LOG_BACKUP_COUNT`. When another live Windows process holds `logs/weibo2gphotos.log` open and `unlink` hits a sharing violation, the rotator truncates the active file instead of losing the rollover.
- `load_settings_with_albums` and `parse_config_doc_str` strip UTF-8 BOMs (`\u{feff}`) before parsing `config.toml`.

**Tuning.**

| Key | Default | Effect |
| :--- | :--- | :--- |
| `W2G_LOG_LEVEL` | `INFO` | Set `DEBUG` to include debug records in `logs/weibo2gphotos.log` |

**Where it lives.**

- [`logging.rs`](../../crates/w2g-core/src/logging.rs) owns `setup_logging`, `LoggerInitOptions`, `DEFAULT_LOG_FILE`, midnight gzip rotation, redaction, `tail_log`, `parse_log_line`, `read_parsed_log_entries`, and `with_log_context`.
- [`cli/mod.rs`](../../crates/weibo2gphotos/src/cli/mod.rs) and [`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs) skip logger setup for read-only commands.
- [`config.rs`](../../crates/w2g-core/src/config.rs) owns BOM-safe `config.toml` loading and credential resolution via [`credentials.rs`](../../crates/w2g-core/src/credentials.rs).

## Graceful shutdown

**Decision.** Treat the first interrupt as a graceful stop that commits the batch in flight, and the second as an immediate abort.

**Context.** A sync uploads photos that must not be lost or half-recorded. An interrupt has to leave the database and the album consistent.

### Stop requests

The foreground CLI intercepts SIGINT and SIGTERM through [`signal.rs`](../../crates/weibo2gphotos/src/platform/signal.rs)
(`ctrlc` and `SignalGuard`). Studio reaches the same `GracefulShutdown` state through
the `sync_stop` loopback command or tray menu.

| Request | Signal | Effect |
| :--- | :--- | :--- |
| First interrupt or graceful stop | `stop_event` | Stop scheduling work and let the active commit finish. |
| Second interrupt, `stop --force` or **Force Stop Sync** | `force_event` | Cut short remaining post-detail requests and displaced-photo trash calls; a second foreground signal exits with code `130`. |

A second foreground `SIGINT` terminates immediately via `std::process::exit(130)`.

**Windows shutdown/logoff.** Console handlers never see `CTRL_LOGOFF_EVENT`/`CTRL_SHUTDOWN_EVENT` in this binary (it loads `user32`/`gdi32` via the GUI and tray, so Windows treats it as a GUI process). [`session.rs`](../../crates/weibo2gphotos/src/platform/session.rs) therefore owns a hidden top-level window on a dedicated pump thread (`w2g-session-end`): `WM_QUERYENDSESSION` is answered `TRUE` immediately (the handler never waits for the drain itself), and only `WM_ENDSESSION` with `wParam != 0` fires once — Studio routes it to `request_quit`, foreground jobs to a quiet graceful-stop request (`request_stop_quiet`, no synchronous logging on the pump thread). A canceled shutdown (`wParam == 0`) is a no-op. This is best-effort by construction: the session can end immediately after applications return from `WM_ENDSESSION`, with no guaranteed drain interval, so a slow drain may be cut off by hard termination (`TerminateProcess`, rolling back to `pending`) and never reach the app's own force-stop path. Database safety does not depend on it (see [run safety](storage-and-run-safety.md#run-safety)); the handler only gives the in-flight batch its chance to commit before the session ends — if the session ends first, the batch rolls back to `pending` like any forced stop.

### In-flight work on stop

- **Discovery and prefetch.** Stop fetching wall pages and starting candidates. Unstarted or interrupted batches return their photos to `pending`.
- **Uploads.** Upload RPCs already started and groups whose Stage 2 commit completed finish attaching and commit records to `state.sqlite3`. Workers stop claiming new items on stop, Phase A discards unstarted groups, and unstaged items are skipped without failure recording. Uncommitted items in the [`ReadyPool`](./discovery-and-queue.md#the-prefetched-batch-pipeline) and staged queues return to `pending`.
- **Descriptions.** Stage 2 still encodes inline descriptions for fresh uploads. `force_upload` gates only the `caption_applied` bookkeeping.
- **Metadata.** `PostBatchWorker` and `apply_metadata_entries` halt pending caption and favorite RPCs, leaving unapplied entries in the database. The worker finishes displaced-photo trash within `GRACEFUL_STOP_METADATA_TIMEOUT`.
- **Waits.** Retry loops, `read_capped`, `AdaptivePacer::wait()`, `ReadyPool::pop_for_upload` and `upload_batch_to_album` watch `stop_event` to interrupt delays.

### Completion and recovery

A halted run leaves `full_sync_completed` unset. `commit_batch` logs each committed
count, and `upload_batch_to_album` warns about partial batches. A forced abort reports
how many uploaded photos still lack captions.

After a forced abort or mid-upload `GoogleAuthExpired`, resume with the same
`state.sqlite3`. The next sync [recovers pending uploads](./uploading-and-albums.md#upload-failures)
by media key or stored SHA-1, even with the [remote duplicate guard](./uploading-and-albums.md#the-remote-duplicate-guard)
disabled. A lookup failure leaves the hash available for another attempt.

**Where it lives.**

- [`shutdown.rs`](../../crates/w2g-core/src/shutdown.rs) owns pure `GracefulShutdown`, `SignalStage`, `stop_event`, and `force_event`.
- [`signal.rs`](../../crates/weibo2gphotos/src/platform/signal.rs) owns `ctrlc` registration, `SignalGuard`, and SIGINT exit code 130.
- [`session.rs`](../../crates/weibo2gphotos/src/platform/session.rs) owns the hidden Windows session-end window and pump thread; Studio and foreground jobs install it next to their existing stop paths.
- [`uploader.rs`](../../crates/w2g-gphotos/src/uploader.rs) owns `upload_batch_to_album`.
- [`batch.rs`](../../crates/w2g-sync/src/commit/batch.rs) owns `commit_batch`.

## Sina CDN ingestion

**Decision.** Send every Sina CDN request with a desktop referer, and spread image requests over the Sina edge shards.

**Context.** Sina CDN rejects browser `User-Agent` requests that omit `Referer` or carry a foreign `Referer` with HTTP 403. A single edge node also throttles or serves transient 404s under burst load.

**Rules.**

- Every media request in `ReqwestTransport` and `CdnClient` carries `Referer: https://weibo.com/` (`SINA_REFERER`) and `DESKTOP_USER_AGENT`.
- Only the Sina CDN and the official Weibo video host may serve media (`is_weibo_media_url`). A photo or clip URL on another host is refused both by the parser and at the fetch boundary.
- Image and preview fetches verify image magic bytes (JPEG, PNG, WebP, GIF) after the capped read instead of trusting `Content-Type`. When preview fetching is configured to reject GIFs (`PreviewFetch::Gif`), `read_all_capped` aborts immediately without retrying as soon as `Content-Type: image/gif` arrives or the opening chunk matches `GIF87a`/`GIF89a`. Non-image bodies rotate across Sina shards as retryable failures.
- `next_sina_url` rotates round-robin across `wx1` to `wx4` by default, while routed image and preview fetches use `SinaShardSelector` to prioritize healthy, low-latency shards, penalize failing or throttled shards with cooldowns, and rotate without shard penalty on `400`/`404`/`410`.
- `ReqwestTransport`, `WeiboClient`, and `CdnClient` resolve `*.sinaimg.cn`, `video.weibo.com`, and `weibo.com` through dual-stack `FastestIpResolver`/`FastestIpCache`, each client owning its own resolver instance (each factory builds a new cache; only callers passing a shared `Arc` resolver share one) ([`fastest_ip.rs`](../../crates/w2g-core/src/net/fastest_ip.rs), [`dns.rs`](../../crates/w2g-core/src/net/dns.rs)).
- DNS resolution probes IPv4 and IPv6 candidates concurrently on a bounded worker pool with an IP-literal fast path and a bounded-TTL cache, preferring the lowest-RTT POP while keeping slower candidates as fallbacks.
- `tvax1`–`tvax4` and `ww1`–`ww4` URLs are folded into `wx` and never requested directly.
- `rotate_sina_host` / `rewrite_to_sina_shard` steps across remaining shards on retries, bypassing single-node throttling and per-shard 404s. Companion Live Photo fetches acquire `LiveClipGate` only around `video.weibo.com` 302 signing and release the gate permit immediately before streaming the redirected `.mov` from `livephoto.us.sinaimg.cn` (validating `is_weibo_media_url` on `Location`), treating HTTP 404 and 410 on either hop as permanent `LiveClipGone` errors.
- `read_all_capped` / `read_capped_checked` pre-allocate the exact declared `Content-Length` (clamped by cap) when available, eliminating vector reallocation copies on large `/large` downloads and `.mov` clips.
- The preview fetch spends one GET per retry attempt, stepping shards per attempt, so `RETRY_PREVIEW` bounds the attempts before the `/large` fallback (while `PreviewFetch::Gif` exits on attempt 1 without fallback).

**Where it lives.**

- [`fastest_ip.rs`](../../crates/w2g-core/src/net/fastest_ip.rs) and [`dns.rs`](../../crates/w2g-core/src/net/dns.rs) — pure-`std` `FastestIpCache` dual-stack TCP RTT probing, bounded worker pool, TTL caching, and shared `FastestIpResolver` (`reqwest::dns::Resolve`) across upload and download HTTP clients.
- [`sina_cdn.rs`](../../crates/w2g-core/src/sina_cdn.rs) owns `SINA_REFERER`, `DESKTOP_USER_AGENT`, `sina_url`, `to_weibo_size`, `next_sina_url`, `rotate_sina_host`, `extract_sina_shard`, `rewrite_to_sina_shard`, `parse_sina_pid_dimensions`, `is_sina_gif_pid`, and `is_weibo_media_url`.
- [`cdn.rs`](../../crates/w2g-weibo/src/cdn.rs) and [`shard_selector.rs`](../../crates/w2g-weibo/src/shard_selector.rs) own async-backed preview (with `PreviewFetch` early GIF abort), original image, cover-thumbnail, and 302-split gated live-clip fetches (`ReqwestTransport`) plus EWMA/penalty shard health routing (`SinaShardSelector`).
- [`sina_cdn.rs`](../../crates/w2g-core/src/net/sina_cdn.rs) owns redirect-safe blocking Studio thumbnail fetches (`CdnClient`), shared `sina_redirect_policy`, and `ThumbSize`.
- [`parser.rs`](../../crates/w2g-weibo/src/parser.rs) owns the host check of parsed photo and clip URLs.

## The periodic progress report

**Decision.** Report the progress of a run as an ordinary log line, once a minute.

**Context.** A live run logs a line per batch, so the terminal scrolls without saying how much is left, and a percentage stays near zero for days on a large backlog. A line that rewrites itself cannot be piped or scrolled back, and it hides the records it draws over.

**Rules.**

- The progress report emits a plain log record without ANSI colors, spinners, or carriage returns. It reaches the console and log file alongside ordinary run events.
- `ProgressReporter` writes one line every `REPORT_INTERVAL_SECONDS` from a background thread while active, skipping duplicate lines when idle and unchanged.
- The report opens `state.sqlite3` via `ReadOnlyDb`, staying silent if the file is missing. Counters query [the state database](./storage-and-run-safety.md#the-state-database).
- The uploads of the run are the rows whose `uploaded_at` is at or after the start of the report, so a rejected row never counts as an upload. Trashing or displacing an uploaded photo keeps its `uploaded_at`, so the run upload counter never moves backwards.
- The stamps carry the offset of the machine that wrote them, so they are compared as instants and not as text. The queue depth is the current pending count.
- The rate counts uploads per second since the report started. The queue spans all accounts and includes photos that screening will reject.
- `BatchProgress` tracks only the active batch (`album`, `number`, and `total` upload candidates), and `ProgressReporter` logs `album`, `batch`, and `batch_total` without per-item progress callbacks.
- `RunActivity` holds discovery counters in memory without a second query. Caps prevent duplicate events from pushing `done` past `total`.
- The report prints only the uploading batch and its album, because durable state updates on batch commit. Batch numbers count inside one account, so the album identifies the source.
- The file records the counts as `uploaded` and `queued`. A positive upload rate adds `rate`, and newly indexed posts add `posts` once discovery succeeds.
- `run_sync_with_deps` starts the report when the sync run opens and stops it before `event=run_summary`, and `ProgressReporter::stop()` is idempotent.

**Where it lives.**

- [`report.rs`](../../crates/w2g-sync/src/progress/report.rs) owns `ProgressReporter`.
- [`counters.rs`](../../crates/w2g-sync/src/progress/counters.rs) owns `BatchProgress` and `RunActivity`.
- [`snapshot.rs`](../../crates/w2g-sync/src/progress/snapshot.rs) owns `format_duration` and the snapshot shapes the report renders.

## Desktop Studio lifecycle and IPC control

**Decision.** Run native GPUI Studio in the same process as its
`DesktopRuntime`. Windows builds include Studio and a windowless launcher.
Linux builds keep the CLI headless by default; the
[opt-in build](../../README.md#build-linux-studio) runs Studio in a graphical
session. Both hosts use an in-process loopback NDJSON server
(`127.0.0.1:0`) authenticated by a per-launch token.

**Context.** Studio shares Rust types with the CLI and uses the same queues
and state database. Authenticated local IPC lets a second process query and
control the running Studio without starting another job or daemon.

### Runtime, telemetry caches, and loopback IPC

- `IpcServer::bind` in [`desktop/ipc_server.rs`](../../crates/weibo2gphotos/src/desktop/ipc_server.rs) listens on `127.0.0.1:0`, handles only the NDJSON control commands (`state`, `sync_start`, `sync_stop`, `show`, `quit`), and verifies `token` in constant time.
- GPUI background tasks call `DashboardState::*_blocking`, `PickerState::{albums,pick_cover}_blocking`, and synchronous `DesktopRuntime` methods directly in-process over shared version-keyed caches and `std::sync::Mutex` locks.
- Read-only telemetry shares one `w2g_db::ReadOnlyPool` (bounded pool of read-only WAL connections, opened lazily on checkout) inside `DashboardState` so Studio and IPC reads never block a live writer; `ext_cache` memoizes `pid -> ext` lookups.
- When `state.sqlite3` is missing on day-one launch, Desktop Studio state sets `db_version` to `"missing"` and read helpers return empty payloads without creating `state.sqlite3`.
- `overview_blocking` caches responses keyed by window minutes and `db_version_token`; `albums_blocking`, `users_blocking`, and `failures_blocking` cache by `db_version_token`, and `force = true` bypasses caches immediately.
- `resolve_thumb_url_with_ext_blocking` builds `wx1` Sina CDN URLs from stored `pid` and `ext` using the [Studio thumbnail sizes](../reference/sina-cdn.md#where-the-sizes-are-set). `CdnClient::fetch_bytes` sends `Referer: https://weibo.com/` and rotates `wx1`–`wx4`.
- `DesktopRuntime` caches `config.toml` by file stamp and `AuthProbe` by `credential_generation()`, visitor-cache stamp, and TTL (invalidated on Refresh), emits monotonic `rev` and `db_version` in `AppStateDto`, and serves sync, config/album CRUD, `update_credentials_sync`, schedules, `trigger_watch_check_sync`, maintenance jobs, `sino-vietnamese`, `find-uid`, log tailing, and window focus.
- GPUI receives runtime revision updates through a bounded wake channel and refreshes the visible workspace without blocking the window thread. A Windows launch with `--minimized` defers its initial dashboard read until Studio is shown; IPC and scheduled jobs can still start.

### Window, tray, and job lanes

- `resolve_app_home` ([`paths.rs`](../../crates/w2g-core/src/paths.rs)) resolves workspace home in strict precedence: `--home`, `W2G_HOME`, CWD (if containing `config.toml` or `state.sqlite3`), up to 3 ancestors of `current_exe()` (only ancestors that themselves contain `config.toml` or `state.sqlite3` count), then `%LOCALAPPDATA%\Weibo2GPhotos` when `LOCALAPPDATA` is set, otherwise the CWD.
- On Windows, `weibo2gphotos-studio.exe` or `weibo2gphotos.exe app [--minimized]` starts the native host with `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` and null stdio. Closing the terminal does not kill that Windows host. When the tray initializes and `[desktop].close_to_tray` is true, closing the window hides it to the tray.
- On Linux with `gpui-studio`, `weibo2gphotos app` and `weibo2gphotos-studio` run in the foreground. Linux has no tray, minimized launch, or login launcher. Close the window or send authenticated `quit` with the same app home to stop Studio.
- The single-instance `.weibo2gphotos.app.lock` stores the local IPC endpoint and token next to the database while Studio runs. Linux creates it owner-only and rejects an insecure or linked lock; do not print or share its contents. A second interactive launch asks the existing window to show rather than starting another Studio.
- Quit shuts down `DesktopRuntime`, stops IPC and releases the app lock. On Windows the tray icon is dropped too.
- `DesktopRuntime` runs a dedicated sync lane (`active_job`) plus independent per-operation maintenance lanes, each with its own `GracefulShutdown`.
- Long-held OS `ProcessLock` guards stay scoped to `.weibo2gphotos.lock` (foreground `sync`, `vacuum`, `rebuild-indexes`, live `album split`, live `reset_account --mode wipe`, and the paired CLI maintenance passes) and `.gphotos_maint.lock` (the paired passes plus live Google Photos maintenance lanes); see the lock table in [Run safety](storage-and-run-safety.md#run-safety). Some Studio maintenance lanes hold only `.gphotos_maint.lock`. Studio shard repair and live search actions take both locks, always taking the run lock first. This prevents a shard binding from changing while Sync or Watch is attaching photos. The CLI exits `2` while another run holds that lock.

### CLI IPC control

> [!WARNING]
> `sync --background` looks for [Studio's lock](../../crates/weibo2gphotos/src/desktop/ipc.rs)
> in the database directory. Two database filenames in that directory share the same lock.
> A running Studio keeps its own home, config and database paths. Use foreground
> `sync` if you need different paths.

- On Windows only, `weibo2gphotos sync --background` sends authenticated `sync_start` over loopback IPC, spawning internal `current_exe() app --gui-host --minimized` with `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` and waiting for `.weibo2gphotos.app.lock` if no Desktop Studio is active. Never pass `--gui-host` directly from a terminal, as doing so keeps the console attached.
- The [CLI](../../crates/weibo2gphotos/src/cli/dispatch.rs) validates the requested settings locally and passes `--home`, `--config` and `--db` when launching Studio. The [`sync_start` request](../../crates/weibo2gphotos/src/desktop/types.rs) carries only `album`, `uids`, `wall_pages` and `dry_run`.
- `weibo2gphotos stop [--force]` skips config validation and file logging, reads `.weibo2gphotos.app.lock`, and sends authenticated `sync_stop` (`{ "force": true|false }`, plus optional `"job_id"` for Studio maintenance stops) to trigger `GracefulShutdown`.
- `stop` polls until the job finishes, the app lock clears, or `STOP_WAIT_TIMEOUT` expires. For a foreground scheduler or watcher, it exits with guidance to use Ctrl+C, SIGTERM on Linux, or a service manager; it sends no signal.
- `weibo2gphotos status` with `--json` or `--toon` queries authenticated `state` when Studio holds `.weibo2gphotos.app.lock` and reports `desktop_app` alongside `state.sqlite3` lock state, counters, recent runs, and trailing log lines. A foreground scheduler or watcher holds the same app lock without opening an IPC server; while held, `foreground_service` shows the mode and PID. The database opens before the app probe, so with a missing or stale-schema database the command returns only the error envelope.

**Consequences.**

- `stop` exits with code `1` when no Desktop Studio is running, or when an active run is still draining. Without a `job_id`, `stop` targets the active sync job, or the newest maintenance job when no sync is running, so exit `0` can mean a maintenance job was stopped. Callers chaining `weibo2gphotos stop && <next step>` must respect a non-zero exit.

**Where it lives.**

- [`desktop/ipc_server.rs`](../../crates/weibo2gphotos/src/desktop/ipc_server.rs), [`desktop/ipc.rs`](../../crates/weibo2gphotos/src/desktop/ipc.rs), and [`desktop/types.rs`](../../crates/weibo2gphotos/src/desktop/types.rs) — `AppBackend`, DTOs, `.weibo2gphotos.app.lock` probing, and the loopback `IpcServer`.
- [`desktop/dashboard_cache.rs`](../../crates/weibo2gphotos/src/desktop/dashboard_cache.rs) and [`cover_picker.rs`](../../crates/w2g-sync/src/maint/cover_picker.rs) — version-cached `DashboardState` telemetry, thumbnail resolution, and atomic `PickerState` cover picks.
- [`desktop/runtime.rs`](../../crates/weibo2gphotos/src/desktop/runtime.rs), [`desktop/jobs.rs`](../../crates/weibo2gphotos/src/desktop/jobs.rs), [`desktop/jobs_maintenance.rs`](../../crates/weibo2gphotos/src/desktop/jobs_maintenance.rs), [`desktop/config_service.rs`](../../crates/weibo2gphotos/src/desktop/config_service.rs), and [`desktop/auth_probe.rs`](../../crates/weibo2gphotos/src/desktop/auth_probe.rs) — `DesktopRuntime`, job lanes, and `GracefulShutdown` control.
- [`desktop/mod.rs`](../../crates/weibo2gphotos/src/desktop/mod.rs), [`desktop/shell/window.rs`](../../crates/weibo2gphotos/src/desktop/shell/window.rs), [`desktop/shell/tray.rs`](../../crates/weibo2gphotos/src/desktop/shell/tray.rs), and [`desktop/gpui_ui/mod.rs`](../../crates/weibo2gphotos/src/desktop/gpui_ui/mod.rs) — native GPUI window, Windows tray, and [Desktop Studio UI](./desktop-studio-ui.md#desktop-studio-design-system).
- [`paths.rs`](../../crates/w2g-core/src/paths.rs), [`assets.rs`](../../crates/weibo2gphotos/src/platform/assets.rs), [`cli/mod.rs`](../../crates/weibo2gphotos/src/cli/mod.rs), [`dispatch.rs`](../../crates/weibo2gphotos/src/cli/dispatch.rs), [`main.rs`](../../crates/weibo2gphotos/src/main.rs), and [`weibo2gphotos-studio.rs`](../../crates/weibo2gphotos/src/bin/weibo2gphotos-studio.rs) — workspace home resolution, launcher, and CLI IPC commands.

## Built-in scheduler and Windows startup

**Decision.** Run recurring syncs and recurring search-and-trash passes on independent schedules inside `DesktopRuntime`, paired with `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` login startup.

**Context.** Using the resident Desktop Studio's in-process scheduler and per-user Windows `Run` key avoids external Task Scheduler XML registration while surviving restarts and keeping all logs and state in one process. Decoupling `auto_trash_*` from `auto_sync_*` lets sync and search-and-trash run on separate cadences without blocking each other.

### Schedule settings

Scheduled runs and live watch start disabled: `[desktop].auto_sync_enabled`, `[desktop].auto_trash_enabled`, and `[desktop].live_watch_enabled` all default to `false`, so setting times or intervals alone never fires a run. Studio and the CLI require a fixed time or a nonzero interval when enabling a scheduled job. Editing schedule settings preserves comments and leaves unrelated TOML settings unchanged. For defaults and bounds, see
[`config.example.toml`](../../config.example.toml) and [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs).

| Trigger | Accepted format | Disabled by |
| :--- | :--- | :--- |
| Enabled gate | Boolean | `auto_sync_enabled` / `auto_trash_enabled` / `live_watch_enabled` = `false` (the default) |
| Clock time | 24-hour `HH:MM` (`00:00`–`23:59`) | Empty list |
| Interval | Whole hours (`0` to max limit) | `0` |

Keys and validators in [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs):

- **Enabled gates.** `[desktop].auto_sync_enabled`, `[desktop].auto_trash_enabled`, and `[desktop].live_watch_enabled`, each defaulting to `false`.
- **Clock time.** `[desktop].auto_sync_times` and `[desktop].auto_trash_times`, validated by `config_profiles::validate_hhmm`.
- **Interval.** `[desktop].auto_sync_interval_hours` and `[desktop].auto_trash_interval_hours`, validated by `config_profiles::validate_interval_hours` against `0..=MAX_INTERVAL_HOURS`.
- **Live watch interval.** `[desktop].live_watch_interval_minutes`, validated by `config_profiles::validate_watch_interval_minutes` against `2..=1440` minutes. The default is `60` when the key is omitted; existing explicit values are unchanged.

### Scheduled jobs

The existing cleanup clock uses `[desktop].auto_trash_enabled` and its times or
interval. Set `[search_trash].scheduled_cleanup` to choose what that clock may do:

| Mode | What runs |
| :--- | :--- |
| `search_and_trash` (default) | Search & Trash only. It does not sweep Archive. |
| `archive_to_trash` | Archive cleanup only. |
| `both` | Search & Trash, then Archive cleanup. |

Give enabled searches an album scope, or allow all tracked albums explicitly
with `[search_trash].allow_all_albums = true` and no global include list.
An explicitly empty include list matches nothing. Preview with
`search-and-trash --dry-run`.

`archive_to_trash` reads the existing Google Photos Archive without querying
keywords or Collections, so it can process a deliberately designated personal
Archive queue. Both modes that sweep Archive also require
`[search_trash].scheduled_archive_allow_all_albums = true`.
It can move manually archived, tracked uploads to Trash across the library.
Preview with `archive-to-trash --dry-run`. The
[manual command](configuration-and-profiles.md#archive-staging-and-manual-archive-cleanup)
remains separate.

The foreground scheduler's `--allow-maintenance` allows scheduled cleanup and
album repair. Sync's permission to move displaced copies to Trash is independent:
it defaults to off and requires `[safety].trash_displaced_duplicates = true`.
An existing `trash-pending` backlog stays recorded while the policy is off.

- The `DesktopRuntime` scheduler thread polls `[desktop]` via `SchedulerTracker`, checking fixed `HH:MM` slots (`due_schedule_slot`, at most once per `"YYYY-MM-DD HH:MM"`) and repeating hour intervals (`interval_anchor`, resetting on fire or skip).
- `LiveWatchLoop` (`w2g-desktop-watcher`) checks for new posts and [retries pending photos](./discovery-and-queue.md#two-phase-live-feed-watch) on `[desktop].live_watch_interval_minutes`. When Live Feed Watch is enabled, `trigger_watch_check_sync` triggers an immediate poll. Otherwise it returns a conflict.
- `next_interval_run` and `next_combined_run` compute the earliest upcoming timestamp across configured clock times and active hour intervals for Studio UI previews (`next_sync_at`, `next_trash_at`).
- Scheduled syncs use the sync lane. Scheduled cleanup runs on `GphotosSearch` with both the database run lock and the Google Photos maintenance lock, from target selection through the final write. It waits for Sync or Watch using the same database; when both are due while idle, the scheduler attempts Sync first. These locks do not prevent changes made directly in Google Photos.
- Before dispatching, `ScheduleLoop` checks in-app lanes and external OS locks (`.weibo2gphotos.lock` / `.gphotos_maint.lock`), queueing a due action until free. Cleanup skips when `state.sqlite3` is absent or the selected passes have no authorized work.

### Windows startup

- In **Settings** → **Schedule & startup**, select **Start in the tray when I sign in to Windows**, then **Save Schedule**.
- `startup::set_run_at_login_with_home` manages the `Weibo2GPhotos` value under `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run`. It registers `"<exe>" --home "<app_home>" --minimized`, preferring the sibling `weibo2gphotos-studio.exe` when present.
- Tray icons reflect live engine state and expose `Live Feed Watch` and `Launch at Windows Login` check states directly in the tray menu.

**Consequences.**

- Scheduled sync and search-and-trash runs fire only while `weibo2gphotos.exe` is running in the user session. Enabling startup keeps the scheduler available after sign-in.

**Where it lives.**

- [`config_profiles.rs`](../../crates/w2g-core/src/config_profiles.rs) — `DesktopSettings`, `MAX_INTERVAL_HOURS`, `validate_hhmm`, and `validate_interval_hours`.
- [`desktop_config.rs`](../../crates/weibo2gphotos/src/platform/desktop_config.rs) — `save_desktop_settings` (reads go through `load_config_doc`); the pure schedule math (`next_scheduled_run`, `next_interval_run`, `next_combined_run`, `due_schedule_slot`) lives in [`desktop/scheduler.rs`](../../crates/weibo2gphotos/src/desktop/scheduler.rs).
- [`startup.rs`](../../crates/weibo2gphotos/src/platform/startup.rs) — `HKCU\...\Run` registry read/write/delete helpers via `winreg`.
- [`desktop/scheduler.rs`](../../crates/weibo2gphotos/src/desktop/scheduler.rs) — 15-second independent sync and search-and-trash scheduler loop.
- [`desktop/watcher.rs`](../../crates/weibo2gphotos/src/desktop/watcher.rs) — `LiveWatchLoop` Two-Phase Live Feed Watcher thread and backoff scheduling.
- [`desktop/shell/tray.rs`](../../crates/weibo2gphotos/src/desktop/shell/tray.rs) — tray status badges (`Idle`/`Watching`/`Running`/`Stopping`/`Error`), `Live Feed Watch`, and startup check menu items.
