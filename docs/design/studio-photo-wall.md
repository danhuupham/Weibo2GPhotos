# Browse photos and review a selection in Studio

[Documentation](../README.md) · [Studio shortcuts and other workspaces](desktop-studio-ui.md#shell-layout-and-shortcuts)

This guide supersedes earlier descriptions of a Photos pager, **Select page**,
and cleanup limited to the current page. The Albums cover pager is unchanged.

## Browse the photo wall

Photos uses a continuous wall instead of pages. Up to five columns share the
available width. Stored dimensions determine each tile’s initial height.
All formats and filters share the 3:10–2:1 aspect limits. Without valid stored
dimensions, a square placeholder adopts the decoded thumbnail’s aspect once;
the retained column adjusts in place and the viewport anchor stays visible.
The learned aspect survives raster eviction while that row is retained and
requires no database write. The gallery requests `mw690`. For long photos,
Studio keeps the top at a 3:10 width-to-height ratio before downscaling for
the display (for example, the first 2300 rows at 690 px wide). The gallery
centers any remaining crop to fill the tile. It uses `orj360` only if the
`mw690` rendition is missing or unusable. Enlarging the window or increasing
the display scale upgrades undersized tiles without changing the photo query
when the batch size stays the same.

The Loupe requests a separate, uncropped preview. When recorded dimensions
agree with the JPEG photo ID in the same orientation, it starts with the
smallest proportional rendition that can cover the native width within the
decoder limits (690 or 1024 px wide). It checks that the response preserves
image detail. Other photos retain the `mw1024` (long photos) or `mw2000`
(ordinary photos) route and
can fall back to [`mw690`](../reference/sina-cdn.md#sizes-requested-by-the-app),
never `orj360` or the original still image.
If no full preview loads, the viewer labels any cached thumbnail it displays
instead.

**Fullscreen** (F11) uses the platform window's real fullscreen mode, with
Photos filters, selection and gallery controls still available. The Studio rail,
header and status bar are hidden. On the same display width, freed rail space
makes the existing columns wider instead of adding narrower ones. The viewport
anchor adapts to the larger display; the normal window returns on exit or when
leaving Photos. Escape keeps dialog, drag and selection priority before
exiting when idle. If the platform delays a fullscreen change, Studio sends
only one toggle at a time and restores the normal chrome while exiting.
If the platform does not confirm an exit, Studio offers an explicit Quit
control once jobs and unsaved edits are settled; it never retries a toggle
or quits automatically.

Browsing does not run face detection or update stored face metadata. Hover or
keyboard-focus a tile to reveal a single-line caption and its lower-right
selection circle. A selected photo keeps its circle visible. Sort by time
taken (newest or oldest) or latest upload. The viewer shows a photo’s score
in its technical details.

Scroll the gallery or press Page Up/Down to move by a viewport. Use **Back to
top** (↑ at the lower right) after scrolling, or press Home outside an input,
to return to the first matching photo without changing filters or selection.
Use the four arrow keys to focus a nearby photo without changing selection.
Up/Down stay in the same column; Left/Right follow the current tile’s center
into the adjacent column. The wall scrolls to reveal the target. At a column
boundary, it scrolls just enough to move the opposite batch out of view,
finishing the scroll as new tiles arrive if necessary. Focus stays on the
current tile while loading. If the read fails, **Retry loading** requests the
same neighboring batch without moving focus back to the wall.
Click a tile when nothing is selected, or press Enter on a focused tile to inspect it.

In the Loupe, Left/Right move one photo at a time and Escape closes the viewer.
The viewer grows with the window up to a 1200-logical-pixel width and 85% of
the available height, including in fullscreen Photos. Ordinary photos fit
the available space. A preview taller than twice its width opens at the top,
centered and at most 640 logical pixels wide, without enlarging its decoded
width in device pixels. A thumbnail can use the recorded width temporarily
while the preview loads. The full preview fades in, or replaces the thumbnail
immediately with reduced motion. The viewer produces an antialiased
display-sized still from the cached preview in the background; resizing or
changing display scale uses those cached source pixels without another
network request. If the image overflows, scroll over
the image or use Up/Down, Page Up/Down or Home/End. The information panel
scrolls independently. Gallery tiles and prefetched previews do not play GIFs.
An opened GIF loops while selected unless reduced motion is on. For missing or
over-budget originals Studio tries the proportional `mw1024` and `mw690`
renditions, accepting actual animations only. Longer animations retain all
their frames and delays, reducing raster dimensions as needed to stay within
48 MiB of retained pixels. A metadata-only frame count rejects an oversized
sequence before compositing; the entire candidate ladder shares 192 MiB of
decoded-canvas work and the [CDN body limits](../reference/sina-cdn.md#sizes-requested-by-the-app).
Animations remain limited to 180 frames. If none loads an animation, Studio
labels the remaining still preview. Transparent GIF frames and gallery posters
are downscaled using alpha-aware interpolation to avoid dark borders.
**Albums → Cover** has a separate pager for ranked cover candidates. Photos
has no page-number field or **Select page** command.

Studio loads neighboring batches as needed rather than reading the entire
query or retaining all its images. Editing filters starts a new feed. The
filter bar reports the total for the query, independently of which tiles are
currently visible. A slow query, retry or thumbnail decode does not add
other photos to a selection.

## Know exactly what cleanup affects

Use the circle on a photo or Ctrl/Cmd-click to toggle it. Normal clicks
also toggle photos while a selection exists. Drag a rectangle to replace the
selection within the visible gallery, leaving offscreen selections intact.
Hold Ctrl/Cmd to toggle the intersected photos, or Shift to add them.
Escape cancels a drag without applying it. Extend a range with Shift-click
or Shift+Space from the keyboard. If the earlier anchor
is no longer loaded, the target starts a new range; Studio does not guess
which unloaded photos you meant. Switching filters or scrolling can hide
a selected photo without removing it from the selection.

**Archive**, **Trash**, **Unarchive** and **Restore** act on eligible selected
photos, **including offscreen selections**. Archive and Trash affect the
library item, not just the album you happen to be browsing. When an eligible
item is offscreen, the dialog shows how many selected items would be affected
and how many are outside the current view. Cancel has initial focus. Escape
dismisses the dialog without submitting an action.

Confirmation is specific to that selection and query. Studio rechecks the
local identities, statuses, known owners and saved destinations before sending
an action. Changed or ambiguous targets cannot be silently substituted.
The application can verify its own tracking database, not independently
discover every album or change on the remote service.

## Shared workspace design

The default light and dark palettes use blue for primary actions and focus;
named palettes keep their own colors. The active workspace uses a
highlight with the theme’s standard corner radius instead of a rail stripe. The existing six Alt+number routes
and compact icon navigation still work.

- **Dashboard:** one band of four metrics, followed by upload and status charts.
  Pending counts all photos queued in the local database, including retries.
  During a job, Studio batches database changes for 15 seconds rather than
  rescanning on every progress event. Refresh reads changes immediately.
- **Photos:** a masonry wall with contextual captions, a result count in the filter
  bar, and actions that appear when you select photos.
- **Albums:** cover imagery stays prominent; its ranked picker is distinct from Photos.
- **Issues** and **History:** rows use separators instead of individual card frames.
- **Settings:** headings and whitespace group related controls.

Development and review use the disposable [offline Studio demo](../../CONTRIBUTING.md#offline-studio-demo); no personal library is needed.
