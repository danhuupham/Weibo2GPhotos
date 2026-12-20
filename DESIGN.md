# Studio design

## Overview

Studio is the desktop app for browsing a Weibo archive, managing album
profiles, and syncing to Google Photos. Make the current task, its scope, and
the next action easy to find.

This guide uses the section structure of [Google Labs’ DESIGN.md format](https://github.com/google-labs-code/design.md/blob/main/docs/spec.md)
without duplicating design tokens in YAML. Use the
[GPUI Kit design guide](https://gpui-kit.com/docs/design-guides/) for component
conventions and the [Studio behavior guide](docs/design/desktop-studio-ui.md)
for workflows, shortcuts, and safety rules.

## Colors

Use GPUI Kit theme roles for backgrounds, text, borders, selection, and focus.
Use [Studio’s theme bridge](crates/weibo2gphotos/src/desktop/gpui_ui/theme.rs)
for appearance and existing product-specific roles. Don’t copy theme values
into individual views or this document. Verify Light and Dark; System follows
the operating system.

Use text with color for status and chart series. Check ordinary text, including
tooltip and error text, against a [4.5:1 contrast target](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html).
Show keyboard focus even on a selected control.

## Typography

Use the selected Studio font for navigation, headings, charts and counts.
Default to the system font. Check compact and comfortable layouts at all
three text sizes and leave confirmation actions reachable in both languages.
Use the Kit text scale and weight to distinguish titles from supporting text.
Check Vietnamese diacritics, Han characters and grouped seven-digit counts
at the display scale used for the native window. When a name is truncated,
keep the full name available from the keyboard.

## Layout

Keep the workspace rail and top controls stable. Give the main content room to
resize; put secondary controls in a labeled overflow menu only when it helps
the layout. Let each work area own its scrolling. Avoid horizontal scrolling
when the content already fits, including when a vertical scrollbar appears.

Keep profile actions visible as the form scrolls. Reset scroll position when
switching between album tasks. Separate destructive actions from Save and
Revert. Use a checkbox for an independent setting such as **Force re-apply**.
Show bulk actions in Photos when a selection exists, including off-page picks.

Let Album Status columns share the available width and retain their minimum
widths in small windows. Keep numeric cells aligned with their headings. Load
into a short table skeleton when no rows are available; keep the current roster
visible during refresh and keep the destination controls still during local reads.
Size the Photos grid to complete rows that fit standard desktop windows without
vertical scrolling; let compact windows scroll results with the collapsed filter bar.
Fill each square cover tile with its image so clicking or activating the tile
picks it locally without a caption below, fitting each page of the cover sheet
on screen at standard desktop sizes and keeping any off-page or unranked saved
cover visible. In Sync history, keep the outcome, time and counts
together so users can compare consecutive runs, and scroll Sync history locally
inside its panel in wide windows. Let long details wrap or expand.

## Components

Start with stock GPUI Kit controls and keep their focus and enabled states.
See the [Studio shell](crates/weibo2gphotos/src/desktop/gpui_ui/mod.rs),
[Issues](crates/weibo2gphotos/src/desktop/gpui_ui/issues.rs), and
[Album Status table](crates/weibo2gphotos/src/desktop/gpui_ui/album_status/table.rs)
for examples. Keep custom controls only when Kit can’t preserve the required
behavior. Show one clearly emphasized action per decision area.

## Do's and Don'ts

- Keep the Photos grid square for browsing and show the full frame in Loupe.
  Keep the Loupe frame still while details or previews load or fail. Use loading
  skeletons without visible loading text and keep an available thumbnail in place
  until the full preview arrives. The grid crop never changes the source file.
- Keep the existing review, confirmation, and cancel behavior for library
  changes. Show what will change and never silently widen an action’s scope.
- Give essential actions visible labels and keyboard access. Don’t leave the
  only control or explanation in a hover state.
- Verify changed screens in the native app at 960×560 and 1440×900 in Light
  and Dark. Check the default 1600×900 window with all three schedules and
  large library counts. Use populated and empty synthetic data, check loading and errors,
  and run the actual keyboard and pointer paths, including focus return.
  Report the tested platform and any limitations. For accessibility testing,
  see [GPUI Kit’s accessibility guide](https://gpui-kit.com/docs/accessibility/).
