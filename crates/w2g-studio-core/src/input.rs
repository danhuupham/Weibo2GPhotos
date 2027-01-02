//! Shared Studio layout metrics, formatting helpers, and modal-safe input widgets.

use gpui::{App, Decorations, Entity, Pixels, Size, Window, div, prelude::*, px, size};
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, Sizable as _, StyleSized as _, WindowExt, h_flex,
    input::{Input as KitInput, InputContentType, InputState},
};

use crate::locale::tr;

/// Short numeric entry or local HH:mm; the label can use more space independently.
pub const SHORT_FIELD: gpui::Rems = gpui::rems(6.);
/// A small finite choice, including its dropdown arrow and translated value.
pub const SHORT_CHOICE: gpui::Rems = gpui::rems(12.);

/// Fixed width of the Studio navigation rail in wide viewports.
pub const STUDIO_RAIL_WIDTH: f32 = 196.;

/// The brand and workspace share a single title-bar baseline at every text size.
pub const STUDIO_HEADER_HEIGHT_REM: f32 = 3.;

/// Viewport width threshold below which Studio switches to compact navigation.
pub const COMPACT_RAIL_BREAKPOINT: f32 = 1100.;

/// Format a non-negative `i64` counter with comma grouping.
#[must_use]
pub fn number(value: i64) -> String {
    w2g_desktop::formatting::format_u64(u64::try_from(value).unwrap_or_default())
}

/// Synchronize a `KitInput`'s placeholder with the currently active locale.
pub fn sync_input_placeholder(
    state: &Entity<InputState>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let label = tr(placeholder);
    if state.read(cx).presentation().placeholder().as_ref() != label {
        state.update(cx, |input, cx| input.set_placeholder(label, window, cx));
    }
}

/// Return whether a GPUI Kit modal dialog or sheet currently covers `window`.
pub fn modal_open(window: &mut Window, cx: &mut App) -> bool {
    window.root::<Root>().flatten().is_some()
        && (window.has_active_dialog(cx) || window.has_active_sheet(cx))
}

/// Non-interactive visual mirror of a GPUI Kit `Input` used while a modal
/// Dialog or Sheet covers the workspace.
///
/// Unlike `Input::disabled(true)` or `Input::readonly(true)`, omitting the live
/// `KitInput` keeps `InputState` untouched — preserving text, caret/selection,
/// scroll offset, and undo/redo history — while registering zero accessibility
/// nodes, `SetValue` handlers, or focus handles behind the modal.
pub fn inert_text_mirror(
    text: &str,
    placeholder: &str,
    masked: bool,
    disabled: bool,
    size: gpui_component::Size,
    prefix: Option<IconName>,
    cx: &App,
) -> gpui::Div {
    // Match Kit Input's prefix gap; the rest of its sizing is public via StyleSized.
    let gap = match size {
        gpui_component::Size::Small => px(4.),
        gpui_component::Size::Large => px(8.),
        _ => px(6.),
    };
    let display = if text.is_empty() {
        (placeholder.to_owned(), cx.theme().muted_foreground)
    } else if masked {
        ("•".repeat(text.chars().count()), cx.theme().foreground)
    } else {
        (text.to_owned(), cx.theme().foreground)
    };
    h_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .line_height(gpui::rems(1.25))
        .input_size(size)
        .input_text_size(size)
        .gap(gap)
        .bg(cx.theme().input_background())
        .when(disabled, |this| this.opacity(0.5))
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().input)
        .children(prefix.map(|icon| {
            Icon::new(icon)
                .small()
                .text_color(cx.theme().muted_foreground)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(display.1)
                .child(display.0),
        )
}

/// Build an inert visual mirror directly from an `InputState`.
pub fn inert_input_mirror(
    state: &Entity<InputState>,
    placeholder: &'static str,
    disabled: bool,
    size: gpui_component::Size,
    cx: &App,
) -> gpui::Div {
    let input = state.read(cx);
    let value = input.value();
    let masked = input.presentation().is_masked();
    inert_text_mirror(
        value.as_ref(),
        tr(placeholder),
        masked,
        disabled,
        size,
        None,
        cx,
    )
}

/// A localized, single-line Studio field backed by Kit. Search and optional text
/// can opt into clearing; required values and structured editors do not.
pub struct StudioInput<'a> {
    state: &'a Entity<InputState>,
    label: &'static str,
    placeholder: &'static str,
    clearable: bool,
    disabled: bool,
}

impl<'a> StudioInput<'a> {
    #[must_use]
    pub const fn new(state: &'a Entity<InputState>, label: &'static str) -> Self {
        Self {
            state,
            label,
            placeholder: label,
            clearable: false,
            disabled: false,
        }
    }

    #[must_use]
    pub const fn placeholder(mut self, placeholder: &'static str) -> Self {
        self.placeholder = placeholder;
        self
    }

    #[must_use]
    pub const fn clearable(mut self, clearable: bool) -> Self {
        self.clearable = clearable;
        self
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn render(self, window: &mut Window, cx: &mut App) -> gpui::AnyElement {
        if modal_open(window, cx) {
            return inert_input_mirror(
                self.state,
                self.placeholder,
                self.disabled,
                gpui_component::Size::Medium,
                cx,
            )
            .into_any_element();
        }
        sync_input_placeholder(self.state, self.placeholder, window, cx);
        KitInput::new(self.state)
            .aria_label(tr(self.label))
            .disabled(self.disabled)
            .cleanable(self.clearable)
            .into_any_element()
    }
}

/// Secret credential input built on GPUI Kit's `InputContentType::Password`.
///
/// The underlying `InputState` stays masked unconditionally so native text
/// services (`EntityInputHandler::text_for_range`) never receive plaintext
/// secrets. Copy, Cut, context-menu copy items, and AccessKit value exposure
/// are blocked alongside native redaction.
pub fn secret_input(
    state: &Entity<InputState>,
    label: &'static str,
    placeholder: &'static str,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    sync_input_placeholder(state, placeholder, window, cx);
    if !state.read(cx).presentation().is_masked() {
        state.update(cx, |input, cx| input.set_masked(true, window, cx));
    }
    let menu_state = state.clone();
    div()
        .w_full()
        .min_w_0()
        .capture_action(|_: &gpui_component::input::Copy, _, cx| cx.stop_propagation())
        .capture_action(|_: &gpui_component::input::Cut, _, cx| cx.stop_propagation())
        .child(
            KitInput::new(state)
                .content_type(InputContentType::Password)
                .aria_label(tr(label))
                .disabled(disabled)
                .context_menu(move |menu, _, cx| {
                    let capabilities = menu_state
                        .read(cx)
                        .context_menu_capabilities()
                        .disabled(disabled)
                        .masked(true);
                    gpui_component::input::default_context_menu(menu, capabilities)
                }),
        )
}

/// Return the inner client content viewport excluding client-side decorations and borders.
#[must_use]
pub fn content_viewport(window: &Window) -> Size<Pixels> {
    let viewport = window.viewport_size();
    let Decorations::Client { tiling } = window.window_decorations() else {
        return viewport;
    };
    let shadow = gpui_component::window_paddings(window);
    // Kit Root adds a 1px border on each untiled edge inside its public shadow paddings.
    let border = |tiled: bool| if tiled { px(0.) } else { px(1.) };
    size(
        viewport.width - shadow.left - shadow.right - border(tiling.left) - border(tiling.right),
        viewport.height - shadow.top - shadow.bottom - border(tiling.top) - border(tiling.bottom),
    )
}
