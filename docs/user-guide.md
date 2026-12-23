# User guide

[Windows setup](../README.md#get-started) · [Linux CLI](../README.md#headless-linux-x86_64) · [Linux Studio](../README.md#build-linux-studio) · [Settings](#check-your-settings) · [Troubleshooting](#troubleshooting) · [Album commands](#inspect-albums-and-photos) · [All docs](README.md)

## Check your settings

- **Windows:** Desktop Studio **Settings** → **Connections** and the
  `weibo2gphotos auth` CLI use Windows Credential Manager.
- **Linux:** Use [the headless setup](../README.md#set-up-linux-sync) and mount
  credentials as owner-only files. `weibo2gphotos auth status` can read their
  status. Studio shows them read-only in **Connections**. Neither Studio nor
  `auth set`/`auth clear` can change the files.

- **Weibo** — For public posts, leave `WEIBO_COOKIE` unset (Visitor mode). On Windows, when you paste a browser `Cookie` header or the DevTools **Application → Cookies** table for `https://weibo.com` in **Settings** → **Connections**, Studio keeps only the essential Weibo (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`, `SCF`, `ALF`) and Sina SSO (`.login.sina.com.cn` `ALC`, `SVB` and `.sina.com.cn` `SCF`, `ALF`, `SUB`, `SUBP`) cookies in the keyring. To enable silent SSO renewal when Weibo expires `SUB` after ~7 days, paste both the `https://weibo.com` table and the `https://login.sina.com.cn/favicon.ico` table (which contains the rolling 30-day `.login.sina.com.cn` `ALC` cookie) together; `.sina.com.cn` `SCF` alone is not enough for renewal.
- **Google Photos** — For uploads, supply `GP_AUTH_DATA` using the [required fields and format](../.agents/skills/auth-and-verify/SKILL.md#gp_auth_data-format). **Configured** means each required field has a value.

Studio and `weibo2gphotos auth status` on either platform [check the settings locally](../crates/weibo2gphotos/src/desktop/auth_probe.rs).
Opening Connections sends no requests to either service.

| Status | What it means |
|---|---|
| **Checking** | Studio is loading the settings. |
| **Visitor** | Weibo can fetch public posts on demand. Live Feed Watch requires a personal cookie. |
| **Configured** | The personal cookie or Google Photos credentials passed local checks. The service can still ask you to sign in. |
| **Missing** | No Google Photos credentials are configured. |
| **Invalid Cookie** or **Invalid** | Check the Weibo cookie format or the required Google Photos fields. |
| **Expired** | The saved Weibo login has passed its known expiry time. |
| **Login Required** | A service rejected the current login. [Replace the Weibo cookie](#weibo-asks-me-to-sign-in-again) or update the Google Photos credentials. |
| **Read Error** | The app could not read the credential. Check the Windows keyring or Linux file permissions. |

Studio remembers login failures for the affected credentials until a successful
authenticated request, a credential change or an app restart. A separate
`auth status` command checks its own local settings. Use `status --json` to
inspect a running Studio session. **Clear** removes only the keyring entry.

## Customize Studio

Press **5** outside a text field to open **Settings**. Search in English or
Vietnamese, with or without accents. A dot marks groups with unsaved edits.
In **Appearance & language**, choose **Color scheme** (System, Light or
Dark) separately from **Theme**. Type in **Default font** to find an installed
or bundled family. If a selected font is missing on this machine, Studio keeps
your choice and uses the system font. Expand **Fonts by area** to override the
default for headings, navigation, content and forms, or tables and logs.
You can also change text size, contrast, card density and motion. **System** language follows the operating system at
launch and falls back to English. Album names stay as entered.

**Apply appearance** saves the preview in `studio-preferences.json` in the
app home. **Cancel** restores the previous look. **Reset to defaults** also
starts a preview. To share a style, choose **Copy theme JSON** and paste it
into a text file. On another device, copy that JSON, choose **Preview from
clipboard**, then apply it if the result looks right. The [format](design/desktop-studio-ui.md#appearance-and-language)
includes only appearance and language, not your installed font list.

## Review activity and recover photos

Press **Ctrl+J** to see jobs and schedules from any workspace. Choose
**Copy diagnostics** to copy a brief report about this installation and its
jobs. The last job's error flag covers the job itself. Check **Issues** for
individual photo failures even if the job finished. Review the text before
sharing it. Studio sends nothing automatically.

In **Issues**, expand a failure group and inspect the photo before choosing
**Retry…**. Check both the Weibo UID and photo ID in the prompt.
Confirming puts that failed photo back in the local queue for a
future sync. If a photo changed or already has upload progress, refresh and
inspect it instead. To find trashed photos, choose **Activity** → **Open trash**.
Select the photos you want to recover and choose **Restore**. Recovery depends
on the items still being available in Google Photos.

## Troubleshooting

### Weibo asks me to sign in again

Weibo typically expires a personal `SUB` session after about 7 days. When you
import the browser DevTools Cookies tables from both `https://weibo.com` and
`https://login.sina.com.cn/favicon.ico` (including the rolling 30-day
`.login.sina.com.cn` `ALC` cookie; `.sina.com.cn` `SCF` alone is not enough),
the app verifies and binds the signed-in account during active personal access
via `https://weibo.com/` and can [silently renew `SUB` for that same account
through Sina SSO and save the update in the Windows keyring](design/operations.md#personal-cookie-updates).
On Linux, renewed cookies stay in memory for the active process and the CLI
never updates mounted credential files. If account identity cannot be verified,
changes account, or Weibo revokes `ALC` or asks for interactive sign-in:

1. Sign in to `https://weibo.com` in your browser, open **F12 → Application →
   Cookies → `https://weibo.com`**, and copy all cookie rows (or copy the
   `Cookie` header if you do not need silent SSO renewal).
2. For silent SSO renewal, open `https://login.sina.com.cn/favicon.ico` in the
   same signed-in browser (using `/favicon.ico` avoids a redirect to
   `my.sina.com.cn`), open **F12 → Application → Cookies →
   `https://login.sina.com.cn`**, and copy those rows too (specifically `ALC`
   and `SVB`).
3. On Windows, paste both tables together (one right after the other; repeated
   header rows are skipped automatically) into **Settings** → **Connections**
   and select **Save Cookie**, or pipe them into `weibo2gphotos auth set
   weibo-cookie`. On Linux, replace the mounted `WEIBO_COOKIE` file through the
   service that provides it.

Retry the interrupted operation. For public posts, clear the Windows keyring
entry or remove the Linux credential file to use Visitor mode.

### I can't find an account

In **Albums** → **+ New**, try the exact Weibo name, pinyin or the numeric UID in
**Weibo UID Finder**. Use **Org Only** only when you want to restrict results to
organization accounts. Check the profile if several accounts have similar names.
If a result already shows an album name, open that album to review the assignment.
Each UID belongs to one album.

### My album is missing

Check the database path in **Settings** → **Connections**. Studio and the CLI
need the same `state.sqlite3` to share albums. The CLI option `--db` selects
the database file. Both `W2G_HOME` and `--home` can change the [application home](../crates/w2g-core/src/paths.rs).
Keep your [existing database](../README.md#state-database) and its upload history.

On Windows, if [background sync](design/operations.md#cli-ipc-control) finds Studio running in
the same database directory, it uses Studio's paths even if you specified another
filename. In `status --json`, compare `db_path` with `desktop_app.db_path` and
check `desktop_app.config_path`. Run `sync` without `--background` to use your CLI paths.

### The preview reports uploads

In a [CLI dry run](../README.md#preview-one-album), the [upload counter](../crates/w2g-sync/src/scheduler/streaming_upload.rs)
counts photos that passed screening. No photos go to Google Photos.
Discovery can still save the next page cursor and [pending photos](design/storage-and-run-safety.md#the-queue).
A later live sync can upload those photos even with `--wall-pages 1`.
Studio's **Preview sync…** reports counts from the first Weibo wall page per
saved source. It does not screen, queue, or estimate uploads.

### A live sync skipped photos

In Studio, open **Photos** and filter by album and status. Check [portrait filters](design/screening-and-deduplication.md#two-stage-screening-and-yunet-face-detection)
and [duplicates](design/screening-and-deduplication.md#visual-deduplication-via-phash) for excluded photos.
For failed or retrying photos, open **Issues** in Studio or run `weibo2gphotos issues` in the CLI.
[Live Feed Watch](design/discovery-and-queue.md#two-phase-live-feed-watch) retries temporary failures even when there are no new posts.

### Two Google Photos albums have the same title

Live sync uses the saved destination ID, not the title. If the saved
destination is missing or unreadable, or if the album has not been bound,
sync skips its uploads rather than choosing an album by title. Use
[`album bind`](../README.md#bind-a-google-photos-destination) to inspect the
candidates and explicitly bind the correct ID. When replacing a saved ID,
verify the destination first and use `--replace`. Read access does not guarantee
that Google Photos will allow an upload or album attachment.

### A schedule didn't run

In Studio **Settings** → **Sync & schedules**, enable **Scheduled Sync**,
choose a time or interval and select
**Save Schedule**. An enabled Sync or Search & Trash schedule needs a fixed time or a nonzero
interval. If an older schedule is enabled without either, add a time or disable it and save.
The [scheduler](design/operations.md#built-in-scheduler-and-windows-startup)
runs while Studio is open, including in the Windows system tray. If Studio has quit,
open it again before the next scheduled time.

For terminal or cloud use, see the [headless CLI equivalents](../README.md#use-studio-workflows-from-the-cli).
The foreground watcher does not use Studio's scheduler or run-at-login setting.
Use the [schedule and startup CLI](../README.md#configure-schedules-and-windows-startup-from-the-cli)
to configure or run them without opening the settings panel.

## Set up an album with an agent

Give the agent the exact album titles and Weibo sources to group. Ask it to
preserve Vietnamese accents and not add accounts without checking with you.
Never include cookies or credentials in prompts.

1. Use `find-uid` to find candidates and verify the source and UID against
   the requested account. Optional Hán–Việt lookup and `--han` can help with
   names; they are not needed to add an album.
2. Use `album set` to save the local title and sources. Setting an existing
   title replaces the source list, so review existing sources before changing it.
3. Inspect and [explicitly bind](../README.md#bind-a-google-photos-destination)
   the chosen Google Photos destination with `album bind`, then
   [preview the sync](../README.md#preview-one-album) before uploading.

## Inspect albums and photos

Run these examples in PowerShell from the repository root. Set `$w2g` once per
session and replace the sample values with your own.

```powershell
$w2g = './target/release/weibo2gphotos.exe'
& $w2g album list --filter "Album" --json
& $w2g album shards --by-year `
    --min-uploaded 10000 --json
& $w2g photo list --status uploaded --toon
```

`album list --filter` ignores case and Vietnamese accents. It shows the saved
titles unchanged; use the exact title when updating an album.

Use `--toon` for compact reports or `--json` for parsers such as
PowerShell's `ConvertFrom-Json`. They have the same fields and exit codes.
Choose one or neither; the `app` launcher takes neither option.
Reports go to stdout, and argument errors go to stderr. Check `$LASTEXITCODE`
even when you get a report.

Photos, captions and album years use [Weibo time (UTC+8)](design/media-formats.md#exif-timestamps-and-the-display-time-zone).
Studio shows app activity in your system time zone.

## Preview album and photo changes

Use [the same PowerShell session](#inspect-albums-and-photos).
Preview [year splits](design/uploading-and-albums.md#year-sharded-overflow-albums)
or check a photo by its PID. Both commands read only local state.

```powershell
& $w2g album split --dry-run --json
& $w2g photo trash --dry-run `
    --pid "PHOTO_PID" --json
```

If you stop a live `photo` command while eligible changes remain, the command
exits nonzero. Completed batches stay applied, and the report lists unfinished
targets as skipped with the reason `aborted`.

To preview removing items from an album, supply its name and the photos'
deduplication keys. This command uses `GP_AUTH_DATA` to look up the keys in
Google Photos. It leaves the album unchanged without `--apply`.

```powershell
& $w2g album remove-items `
    --album "Album Name" `
    --dedup-key "dk1,dk2" --json
```

## Apply album changes

Use [the same PowerShell session](#inspect-albums-and-photos) and run only the
command for the change you want.

### Remove items from an album

After [reviewing the preview](#preview-album-and-photo-changes), use the same
album and keys with `--apply`. The photos stay in your Google Photos library.

```powershell
& $w2g album remove-items `
    --album "Album Name" `
    --dedup-key "dk1,dk2" --apply --json
```

### Rename an album

Supply the complete UID list. Check `remote_rename` in the JSON result for
the status of the Google Photos titles.

```powershell
& $w2g album set --name "New Name" `
    --rename-from "Album Name" `
    --uids "123456,789012" --json
```

### Stop syncing an album

> [!WARNING]
> Check the exact name with `album list` and review the [search filters](design/configuration-and-profiles.md#resolution-and-cli-management)
> before removing an album. If this removes the last entry in an include list,
> the empty list stays in the config and matches nothing. Check the remaining
> scopes before resuming scheduled cleanup.

`album remove` stops syncing the album and preserves upload history and Google Photos
items. It also removes the album name from search filters in `config.toml`.

```powershell
& $w2g album remove `
    --name "New Name" --json
```
