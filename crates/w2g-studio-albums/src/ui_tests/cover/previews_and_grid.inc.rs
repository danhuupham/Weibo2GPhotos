const PREVIEW_SELECTORS: [&str; 3] = [
    "cover-preview-ready",
    "cover-preview-unavailable",
    "cover-preview-loading",
];

struct CandidatePreviews {
    edge: f32,
    image_width: u32,
    image_height: u32,
}

fn border_fixture(width: u32, height: u32) -> Arc<RenderImage> {
    let image = RgbaImage::from_fn(width, height, |x, y| {
        // BGRA: distinct vertical and horizontal borders let a native
        // fixture distinguish a centered crop from a stretched image.
        Rgba(if x < width / 6 || x >= width - width / 6 {
            [16, 16, 240, 255]
        } else if y < height / 6 || y >= height - height / 6 {
            [240, 16, 16, 255]
        } else {
            [56, 145, 70, 255]
        })
    });
    Arc::new(RenderImage::new([Frame::new(image)]))
}

impl Render for CandidatePreviews {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let thumbnails = [
            Some(Some(border_fixture(self.image_width, self.image_height))),
            Some(None),
            None,
        ];
        div()
            .debug_selector(|| "cover-tile-fixture".to_owned())
            .w(px(self.edge))
            .flex()
            .flex_col()
            .children(
                PREVIEW_SELECTORS
                    .into_iter()
                    .zip(thumbnails)
                    .map(|(selector, thumbnail)| {
                        div().w_full().h(px(self.edge)).child(
                            cover_candidate_preview(thumbnail.as_ref(), true, 1., cx)
                                .debug_selector(|| selector.to_owned()),
                        )
                    }),
            )
    }
}

#[gpui::test]
fn cover_previews_fill_their_tracks_for_both_image_orientations(cx: &mut TestAppContext) {
    cx.update(|cx| {
        if !cx.has_global::<gpui_component::Theme>() {
            gpui_component::init(cx);
        }
        cx.set_reduce_motion(true);
    });
    for edge in [72., 104., 128., 186., 240., 300.] {
        for (image_width, image_height) in [(24, 48), (48, 24)] {
            let (_, cx) = cx.add_window_view(move |_, _| CandidatePreviews {
                edge,
                image_width,
                image_height,
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let tile = cx
                .debug_bounds("cover-tile-fixture")
                .expect("paint the real preview fixture container");
            for selector in PREVIEW_SELECTORS {
                let preview = cx
                    .debug_bounds(selector)
                    .expect("paint the candidate preview");
                assert_eq!(
                    preview.size,
                    size(px(edge), px(edge)),
                    "tile edge {edge}, {selector}"
                );
                assert_eq!(
                    preview.center().x,
                    tile.center().x,
                    "tile edge {edge}, {selector}"
                );
            }
            assert_eq!(
                cx.debug_bounds("cover-thumbnail-pulse"),
                cx.debug_bounds(PREVIEW_SELECTORS[2])
            );
            let well = cx
                .debug_bounds(PREVIEW_SELECTORS[0])
                .expect("paint the ready preview well");
            let img = cx
                .debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR)
                .expect("paint the ready preview image");
            assert_eq!(
                img, well,
                "{image_width}×{image_height} image in a {edge}px square must crop inside the well"
            );
        }
    }
}

fn seed_cover_sheet_candidates(
    db_path: &Path,
    album: &str,
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let photos: Vec<_> = (1..=96)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("cover-pid-{n:02}"),
                "cover-post",
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("media-{n:02}"));
            photo.dedup_key = Some(format!("dedup-{n:02}"));
            photo.photo_score = 100.0 - f64::from(n);
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        "222222",
        1,
        &["cover-post"],
        &photos,
        Some(album),
        &[PostRecord::new("cover-post")],
    )?;
    drop(db);

    // Use a local thumbnail stub so tests never touch Sina CDN across reloads.
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|pid| {
            let even = pid
                .rsplit('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|n| n % 2 == 0);
            let (w, h) = if even { (24, 48) } else { (48, 24) };
            Some(border_fixture(w, h))
        }));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    Ok(())
}

#[test]
fn cover_pages_choose_complete_rows_with_equal_gutters() {
    for (width, height, columns, rows, edge) in [
        (1156., 678., 5, 3, 218.),
        (996., 678., 4, 3, 218.),
        (1476., 858., 5, 3, 278.),
        (1356., 672., 6, 3, 216.),
        (780., 780., 4, 4, 186.),
    ] {
        let grid = CoverGrid::new(size(px(width), px(height)), 12.);
        assert_eq!(grid.page_size(), columns * rows);
        assert_eq!(grid.metrics(grid.page_size()), (columns, edge));
    }
}

