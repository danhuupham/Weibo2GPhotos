# Browse photos and review a selection in Studio

[Documentation](../README.md) · [Studio shortcuts and other workspaces](desktop-studio-ui.md#shell-layout-and-shortcuts)

This guide supersedes earlier descriptions of a Photos pager, **Select page**,
and cleanup limited to the current page. The Albums cover pager is unchanged.

## Browse the photo wall

Photos uses a continuous wall instead of pages. Up to five columns share the available width;
each photo’s stored dimensions determine its height before its thumbnail
arrives. Missing dimensions produce a square. Extreme aspect ratios are
bounded so the selection control remains reachable. Long portraits and normal
landscapes fit without cropping. Ultra-wide photos (wider than 2:1) use centered
gallery crops; open a photo in the Loupe to see the full frame. Studio requests
a sharper preview rendition and falls back to a smaller thumbnail when needed.
Browsing does not run face detection or update stored face metadata. Hover or keyboard-focus a
tile for its caption; **Highest score** also shows the score on the image.

Scroll the gallery or press Page Up/Down to move by a viewport. Use **Back to
top** (↑ in the footer) after scrolling, or press Home outside an input, to
return to the first matching photo without changing filters or selection. Left/Right
moves by a batch when not editing an input. Click or activate a tile to
inspect it; inside the preview, the arrows move one photo at a time, and
Escape closes it. Gallery tiles and prefetched previews stay still.
An opened GIF loops while selected unless reduced motion is on. If the original
is unavailable or exceeds the preview limits (12 MiB input, 180 frames, or
48 MiB of retained pixels), Studio keeps showing the still preview. **Albums → Cover** has a separate pager for ranked cover
candidates. Photos has no page-number field or **Select page** command.

Studio loads neighboring batches as needed rather than reading the entire
query or retaining all its images. Editing filters starts a new feed. The
footer reports the total for the query, independently of which tiles are
currently visible. A slow query, retry or thumbnail decode does not add
other photos to a selection.

## Know exactly what cleanup affects

Use the circle on a photo or Ctrl/Cmd-click to toggle it. Extend a range
with Shift-click or Shift+Space from the keyboard. If the earlier anchor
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
named palettes keep their own colors. The active workspace uses a rounded
navigation pill instead of a rail stripe. The existing six Alt+number routes
and compact icon navigation still work.

- **Dashboard:** one band of four metrics, followed by upload and status charts.
  Pending counts all photos queued in the local database, including retries.
  During a job, Studio batches database changes for 15 seconds rather than
  rescanning on every progress event. Refresh reads changes immediately.
- **Photos:** a masonry wall with contextual captions and a persistent footer.
- **Albums:** cover imagery stays prominent; its ranked picker is distinct from Photos.
- **Issues** and **History:** rows use separators instead of individual card frames.
- **Settings:** headings and whitespace group related controls.

Development and review use the disposable [offline Studio demo](../../CONTRIBUTING.md#offline-studio-demo); no personal library is needed.
