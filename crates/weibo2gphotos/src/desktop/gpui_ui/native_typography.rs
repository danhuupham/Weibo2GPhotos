//! Developer-only probe of the actual platform text shaper, not GPUI's test double.
use std::{
    cell::{Cell, RefCell},
    error::Error,
    io::{self, Write},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    App, AppContext as _, Bounds, Context, Font, LineLayout, Pixels, QuitMode, Render, TextRun,
    Window, WindowBounds, div, font, px, size,
};

use super::{
    StudioRoot,
    preferences::{Style, Typeface},
    theme::{FontRole, native_data_faces, numeric_font_in, paint_scope, role_font_in, update},
};
use crate::desktop::shell::window::window_options;
use gpui::prelude::*;
use gpui_component::ActiveTheme as _;

const SAMPLE: &str = "Tiếng Việt 漢字";
const TEXT_SIZE: Pixels = px(18. * 0.875);

const SCALE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq)]
struct Observation {
    scale: f32,
    width: f32,
    height: f32,
}

impl Observation {
    fn sample(window: &Window) -> Self {
        let viewport = window.viewport_size();
        Self {
            scale: window.scale_factor(),
            width: f32::from(viewport.width),
            height: f32::from(viewport.height),
        }
    }

    fn matches(self, expected: f32, rendered: Option<Self>) -> bool {
        self.scale.to_bits() == expected.to_bits()
            && (960.0..=1024.0).contains(&self.width)
            && (560.0..=640.0).contains(&self.height)
            && rendered == Some(self)
    }
}

struct Probe {
    rendered: Rc<Cell<Option<Observation>>>,
}

impl Render for Probe {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.rendered.set(Some(Observation::sample(window)));
        let _palette = paint_scope(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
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

fn check(window: &Window, cx: &App, family: &str) -> Result<(f32, f32), String> {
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
    Ok((before, after))
}

fn report_default(window: &Window, cx: &App, family: &str) -> Result<(), String> {
    let (before, after) = check(window, cx, family)?;
    writeln!(
        io::stdout(),
        "Native text shaping passed: six-digit spread {before:.2}px → {after:.2}px; Vietnamese/Han glyphs present with Han fallback."
    ).map_err(|err| err.to_string())
}

type ProbeResult = Rc<RefCell<Option<Result<(), String>>>>;

struct ScaleProbe {
    family: String,
    expected: f32,
    deadline: Instant,
    rendered: Rc<Cell<Option<Observation>>>,
    result: ProbeResult,
}

impl ScaleProbe {
    fn observe(self, window: &mut Window, cx: &mut App) {
        if self.result.borrow().is_some() {
            return;
        }
        let actual = Observation::sample(window);
        if Instant::now() >= self.deadline {
            *self.result.borrow_mut() = Some(Err(
                "Native fractional scale or viewport did not settle".into(),
            ));
            cx.quit();
        } else if actual.matches(self.expected, self.rendered.get()) {
            // The native renderer must already have entered Probe::render at
            // these platform values, not just received a pending scale event.
            let outcome = check(window, cx, &self.family).and_then(|(before, after)| {
                let mut output = io::stdout().lock();
                writeln!(
                    output,
                    "W2G_NATIVE_TYPOGRAPHY_OK {:.2} {:.2} {:.2} {before:.3} {after:.3}",
                    actual.scale, actual.width, actual.height,
                )
                .and_then(|()| output.flush())
                .map_err(|err| err.to_string())
            });
            let failed = outcome.is_err();
            *self.result.borrow_mut() = Some(outcome);
            if failed {
                cx.quit();
            }
            // On success leave this exact native view mapped until the
            // private compositor confirms ownership and sends xdg Close.
        } else {
            window.refresh();
            window.on_next_frame(move |window, cx| self.observe(window, cx));
        }
    }
}

pub(crate) fn run(family: String, expected_scale: Option<f32>) -> Result<(), Box<dyn Error>> {
    if expected_scale
        .is_some_and(|scale| ![1.25_f32.to_bits(), 1.5_f32.to_bits()].contains(&scale.to_bits()))
    {
        return Err("Expected native scale must be 1.25 or 1.5".into());
    }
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
                if expected_scale.is_some() {
                    size(px(960.), px(560.))
                } else {
                    size(px(600.), px(300.))
                },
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
                let rendered = Rc::new(Cell::new(None));
                let observation = Rc::clone(&rendered);
                window.on_next_frame(move |window, cx| {
                    if checked.borrow().is_some() {
                        return;
                    }
                    if let Err(error) = prepared {
                        *checked.borrow_mut() = Some(Err(error));
                        cx.quit();
                    } else if let Some(expected) = expected_scale {
                        ScaleProbe {
                            family,
                            expected,
                            deadline: Instant::now() + SCALE_TIMEOUT,
                            rendered: observation,
                            result: checked,
                        }
                        .observe(window, cx);
                    } else {
                        *checked.borrow_mut() = Some(report_default(window, cx, &family));
                        cx.quit();
                    }
                });
                cx.new(|_| Probe { rendered })
            });
            if expected_scale.is_some() {
                // Bound the experiment even if no next-frame callback arrives.
                let watchdog = Rc::clone(&completion);
                let timer = cx.background_executor().timer(SCALE_TIMEOUT);
                cx.spawn(async move |cx| {
                    timer.await;
                    if watchdog.borrow().is_none() {
                        *watchdog.borrow_mut() =
                            Some(Err("Native fractional typography probe timed out".into()));
                        cx.update(|app| app.quit());
                    }
                })
                .detach();
            }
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

#[cfg(test)]
mod tests {
    use super::Observation;

    #[test]
    fn fractional_observation_requires_the_same_rendered_scale_and_viewport() {
        let actual = Observation {
            scale: 1.25,
            width: 960.,
            height: 560.,
        };
        assert!(actual.matches(1.25, Some(actual)));
        assert!(!actual.matches(1.25, None));
        assert!(!actual.matches(1.5, Some(actual)));
        for other in [
            Observation {
                scale: 1.,
                ..actual
            },
            Observation {
                scale: 2.,
                ..actual
            },
            Observation {
                width: 1024.,
                ..actual
            },
        ] {
            assert!(!actual.matches(1.25, Some(other)));
        }
        let too_large = Observation {
            height: 641.,
            ..actual
        };
        assert!(!too_large.matches(1.25, Some(too_large)));
    }
}
