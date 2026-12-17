//! Optional local-YuNet crop backfill for already screened historical photos.

use std::sync::Arc;

use gpui::RenderImage;
use w2g_core::config_profiles::{FavoritesConfig, ScreeningConfig};
use w2g_core::models::NormalizedFaceBox;
use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_db::photos::PhotoFaceBox;
use w2g_sync::SyncError;
use w2g_sync::ports::{FaceAnalyzer, FacePolicy};

use super::state::PhotoKey;
use crate::desktop::runtime::DesktopRuntime;

pub(super) struct FacePreview {
    pub key: PhotoKey,
    pub album: Option<String>,
    pub image: Arc<RenderImage>,
}

fn face_crop(
    image: &RenderImage,
    detector: &dyn FaceAnalyzer,
    policy: FacePolicy,
) -> Option<NormalizedFaceBox> {
    let size = image.size(0);
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let rgb = image
        .as_bytes(0)?
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixels| [pixels[2], pixels[1], pixels[0]])
        .collect::<Vec<_>>();
    detector
        .analyze_rgb(&rgb, width, height, policy)
        .best_box_norm
}

fn find_face_box(
    preview: FacePreview,
    detector: &dyn FaceAnalyzer,
    mut screening: ScreeningConfig,
    albums: &[crate::desktop::types::AlbumConfigDto],
) -> Option<PhotoFaceBox> {
    if let Some(album) = albums
        .iter()
        .find(|album| preview.album.as_deref() == Some(&album.name))
    {
        album
            .overrides
            .apply_to(&mut screening, &mut FavoritesConfig::default());
    }
    let bounds = face_crop(&preview.image, detector, FacePolicy::from(&screening))?;
    let (uid, pid) = preview.key;
    Some(PhotoFaceBox { uid, pid, bounds })
}

/// Use only the detector already available to Studio; browsing never downloads a model.
pub(super) fn backfill_existing(
    runtime: &DesktopRuntime,
    previews: Vec<FacePreview>,
    stop: &StopEvent,
) -> Result<Vec<PhotoFaceBox>, SyncError> {
    if stop.is_set() {
        return Ok(Vec::new());
    }
    let Some((detector, screening)) = runtime.preview_face_filter()? else {
        return Ok(Vec::new());
    };
    let config = runtime.get_config_sync();
    let boxes = previews
        .into_iter()
        .take_while(|_| !stop.is_set())
        .filter_map(|preview| {
            find_face_box(
                preview,
                detector.as_ref(),
                screening.clone(),
                &config.albums,
            )
        })
        .collect::<Vec<_>>();
    if boxes.is_empty() || stop.is_set() {
        return Ok(Vec::new());
    }
    let db = SyncDatabase::open_existing(runtime.db_path())?;
    Ok(db.photos.backfill_face_boxes(boxes)?)
}

/// Fit a cover image while keeping the detected portrait centre visible as far as bounds allow.
pub(super) fn cover_geometry(
    source: (f32, f32),
    viewport: (f32, f32),
    focus: NormalizedFaceBox,
) -> Option<(f32, f32, f32, f32)> {
    if source.0 <= 0. || source.1 <= 0. || viewport.0 <= 0. || viewport.1 <= 0. {
        return None;
    }
    let (x, y, w, h) = focus;
    let x = (x + w * 0.5).clamp(0., 1.) as f32;
    let y = (y + h * 0.5).clamp(0., 1.) as f32;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let scale = (viewport.0 / source.0).max(viewport.1 / source.1);
    let width = (source.0 * scale).max(viewport.0);
    let height = (source.1 * scale).max(viewport.1);
    let left = (viewport.0 * 0.5 - x * width).clamp(viewport.0 - width, 0.);
    let top = (viewport.1 * 0.5 - y * height).clamp(viewport.1 - height, 0.);
    Some((left, top, width, height))
}

#[cfg(test)]
mod tests {
    use super::cover_geometry;

    #[test]
    fn cover_centres_face_without_exposing_empty_background() {
        let crop = cover_geometry((100., 300.), (100., 100.), (0.4, 0.7, 0.2, 0.2));
        assert_eq!(crop, Some((0., -190., 100., 300.)));
        let edge = cover_geometry((100., 300.), (100., 100.), (0.4, 0.98, 0.2, 0.02));
        assert_eq!(edge, Some((0., -200., 100., 300.)));
        assert_eq!(
            cover_geometry((0., 300.), (100., 100.), (0., 0., 1., 1.)),
            None
        );
    }
}
