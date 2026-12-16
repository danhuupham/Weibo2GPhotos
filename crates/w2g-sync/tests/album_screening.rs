//! Mixed album policies sharing one detector in the streaming pipeline.

#[cfg(test)]
mod support;

use std::sync::Arc;

use support::{MockMedia, MockMobileBackend, MockWeibo, make_patterned_jpeg, temp_settings_and_db};
use w2g_core::config_profiles::{AlbumConfig, AlbumOverrides};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{PendingPhoto, PostRecord};
use w2g_media::face_filter::{ClearFaceFilter, FaceFilterError, FaceRow, YunetDetector};
use w2g_sync::sync_run::{
    SyncDeps, SyncRunOptions, run_sync_with_deps_options, should_force_upload,
};

struct TwoFaces;

impl YunetDetector for TwoFaces {
    fn detect_rgb(
        &self,
        _: &[u8],
        _: usize,
        _: usize,
        _: f32,
    ) -> Result<Vec<FaceRow>, FaceFilterError> {
        Ok([(20.0, 0.95), (120.0, 0.99)]
            .into_iter()
            .map(|(x, score)| FaceRow {
                x,
                y: 40.0,
                w: 60.0,
                h: 60.0,
                score,
                re_x: x + 15.0,
                re_y: 55.0,
                le_x: x + 40.0,
                le_y: 55.0,
                nose_x: x + 30.0,
                nose_y: 68.0,
                rm_x: x + 18.0,
                rm_y: 84.0,
                lm_x: x + 42.0,
                lm_y: 84.0,
            })
            .collect())
    }
}

#[test]
fn same_image_uses_each_albums_face_policy_on_preview_and_original() {
    let cases = [
        ("Solo", "100", "multi_face"),
        ("Group", "200", "uploaded"),
        ("Large faces", "300", "no_face"),
        ("High confidence", "400", "no_face"),
        ("Strict counting", "500", "uploaded"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        cases
            .iter()
            .map(|&(album, uid, _)| (album.to_owned(), vec![uid.to_owned()]))
            .collect(),
    );
    settings.screening.solo_only = true;
    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 7);
    for (album, uid, _) in cases {
        let mut overrides = AlbumOverrides::default();
        match album {
            "Group" => overrides.solo_only = Some(false),
            "Large faces" => overrides.min_face_ratio = Some(0.6),
            "High confidence" => overrides.face_confidence_threshold = Some(1.0),
            "Strict counting" => overrides.multi_face_confidence_threshold = Some(1.0),
            _ => {}
        }
        if overrides.has_overrides() {
            settings
                .album_configs
                .insert(album.to_owned(), AlbumConfig { overrides });
        }
        db.albums
            .ensure_runtime_album_for_uids(album, &[uid.to_owned()])
            .unwrap();
        db.discovery
            .record_discovery_page(
                uid,
                &[uid.to_owned()],
                &[PendingPhoto::new(uid, uid, None, 1, 1)],
                None,
                true,
                &[PostRecord::new(uid)],
            )
            .unwrap();
        if !matches!(album, "Large faces" | "Strict counting") {
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{uid}.jpg"),
                jpg.clone(),
            );
        }
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{uid}.jpg"),
            Ok(Some(jpg.clone())),
        );
    }
    let face_filter = ClearFaceFilter::with_detector(
        TwoFaces,
        settings.screening.face_confidence_threshold as f32,
        settings.screening.min_face_ratio,
        settings.screening.solo_only,
        settings.screening.multi_face_confidence_threshold as f32,
    );
    run_sync_with_deps_options(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client: MockMobileBackend::client(Arc::default()),
            media,
            face_filter: Arc::new(face_filter),
            shutdown: Arc::new(GracefulShutdown::new()),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        should_force_upload(&settings),
        SyncRunOptions {
            skip_discovery: true,
            skip_startup_metadata: true,
            ..Default::default()
        },
    )
    .unwrap();

    for (album, uid, expected) in cases {
        let row = db.query_photo_detail(uid, uid).unwrap().unwrap();
        assert_eq!(row.item.status, expected, "{album}");
        let primary = (expected != "no_face").then_some((0.6, 0.2, 0.3, 0.3));
        assert_eq!(row.item.face_box_norm, primary, "{album}");
    }
}
