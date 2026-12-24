//! Developer-only probe of the actual platform text shaper, not GPUI's test double.
use std::{
    cell::RefCell,
    error::Error,
    io::{self, Write},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, AppContext as _, Bounds, Context, Font, LineLayout, Pixels, QuitMode, Render, TextRun,
    Window, WindowBounds, div, font, px, size,
};

use super::{
    StudioRoot,
    preferences::{Style, Typeface},
    theme::{
        FontRole, Tone, native_data_faces, numeric_font_in, paint_scope, role_font_in, tone, update,
    },
};
use crate::desktop::shell::window::window_options;
use gpui::prelude::*;

const SAMPLE: &str = "Tiếng Việt 漢字";
const TEXT_SIZE: Pixels = px(18. * 0.875);

struct Probe;

impl Render for Probe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .size_full()
            .bg(tone(Tone::Canvas))
            .text_color(tone(Tone::Text))
            .text_sm()
            .child(role_font_in(div(), FontRole::Data, cx).child(SAMPLE))
            .child(numeric_font_in(div(), cx).child("111111"))
            .child(numeric_font_in(div(), cx).child("888888"))
    }
}

fn shape(window: &Window, face: &Font, value: &str) -> Arc<LineLayout> {
    window.text_system().layout_line(
        value,
        TEXT_SIZE,
        &[TextRun {
            len: value.len(),
            font: face.clone(),
            color: gpui::rgb(0).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    )
}

fn has_glyph_at(line: &LineLayout, index: usize) -> bool {
    line.runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .any(|glyph| glyph.index == index && glyph.id.0 != 0)
}

fn digit_spread(window: &Window, face: &Font) -> Result<f32, String> {
    let mut min = f32::INFINITY;
    let mut max = 0_f32;
    for digit in '0'..='9' {
        let line = shape(window, face, &digit.to_string().repeat(6));
        if line
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .any(|glyph| glyph.id.0 == 0)
            || !(0..6).all(|index| has_glyph_at(&line, index))
            || line.width <= px(0.)
        {
            return Err("Digits failed to shape".into());
        }
        let width = f32::from(line.width);
        min = min.min(width);
        max = max.max(width);
    }
    Ok(max - min)
}

fn check(window: &Window, cx: &App, family: &str) -> Result<(), String> {
    let (selected, numeric) = native_data_faces(cx);
    if selected.as_str() != family {
        return Err("Requested fixture font is not installed".into());
    }
    let plain = font(selected.clone());
    let before = digit_spread(window, &plain)?;
    let after = digit_spread(window, &numeric)?;
    if before <= 0.1 || numeric.family == selected {
        return Err("Use a proportional fixture font without working tabular digits".into());
    }
    if after > 0.1 {
        return Err(format!(
            "Numeric cells still have a {after:.2}px width difference"
        ));
    }
    let line = shape(window, &plain, SAMPLE);
    let original = cx.text_system().resolve_font(&plain);
    if line.runs.is_empty()
        || line
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .any(|glyph| glyph.id.0 == 0)
        || SAMPLE
            .char_indices()
            .filter(|(_, ch)| matches!(ch, 'ế' | 'ệ'))
            .any(|(index, _)| !has_glyph_at(&line, index))
        || SAMPLE
            .char_indices()
            .filter(|(_, ch)| matches!(ch, '漢' | '字'))
            .any(|(index, _)| {
                !line.runs.iter().any(|run| {
                    run.font_id != original && run.glyphs.iter().any(|glyph| glyph.index == index)
                })
            })
    {
        return Err(
            "Fixture text did not shape with a distinct Han fallback and non-missing glyphs".into(),
        );
    }
    writeln!(
        io::stdout(),
        "Native text shaping passed: six-digit spread {before:.2}px → {after:.2}px; Vietnamese/Han glyphs present with Han fallback."
    ).map_err(|err| err.to_string())
}

pub(crate) fn run(family: String) -> Result<(), Box<dyn Error>> {
    let result = Rc::new(RefCell::new(None));
    let completion = Rc::clone(&result);
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            StudioRoot::init_kit(cx);
            let mut options = window_options(cx, false);
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(600.), px(300.)),
                cx,
            )));
            let checked = Rc::clone(&completion);
            let opening = cx.open_window(options, move |window, cx| {
                let selection =
                    serde_json::from_value::<Typeface>(serde_json::json!({"family": &family}));
                let prepared = selection.map_err(|err| err.to_string()).map(|face| {
                    let mut style = Style::default();
                    style.size = 18;
                    style.font = Typeface::Sans;
                    style.set_font_override(FontRole::Data, Some(face));
                    update(cx, style, window.appearance());
                    window.set_rem_size(px(18.));
                });
                window.on_next_frame(move |window, cx| {
                    *checked.borrow_mut() =
                        Some(prepared.and_then(|()| check(window, cx, &family)));
                    cx.quit();
                });
                cx.new(|_| Probe)
            });
            cx.spawn(async move |cx| {
                if let Err(err) = opening.await {
                    *completion.borrow_mut() = Some(Err(err.to_string()));
                    cx.update(|app| app.quit());
                }
            })
            .detach();
        });
    let outcome = result.borrow_mut().take();
    outcome
        .ok_or_else(|| "Native typography window did not render".to_owned())?
        .map_err(Into::into)
}
