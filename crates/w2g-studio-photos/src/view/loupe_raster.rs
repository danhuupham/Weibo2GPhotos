//! Retain one device-sized still without replacing the reusable decoded preview.

use gpui::{App, AppContext as _, Context, ImageId, Pixels, RenderImage, Window};
use std::sync::Arc;
use w2g_studio_core::thumbnails::resize_loupe_still;

type RasterKey = (ImageId, (u32, u32));
type Request = (RasterKey, Arc<RenderImage>);

#[derive(Default)]
struct LoupeRaster {
    desired: Option<Request>,
    running: bool,
    // The None result is a completed request that can use the decoded image as-is.
    ready: Option<(RasterKey, Option<Arc<RenderImage>>)>,
}

impl LoupeRaster {
    fn desired_key(&self) -> Option<RasterKey> {
        self.desired.as_ref().map(|(key, _)| *key)
    }

    fn clear_ready(&mut self, cx: &mut App) {
        if let Some((_, Some(image))) = self.ready.take() {
            cx.drop_image(image, None);
        }
    }

    fn request(&mut self, desired: Option<Request>, cx: &mut Context<'_, Self>) {
        if self.desired_key() == desired.as_ref().map(|(key, _)| *key) {
            return;
        }
        self.desired = desired;
        self.clear_ready(cx);
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<'_, Self>) {
        if self.running {
            return;
        }
        let Some((key, source)) = self.desired.clone() else {
            return;
        };
        self.running = true;
        let task = cx.background_spawn(async move {
            let scaled = resize_loupe_still(&source, key.1);
            (!Arc::ptr_eq(&source, &scaled)).then_some(scaled)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                if this.desired_key() == Some(key) {
                    this.ready = Some((key, result));
                    cx.notify();
                } else {
                    // A resize or page turn superseded this image. Only the
                    // newest measured target starts another background job.
                    this.start(cx);
                }
            });
        })
        .detach();
    }
}

pub(super) fn display_still(
    source: &Arc<RenderImage>,
    width: Pixels,
    height: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Arc<RenderImage> {
    let scale = window.scale_factor();
    let pixels = |logical: Pixels| (f32::from(logical) * scale).round().max(1.) as u32;
    let target = (pixels(width), pixels(height));
    let original = source.size(0);
    let key = (source.id, target);
    let desired = (source.frame_count() == 1
        && (original.width.0 > target.0 as i32 || original.height.0 > target.1 as i32))
        .then(|| (key, Arc::clone(source)));
    let state = window.use_keyed_state("loupe-device-raster", cx, |_, cx| {
        cx.on_release(|raster: &mut LoupeRaster, cx| raster.clear_ready(cx))
            .detach();
        LoupeRaster::default()
    });
    let raster = state.read(cx);
    if raster.desired_key() != desired.as_ref().map(|(key, _)| *key) {
        let state = state.downgrade();
        // Measurement happens while painting. Schedule the coalesced request
        // after the frame, never doing pixel work or notifying in prepaint.
        window.on_next_frame(move |_, cx| {
            let _ = state.update(cx, |raster, cx| raster.request(desired, cx));
        });
    }
    if let Some((ready, Some(image))) = &raster.ready
        && *ready == key
    {
        return Arc::clone(image);
    }
    Arc::clone(source)
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn device_raster_is_reused_then_upgraded_from_the_same_source(cx: &mut gpui::TestAppContext) {
    use gpui::prelude::*;
    use gpui::{Render, Size, div, img, px, size};
    use image::{Frame, Rgba, RgbaImage};
    use std::cell::Cell;
    use std::rc::Rc;

    type RasterSample = (ImageId, i32, i32, u8);

    struct Probe {
        source: Arc<RenderImage>,
        bounds: Size<Pixels>,
        seen: Rc<Cell<Option<RasterSample>>>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let source = self.source.clone();
            let seen = self.seen.clone();
            div().w(self.bounds.width).h(self.bounds.height).child(
                gpui::container_query(move |bounds, window, cx| {
                    let raster = display_still(&source, bounds.width, bounds.height, window, cx);
                    let pixels = raster.size(0);
                    seen.set(Some((
                        raster.id,
                        pixels.width.0,
                        pixels.height.0,
                        raster.as_bytes(0).unwrap()[0],
                    )));
                    img(raster).size_full()
                })
                .size_full(),
            )
        }
    }

    let raster = |value| {
        Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
            400,
            200,
            Rgba([value, 60, 120, 255]),
        ))]))
    };
    let source = raster(31);
    let seen = Rc::new(Cell::new(None));
    let (probe, cx) = cx.add_window_view(|_, _| Probe {
        source: source.clone(),
        bounds: size(px(80.), px(40.)),
        seen: seen.clone(),
    });
    cx.simulate_scale_factor_change(1.);
    let settle = |cx: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update(|window, app| {
                window.simulate_next_frame(app);
                window.draw(app).clear(app);
            });
        }
    };
    settle(cx);
    let (id, w, h, color) = seen.get().unwrap();
    assert_ne!(id, source.id);
    assert_eq!((w, h, color), (80, 40, 31));
    settle(cx);
    assert_eq!(
        seen.get().unwrap().0,
        id,
        "settled frames reuse the same raster"
    );

    cx.simulate_scale_factor_change(1.5);
    probe.update(cx, |probe, cx| {
        probe.bounds = size(px(120.), px(60.));
        cx.notify();
    });
    settle(cx);
    let (larger, w, h, color) = seen.get().unwrap();
    assert_ne!(larger, id);
    assert_eq!((w, h, color), (180, 90, 31));
    assert_eq!(source.size(0).width.0, 400);

    // Rapidly changing the target and source cannot publish the retired photo.
    let next = raster(211);
    probe.update(cx, |probe, cx| {
        probe.bounds = size(px(40.), px(20.));
        cx.notify();
    });
    cx.update(|window, app| {
        window.draw(app).clear(app);
    });
    probe.update(cx, |probe, cx| {
        probe.source = next;
        probe.bounds = size(px(100.), px(50.));
        cx.notify();
    });
    settle(cx);
    let (_, w, h, color) = seen.get().unwrap();
    assert_eq!((w, h, color), (150, 75, 211));
}
