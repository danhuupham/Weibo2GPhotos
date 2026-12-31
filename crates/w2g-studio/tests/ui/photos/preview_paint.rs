//! Exercise the actual Studio Photos route: synthetic CDN -> decoder -> GPU sprite.
use super::*;
use gpui::{
    AppContext as _, DevicePixels, HeadlessAppContext, PlatformHeadlessRenderer, Scene, Size,
};
use image::{Rgba, RgbaImage};
use std::{cell::RefCell, io::Cursor, rc::Rc, time::Duration};
use w2g_core::{models::PhotoStatus, net::sina_cdn::CdnError};
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_desktop::dashboard_cache::CdnFetcher;

struct Posters;

impl CdnFetcher for Posters {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        assert!(url.contains("/mw1024/"));
        let (w, h) = if url.ends_with("/stage-scroll.png") {
            (80, 1280)
        } else if url.ends_with("/stage-panorama.png") {
            (1280, 80)
        } else {
            panic!("unexpected fixture URL: {url}");
        };
        let image = RgbaImage::from_fn(w, h, |x, y| {
            let (pos, dim) = if h > w { (y, h) } else { (x, w) };
            if pos < dim / 5 {
                Rgba([234, 40, 60, 255])
            } else if pos >= dim * 4 / 5 {
                Rgba([20, 220, 100, 255])
            } else {
                Rgba([55, 80, 190, 255])
            }
        });
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        Ok(png.into_inner())
    }
}

// Scene capture works without a display or hardware GPU on all existing Studio UI test runners.
#[derive(Clone, Default)]
struct SubmittedImages(Rc<RefCell<Vec<gpui::PolychromeSprite>>>);

impl PlatformHeadlessRenderer for SubmittedImages {
    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        Arc::new(gpui::HeadlessAtlas::default())
    }
    fn render_scene(&mut self, scene: &Scene, _: Size<DevicePixels>) -> gpui::Result<()> {
        self.0.borrow_mut().clone_from(&scene.polychrome_sprites);
        Ok(())
    }
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> gpui::Result<RgbaImage> {
        self.render_scene(scene, size)?;
        Ok(RgbaImage::default())
    }
}

fn render_fixture(cx: &mut HeadlessAppContext) -> RgbaImage {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let photos = ["stage-scroll", "stage-panorama"].map(|pid| {
        let mut p = PhotoRecord::new(pid, "concert", PhotoStatus::Uploaded);
        p.ext = ".png".into();
        p.filename = Some(format!("{pid}.png"));
        // Exercise a bounded portrait with a face at its far end, and a panorama lacking metadata.
        if pid == "stage-scroll" {
            p.width = Some(80);
            p.height = Some(1280);
            p.face_box_norm = Some((0.4, 0.85, 0.2, 0.1));
        }
        p
    });
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["concert"],
            &photos,
            None,
            &[PostRecord::new("concert")],
        )
        .unwrap();
    drop(db);
    let mut runtime = DesktopRuntime::with_credential_store(
        home.path().into(),
        home.path().join("config.toml"),
        path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    runtime.fixture_cdn = Some(Arc::new(Posters));
    let mut studio = None;
    let window = cx
        .open_window(size(px(1280.), px(900.)), |window, app| {
            let root = app.new(|cx| StudioRoot::in_kit(runtime, true, window, cx));
            studio = StudioRoot::entity(root.read(app));
            root
        })
        .unwrap();
    // As with a user click, the shell must be painted before capturing the return-focus target.
    cx.update_window(window.into(), |_, window, app| {
        window.draw(app).clear(app);
        studio.unwrap().update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    })
    .unwrap();
    for _ in 0..3 {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(250));
        cx.update_window(window.into(), |_, win, app| {
            win.simulate_next_frame(app);
            win.refresh();
            win.draw(app).clear(app);
        })
        .unwrap();
    }
    cx.capture_screenshot(window.into()).unwrap()
}

#[test]
fn photos_submits_both_ends_of_tall_and_wide_renditions_for_paint() {
    let painted = SubmittedImages::default();
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui::NoopTextSystem),
        Arc::new(gpui_kit_assets::Assets),
        {
            let painted = painted.clone();
            move || Ok(Some(Box::new(painted.clone())))
        },
    );
    render_fixture(&mut cx);
    let sprites = painted.0.borrow();
    for (w, h) in [(64, 1024), (1024, 64)] {
        let sprite = sprites
            .iter()
            .find(|s| (s.tile.bounds.size.width.0, s.tile.bounds.size.height.0) == (w, h))
            .expect(
                "the renderer receives the entire original aspect, not a cropped atlas subregion",
            );
        // Texture is fully visible, unlike a full-size sprite hidden behind a clip.
        assert_eq!(
            sprite.bounds.intersect(&sprite.content_mask.bounds),
            sprite.bounds
        );
        assert!(
            (sprite.bounds.size.width.0 - sprite.bounds.size.height.0 * w as f32 / h as f32).abs()
                <= (w as f32 / h as f32).max(1.) + 1.
        );
    }
}
