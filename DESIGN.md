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

Use the Kit font and text scale. Distinguish workspace titles, section
headings, and supporting details without inventing one-off sizes. Check
Vietnamese and Han text. If a name must truncate, keep the full name available
without requiring a mouse.

## Layout

Keep the workspace rail and top controls stable. Give the main content room to
resize; put secondary controls in a labeled overflow menu only when it helps
the layout. Let each work area own its scrolling. Avoid horizontal scrolling
when the content already fits, including when a vertical scrollbar appears.

## Components

Start with stock GPUI Kit controls and keep their focus and enabled states.
See the [Studio shell](crates/weibo2gphotos/src/desktop/gpui_ui/mod.rs),
[Issues](crates/weibo2gphotos/src/desktop/gpui_ui/issues.rs), and
[Album Status table](crates/weibo2gphotos/src/desktop/gpui_ui/album_status/table.rs)
for examples. Keep custom controls only when Kit can’t preserve the required
behavior. Show one clearly emphasized action per decision area.

## Do's and Don'ts

- Keep the Photos grid square for browsing and show the full frame in Loupe.
  The grid crop is display-only and never changes the source file.
- Keep the existing review, confirmation, and cancel behavior for library
  changes. Show what will change and never silently widen an action’s scope.
- Give essential actions visible labels and keyboard access. Don’t leave the
  only control or explanation in a hover state.
- Verify changed screens in the native app at 960×560 and 1440×900 in Light
  and Dark. Use populated and empty synthetic data, check loading and errors,
  and run the actual keyboard and pointer paths, including focus return.
  Report the tested platform and any limitations. For accessibility testing,
  see [GPUI Kit’s accessibility guide](https://gpui-kit.com/docs/accessibility/).
