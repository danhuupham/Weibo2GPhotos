# Native Desktop Studio interface

[Documentation](../README.md#design-decisions) ·
[Architecture](#studio-architecture) · [Shortcuts](#shell-layout-and-shortcuts)
· [Workspaces](#workspaces-and-modals) ·
[Rendering](#fonts-textures-and-background-workers) ·
[Window and tray](#window-tray-and-loopback-ipc-safety)

## Studio architecture

Studio uses GPUI for its native window and calls the shared
`DesktopRuntime`, `DashboardState` and `PickerState` in process. The frontend
chooses which workspace to display and builds typed requests; the runtime
and database own library state, permission checks and job status. All six
Studio crates use GPUI Kit 1.2.0. Kit owns standard control sizing, focus,
keyboard traversal and overlays; the workspace owns drafts, selection and
which actions are valid.

For design and implementation, use the
[GPUI Kit design guides](../../.agents/skills/gpui-kit-design-guides/SKILL.md)
and [GPUI Kit coding skill](../../.agents/skills/gpui-kit/SKILL.md).

Search fields offer a Clear action for just their own query; it keeps typing
focus and leaves other filters or drafts intact. Quick Launcher puts this action
beside its existing shortcuts; Esc still closes the palette. Optional display
text can be cleared, but required identifiers, credentials, numeric values
and schedule or scope editors use deliberate editing. When a modal covers a
field, its mirror has no live Clear button.

Inline picker feedback uses the same Kit text size as its option rows. A
full-page empty-state heading is a different role, not a larger list item.

### Action icons

Use the Kit/Lucide family throughout Studio. Reuse the semantic action
mappings in [Studio icons](../../crates/w2g-studio-core/src/icons.rs) for
refresh and retry, copy, file browsing and reveal, sync start and stop, plan
inspection, fullscreen enter and exit, and trash. The existing theme action
chooses the sun or moon for its target appearance. Use Kit's native caption
glyphs for native window controls, not for fullscreen. Distinct navigation,
decorative and status glyphs can use Kit directly. Keep clear text on commands
where it carries their meaning, including Save, Revert and Cancel.
`StudioAssets` composes Kit's default icons with a small set of additional Lucide
glyphs and is registered at the application and native test entry points.
Don't embed the full icon catalogue or copy its SVGs into Studio.

### Shell layout and shortcuts

Select a [Studio window](../../crates/w2g-studio/src/shell/window.rs) size
in **Settings → Appearance & language → Window size**. Standard
(1280 × 720), Large (1600 × 900, the default), and Extra Large (1920 × 1080)
are 16:9 **client** sizes in logical pixels; the native frame is additional. A preset changes the window, not text size
or display scaling. On Windows the native frame cannot be freely resized or
maximized; the window can still be moved, minimized or reopened from the tray.
On Linux the current GPUI X11/Wayland backends leave manual resizing and
tiling to the window manager or compositor. On Wayland, Studio requests its
preset on launch and when the user changes or cancels a size preview. It
does not attempt to override the compositor's configured size when the
window is tiled, moved between outputs, or remapped at the same preference.

All three preferred sizes remain selectable. Studio fits the chosen size to
its display's available client budget, using measured normal-window metrics
on Windows and best-effort bounds on Linux. When there is insufficient room,
Studio requests the next smaller fitting size. If Standard cannot fit, Studio
automatically requests up to 960 × 560 (or less when necessary); this is not a
selectable preset. A previously saved `compact` preference reads as Standard
without rewriting the file. A
temporary fallback does not change the preference: the preferred size can
be used again on a larger display.
Wayland may require a different size selection or reopening Studio to request a new fitted client size. The
preset is stored alongside appearance in the local Studio preferences, not
derived from the last window bounds. The obsolete `studio-window-size.json`
does not override it. Position, maximized/fullscreen state and selections
are not restored. Select a workspace from the left
rail, or use the shortcuts below. Dashboard, Photos and Albums form the library
group. Issues and History follow a divider; Settings sits at the bottom when
space permits. All six share one Tab stop and arrow-key sequence. Home and
End move to the first and last workspace; Enter opens the highlighted one.
Hover over a workspace label or a collapsed icon for its name and Alt+number
shortcut. Escape hides the tooltip without moving the pointer.
The initial Quick Launcher list shows each workspace's Alt+number keycap
in either layout. The rail waits for valid native window bounds during hidden
startup so its navigation rows are available when Studio is shown.

The brand and toolbar share a three-rem header at desktop widths. Studio
derives rail, card, selector and media surfaces from the active palette
without rewriting Kit's global colors. On Windows, the logo, workspace
toolbar and window controls form one title bar using the active theme.
Drag the logo, workspace heading or a blank area to move the window.
Minimize and Close use Windows caption actions. Both expose **Invoke** to
Windows UI Automation.
Invoking Close posts the same `WM_CLOSE` as a caption click, preserving
close-to-tray and unsaved-edit review.
Other platforms retain their system title bars. The GPUI Kit toolbar groups
the workspace name (along with the **Library** / **Album Status** segmented
switcher on **Albums**), Quick Launcher, appearance, refresh, Activity and sync
controls. The search button between the heading and the action group opens
Quick Launcher, where typing starts. At compact widths its prompt shortens
but the keycap stays visible. When space is tight on Albums or while jobs
are active, Activity can collapse to its icon and **Sync all albums** drops
its play icon but retains its full scope label. Open Activity to see the full
job phase. Sync and save remain separate commands. Selection, disabled
controls and destructive confirmations retain distinct states.
The sun or moon button switches directly to the opposite of the current
light or dark appearance, even when following the system. Choose **System**
in **Settings → Appearance & language → Color scheme** to follow the
operating system again. You can also search for **Toggle color scheme** or
**Refresh Studio** in Quick Launcher.
Refresh reloads the current workspace just like the toolbar button.

A status bar stays below the active workspace, outside its scroll region.
It shows the Studio version, database size and, on wider windows, library
photo count when the Dashboard snapshot is available. Select the Weibo and
Google Photos connection indicators to open **Accounts**. At the smallest
widths, service icons replace the status text and secondary metrics are
hidden. The tooltip and accessible name retain both full statuses. The bar
uses the existing local snapshot without a new database query or network check.

The hosted Windows minimized-start smoke checks the restored native client
size at its observed DPI, native-frame containment within the current monitor's
work area, Minimize/Maximize button availability, and whether real non-client
hit tests on the window edges advertise resizing. It verifies the Minimize,
Close and drag targets with window-local mouse moves and native hit tests,
then sends a title-bar double-click only to the verified Studio window and
confirms it stays at the preset with the same navigation. It also invokes
Minimize and Close via UI Automation, checks for a minimized or tray-hidden
window respectively, and restores the same window after each action. On a
monitor fitting Standard the smoke verifies the Settings picker offers all
three choices and no Small option. It previews Extra Large, verifies the
actual fitted client (Extra Large, Large, or Standard), confirms all six
visible navigation rows at 18px, cancels the preview, and confirms Standard
and Dashboard navigation return. A disposable hosted Windows runner may
temporarily use an enumerated supported mode selected against DPI, work area
and an estimated frame, restored on exit. The actual HWND verifies the fit
with its measured frame and DPI. If Standard cannot fit, the transition is
reported as unsupported. This does not test global Snap
shortcuts or desktop drag gestures.
The X11 smoke compares a Large client on a 1920 × 1080 display with its
fallback to Standard on a 1600 × 900 display. It checks that obsolete
dimensions are ignored and left unchanged, and the preferred size survives
restart and maximized, fullscreen and minimized exits.
These are isolated test environments, not proof for every desktop compositor
or physical mixed-DPI monitor configuration.

| Shortcut | Action |
| :--- | :--- |
| `1` through `6` | Dashboard, Photos, Albums, Issues, History, Settings outside editors, time fields, pickers and modal focus |
| `Alt+1` through `Alt+6` | Switch workspace without taking the number key away from text entry |
| `Ctrl+K` | Open or close Quick Launcher |
| `Ctrl+J` | Open or close Activity. Escape also closes it. |
| `Ctrl+R` | Refresh Studio |
| `Ctrl+S` | Save eligible album profile or current Settings edits |
| `↑` / `↓`, `Enter`, `Esc` | Navigate Quick Launcher results, run the selection or close |
| `Ctrl+F`, `←` / `→` or `Ctrl+←` / `Ctrl+→` | Focus the Photos album picker, or navigate the grid. Open a picker to type and filter its choices. |
| `←` / `→`, `Esc` | Inspect neighboring photos across pages or close the viewer |
| `↑` / `↓`, `Enter`, `←` / `→`, `Esc` | Select an Album Status row, open details, pan columns or close details |
| `F5` | Refresh Album Status or retry unavailable Photos picker choices |
| `F11` | Enter or exit fullscreen Photos browsing |
| `Shift+F10` | Request the focused text field's edit menu at the caret |
| `Page Up` / `Page Down` | Scroll focused review, lookup, feedback or notice content |

On macOS, use Command for Quick Launcher, Refresh and Save. Photos also
accepts the platform modifier for search and paging. Activity uses Control.
Studio draws key hints with outlined Kit keycaps, including action tooltips.
The launcher fits whole results above a shortcut bar. Select the Esc hint to
close it with the mouse. The bar also identifies the external Hán–Việt lookup
provider before you enter a query.

Unsaved album or settings edits prompt before a workspace change discards
them. A centered GPUI Kit modal dialog keeps the live workspace visible beneath
a dimmed backdrop that occludes pointer input, traps keyboard focus, blocks
background workspace shortcuts, suppresses background form inputs and pickers
against direct assistive edits while preserving draft text, selection and undo
history, and exposes the dialog as modal (`aria-modal`)
to assistive technology. **Keep editing** has visible initial focus. Escape or
clicking the backdrop keeps the draft and restores the previous input when
available. Tab moves only between the two dialog actions. Holding Enter
cannot carry a discard into the next confirmation. Discard, album review,
photo viewer navigation and launcher actions check Kit's active dialog ID so
a queued action cannot reach through a newer dialog.

Quick Launcher, Discard, album reviews, the photo viewer, Inspect sync plan,
Force stop and both sign-in flows use Kit's `FadeSlide` entrance and exit.
Dismissal releases modal input immediately. A closing viewer retains its last
image until the exit finishes, even if another photo opens in the meantime.

Quick Launcher hosts command search in a separate Kit dialog over the live workspace,
dismisses on Escape or a backdrop click, and routes to the selected workspace
or album; its sync actions use the same runtime as the visible controls. If you
Tab to the top-bar launcher button and press Enter, Escape returns focus to
that button. Press Enter to reopen it. Workspace and refresh shortcuts are
available after you close the launcher. Activity opens in a right-hand Kit
sheet over the live workspace and dismisses on Escape, Ctrl+J or a backdrop
click. If you open it from the toolbar, Escape or Ctrl+J returns focus to the
Activity button.

#### Active jobs

Studio shows progress and exposes the stop actions for running jobs. The
runtime owns graceful shutdown and rejects jobs blocked by other work.
Activity starts with running jobs and indicates when Studio is idle or locked.
The latest result stays with the job list. Separate panels show scheduled
runs and quick actions. The sheet scales with text size. It lists accepted
jobs from the Dashboard snapshot. The toolbar's **Activity** button shows a
dot for running jobs or Live Feed Watch and a warning icon when another
process owns the library lock. A healthy watch between checks (`Watching`)
shows a steady dot. Only active sync or maintenance jobs and a valid, enabled
watch in `Polling` or `Syncing` pulse. GPUI animates the halo in the scene at
up to 24 frames per second without rebuilding the workspace.
**Refresh status** and **Copy diagnostics** stay in the footer while the job
list scrolls. The report
includes job and connection states, version, platform and known counts.
It excludes raw errors, progress messages, paths, identifiers and names.
See [job lanes](operations.md#window-tray-and-job-lanes).

### Runtime and verification

- Keep keyboard focus and user edits when refreshing read-only state.
- Do not turn a scoped action into an all-albums action if the exact
  selection cannot be represented or verified. Keep review and apply
  actions distinct and make remote effects clear before dispatch.
- Move SQLite, credential and network work off the window thread. Ignore
  stale results when they no longer correspond to the selected record.
- Test behavior with a real control and synthetic data. A native launch
  smoke cannot show whether a click acted on the right item.

### Workspaces and modals

#### Dashboard

The four library totals share the summary region. **Uploaded total** is the
current library-wide uploaded count. **Failed photos** shows the count needing
attention, with filtered photos counted separately. Select a total with the
mouse or keyboard to open the corresponding Photos filter, Issues, or Albums.
Both the totals and **Photo status** rows are Kit buttons. Tab focuses a
button; Enter or Space activates it.
**Upload activity** and **Photo status** share the same top and bottom edges
when side by side. The upload plot grows with the window up to 460 pixels tall;
short windows use more compact cards and status rows. In narrow windows the
panels stack at their natural heights.
Use the equal-width range buttons in **Upload activity** to change the chart
range. A tinted background and heavier label mark the selection. Each
button's tooltip and accessible description give
the full range and the time per bar, using the same interval as the query.
**Uploaded in this range** sums the uploads in the visible time slots. Hover
over a bar to inspect its count. Assistive technology can read every plotted
slot without hover.
Refreshing an already loaded chart range keeps its previous counts and chart
visible. A small indicator beside the chart title marks the refresh; an
unchanged status poll does not show it. Switching to an uncached range keeps
the library totals and photo status visible while placeholders replace only
the chart and its range total.
**Photo status** shows the whole library across all chart ranges. Each row
shows a count and its percentage of **Total photos**. Each status has a
consistent categorical color in the ring, legend and tooltip, with separate
light and dark shades. Labels and counts never rely on color. The ring grows
into the space beside the total without crowding the rows. Hovering over a segment
highlights its row and shows the exact count and share. Hovering over a row
emphasizes its segment. Leaving the chart and legend clears the highlight,
including when the pointer leaves the window. Select a row to see those photos.
Scheduled watch, sync and cleanup times appear in **Activity** (`Ctrl+J`).
**Pending** estimates time from the recent processing rate. For a backlog
under one day it shows hours or minutes, with a minimum of one minute.
**Sync all albums** starts a full configured run regardless of the current
workspace or photo filters.
Studio keeps the last overview for each chart range in
`studio-dashboard-cache.json` in the app home. It stores aggregate counts, chart
buckets, and the database path and size, never individual run records or their
errors. Studio paints that placeholder at launch and replaces it when the fresh
query finishes. During sync or maintenance, Studio batches committed changes
into overview updates at most once every 15 seconds. An explicit refresh or a
return to idle shows pending changes without waiting for the timer.
On first run, Studio shows three setup steps. An initialized library without
albums or photos keeps these steps above compact totals and charts.
**Connect accounts** is complete when Google Photos is configured and Weibo
is configured or in Visitor mode.
**Check accounts** opens **Settings** → **Accounts**. **Open album library**
opens the local profiles without starting a job. Before uploading, use
**Albums** or the CLI to
[bind a destination](../cli-and-automation.md#bind-a-google-photos-destination)
and [inspect one album](../cli-and-automation.md#inspect-one-album).

#### Issues

Inspect failed photos grouped by error message in a bounded reading column.
Click the group heading or press Enter or Space on it to show photo details
beside the available actions. Review eligible retries before dispatch.
Read the result before widening the selection. Complete sync and maintenance run history lives in
**History**. **Retry…** queues one failed photo after confirmation. A stale
failure or an item with upload progress cannot be requeued here. Collapsing a
group immediately removes its actions from keyboard and pointer navigation,
even while the details are still sliding out.

#### History

The run history merges sync runs from the state database with finished Studio
jobs, newest first. Each card groups the job kind, outcome and known counts
with the summary, local start time and duration. Sync runs
keep their uploaded, filtered and error counts; Studio jobs show the counts
reported by the job. A missing count is unknown. Use the job filters
to narrow the list to one kind. Runs with a stored error have a **Show error
details** accordion. Click or press Enter or Space to expand it. Collapsing
it removes the diagnostic from both the view and the accessibility tree.
Translatable job summaries follow the current UI language.
The database retains the newest 500 Studio jobs, including previews and sync
jobs that fail before creating a sync record. Once a sync record exists, it
supplies the only history row for that run. An unfinished sync shows
**Running** only when its database `run_id` matches the active worker's
reported `run_id`. Until the worker has a run ID, older unfinished rows stay
**Unfinished** regardless of their local start times.

#### Photos

See [the Studio photo wall](studio-photo-wall.md) for browsing, keyboard
controls, selection and the viewer. The wall scrolls continuously. Arrow keys
move focus between neighboring tiles and reveal them without selecting them.
Enter opens the focused photo. Filter by album, account or status. **Clear
filters** keeps the sort order and photo selection. Refreshing the same query
keeps settled results visible while the new read completes.
The viewer fits ordinary photos and lets long ones scroll vertically at the
available width, separately from the details rail. It offers **Copy PID**,
**Copy Post ID** and **Copy Media key**. Left and Right step through the
filtered results. Escape returns focus to the original tile,
or to Photos if it is no longer loaded. **Set as cover** requests an update to
the saved Google Photos destination; choosing a candidate in **Albums → Cover**
only saves the choice.

**Archive**, **Trash**, **Unarchive** and **Restore** include eligible selected
items outside the current view. Archive and Trash affect the library item,
not just its album. If eligible items are offscreen, Studio shows their count
before submitting any action. Cancel is focused by default; Escape cancels.
Studio rechecks tracked owners and saved destinations before applying the
action; it cannot detect every change made outside the app. **Open trash** in
Activity opens the trashed entries for recovery.

#### Albums

Open **Albums** → **Library** to search profiles by title, Han name or Weibo
UID. Tab to the Kit roster and use Up/Down to highlight a saved profile; Enter
or a click selects it. Highlighting does not replace the active saved profile.
Switching with unsaved edits requires explicit confirmation. Changing the
filter or refreshing remaps the roster cursor by exact title, not row position.
The **All** and **Needs cover** filters narrow the album roster without
changing the profile. The roster scales with text size and marks the active
profile by tint and label weight, without a second checkmark. A segmented
bar next to the album name switches between **Cover** and **Profile**. Both tab bars use
Kit's keyboard focus ring without underlining labels on pointer clicks.
In **Profile**, the **Screening and favorites** accordion opens automatically
for saved custom settings. Click its heading or press Enter or Space to toggle
it without resetting the draft. **Save profile** and **Revert** stay visible
while the fields scroll. Name and UID lookups (`find-uid` and
`sino-vietnamese`) remain available from the CLI.

The removal, discard, binding and cover-apply reviews are Kit
modal dialogs with **Cancel** focused first. Tab and Shift+Tab stay inside the
review until it closes. Escape, Cancel and backdrop clicks make no changes and return focus to
the opener when it is available, otherwise to the Albums pane. The review
names the exact saved scope. Long details scroll inside the dialog without
moving its actions; workspace or stage changes invalidate the review.
Use the top bar to refresh the library. In **Cover**, click or activate any
candidate to save the selected cover in the library. This does not update
Google Photos. The grid fits square (1:1) center crops below the target,
destination and page controls. Studio ranks all eligible photos in the
selected album or year slot. It fits 12 to 18 candidates per full page to
maximize the area occupied by photos, with the same gap between rows and
columns. A short final page can use larger squares, up to the 300-pixel
thumbnail edge. The grid uses the space left in the selected window preset
after laying out the controls at the current text size.
If the minimum tile size cannot fit, the cover area scrolls vertically.
Hovering over a candidate does not add a text label. The selected cover uses
the same round corner checkmark as Photos. Progress and results share
the action bar, so they do not move the tiles. Standard desktop windows fit
each page of candidates on one screen. The Albums Kit pager shows page numbers
and collapses long ranges into menus. Compact windows show the page count and
arrows. [Photos](studio-photo-wall.md) instead uses a continuous wall with Back to top. Changing albums or year slots resets to page 1. An
off-page saved cover links to its page if the photo is still eligible.
Refresh keeps the loaded gallery (including an empty result), target and page visible until the focused
read finishes. Select one album or all albums, choose whether to force a
re-apply, and select **Apply…** to review the exact scope. Confirm **Apply to
Google Photos** to start the job. An open Apply review blocks background actions;
cancel it before selecting another cover or editing the scope. A scope or
force change from a refreshed state, or leaving Cover, invalidates an open
review. Select **Apply…** again to review the current choice. **Sync Album**
uses the saved selected album, not the current draft name. **Check Weibo
photos** reads up to one Weibo wall page per saved source. It compares the photo
IDs shown on those pages
with the local library, without queuing pending items, advancing discovery, or
opening Google Photos. Entries without a photo ID are reported separately. No
readable entries does not prove that a source has no photos, and the totals are
not an upload estimate. The check uses the usual Weibo session, including normal
session refresh. The CLI dry run still performs discovery and can save pending
items. **Profile** can verify and link an existing Google Photos ID to an
unbound primary slot after confirmation. Refresh keeps the destination field,
draft text and focus for the same unbound profile; Review destination becomes
available again when the local reads finish. Use the
[binding CLI](../cli-and-automation.md#bind-a-google-photos-destination)
for discovery, creation and replacement.

In **Album Status**, the columns expand with the window. Use the left and
right arrow keys to scroll when the columns no longer fit. Select a row and
press Enter to inspect its saved destination. Escape closes the details.
Refreshing the selected album keeps its last saved destination visible until
the new read completes.

#### Settings

[SettingsPane](../../crates/w2g-studio-settings/src/lib.rs)
shares one Kit `SettingsState` across the [settings view](../../crates/w2g-studio-settings/src/view.rs).
The four global library pages keep [independent drafts](../../crates/w2g-studio-settings/src/library.rs);
saving a page passes only its [configuration group](../../crates/w2g-desktop/src/config_service/library.rs)
to the settings service.
Each `SettingPage` groups related controls in a `SettingGroup`. Short numeric
fields stay compact, while related library fields share a row when space allows
and wrap as the window narrows or text size increases. Draft actions stay
below the scrolling form on **General** (Windows), **Sync & schedules**
and the four library pages. The sidebar extends beside the
draft and appearance preview actions so its last page remains reachable
in a compact window. A search with no matching page hides its draft commands
without discarding edits. Items in one draft share English, Vietnamese and unaccented
[search terms](../../crates/w2g-studio-settings/src/search.rs) so a
search for **dong bo** or **cleanup mode** keeps the schedule, its warnings
and its actions together. Kit filters the sidebar, shows one matching page
and resets the list when the query changes. Escape in the search box clears
the query and keeps the current page selected.

**Accounts** checks status without fetching account data from either service.
Windows uses the OS keyring for editing credentials, offering **Sign in with
QR…**
([`weibo_qr.rs`](../../crates/w2g-studio-settings/src/weibo_qr.rs)) to
establish an isolated personal Weibo session and **Connect Google Photos…**
([`google_auth.rs`](../../crates/w2g-studio-settings/src/google_auth.rs))
for an unofficial Embedded Setup compatibility flow (not a registered Google
OAuth grant) that exchanges an `oauth_token` cookie into mobile `GP_AUTH_DATA`,
verifies live access, blocks active jobs/locks and cross-account or unproven
post-Clear replacements across the shared Windows keyring namespace (permitting
only fresh setup on an untouched keyring + clean library or proven same-account
refresh), and completes the OS keyring write without dismissing mid-save while
keeping manual `GP_AUTH_DATA` entry as a compatibility path. Linux
shows [read-only mounted credentials](../linux.md#set-up-linux-sync). **Sync
& schedules** offers recurring jobs. **General** contains startup and window
preferences on Windows; on Linux it is informational. **Sync & schedules**,
**Photo rules · Defaults**, **Photo rules · Duplicates**, **Cleanup** and
**System · Performance** are editable on both platforms. The sidebar uses one
list. Defaults and Duplicates share the **Photo rules** prefix; Performance
and Files & diagnostics share **System**.
Cleanup remains separate. Each page has its own draft, Save and Revert
controls, and scoped Ctrl/Cmd+S. **Edit schedule** and **Edit cleanup rules**
link the two cleanup pages. Studio merges Watch and Sync changes with the
current file under the configuration lock. Each switch and the Watch interval
are independent; the Sync frequency, times and start form one clock. If another
writer chose different values for the same group, Studio keeps the draft and
asks you to review it. The tray toggles only the saved Watch switch.
Saving a mode also updates the shared archive permission. A successful local
save on either page updates just that shared state in the other draft without
accepting unrelated external edits.
**System · Files & diagnostics** shows the local database path, the read-only
configuration file path (quit Studio before editing it), and the same sanitized
diagnostics report as Activity.

**Appearance & language** holds both visual preferences and the searchable
**Language** picker, marking unsaved previews together. Ctrl/Cmd+S
saves only the displayed page. Empty results and **Accounts** never submit a
draft. Credential fields stay masked and require explicit per-service actions.
Kit's native `Notification` presents one readable receipt at the top right
below the toolbar. A small pending count indicates additional receipts; urgent
results take priority and other receipts appear after dismissal or expiry.
The card sits just below the toolbar. In Photos and Albums it also clears
the controls for the current view, such as filters or the cover picker's
page buttons. The workspace clips Kit's slide so the toast cannot catch
clicks on those controls. Long messages scroll above Photos' selection bar
and Back to top button without moving either control. Focus the message
and use Page Up and Page Down to read it with the keyboard.

Successful action receipts disappear after five seconds unless hovered or
focused. Warnings and errors stay until dismissed. Results belong to the
workspace where the action took place; a sync result can appear anywhere.
Dialogs and sheets hide background receipts. Within a sheet or the photo
viewer, copy feedback stays beside the control that was used. Form errors,
ongoing work, cached-data warnings and retry controls stay next to the data
they describe. Saving a cover pick is local; starting its update does not
confirm that Google Photos changed.

If no command or saved album matches, Quick Launcher also searches Settings
pages. Enter **cleanup mode** and select **Settings · Sync & schedules** to
clear the Settings query and open that page without changing other drafts.

#### Appearance and language

[Preferences](../../crates/w2g-studio-core/src/preferences.rs)
live in the app home as `studio-preferences.json`. Normal exit flushes the
latest applied choice even if a previous write is still running. In
Settings, **Color scheme** selects System, Light or Dark. **Light theme** and
**Dark theme** independently choose GPUI Kit's unmodified **Default** theme or
a bundled GPUI Kit palette for each mode; both pickers stay visible and searchable so
changing Color scheme never shifts layout or overrides the other mode's pick.
In **Color scheme**, type an initial or use Home and End to move the highlight.
Enter applies the preview; Tab moves on without committing a highlighted choice.
Theme and font searches highlight matching text.
**Default font** searches the system and bundled font families without
downloading anything. If a chosen family is unavailable, Studio uses the system
font without discarding your choice. Album Status count cells use tabular
digits in the active font when native shaping confirms equal advances;
otherwise they try bundled Space Mono or GPUI Kit's monospace family.
Textual cells inherit the active font. **Window size** previews the selected
preset independently of text size; cancelling restores the prior preference.
Select **Apply appearance and language** (or press Ctrl/Cmd+S on **Appearance
& accessibility**) to save all pending previews, or **Cancel preview** to
restore the last saved values.
Resetting appearance defaults does not reset the selected language.

All six workspaces and both Albums tabs share a directional slide and a
brief expanding, fading accent beneath the heading (180 ms by default).
Navigation changes the destination and focus immediately; the content and
its hit targets travel together without changing scroll positions or selection.
Refresh does not restart the transition. Spring indicators follow the active
row in the main and Settings sidebars. Issue details can reverse direction
mid-reveal. Kit owns tab indicators, switches, sheets and loading feedback.

Hovering a workspace row or an enabled action button plays one short gesture
on its icon. For example, Settings turns one gear tooth, Refresh turns once,
and navigation arrows move in their direction. Only the SVG moves: the label,
focus ring and pointer target stay put. Holding the pointer still does not
repeat the gesture. Disabled buttons and status indicators do not start one.

Entrances are bounded to the visible page: at most 20 photo or cover tiles,
16 list rows, 12 launcher results and eight Activity sections stagger in.
Decoded thumbnails fade in without another fetch. Selection actions use a
fixed slot beside the pager, and picking a cover briefly highlights its tile.
Dashboard cards arrive in sequence; Kit raises the upload bars and sweeps the
photo status ring. Changing the range replays only the bars, not the cards
or panels.
Animation frames never request a new database page or CDN image.

Changing the visible mode or palette applies the new theme immediately.
A non-interactive layer of the previous rail and canvas colors fades away
within the same 180 ms interval. It does not appear at startup or for changes
to language, font or size alone.

**Reduce motion**, whether enabled in Studio or by the operating system,
settles transitions immediately, including those in flight. Live indicators
remain static. Studio motion schedules no extra frames or background wakes
when reduced or once idle. The preference remains a boolean in version 7.

```json
{
  "version": 7,
  "color_scheme": "dark",
  "light_theme": "aurora-light",
  "dark_theme": "solarized-dark",
  "language": "system",
  "font": "system",
  "size": 16,
  "window_size": "large",
  "reduce_motion": false
}
```

Choose `dark`, `light` or `system` for `color_scheme`, `default` or a bundled
light theme ID for `light_theme`, `default` or a bundled dark theme ID for
`dark_theme`, `en`, `vi` or `system` for language, and 14, 16 or 18 for size.
For `font`, use `system`, `sans` (IBM Plex Sans), `serif` (Crimson Pro), or
a named family object (`{"family": "..."}`). Saved `serif` selections now use
Crimson Pro. An explicitly named font still works if installed; otherwise
Studio renders with System without clearing the preference. Only the selected value is saved,
never the installed font list. All bundled themes work offline and each picker
only offers themes that match its mode. `window_size` accepts `standard`,
`large` (the default), or `extra_large`; the previous `compact` value reads
as Standard. Studio accepts version 7 preferences. Unreadable or unsupported
preferences fall back to defaults without rewriting the file on startup.

Studio uses [`rust-i18n`](../../crates/w2g-studio-core/src/lib.rs) following GPUI
Kit's i18n architecture (`rust_i18n::i18n!("locales", fallback = "en")`,
`rust_i18n::extend!(gpui_component)` before `gpui_component::init(cx)`, and
`gpui_component::set_locale` on language changes). Use English interface strings
as Studio keys in per-locale catalogs such as the
[Vietnamese catalog](../../crates/w2g-studio-core/locales/vi.yml), and place GPUI
Component overrides under the `gpui_component` namespace in
[`locales/ui.yml`](../../crates/w2g-studio-core/locales/ui.yml). For named
parameters, use a stable `app.*` key with English and translated values in
that same file. Pass the key and values to `rust_i18n::t!`; the catalog's
`%{name}` placeholders can be reordered without changing the arguments. Keep
existing `{}` slots in source order. Use whole singular/plural phrases or
count-neutral labels, not sentence fragments.
Workers should return data; resolve app-owned wording in the window's current
language, and leave album names, IDs, and provider error details untouched.

To add a language, place `<id>.yml` beside `vi.yml`, add templates and overrides
to `locales/ui.yml`, and append one row to
[`bundled_languages!`](../../crates/w2g-studio-core/src/locale.rs)
with its primary language ID and native display name. That row supplies the
Settings choice, persisted ID, system-language match, and locale lookup. Run
`python -B .github/scripts/dev-check.py studio --all`
and check wrapping and focus in the native app. Missing entries fall back to
English. Service responses and technical error details can retain their original
language.

### Offline Studio demo

Run these commands from the checkout on a
[supported Studio platform](../../README.md#get-started). The default scenario is
`normal`. The first build may need to download Rust dependencies.

```sh
cargo xtask demo
cargo xtask demo edge --size 960x560
cargo xtask demo errors --size 1280x720
cargo xtask demo --check
```

| Scenario | Albums | Photos | What to check |
| :--- | ---: | ---: | :--- |
| `empty` | 0 | 0 | First launch, empty lists and missing credentials |
| `normal` | 20 | 500 | Charts, mixed statuses, multi-account albums, year shards, covers and schedules |
| `large` | 100 | 2,000,000 | Large counts, scrolling, pagination and filters at 1600×900 |
| `errors` | 8 | 400 | Expired sessions, missing previews, failed runs and retries for the same photo ID across accounts |
| `edge` | 12 | 900 | Long and short titles, accents and mixed scripts |

Each run creates a temporary SQLite library and settings folder. Photos and
previews show locally generated stage portraits. Album names are fictional
artists; posts include rehearsals, premieres and press sessions. The demo simulates connection
and watch status. It skips the OS keyring, tray, IPC server and background
schedules. Online actions and changes to credentials or schedules are blocked.
Try a local edit or retry, then close the window to discard changes.

Use `--check` to validate counts and run the dashboard and failure queries
without opening a window. The large scenario builds real rows and indexes,
so allow several GB of free temporary disk space. Tests can pass a fixed UTC
time to the [generator](../../crates/w2g-db/src/demo.rs) to reproduce dates.
The launcher anchors activity to the current time to populate recent charts.

If you already have a separate CLI home seeded with the normal demo, these
read-only examples find **Aster Vale** and list the artist’s 19 uploaded photos.
Use the [CLI setup](../cli-and-automation.md#run-the-examples) and point
`$fixture` at that synthetic home, not your personal library:

```powershell
& $w2g --home "$fixture" album list --filter "Aster" --json
& $w2g --home "$fixture" photo list --album "Aster Vale" --status uploaded --toon
```

#### Measure large-library reads

Run `cargo run --locked -p weibo2gphotos --example studio-query-bench -- --large`
for backend timings on a new, disposable two-million-photo demo. Omit `--large`
for a quick 500-photo run. To reuse the same distribution when comparing
revisions, pass the printed timestamp to `--anchor` in both runs. Recent chart
buckets still use the current clock; compare the revisions close together.

Fixture creation is reported separately. The first access uses a fresh
application cache, not necessarily a cold OS file cache. A subsequent identical
access measures the application cache; neither number includes frame rendering,
thumbnail decoding, or time to paint a native window. Compare the same build
profile, viewport for separate native tests, hardware, and fixture size.

### Fonts, textures, and background workers

Use the [offline Studio demo](#offline-studio-demo) to
exercise the native workspaces with temporary data. Its local image provider
feeds the same cover, grid and Loupe loaders as a regular session.

Studio defaults to the system font. Settings pins System first, followed by
bundled and installed families together in case-insensitive alphabetical order.
The six bundled families work offline: Be Vietnam Pro, Crimson Pro, IBM Plex
Sans, Lexend, Lora and Space Mono. Studio reads
installed families once per session; restart after installing a font.
Each theme picker pins Default first, then lists mode-appropriate palettes
by name. Options include Aurora Light; Ayu, Catppuccin, Everforest, Flexoki,
Mellifluous and Solarized; and Tokyo Moon, Night and Storm (dark). See the [asset notices](../../THIRD_PARTY_NOTICES.md).
Workspaces run
blocking queries, thumbnail fetches and cover work on the background
executor. Photos runs up to four thumbnail workers and retains at most 128
entries and 128 MiB of decoded gallery pixels. It normally preloads the next
row. Under memory pressure it keeps the nearest tiles, drops evicted textures
and refills the viewport plus a half-screen buffer as it moves. Larger device
columns upgrade cached tiles; outdated smaller results cannot replace them.
Photo Loupe caches up to eight decoded stills (64 MiB total) in RAM, not on disk. After
the current preview loads, it requests up to two photos in the direction of
travel and one in the opposite direction, one at a time. It can reuse the
next page's first row. If a page turn fails or its requested row no longer
exists, the current photo and coherent gallery stay open; navigation can
retry without discarding the previous preview. A failed gallery refresh also
retains its displayed batch and exposes Retry while the viewer stays open;
subsequent navigation resolves offsets from the actual displayed batch size.
The gallery and speculative requests have a 2 MiB download limit. Only the
selected still may use 8 MiB. Within a query, Loupe remembers up to eight
oversized prefetches by account, photo ID, extension and requested Loupe size. Rebuilding the
neighbor queue skips these photos until selected, without evicting decoded
previews. Other failures during promotion, including throttling, are
reported without a retry. A single preview can use the entire cache budget
(up to 16,384 pixels per edge and 16,777,216 BGRA pixels). Older entries are
evicted first. The visible photo remains open even if evicted from the cache.
Navigating replaces queued work; the details reader permits one
blocking lookup and one latest pending request. A retained gallery refresh
re-reads the open photo's local record and eligible cover slot without
replacing its image unless the extension or requested size changes. Displayed
detail errors remain semantic for localization;
a failed refresh keeps the former snapshot clearly marked and disables cover
picks. Only one local cover selection and job handoff can be pending, even
when the user changes photos. Closing the viewer stops further preview
requests. Failed previews are not cached. The details rail shows the stored
archive filename (not a verified remote filename), dimensions, readable file
size and times above the Weibo post. Expanding **Technical details** scrolls
the rail to the disclosure. The diagnostics and exact byte count keep their
full height above the copy actions, even after a long post.
The wider rail on a large window does not crop the preview image. The
[shared loader](../../crates/w2g-studio-core/src/thumbnails.rs)
uses the [Sina CDN sizes](../reference/sina-cdn.md#where-the-sizes-are-set).

### Window, tray, and loopback IPC safety

Windows supports the system tray and login launcher. A Close that hides
the window to the tray leaves edits in place. On Windows or Linux, a window
Close that would exit Studio asks before discarding unsaved Album or Settings
edits. **Keep editing** is focused by default; **Discard changes and close**
exits without saving the draft. Authenticated quit and OS shutdown keep their
existing behavior.
See [lifecycle and IPC](operations.md#desktop-studio-lifecycle-and-ipc-control)
for local session controls and lock behavior.

**Where it lives.** The
[workspace shell](../../crates/w2g-studio/src/root.rs) owns
[navigation](../../crates/w2g-studio/src/root/navigation.rs),
[keyboard shortcuts](../../crates/w2g-studio/src/root/chrome.rs) and
[unsaved edit confirmation](../../crates/w2g-studio/src/root/close_review.rs).
The
[native window host](../../crates/w2g-studio/src/shell/window.rs)
owns GPUI startup and shutdown. The
[desktop runtime](../../crates/w2g-desktop/src/runtime.rs) owns
shared operations and the authenticated IPC backend.


### Experimental Wayland fractional typography and dirty Close

The [native Wayland snapshot lane](../../.github/workflows/native-wayland-experimental.yml)
also launches the offline typography example in two separate private Sway
compositors. Physical 1280×800 at 125% and 1536×960 at 150% must both expose
a logical 1024×640 output and the fractional-scale and viewporter protocols.
The driver requires the same owned, mapped native xdg-shell view to report
its actual GPUI scale and compact viewport after a render at those values.
The native shaper checks the installed proportional Cabin font, aligned
numeric fallback, and Vietnamese/Han glyphs with distinct Han fallback.
The fixture exits only after the compositor closes its verified view; no
production CLI, credential store, library or screenshot is used. This is
a capability and native shaping check, not presented-pixel proof.

A separate production Studio trial runs the existing disposable Settings
dirty-Close keyboard/clipboard journey in English and Vietnamese at both
fractional scales. It requires the actual compositor mode and scale, the
original focused compact native client, and window-local AT-SPI device bounds
for the unique dialog host, content group and both actions. Inside the
540-logical-pixel surface, the 506-logical-pixel content group must measure
632.5 or 759 device pixels respectively (within one pixel of rounding).
Both actions must fit inside it without overlap, and the popup must be centered. Keep editing must preserve
the draft and field focus, and explicit Discard must close without changing
the fixture. This is actual accessibility geometry and focus evidence,
not a direct scale getter from the production child, screenshot/presented
pixels, visible focus-ring proof or Windows display scaling.

### Hosted Windows desktop capability

The [Windows desktop preflight](../../.github/workflows/windows-desktop-preflight.yml)
runs on the same `windows-2025-vs2026` hosted runner label as Studio CI, as part
of automatic main and full release snapshots. It can also be dispatched
manually for diagnostics. The probe refuses
to run outside a GitHub-hosted Windows VM. It checks an active input desktop,
creates a small synthetic window, verifies ownership and foreground focus
before one unmodified F13 pair, and confirms the marked key events reach that
window. It captures only the synthetic client into memory and checks its two
colors; no screen capture or image artifact is retained. The job fails if any
capability is unavailable, and does not try to force an interactive session.

The probe logs the owned window's actual DPI under per-monitor-v2 awareness.
A result of 96 DPI is not a 125% or 150% scaling check. This is a runner
capability check, not native Studio layout, keyboard workflow, tray or
active-job shutdown evidence. The separate guard tests use stand-ins and
send no input.

On the same guarded VM, the native demo reuses the minimized Studio smoke's
locally installed Framework UI Automation client and MTA preflight before
building and launching the real Studio GPUI
window with the disposable Normal fixture at a requested logical 960×560
size. It independently checks the input session and exact foreground owner,
reads only matching UI Automation controls and focus under that window with a
bounded numeric/name-index protocol (no raw provider output). It first sends
Alt+2 to open Photos, Tabs twice to the Quick Launcher button, opens it with
Enter, and verifies that Escape restores focus to that button before Alt+3
must open the Albums pane. Then it opens the scoped Aster Vale profile
removal review. Cancel must receive focus, both Escape and Enter on Cancel
must restore focus to the opener, and the synthetic configuration and logical
library contents must stay unchanged throughout. If a keyboard sequence is
partially injected, only missing releases of its pressed keys are attempted
after rechecking desktop and window ownership; the check still fails without
retrying the command. A targeted native Close must exit cleanly and remove the
demo home. This keyboard journey captures no images.

The same job runs a fresh offline demo to edit one synthetic timer, request
native Close and check the centered discard dialog and initial **Keep editing**
focus under the owned window. The named content group, not the full-client Kit
dialog host, supplies the popup geometry; the two actions must belong to
that group. It attempts one bounded client-only PrintWindow
capture with composed content requested, with no desktop capture or fallback.
Escape must restore the timer draft and focus; explicit Discard must close
without saving. Only after the journey succeeds is
the fixed synthetic candidate image retained for three days. Inspect its actual
pixels separately: successful accessibility and geometry checks alone do not
prove visible styling. Blank or unavailable capture fails the snapshot check.

Generate README images locally using the [offline Studio demo](../../CONTRIBUTING.md#offline-studio-demo)
with `normal --size 1600x900 --readme-theme light` (or `dark`). Inspect the
actual window pixels before replacing an image. GitHub runs only the native
acceptance journeys described here.

The job logs the actual window DPI and client size. These checks test offline
Studio workspaces, not the production shell, tray Open/Quit or active jobs; a
96 DPI run does not cover increased-DPI layout.

The [Windows active VACUUM driver](../../.github/scripts/smoke-windows-active-vacuum-close.py)
uses a separate disposable fixture, an in-memory credential store and a real
local SQLite VACUUM. With its writer still blocked, it sends one native Close
to the original foreground Studio window and requires the same job to enter
Stopping after the window closes. Only after releasing the writer may the
process finish, having checked the run lock, history, fixture contents and
database integrity. The driver retains up to 4,096 raw output bytes from the
synthetic fixture. Failure reports include the exit status and at most another
4,096 bytes of rendered, escaped ASCII tail including prefixes and line
endings. Incomplete capture emits no partial fixture text, and successful checks
emit no child output. This check needs neither keyboard input nor credentials;
it does not exercise the production tray, a network job or display scaling.

### Synthetic first-use and recovery checks

The offline acceptance tests use a fresh temporary database, synthetic source
IDs and generated JPEGs. No account or existing library is needed.

- The Studio [workspace tests](../../crates/w2g-studio/tests/ui/root.rs)
  exercise the first-run connection and album-library links without starting a
  job or creating a library. The [album preview tests](../../crates/w2g-desktop/src/runtime/album_preview.rs)
  inventory a saved profile's first page without staging photos, reading another
  source, or creating a sync record.
- The [album workspace tests](../../crates/w2g-studio/tests/ui/albums.rs)
  open New, save a local profile, and cancel or confirm the first binding.
  Confirm uses the production collection verifier and guarded local write with
  scripted collection reads and an empty in-memory credential store. Edited
  reviews, invalid IDs, refused or malformed reads and a peer-owned destination
  cannot change the saved binding. The accepted exact read saves only the chosen
  profile, clears the input and shows its localized receipt. They also check
  the exact source and destination in **Check Weibo photos** with a distinct peer, using the
  production read-only inventory with a scripted first-page source. They then
  seed known post-sync photo rows in that same temporary library and window
  (the separate core test below exercises actual sync orchestration). A hidden
  alias blocks Archive and Trash without sending a request or changing the library.
  The test holds one dispatched Archive before the mock request to verify
  pending focus and retained selection without a mutation. Activity retains
  focus when that action settles. A subsequent held Unarchive is followed by
  navigation to the Loupe before the next Photos frame; the Loupe owns focus
  from its first frame and after settlement. Actual Studio Archive, Unarchive,
  Trash and Activity's Open Trash route verify exactly one shared item per
  accepted batch, preservation of the unrelated peer and both a failed
  Restore and an accepted retry with localized receipts. Ctrl+J still opens
  Activity after the selection controls disappear, including after a compact
  Vietnamese Restore. The mock provider and offline artwork never access real
  accounts or photos.
- The [keyboard first-sync integration tests](../../crates/w2g-studio/tests/ui/keyboard_sync.rs)
  use Alt+3, Tab, Enter, typed input and Ctrl+S (in a separate journey)
  to create a new profile, verify its binding, check its Weibo source,
  and start its scoped Sync Album. The first pending frame after Enter on
  Save or Sync Album and Ctrl+S from a profile field retains mounted pane
  focus when the initiating control becomes disabled. Ctrl+S from roster
  search or a stage tab retains that control's focus through the save.
  A held disposable run lock rejects dispatch without provider calls or run
  rows.
  Releasing the lock allows the real Studio job runner and shared sync
  orchestration to process one generated JPEG through strictly scripted
  provider ports. Ctrl+J opens Activity while the real worker is pending;
  a shell-equivalent status notification refreshes the same mounted Activity
  after settlement without stealing focus. The selected profile gets exactly
  one real SQLite upload row, the runtime receipt carries its exact scope,
  and SQLite history records one completed aggregate run. The other saved
  profile and its account state stay unchanged. The GPUI tests simulate
  keyboard input in a headless window; they do not validate native desktop
  input or a live Weibo or Google Photos account.
- The [native first-sync host](../../crates/w2g-studio/tests/ui/keyboard_sync/native.rs)
  is available only in the debug Studio test binary. The
  [desktop journey](../../.github/scripts/first_sync_journey.py) types the
  profile, cancels and confirms the exact binding, checks its saved Weibo source and
  starts Sync Album with native keys. The worker stays pending until the
  driver reads its scope in Activity; the same dialog must then show the
  completed receipt. This uses X11/AT-SPI on a private X server or Windows
  input/UI Automation on a fresh hosted runner, with synthetic providers
  and a temporary SQLite database. A passing portable GPUI test does not
  substitute for either platform result.
- The [first-sync recovery test](../../crates/w2g-sync/tests/it/first_sync_recovery.rs)
  saves two profiles, verifies and binds only the chosen destination with a
  mock provider, and runs a one-page sync through the production runner. It then
  checks that local validation alone sends no request, archives and unarchives
  one uploaded item, trashes it without affecting its unselected peer,
  and checks both a failed restore request and an accepted retry. The peer's
  library state and the other unbound profile remain unchanged. An accepted
  restore batch is not independent confirmation from Google Photos.
- The existing [photo workspace tests](../../crates/w2g-studio/tests/ui/photos.rs)
  check selection geometry, page scope, and the restore receipt.

Run the portable service regression and, on a Studio-capable test build, the
Studio tests:

```sh
cargo test --locked -p w2g-sync --test it first_sync_recovery::
python -B .github/scripts/dev-check.py studio --all
```

These are synthetic acceptance checks, not live provider verification.

### Paired native performance measurements

For optional paired diagnostics, dispatch **Distribution snapshot** on `main`
with `studio_perf_base` set to the complete SHA of an ancestor to compare.
Ordinary PRs and automatic main/tag checks do not run this benchmark. The
Linux job builds both revisions on one runner, outside the measured
intervals, and uploads aggregate timings and process RSS in
`studio-native-performance`. No production launcher, keyring or online
provider participates.

The driver seeds each revision’s private deterministic fixture in a separate
process. Both launch intervals begin with a new demo process.
A cold observation advises the OS to evict **only the disposable SQLite file**
before launching Studio. It is not a cold machine or GPU. A warm observation
starts a fresh process on that revision's same synthetic library, preserving
its on-disk Dashboard placeholder. Time to map the X11 window and time to
observe the Dashboard count through AT-SPI are separate measurements; neither
proves a fresh aggregate query finished. Range, scoped photo navigation and
repeat workspace timings use real keyboard input and the resulting accessible
content. Polling and AT-SPI traversal are part of the observed latency. RSS is
sampled in KiB and includes allocator and software-renderer memory, not just
retained image bytes. For selected large-library routes, thumbnail completion
means every expected accessible photo cell has left its loading state.
Decoded and unavailable thumbnail counts are reported separately.
A 50 ms foreground timer records its sample count, maximum lateness and number
of callbacks at least 50 ms late. It does not request frames: this is an
event-loop service-delay proxy including OS scheduling, not frame time or a
CPU profiler. Compare these timings separately from isolated SQL
plans and GPUI's offscreen test renderer.
