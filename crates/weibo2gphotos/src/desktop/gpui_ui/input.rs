//! Single-line Studio field. Native text services use UTF-16; the draft stays in UTF-8.
use crate::desktop::gpui_ui::locale::tr;
use std::ops::Range;

use crate::desktop::gpui_ui::theme::{Tone, paint_scope, tone};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Global, GlobalElementId,
    InspectorElementId, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    Point, ShapedLine, SharedString, Style, TextRun, UTF16Selection, Window, actions, div, fill,
    point, prelude::*, px, relative, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

actions!(
    studio_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        ExtendLeft,
        ExtendRight,
        Home,
        End,
        SelectAll,
        Copy,
        Cut,
        Paste,
    ]
);

struct KeysInstalled;
impl Global for KeysInstalled {}

fn install_keys(cx: &mut App) {
    if cx.has_global::<KeysInstalled>() {
        return;
    }
    cx.set_global(KeysInstalled);
    let context = Some("StudioInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", ExtendLeft, context),
        KeyBinding::new("shift-right", ExtendRight, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("ctrl-a", SelectAll, context),
        KeyBinding::new("ctrl-c", Copy, context),
        KeyBinding::new("ctrl-x", Cut, context),
        KeyBinding::new("ctrl-v", Paste, context),
    ]);
}

/// Signals a user edit. Credentials are never included in events.
pub(crate) struct InputChanged;

pub(crate) struct Input {
    text: String,
    placeholder: &'static str,
    label: &'static str,
    secret: bool,
    revealed: bool,
    preserve_multiline_paste: bool,
    disabled: bool,
    focus: FocusHandle,
    // Anchor and cursor preserve selection direction.
    anchor: usize,
    cursor: usize,
    marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Bounds<Pixels>, Pixels)>,
    selecting: bool,
}

impl EventEmitter<InputChanged> for Input {}

impl Input {
    pub(crate) fn new(
        text: &str,
        placeholder: &'static str,
        secret: bool,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        install_keys(cx);
        Self {
            text: text.to_owned(),
            placeholder,
            label: placeholder,
            secret,
            revealed: false,
            preserve_multiline_paste: false,
            disabled: false,
            focus: cx.focus_handle().tab_stop(true),
            anchor: text.len(),
            cursor: text.len(),
            marked: None,
            layout: None,
            selecting: false,
        }
    }

