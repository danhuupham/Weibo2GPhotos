# User guide

[Windows setup](#set-up-in-desktop-studio) ·
[Linux CLI](linux.md#headless-linux-x86_64) ·
[Linux Studio](linux.md#build-linux-studio) ·
[CLI & automation](cli-and-automation.md) ·
[Dashboard](#read-the-dashboard) · [Settings](#check-your-settings) · [Troubleshooting](#troubleshooting) ·
[Album commands](#inspect-albums-and-photos) · [All docs](README.md)

For CLI examples, [set `$w2g` once for your shell](cli-and-automation.md#run-the-examples).

## Set up in Desktop Studio

[Download and verify the app](distributions.md#install-a-verified-download)
first. For an existing library, [back up and update in place](distributions.md#update-an-existing-installation);
skip new-library setup and retain the same app home.

### Choose a Windows library

**New library:** There is no `config.example.toml` beside the single EXE,
and you do not need to download one. Open Studio. Under **Settings** →
**System · Files & diagnostics**, confirm the app home before setting up accounts.
Windows normally uses `%LOCALAPPDATA%\Weibo2GPhotos`. An explicit `--home`
or `W2G_HOME` takes precedence; otherwise an existing `config.toml` or
`state.sqlite3` in the working directory or
[near the executable](design/operations.md#window-tray-and-job-lanes)
can select a different home.

To use the settings recommended in the [example](../config.example.toml), open
**Settings** → **Photo rules · Defaults**, choose **All photos** and **Original
metadata**, then press **Ctrl+S**. In v0.1.0, that metadata choice is called
**Preserve original metadata**. Studio saves the choices to `config.toml` in
your app home. Without explicit settings, the app uses **Faces only**
(`portrait`) and **Weibo metadata** (`curate`).

### Connect and sync one album

> [!IMPORTANT]
> A sync is not a byte-for-byte backup. A live sync automatically moves
> eligible replaced duplicates to Google Photos Trash after the winner
> uploads successfully. It keeps shared keys that still have an uploaded
> owner and respects the selected scope. Dry runs leave Google Photos unchanged.
> [Scheduled cleanup](design/operations.md#scheduled-jobs) has separate rules.

For Linux, follow [Linux account setup](linux.md#set-up-linux-sync).
On modern Windows, double-click the downloaded `weibo2gphotos.exe`;
on older Windows, use `weibo2gphotos-studio.exe` from the compatibility ZIP.
For a source checkout, see the [build instructions](../CONTRIBUTING.md#build-on-windows).

1. **Connect accounts.** Open **Settings** → **Accounts** or click the service
   statuses at the bottom of any workspace. On Windows, leave Weibo blank for
   public posts in Visitor mode, or choose **Sign in with QR…**. Select
   **Connect Google Photos…** and confirm the destination account. Windows
   Credential Manager shares the Google credential across app homes for the
   same Windows user. On Linux, first [mount credentials](linux.md#set-up-linux-sync),
   then check the read-only account statuses. [Configured](#check-your-settings)
   means the credentials passed local checks, not that the session is still valid.
2. **Save a local profile.** Open **Albums** → **New**, enter a title and one
   or more Weibo user IDs (UIDs), then choose **Save profile**. Each UID belongs
   to one profile. [Look up a UID by name](#i-cant-find-an-account).
3. **Link the destination.** Under **Albums** → **Profile**, paste an existing
   Google Photos album ID. Choose **Review destination…** to check access
   online, verify the title and ID, then confirm. To find, create or replace a
   destination, use [`album bind`](cli-and-automation.md#bind-a-google-photos-destination).
4. **Inspect the plan.** Select **Inspect plan** to review the saved sources,
   destination and queue locally. It does not contact either service. The
   optional **Check Weibo photos** action reads the first page of each source
   online without uploading anything.
5. **Sync one album.** Choose **Sync Album** to upload from the selected profile.
   Open **Activity** to follow the job and **Issues** to review failures.

## Check your settings

- **Windows:** Desktop Studio **Settings** → **Accounts** and the
  `auth` commands use Windows Credential Manager.
- **Linux:** [Mount credentials as owner-only files](linux.md#set-up-linux-sync).
  Check them with `"$w2g" auth status` or in **Accounts**. Neither Studio nor
  the CLI can change the files.
- **Weibo** — For public posts, leave `WEIBO_COOKIE` unset (Visitor mode). On
  Windows, choose **Sign in with QR…** in **Settings** → **Accounts** (or run
  `& $w2g auth qr-login`) to sign in with the Weibo mobile app in an
  isolated session, or paste a browser `Cookie` header. QR sign-in captures
  both `weibo.com` session cookies and long-lived Weibo Passport / Sina SSO
  renewal cookies (`SUB`, `SUBP`, `SCF`, `ALF`, `SRT`, `SRF`, `ALC`, `SUP`,
  `SSOLoginState`, `XSRF-TOKEN`, `WBPSESS`) in the keyring so the app can renew
  `SUB` past its 7-day window.
- **Google Photos** — On Windows, choose **Connect Google Photos…** in
  **Settings** → **Accounts** (or pipe a Google Embedded Setup `oauth_token`
  cookie to `& $w2g auth google-login`) for an unofficial compatibility
  flow that exchanges the cookie for the same mobile `GP_AUTH_DATA` format used
  by manual setup (not a registered Google OAuth grant), verifies live access,
  and confirms the account before saving to the keyring. Account updates are
  blocked while sync, maintenance, or foreground watch/scheduler jobs are
  active. Because Windows Credential Manager stores one shared `GP_AUTH_DATA`
  entry for all `--home` libraries under the same Windows user, this flow only
  connects a brand-new keyring on a clean library or refreshes the proven same
  Google account — replacing a different account or connecting after **Clear**
  (or on a populated library with saved Google Photos bindings, unfinished
  repair jobs, queued photos, or upload history) is rejected; use a separate OS
  user account (or mounted credential files on Linux) to isolate a different
  Google account. Manual `GP_AUTH_DATA` paste remains available using the
  [required fields and format](../.agents/skills/auth-and-verify/SKILL.md#gp_auth_data-format).

On both platforms, Studio and the `auth status` command
[check the settings locally](../crates/w2g-desktop/src/auth_probe.rs).
Select the Weibo and Google Photos statuses at the bottom of any workspace
to open **Accounts**. Opening Accounts sends no requests to either service.

| Status | What it means |
|---|---|
| **Checking** | Studio is loading the settings. |
| **Visitor** | Weibo can fetch public posts on demand. Live Feed Watch requires a personal cookie. |
| **Configured** | The personal cookie or Google Photos credentials passed local checks. The service can still ask you to sign in. |
| **Missing** | No Google Photos credentials are configured. |
| **Invalid Cookie** or **Invalid** | Check the Weibo cookie format or the required Google Photos fields. |
| **Expired** | The saved Weibo login has expired and cannot be restored automatically. Sign in again with QR. |
| **Login Required** | A service rejected the current login. [Replace the Weibo cookie](#weibo-asks-me-to-sign-in-again) or update the Google Photos credentials. |
| **Read Error** | The app could not read the credential. Check the Windows keyring or Linux file permissions. |

Studio remembers login failures for the affected credentials until a successful
authenticated request, a credential change or an app restart. A separate
`auth status` command checks its own local settings. Use `status --json` to
inspect a running Studio session. **Clear** removes only the keyring entry.

### Does Google Photos count uploads against my storage?

Weibo2GPhotos requests Original quality through the [unofficial mobile API](reference/gphotos-rpc.md#upload-and-album-membership).
The maintainer reports that these uploads do not count toward their Google
storage quota. Google decides which uploads qualify, and that can change.
**Configured** confirms neither unlimited storage nor a particular quota.

To check your account, open a recent upload in Google Photos and look at its
**Info** panel for storage details. The size under **Uploaded total** in Studio
is the sum of the files' sizes, not the space Google charges to your account.

## Search Studio

Click the search button at the top of any workspace or press **Ctrl+K** to
open Quick Launcher. The initial list shows the **Alt+1** through **Alt+6**
shortcuts for switching workspaces outside the launcher. Type an album name
or a command, use the arrow keys to choose a result, then press **Enter**.
**Escape** closes the launcher.

## Read the Dashboard

Select **Uploaded total** or **Pending** to open Photos filtered to that
status. **Failed photos** opens Issues; the separate filtered-photo count
excludes failed and trashed photos. **Albums** opens the album workspace.

Change the range in **Upload activity** to see uploads for that period.
Hover over a range to see how much time each bar covers. For example, **3D**
shows three days in three-hour intervals.
**Photo status** always counts the whole library. Hover over a segment to see
its count and percentage, or hover over a status row to find its segment.
Select the row to see matching photos. Open **Activity** (Ctrl+J) for jobs and
upcoming schedules.

## Browse and select photos

Scroll the **Photos** wall or press Page Up or Page Down. Use the arrow keys
to move focus between photos. The wall scrolls to keep the focused photo in
view without changing your selection. Press Enter to inspect it, or click a
thumbnail when nothing is selected.

In the viewer, Left and Right move one photo at a time. Long photos open at
the top. Scroll over the photo or press Up/Down, Page Up/Down or Home/End to
read it without scrolling the details. Escape or a click outside closes the viewer.
Use **Back to top** (↑ at the lower right) or press Home outside an input
to return to the first matching photo without changing your filters or selection.
Select **Fullscreen** or press F11 for an expanded Photos gallery without the
Studio rail, title bar or status bar. Use F11 or **Exit fullscreen** to return
without changing filters, search or selection. Escape first dismisses dialogs,
cancels a drag or clears selection; an idle Escape also exits fullscreen.
Navigating to another workspace restores the normal window.

See [the photo wall guide](design/studio-photo-wall.md) for layout and GIF playback.

Hover over or keyboard-focus a tile to reveal its lower-right circle and
caption. Use the circle to select it; selected photos keep their circles
visible. Ctrl/Cmd-click a photo to toggle it without reaching its circle.
Once a selection exists, click any thumbnail to select or deselect it. Drag
across the gallery to select a rectangle of photos, hold Ctrl to toggle or
Shift to add, and press Escape
to cancel an unfinished drag. Shift-click or press Shift+Space to select a
range. **Archive**, **Trash**, **Unarchive** and **Restore** include
eligible selected photos even after you scroll away or change filters.
Archive and Trash affect the Google Photos library item, not just its album.
If an eligible photo is offscreen, Studio shows the affected and offscreen
counts before you confirm. Cancel has focus by default; Escape cancels
without changing any photos. Use **Clear selection** to start over.

## Customize Studio

On Windows, drag the logo, workspace title or empty space in the top bar to
move Studio. Select the sun or moon to switch between light and dark in one
click. To follow the operating system again, choose **System** in **Color scheme**.

Press **Alt+6** to open **Settings**. Search in English or
Vietnamese, with or without accents. Press **Tab** from search to reach the
page list, use the arrow keys to move and press **Enter** to open a page.
A dot before a page name marks unsaved changes. In
**Appearance & language**, choose **Color scheme** (System, Light or
Dark) alongside independent **Light theme** and **Dark theme** pickers (GPUI
Kit's Default theme or a bundled theme for each mode), and pick **Language**
(English, Vietnamese or **System**). System follows the
operating system at launch and falls back to English. Album names stay as
entered. Type in **Default font** to find an installed or bundled family. If a
selected font is missing on this machine, Studio keeps your choice and uses the
system font. **Text size** sets the base font to 14, 16 (default), or 18 logical
pixels, independent of display scaling. Hover over a workspace or an action
such as **Refresh Studio** to see its icon move once. **Reduce motion** turns
off these gestures and limits other transitions. Studio also respects your
operating system's reduced-motion preference.

**Window size** previews the size of the app without changing text size:
Standard (1280 × 720), Large (1600 × 900, the default), or Extra Large
(1920 × 1080). All are 16:9 client sizes in logical pixels. Extra Large is
always available to choose. Studio requests the preferred client size or a
smaller size to suit the display, without overwriting your preference.
Windows accounts for its native frame and display scaling and allows moving
and minimizing, but not free resizing or maximizing. On Linux the window
manager can still resize or tile Studio.

**Apply appearance and language** saves all pending appearance and language
previews in `studio-preferences.json` in the app home. **Cancel preview**
restores them to their last saved values. While **Appearance & language**
is open, **Ctrl+S** applies the preview. **Reset to defaults** previews
appearance defaults without changing your language. The
[format](design/desktop-studio-ui.md#appearance-and-language) includes only
appearance and language, not your installed font list.

### Which settings can I edit in Studio?

Use the save button on the current page or **Ctrl+S** to apply its changes.
**Revert Draft** restores the saved values on that page. Other drafts stay untouched.

| Where to edit | What changes | Where it is saved |
| --- | --- | --- |
| **General** on Windows | Close to tray | `close_to_tray` under `[desktop]` in `config.toml` |
| **General** on Windows | Launch at sign-in | Windows startup entry |
| **Sync & schedules** | Live Feed Watch, sync and cleanup timers | `[desktop]` in `config.toml` |
| **Sync & schedules** → **Scheduled Cleanup** | Selecting an Archive mode and saving allows moving tracked photos from Archive to Trash across all albums | `scheduled_cleanup` and `scheduled_archive_allow_all_albums` under `[search_trash]` in `config.toml` |
| **Photo rules · Defaults** | Face filters, aspect ratios, favorites and metadata | `[screening]`, `[favorites]` and `[metadata]` |
| **Photo rules · Duplicates** | Distance limits and UID overrides; eligible replacements retire automatically | `[phash]` |
| **Cleanup** | Collections, keyword rules, album filters and permissions for scheduled cleanup | `[search_trash]` |
| **System · Performance** | Workers, memory, page delay, feed discovery and (newer builds) inference device | `[runtime]` and `[discovery]` |
| **Albums** → **Profile** → **Screening and favorites** | Face filters and favorite rules for the selected album | Album overrides in `state.sqlite3` |

In builds with the new device picker (added after v0.1.0), use **System · Performance**
→ **Face screening device** to select Automatic, CPU or an available GPU.
Save the choice. Automatic and unavailable-GPU fallbacks can use CPU; a saved
unavailable GPU is retained. This affects only face screening. Check the
actual effective backend with the
[CLI diagnostics](cli-and-automation.md#edit-global-settings), not the selected
preference alone.

### Set up cleanup rules

1. Choose collections from the list or add keywords. Remove unsupported
   entries from an older configuration before saving.
2. Limit the search to specific albums. Enter one album per line. An empty
   include list matches no albums. Switching off **Limit to included albums**
   removes that limit. Exclusions win and keyword filters can narrow the scope.
3. Check the counts for manual and scheduled searches. These count eligible
   sources, not photos. Allow unrestricted scheduled searches only if intended.
   Save the rules, then use **Edit schedule** to set the mode and timing.

While Search & Trash runs, its activity row shows the search phase and
settled trash batches. **History** and the log report each keyword or
collection: found and uploaded keys, eligible targets, skipped reasons,
completed mutations, failures and unfinished sources/batches. A photo can
appear under multiple sources, but the total plan counts it once. A preview
does not trash anything.

**Matched uploads** means the local library still marks the exact Google Photos
key as uploaded. Older logs called all other results `not_uploaded`, even for
photos previously moved to Trash. New runs distinguish a missing key, a local
Trash mark and other local states. These are not upload failures. Check
`event=search_key_skips` for distinct counts across keywords and collections.
If a photo still appears in Google Photos, verify its state before taking any
action; search results alone do not prove that it should be trashed again.

**Archive to Trash** covers all tracked uploaded photos returned by the
Archive listing, including manually archived items. Search filters do not
apply. Items without a matching local deduplication key, without an uploaded
row, or already marked trashed locally are reported separately and left
unchanged. The last case can indicate that local and remote state disagree;
it does not establish that the item can safely be deleted. Selecting an
Archive mode and saving the schedule grants this permission.

For debugging, search `logs/weibo2gphotos.log` for
`event=search_source_outcome` (per-source details) or
`event=job_finished` (phase, outcome, counts and elapsed time).
Studio records `process_id` and `job_id` together; the finished event
includes the persisted History ID when available. The human CLI log stays
concise. Inspect logs locally before sharing, as configured keywords and
album names can be personal.

See [Edit global settings](cli-and-automation.md#edit-global-settings) for CLI
examples and [TOML sections](design/configuration-and-profiles.md#toml-sections)
for defaults.

**Settings** → **System · Files & diagnostics** shows the database and configuration
paths and sanitized diagnostics. Copy the configuration path, wait for active
jobs to finish and quit Studio before editing the file. On Linux, closing the
window exits Studio. On Windows, choose **Quit Weibo2GPhotos** from the tray
if Studio is still running.

## Review activity and recover photos

Press **Ctrl+J** from any workspace to see all current jobs, the last result and
the next scheduled runs. A queued job has been accepted but has not started.
A search that ends early is not the same as a completed scan with no matches.
If a sync is interrupted, work it already completed is not rolled back. Check
the reported counts and review the scope before making further changes. Studio
omits unknown counts.

For a sign-in problem, choose **Accounts**. In **Activity** or **Settings** →
**System · Files & diagnostics**, choose **Copy diagnostics** to copy the app version,
connection states, operation, phase, last outcome and known counts. The report
excludes names, IDs, paths and raw provider messages. Review it before sharing.
Studio does not send it anywhere.

In **Issues**, expand a failure group and inspect the photo before choosing
**Retry…**. Check both the Weibo UID and photo ID in the prompt. Confirming puts
that failed photo back in the local queue for a future sync. If a photo changed
or already has upload progress, refresh and inspect it instead. To find trashed
photos, choose **Activity** → **Open trash**. Select the photos you want to
recover and choose **Restore**. Recovery depends on the items still being
available in Google Photos.

## Troubleshooting

### Weibo asks me to sign in again

On Windows, sessions established via **Sign in with QR…** (or `auth qr-login`)
store Weibo Passport and Sina SSO renewal cookies alongside `SUB`. Watch and
sync automatically roll the session every 12 hours and silently restore `SUB`
through Weibo SSO when the 7-day `SUB` token expires,
[verifying and saving updates](design/operations.md#personal-cookie-updates)
without accessing your browser. Renewal must confirm the same Weibo account.
If an older session expires before the app can confirm its account, or you
saved a `SUB`-only browser header, use **Sign in with QR…** again. Reads may
retry once after recovery, but the app never repeats a Follow request on your
behalf. Check the follow status before trying again. You still
need to sign in again if you revoke the session in the Weibo app, change your
password, or hit a Weibo security challenge. On Linux, the CLI never updates
mounted credential files.

1. On Windows, open **Settings** → **Accounts** and choose **Sign in with
   QR…**, or run `& $w2g auth qr-login`, then scan and confirm in the
   Weibo mobile app.
2. Alternatively, sign in to Weibo in a browser, copy a fresh cookie, and paste
   it into **Settings** → **Accounts** (**Save Cookie**) or pipe it to
   `& $w2g auth set weibo-cookie`. On Linux, replace the mounted
   `WEIBO_COOKIE` file through the service that provides it.

Retry the interrupted operation. For public posts, clear the Windows keyring
entry or remove the Linux credential file to use Visitor mode.

### I can't find an account

[Set up the CLI](cli-and-automation.md#run-the-examples), then search Weibo by
name or pinyin, or look up a numeric UID directly:

```powershell
& $w2g find-uid "Account name"
& $w2g find-uid --uid 1000000001
```

Add `--org` to restrict text searches to organization accounts. Check the
profile if several accounts have similar names.
If an account already belongs to an album, open that album in Studio to review
the assignment. Each UID belongs to one album.

### My album is missing

Check the database path in **Settings** → **System · Files & diagnostics**. Studio and
the CLI need the same `state.sqlite3` to share albums. The CLI option `--db`
selects the database file. Both `W2G_HOME` and `--home` can change the
[application home](../crates/w2g-core/src/paths.rs). Keep your
[existing database](../README.md#keep-your-library-safe) and its upload history.

On Windows, if [background sync](design/operations.md#cli-ipc-control) finds
Studio running in the same database directory, it uses Studio's paths even if
you specified another filename. In `status --json`, compare `db_path` with
`desktop_app.db_path` and check `desktop_app.config_path`. Run `sync` without
`--background` to use your CLI paths.

### The preview reports uploads

In a [CLI dry run](cli-and-automation.md#inspect-one-album), the
[upload counter](../crates/w2g-sync/src/scheduler/streaming_upload.rs) counts
photos that passed screening. No photos go to Google Photos. Discovery can still
save the next page cursor and
[pending photos](design/storage-and-run-safety.md#the-queue). A later live sync
can upload those photos even with `--wall-pages 1`. Studio's **Check Weibo photos**
reports counts from the first Weibo wall page per saved source. It does not
screen, queue, or estimate uploads.

### A live sync skipped photos

In Studio, open **Photos** and filter by album and status. Check
[face filters](design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection)
and
[duplicates](design/screening-and-deduplication.md#visual-deduplication-via-phash)
for excluded photos. For failed or retrying photos, open **Issues** in Studio or
run `& $w2g issues` in the CLI.
[Live Feed Watch](design/discovery-and-queue.md#two-phase-live-feed-watch)
retries temporary failures even when there are no new posts.

### Two Google Photos albums have the same title

Live sync uses the saved destination ID, not the title. If the saved
destination is missing or unreadable, or if the album has not been bound,
sync skips its uploads rather than choosing an album by title. Use
[`album bind`](cli-and-automation.md#bind-a-google-photos-destination) to
inspect the candidates and explicitly bind the correct ID. When replacing a
saved ID, verify the destination first and use `--replace`. Read access does not
guarantee that Google Photos will allow an upload or album attachment.

### A schedule didn't run

In Studio **Settings** → **Sync & schedules**, enable **Scheduled Sync** or
**Scheduled Cleanup**, then choose one mode and select **Save changes**:

- **Daily times:** type local 24-hour times separated by commas, such as
  `08:30, 21:00`, or use the clock and **Add time**. Edit the list to remove a time.
- **Repeating interval:** choose 1–720 hours. Type the local start as
  `YYYY-MM-DD HH:mm` (24-hour), or use the calendar. For example,
  a start at 03:00 and a six-hour interval runs at 03:00, 09:00, 15:00 and
  21:00 on a day without a clock change. Timing is based on elapsed hours
  from the saved start, not the time Studio opens or the previous job ends.

Dashboard next checks and scheduled slots use local `YYYY-MM-DD HH:mm`.
An anchored slot shows its UTC offset only during a repeated local minute.
The next three upcoming scheduled slots describe the **saved** rule, not
unsaved edits or a guaranteed start time. A due job can still be waiting for
another job or lock to finish. Existing combined or process-relative schedules
keep their previous behavior
until you explicitly choose and save a new mode. If an older schedule is
enabled without a trigger, add one or disable it and save.

The [scheduler](design/operations.md#built-in-scheduler-and-windows-startup)
runs while Studio is open, including in the Windows system tray. If Studio
has quit, missed runs are not replayed; reopen it before the next scheduled
time. A job of the same kind already running at a scheduled time is not
started again.

Choose **Sync now** to start an ordinary sync without changing the schedule.
**Cleanup now** asks for confirmation before running the saved, authorized
cleanup rules. Save or discard pending cleanup changes first. Neither button
changes the recurring schedule's start or interval.

For terminal or cloud use, see the
[headless CLI equivalents](cli-and-automation.md#use-studio-workflows-from-the-cli).
The foreground watcher does not use Studio's scheduler or run-at-login setting.
Use the
[schedule and startup CLI](cli-and-automation.md#configure-schedules-and-windows-startup-from-the-cli)
to configure or run them without opening the settings panel.

## Set up an album with an agent

Give the agent the exact album titles and Weibo sources to group. Ask it to
preserve Vietnamese accents and not add accounts without checking with you.
Never include cookies or credentials in prompts.

1. Use `find-uid` to find candidates and verify the source and UID against
   the requested account. Optional Hán–Việt lookup and `--han` can help with
   names; they are not needed to add an album.
2. Use `album set --create-only` for a new local profile. If a name or UID
   is reserved by an existing or removed album, stop and check its identity.
   Use plain `album set` only for deliberate edits: it replaces the source list.
3. Inspect and
   [explicitly bind](cli-and-automation.md#bind-a-google-photos-destination)
   the chosen Google Photos destination with `album bind`.

## Inspect albums and photos

[Set up the CLI](cli-and-automation.md#run-the-examples) and replace the sample
values with your own.

```powershell
& $w2g album list --filter "Event" --json
& $w2g album shards --by-year --min-uploaded 10000 --json
& $w2g photo list --album "Event Archive" --status uploaded --toon
```

`album list --filter` ignores case and Vietnamese accents. It shows the saved
titles unchanged; use the exact title when updating an album.

Reports go to stdout and argument errors to stderr. In PowerShell, use
`ConvertFrom-Json` for JSON reports and check `$LASTEXITCODE`.

Photos, captions and album years use
[Weibo time (UTC+8)](design/media-formats.md#exif-timestamps-and-the-display-time-zone).
Studio shows app activity in your system time zone.

## Preview album and photo changes

Use [the same shell session](#inspect-albums-and-photos). Preview
[year splits](design/uploading-and-albums.md#year-sharded-overflow-albums) or
check a photo by its PID. Both commands read only local state.

```powershell
& $w2g album split --album "Event Archive" --dry-run --json
& $w2g photo trash --pid "PHOTO_PID" --dry-run --json
```

If you stop a live `photo` command while eligible changes remain, the command
exits nonzero. Completed batches stay applied, and the report lists unfinished
targets as skipped with the reason `aborted`.

To preview removing items from an album, supply its name and the photos'
deduplication keys. This command uses `GP_AUTH_DATA` to look up the keys in
Google Photos. It leaves the album unchanged without `--apply`.

```powershell
& $w2g album remove-items --album "Event Archive" --dedup-key "dk1,dk2" --json
```

## Apply album changes

Use [the same shell session](#inspect-albums-and-photos) and run only the
command for the change you want.

### Remove items from an album

After [reviewing the preview](#preview-album-and-photo-changes), use the same
album and keys with `--apply`. The photos stay in your Google Photos library.

```powershell
& $w2g album remove-items --album "Event Archive" --dedup-key "dk1,dk2" --apply --json
```

### Rename an album

Supply the complete UID list. Check `remote_rename` in the JSON result for
the status of the Google Photos titles.

```powershell
& $w2g album set --name "New Name" --rename-from "Event Archive" --uids "1000000001,1000000002" --json
```

### Stop syncing an album

> [!WARNING]
> Check the exact name with `album list` and review the
> [search filters](design/configuration-and-profiles.md#resolution-and-cli-management)
> before removing an album. If this removes the last entry in an include list,
> the empty list stays in the config and matches nothing. Check the remaining
> scopes before resuming scheduled cleanup.

`album remove` stops syncing the album and preserves upload history and Google
Photos items. It also removes the album name from search filters in
`config.toml`.

```powershell
& $w2g album remove --name "New Name" --json
```