#[test]
fn cover_grid_metrics_fit_the_largest_square_or_scroll_vertically() {
    const GAP: f32 = 8.;
    for (width, height, count, fits) in [
        (900., 400., 18, true),
        (1132., 564., 18, true),
        (972., 564., 18, true),
        (828., 412., 18, true),
        (1452., 744., 18, true),
        (1132., 564., 12, true),
        (1132., 564., 3, true),
        (594., 140., 18, false),
        (148., 160., 18, false),
        (60., 60., 1, false),
        (60., 60., 0, false),
    ] {
        let (cols, edge) = CoverGrid::new(size(px(width), px(height)), GAP).metrics(count);
        let count = count.max(1);
        assert!((1..=MAX_COVER_COLUMNS.min(count)).contains(&cols));
        assert!((width.min(MIN_COVER_TILE)..=MAX_COVER_TILE).contains(&edge));
        let span = |n: usize| n as f32 * edge + (n - 1) as f32 * GAP;
        assert!(span(cols) <= width, "{width}x{height}: horizontal overflow");
        let capacity = |side: f32| {
            let slots = |available: f32| ((available + GAP) / (side + GAP)).floor() as usize;
            slots(width).min(MAX_COVER_COLUMNS) * slots(height)
        };
        if fits {
            assert!(span(count.div_ceil(cols)) <= height);
            assert!(
                edge == MAX_COVER_TILE || capacity(edge + 1.) < count,
                "{width}x{height}: a larger square fits all {count} candidates"
            );
        } else {
            assert!(capacity(MIN_COVER_TILE) < count);
        }
    }
}

fn seed_album_photos(
    db_path: &Path,
    album: &str,
    uid: &str,
    prefix: &str,
    count: usize,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let photos: Vec<_> = (1..=count)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("{prefix}-pid-{n:02}"),
                format!("{prefix}-post"),
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("{prefix}-media-{n:02}"));
            photo.dedup_key = Some(format!("{prefix}-dedup-{n:02}"));
            photo.photo_score = 100.0 - n as f64;
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        uid,
        1,
        &[&format!("{prefix}-post")],
        &photos,
        Some(album),
        &[PostRecord::new(format!("{prefix}-post"))],
    )?;
    Ok(())
}

fn read_album_cover(db_path: &Path, album: &str) -> Result<Option<String>, w2g_db::DbError> {
    Ok(ReadOnlyDb::open(db_path)?
        .query_cover_targets(Some(album), 1)?
        .into_iter()
        .find(|t| t.album_name == album)
        .and_then(|t| t.media_key))
}

fn swap_first_cover_cells(albums: &gpui::Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    albums.update(cx, |pane, cx| {
        let album_num = pane.covers.focused.album_num;
        let target = pane.covers.target;
        if let Some(album) = pane
            .covers
            .focused
            .picker
            .albums
            .iter_mut()
            .find(|a| Some(a.album_num) == album_num && Some(a.start_year) == target)
        {
            album.cells.swap(0, 1);
        }
        cx.notify();
    });
    cx.run_until_parked();
}

fn focus_control_without_click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    // Navigate to the actual Kit button by keyboard, not pointer-down:
    // pointer-down must never select or focus a cover.
    let candidate = selector
        .strip_prefix("cover-candidate-")
        .and_then(|number| number.parse::<usize>().ok());
    cx.simulate_accessibility_activation();
    let expected_id = if let Some(rest) = selector.strip_prefix("cover-target-") {
        let idx = rest.parse::<usize>().ok()?;
        format!("{:?}", ElementId::from(("cover-target", idx)))
    } else {
        format!("{:?}", ElementId::from(selector))
    };
    let named_prefix = format!("{selector:?}");
    for _ in 0..96 {
        let matched = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            let raw = window.debug_a11y_tree_json()?;
            let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let id = tree["gpui_focus"].as_str()?;
            let node = &tree["nodes"][id];
            if let Some(number) = candidate {
                let _palette = paint_scope(app);
                let label = node["aria"]["label"].as_str()?;
                return Some(
                    label == message("Cover candidate {}: select as cover", &[&number])
                        || label == message("Cover candidate {}: selected", &[&number]),
                );
            }
            let element_id = node["element_id"].as_str()?;
            Some(element_id == expected_id.as_str() || element_id.contains(&named_prefix))
        });
        if matched == Some(true) {
            return Some(());
        }
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    None
}

type CoverFixture<'a> = (
    tempfile::TempDir,
    std::path::PathBuf,
    gpui::Entity<AlbumsPane>,
    &'a mut VisualTestContext,
);

fn open_cover_fixture<'a>(
    cx: &'a mut TestAppContext,
    albums_to_seed: &[(&str, &str)],
) -> Result<CoverFixture<'a>, Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("config.toml");
    let db_path = temp.path().join("fixture.sqlite3");
    save_config_doc(&config, &ConfigDocument::default())?;
    let db = w2g_db::SyncDatabase::open(&db_path)?;
    for &(name, uid) in albums_to_seed {
        db.albums
            .create_album_entry(&AlbumEntry::new(name, vec![uid.to_owned()]))?;
    }
    drop(db);
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        config,
        db_path.clone(),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (albums, cx) =
        super::test_window::add_album_view(cx, |window, cx| AlbumsPane::new(runtime, window, cx))?;
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    Ok((temp, db_path, albums, cx))
}