    pub(super) fn with_label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }

    /// Keep newline and tab separators when pasting structured multi-row credentials
    /// (such as a browser `DevTools` Cookies table) while painting a single-line control.
    pub(super) const fn with_multiline_paste(mut self) -> Self {
        self.preserve_multiline_paste = true;
        self
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) const fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// Not a user edit: does not emit `InputChanged`.
    pub(crate) fn set_text(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        if self.text != text {
            self.text.clear();
            self.text.push_str(text);
            self.cursor = self.text.len();
            self.anchor = self.cursor;
            self.marked = None;
            self.layout = None;
            cx.notify();
        }
    }

    pub(crate) fn set_revealed(&mut self, revealed: bool, cx: &mut Context<'_, Self>) {
        self.revealed = self.secret && revealed;
        self.layout = None;
        cx.notify();
    }

    pub(crate) fn set_disabled(&mut self, disabled: bool, cx: &mut Context<'_, Self>) {
        self.disabled = disabled;
        self.marked = None;
        self.selecting = false;
        cx.notify();
    }

    fn masked(&self) -> bool {
        self.secret && !self.revealed
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    fn place(&mut self, cursor: usize, extend: bool, window: &Window, cx: &mut Context<'_, Self>) {
        if self.disabled {
            return;
        }
        self.cursor = self.text.floor_char_boundary(cursor.min(self.text.len()));
        if !extend {
            self.anchor = self.cursor;
        }
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn step(&self, right: bool) -> usize {
        let mut boundaries = self.text.grapheme_indices(true).map(|(i, _)| i);
        if right {
            boundaries
                .find(|&i| i > self.cursor)
                .unwrap_or(self.text.len())
        } else {
            boundaries
                .rev()
                .find(|&i| i < self.cursor)
                .unwrap_or_default()
        }
    }

    fn arrow(&mut self, right: bool, extend: bool, window: &Window, cx: &mut Context<'_, Self>) {
        let sel = self.selection();
        let to = if extend || sel.is_empty() {
            self.step(right)
        } else if right {
            sel.end
        } else {
            sel.start
        };
        self.place(to, extend, window, cx);
    }

    fn erase(&mut self, right: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.disabled {
            return;
        }
        if self.selection().is_empty() {
            self.anchor = self.step(right);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn copy(&self, cx: &mut Context<'_, Self>) {
        let selection = self.selection();
        if !self.secret
            && !self.disabled
            && !selection.is_empty()
            && let Some(text) = self.text.get(selection)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    fn edit_range(&self, native: Option<Range<usize>>) -> Range<usize> {
        native
            .map(|r| range_from_utf16(self.text(), r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn replace(&mut self, range: Range<usize>, inserted: &str) -> Range<usize> {
        // Multiline clipboard data must never grow a one-line field. Fields that accept
        // structured multi-row pastes (such as browser DevTools cookie tables) keep LF
        // delimiters in the draft while painting a single line.
        let normalized = if self.preserve_multiline_paste {
            inserted.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            inserted.replace(['\r', '\n'], " ")
        };
        let end = range.start + normalized.len();
        let start = range.start;
        self.text.replace_range(range, &normalized);
        self.anchor = end;
        self.cursor = end;
        self.marked = None;
        start..end
    }

    fn changed(&self, window: &Window, cx: &mut Context<'_, Self>) {
        window.notify_text_input_changed(&self.focus);
        cx.emit(InputChanged);
        cx.notify();
    }

    fn logical_from_paint(&self, paint: usize) -> usize {
        if self.masked() {
            self.text
                .char_indices()
                .nth(paint / '•'.len_utf8())
                .map_or(self.text.len(), |(i, _)| i)
        } else {
            paint.min(self.text.len())
        }
    }

    fn paint_from_logical(&self, logical: usize) -> usize {
        if self.masked() {
            self.text
                .get(..logical)
                .map_or(0, |prefix| prefix.chars().count())
                * '•'.len_utf8()
        } else {
            logical
        }
    }

    fn at_point(&self, point: Point<Pixels>) -> usize {
        if self.text.is_empty() {
            return 0;
        }
        self.layout
            .as_ref()
            .map_or(self.cursor, |(line, bounds, x)| {
                self.logical_from_paint(line.closest_index_for_x(point.x - bounds.left() + *x))
            })
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus, cx);
        self.place(self.at_point(e.position), e.modifiers.shift, window, cx);
        self.selecting = true;
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.selecting {
            self.place(self.at_point(e.position), true, window, cx);
        }
    }
}

fn byte_at_utf16(text: &str, offset: usize) -> usize {
    let mut seen = 0;
    for (byte, ch) in text.char_indices() {
        if seen >= offset {
            return byte;
        }
        seen += ch.len_utf16();
    }
    text.len()
}

fn range_from_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    let start = byte_at_utf16(text, range.start);
    start..byte_at_utf16(text, range.end).max(start)
}

fn range_to_utf16(text: &str, bytes: Range<usize>) -> Range<usize> {
    let count = |end| {
        text.get(..end)
            .map_or(0, |prefix| prefix.encode_utf16().count())
    };
    count(bytes.start)..count(bytes.end)
}

impl Focusable for Input {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for Input {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<String> {
        let bytes = range_from_utf16(self.text(), range);
        let actual = range_to_utf16(self.text(), bytes.clone());
        let text = if self.secret {
            // Even Reveal is a visual-only action; native text services don't get secrets.
            "•".repeat(actual.len())
        } else {
            self.text.get(bytes)?.to_owned()
        };
        *adjusted_range = Some(actual);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<UTF16Selection> {
        (ignore_disabled_input || !self.disabled).then(|| UTF16Selection {
            range: range_to_utf16(self.text(), self.selection()),
            reversed: self.cursor < self.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.disabled {
            let range = range_from_utf16(self.text(), range);
            self.anchor = range.start;
            self.place(range.end, true, window, cx);
        }
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|r| range_to_utf16(self.text(), r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.marked = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.disabled {
            self.replace(self.edit_range(range), text);
            self.changed(window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.disabled {
            let bytes = self.replace(self.edit_range(range), new_text);
            if let Some(selection) = new_selected_range
                && let Some(inserted) = self.text.get(bytes.clone())
            {
                let next = range_from_utf16(inserted, selection);
                self.anchor = bytes.start + next.start;
                self.cursor = bytes.start + next.end;
            }
            self.marked = (!bytes.is_empty()).then_some(bytes);
            self.changed(window, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, bounds, scroll) = self.layout.as_ref()?;
        let bytes = range_from_utf16(self.text(), range_utf16);
        let x = |index| bounds.left() - *scroll + line.x_for_index(self.paint_from_logical(index));
        Some(Bounds::from_corners(
            point(x(bytes.start), bounds.top()),
            point(x(bytes.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<usize> {
        self.layout.as_ref()?.1.localize(&point)?;
        self.text
            .get(..self.at_point(point))
            .map(|text| text.encode_utf16().count())
    }
}

struct InputLine(Entity<Input>);

struct LineLayout {
    line: ShapedLine,
    scroll: Pixels,
}

impl Element for InputLine {
    type RequestLayoutState = ();
    type PrepaintState = Option<LineLayout>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            size: size(relative(1.).into(), window.line_height().into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let _palette = paint_scope(cx);
        let input = self.0.read(cx);
        let style = window.text_style();
        let (display, color) = if input.text.is_empty() {
            (
                SharedString::from(tr(input.placeholder)),
                tone(Tone::Muted).into(),
            )
        } else if input.masked() {
            ("•".repeat(input.text.chars().count()).into(), style.color)
        } else if input.preserve_multiline_paste {
            (input.text.replace(['\n', '\t'], " ").into(), style.color)
        } else {
            (input.text.clone().into(), style.color)
        };
        let runs = [TextRun {
            len: display.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let line = window.text_system().shape_line(
            display,
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let cursor = line.x_for_index(input.paint_from_logical(input.cursor));
        let previous = input
            .layout
            .as_ref()
            .map_or(px(0.), |(_, _, scroll)| *scroll);
        let scroll = (cursor - bounds.size.width + px(2.))
            .max(previous.min(cursor))
            .max(px(0.))
            .min((line.width - bounds.size.width + px(2.)).max(px(0.)));
        Some(LineLayout { line, scroll })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(LineLayout { line, scroll }) = prepaint.take() else {
            return;
        };
        let input = self.0.read(cx);
        let focus = input.focus.clone();
        if !input.disabled {
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        }
        let left = bounds.left() - scroll;
        let x = |logical| left + line.x_for_index(input.paint_from_logical(logical));
        let selection = input.selection();
        if focus.is_focused(window) && !input.disabled {
            let (selection_left, width) = if selection.is_empty() {
                (x(input.cursor), px(1.))
            } else {
                (
                    x(selection.start).min(x(selection.end)),
                    (x(selection.end) - x(selection.start)).abs(),
                )
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(selection_left, bounds.top()),
                    size(width, bounds.size.height),
                ),
                if selection.is_empty() {
                    rgba(0x2563_ebff)
                } else {
                    rgba(0x2563_eb44)
                },
            ));
        }
        if !input.masked()
            && let Some(marked) = input.marked.clone()
        {
            let start = x(marked.start);
            let end = x(marked.end);
            window.paint_quad(fill(
                Bounds::new(
                    point(start.min(end), bounds.bottom() - px(2.)),
                    size((end - start).abs(), px(1.)),
                ),
                rgba(0x2563_ebff),
            ));
        }
        let _ = line.paint(
            point(left, bounds.top()),
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
        self.0
            .update(cx, |input, _| input.layout = Some((line, bounds, scroll)));
    }
}

impl Render for Input {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let field = div()
            .id("field")
            .role(if self.secret {
                gpui::Role::PasswordInput
            } else {
                gpui::Role::TextInput
            })
            .aria_label(tr(self.label))
            .when(!self.secret, |d| d.aria_value(self.text.clone()))
            .min_w_0()
            .w_full()
            .overflow_hidden()
            .border_1()
            .border_color(tone(Tone::Border))
            .rounded_md()
            .text_sm()
            .line_height(px(22.))
            .bg(tone(Tone::Surface))
            .text_color(tone(Tone::Text))
            .px_2()
            .py_1()
            .child(InputLine(cx.entity()));
        if self.disabled {
            return field.opacity(0.6);
        }
        field
            .key_context("StudioInput")
            .track_focus(&self.focus)
            .focus(|d| d.border_color(tone(Tone::Accent)))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_action(cx.listener(|this, _: &Backspace, w, cx| this.erase(false, w, cx)))
            .on_action(cx.listener(|this, _: &Delete, w, cx| this.erase(true, w, cx)))
            .on_action(cx.listener(|this, _: &Left, w, cx| this.arrow(false, false, w, cx)))
            .on_action(cx.listener(|this, _: &Right, w, cx| this.arrow(true, false, w, cx)))
            .on_action(cx.listener(|this, _: &ExtendLeft, w, cx| this.arrow(false, true, w, cx)))
            .on_action(cx.listener(|this, _: &ExtendRight, w, cx| this.arrow(true, true, w, cx)))
            .on_action(cx.listener(|this, _: &Home, w, cx| this.place(0, false, w, cx)))
            .on_action(
                cx.listener(|this, _: &End, w, cx| this.place(this.text.len(), false, w, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectAll, w, cx| {
                this.anchor = 0;
                this.place(this.text.len(), true, w, cx);
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Cut, w, cx| {
                if !this.secret && !this.selection().is_empty() {
                    this.copy(cx);
                    this.replace_text_in_range(None, "", w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, w, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.replace_text_in_range(None, &text, w, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_utf16_offsets_respect_vietnamese_han_and_supplementary_character() {
        let text = "Ảnh 活🎞!";
        assert_eq!(text.get(range_from_utf16(text, 4..7)), Some("活🎞"));
        assert_eq!(text.get(range_from_utf16(text, 3..5)), Some(" 活"));
        assert_eq!(range_to_utf16(text, 6..13), 4..7);
        assert_eq!(range_from_utf16(text, 1_000..1_001), text.len()..text.len());
    }
    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    async fn platform_input_and_clipboard_respect_secret_fields(cx: &mut gpui::TestAppContext) {
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |_, cx| {
                    cx.new(|cx| Input::new("", "Synthetic credential", true, cx))
                })
            })
            .await;
        let Ok(window) = window else {
            panic!("test window could not open");
        };
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let Ok(input) = window.root(&mut cx) else {
            panic!("test input could not open");
        };
        cx.update(|window, cx| {
            input.read(cx).focus_handle(cx).focus(window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("synthetic clipboard".to_owned()));
        });
        cx.simulate_input("Ả活🎞");
        assert_eq!(
            input.read_with(&cx, |input, _| input.text().to_owned()),
            "Ả活🎞"
        );
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_revealed(true, cx);
                let mut adjusted = None;
                let visible = input.text_for_range(0..4, &mut adjusted, window, cx);
                assert_eq!(visible.as_deref(), Some("••••"));
                assert_eq!(adjusted, Some(0..4));
            });
        });
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("synthetic clipboard")
            );
        });
        cx.simulate_keystrokes("right backspace");
        assert_eq!(
            input.read_with(&cx, |input, _| input.text().to_owned()),
            "Ả活"
        );
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    async fn multiline_paste_preserves_devtools_rows_for_secret_cookie_field(
        cx: &mut gpui::TestAppContext,
    ) {
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |_, cx| {
                    cx.new(|cx| Input::new("", "Synthetic cookie", true, cx).with_multiline_paste())
                })
            })
            .await;
        let Ok(window) = window else {
            panic!("test window could not open");
        };
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let Ok(input) = window.root(&mut cx) else {
            panic!("test input could not open");
        };
        let tsv = "SUB\t_2A25Row1\t.weibo.com\t/\r\nSCF\tRow2Scf\t.sina.com.cn\t/";
        cx.update(|window, cx| {
            input.read(cx).focus_handle(cx).focus(window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string(tsv.to_owned()));
        });
        cx.simulate_keystrokes("ctrl-v");
        assert_eq!(
            input.read_with(&cx, |input, _| input.text().to_owned()),
            "SUB\t_2A25Row1\t.weibo.com\t/\nSCF\tRow2Scf\t.sina.com.cn\t/"
        );
    }
}
