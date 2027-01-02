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
        let (w, h) = match (url.split('/').nth(3), url.rsplit('/').next()) {
            (Some("mw690"), Some("stage-scroll.png")) => (180, 2475),
            (Some("mw1024"), Some("stage-scroll.png")) => (240, 3300),
            (Some("mw690" | "mw2000"), Some("stage-portrait.png")) => (320, 480),
            (
                Some("mw690" | "mw2000"),
                Some("stage-panorama.png" | "stage-panorama-legacy.png"),
            ) => (1280, 80),
            _ => panic!("unexpected fixture URL: {url}"),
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
struct SubmittedImages {
    sprites: Rc<RefCell<Vec<gpui::PolychromeSprite>>>,
}

impl PlatformHeadlessRenderer for SubmittedImages {
    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        Arc::new(gpui::HeadlessAtlas::default())
    }
    fn render_scene(&mut self, scene: &Scene, _: Size<DevicePixels>) -> gpui::Result<()> {
        self.sprites
            .borrow_mut()
            .clone_from(&scene.polychrome_sprites);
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

fn render_fixture(cx: &mut HeadlessAppContext, painted: &SubmittedImages) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let photos = [
        "stage-scroll",
        "stage-panorama",
        "stage-panorama-legacy",
        "stage-portrait",
    ]
    .map(|pid| {
        let mut p = PhotoRecord::new(pid, "concert", PhotoStatus::Uploaded);
        p.ext = ".png".into();
        p.filename = Some(format!("{pid}.png"));
        // Tall portrait with a face at its far end; two panoramas, one without metadata.
        if pid == "stage-scroll" {
            p.width = Some(1024);
            p.height = Some(14080);
            p.face_box_norm = Some((0.4, 0.85, 0.2, 0.1));
        } else if pid == "stage-portrait" {
            p.width = Some(320);
            p.height = Some(480);
        } else if pid == "stage-panorama" {
            p.width = Some(1280);
            p.height = Some(80);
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
    let studio = studio.unwrap();
    cx.update_window(window.into(), |_, window, app| {
        window.draw(app).clear(app);
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.reduce_motion = true;
            style.color_scheme = theme::Preference::Dark;
            studio.change_style(style, window, cx);
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    })
    .unwrap();
    settle(cx, window.into());
    {
        let sprites = painted.sprites.borrow();
        let portrait = sprites
            .iter()
            .find(|s| {
                let tile = s.tile.bounds;
                // The proportional strip is cropped to its first 180 × 600 pixels locally.
                (tile.size.width.0 - 180).abs() <= 1
                    && (tile.size.height.0 - 600).abs() <= 2
                    && tile.origin.y.0 <= 1
                    && tile.origin.x.0 == 0
            })
            .expect("the tall portrait uses the local top crop without a second center crop");
        assert_eq!(
            portrait.bounds.size.width,
            portrait.content_mask.bounds.size.width
        );
        assert!((portrait.bounds.size.height.0 - portrait.bounds.size.width.0 / 0.3).abs() <= 2.);
        let ordinary = sprites
            .iter()
            .find(|s| {
                let tile = s.tile.bounds;
                (tile.size.width.0 - 320).abs() <= 2
                    && (tile.size.height.0 - 480).abs() <= 2
                    && tile.origin.x.0 <= 1
                    && tile.origin.y.0 <= 1
            })
            .expect("ordinary portrait fills its tile within snapping tolerance");
        assert_eq!(
            ordinary.bounds.intersect(&ordinary.content_mask.bounds),
            ordinary.bounds
        );
        assert!(
            (ordinary.bounds.size.width.0 - ordinary.bounds.size.height.0 * 2. / 3.).abs() <= 2.
        );
        // Both panoramas use a 2:1 tile after the legacy photo learns its
        // dimensions from the thumbnail. Inspect both actual painted sprites,
        // including the centered subregion of each 1024×64 atlas texture.
        let panoramas = sprites
            .iter()
            .filter(|s| {
                let tile = s.tile.bounds;
                tile.size.height.0 == 64
                    && (2 * tile.origin.x.0 + tile.size.width.0 - 1024).abs() <= 2
                    && tile.origin.y.0 == 0
            })
            .collect::<Vec<_>>();
        assert_eq!(
            panoramas.len(),
            2,
            "both panoramas paint a centered atlas crop"
        );
        assert_ne!(panoramas[0].bounds.origin, panoramas[1].bounds.origin);
        for panorama in panoramas {
            assert!((panorama.tile.bounds.size.width.0 - 128).abs() <= 1);
            let visible = panorama.bounds.intersect(&panorama.content_mask.bounds);
            assert_eq!(visible, panorama.bounds);
            assert!((visible.size.width.0 / visible.size.height.0 - 2.).abs() < 0.03);
        }
    }

    // The inspector must show both ends of each original, not the cropped tile.
    for (pid, full_size) in [
        ("stage-scroll", (240, 3300)),
        ("stage-panorama", (1280, 80)),
    ] {
        cx.update_window(window.into(), |_, win, app| {
            let pane = studio.read(app).photos.clone().unwrap();
            pane.update(app, |pane, cx| {
                pane.open_photo("100".into(), pid.into(), win, cx);
            });
        })
        .unwrap();
        settle(cx, window.into());
        let sprites = painted.sprites.borrow();
        let photo = sprites
            .iter()
            .find(|s| (s.tile.bounds.size.width.0, s.tile.bounds.size.height.0) == full_size)
            .expect("the loupe submits the entire full-size preview");
        let visible = photo.bounds.intersect(&photo.content_mask.bounds);
        if pid == "stage-scroll" {
            assert_eq!(photo.bounds.origin, visible.origin);
            assert_eq!(photo.bounds.size.width, visible.size.width);
            // The synthetic strip is tall enough to overflow even at its
            // capped native physical width; no extra stretching is required.
            assert!(photo.bounds.size.height > visible.size.height);
            assert!((photo.bounds.size.width.0 - full_size.0 as f32).abs() <= 1.);
        } else {
            assert_eq!(visible, photo.bounds);
        }
        let aspect = full_size.0 as f32 / full_size.1 as f32;
        assert!(
            (photo.bounds.size.width.0 - photo.bounds.size.height.0 * aspect).abs() <= 1. + aspect
        );
    }
}

fn settle(cx: &mut HeadlessAppContext, window: gpui::AnyWindowHandle) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(250));
        cx.update_window(window, |_, win, app| {
            win.simulate_next_frame(app);
            win.refresh();
            win.draw(app).clear(app);
        })
        .unwrap();
    }
    cx.capture_screenshot(window).unwrap();
}

#[test]
fn photos_paints_cdn_portraits_centered_panoramas_and_scrollable_loupe_previews() {
    let painted = SubmittedImages::default();
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui::NoopTextSystem),
        Arc::new(w2g_studio_core::icons::StudioAssets),
        {
            let painted = painted.clone();
            move || Ok(Some(Box::new(painted.clone())))
        },
    );
    render_fixture(&mut cx, &painted);
}
