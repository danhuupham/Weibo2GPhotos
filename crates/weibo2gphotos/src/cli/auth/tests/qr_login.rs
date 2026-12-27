use std::io::Cursor;

use serde_json::Value;
use w2g_core::credentials::MemoryCredentialStore;

use super::*;

fn qr_attempt<'a>(
    baseline: &'a CredentialBaseline,
    qr_image_bytes: &'a [u8],
    stop: &'a StopEvent,
) -> QrLoginAttempt<'a> {
    QrLoginAttempt {
        baseline,
        qr_image_bytes,
        stop,
        poll_interval: Duration::from_millis(1),
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn auth_cli_qr_login_saves_session_without_leaking_secrets_and_handles_expiry() {
    use image::{ImageFormat, Rgba, RgbaImage};
    use w2g_weibo::qr_login::QrLoginResult;

    let mut png_bytes = Vec::new();
    let mut qr_img = RgbaImage::from_pixel(40, 40, Rgba([255, 255, 255, 255]));
    for y in 6..34 {
        for x in 6..34 {
            if (x + y) % 3 == 0 {
                qr_img.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
    }
    qr_img
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();

    let store = MemoryCredentialStore::new();
    let stop = StopEvent::new();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let serialized = serde_json::json!([
        {
            "name": "SUB",
            "value": "_2A25CliQrSecret",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": true
        },
        {
            "name": "SUBP",
            "value": "0033CliQrSubp",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": false
        }
    ])
    .to_string();

    let baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    let mut poll_idx = 0_usize;
    let code = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&baseline, &png_bytes, &stop),
        || {
            let current = poll_idx;
            poll_idx += 1;
            Ok(match current {
                0 => QrPollOutcome::Waiting,
                1 => QrPollOutcome::Scanned,
                _ => QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                    serialized.clone(),
                    vec!["SUB".to_owned(), "SUBP".to_owned()],
                )),
            })
        },
        Some(OutputFormat::Json),
        &mut out,
        &mut err,
    )
    .unwrap();

    assert_eq!(code, 0);
    let stdout = String::from_utf8(out).unwrap();
    let stderr = String::from_utf8(err).unwrap();
    assert!(!stdout.contains("_2A25CliQrSecret"));
    assert!(!stderr.contains("_2A25CliQrSecret"));
    assert!(stderr.contains("QR scanned"));
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["key"], "WEIBO_COOKIE");
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(serialized.as_str())
    );

    let mut out2 = Vec::new();
    let mut err2 = Vec::new();
    let baseline2 = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    let exp = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&baseline2, &png_bytes, &stop),
        || Ok(QrPollOutcome::Expired),
        None,
        &mut out2,
        &mut err2,
    )
    .unwrap_err();
    assert!(exp.to_string().contains("expired"));
}

#[test]
fn terminal_qr_renderer_detects_exact_module_grid_from_finder_pattern() {
    use image::{GrayImage, ImageFormat, Luma};

    // Construct a Version 5 QR-shaped image (37x37 modules at 4px/module + 8px white quiet zone).
    const MODULES: u32 = 37;
    const SCALE: u32 = 4;
    const BORDER: u32 = 8;
    let size = MODULES * SCALE + BORDER * 2;
    let mut img = GrayImage::from_pixel(size, size, Luma([255]));

    let mut draw_module = |mx: u32, my: u32| {
        for dy in 0..SCALE {
            for dx in 0..SCALE {
                img.put_pixel(
                    BORDER + mx * SCALE + dx,
                    BORDER + my * SCALE + dy,
                    Luma([0]),
                );
            }
        }
    };
    // Top-left 7x7 finder pattern plus bottom-right corner anchor so crop spans 37x37 modules.
    for my in 0..7 {
        for mx in 0..7 {
            let border = mx == 0 || mx == 6 || my == 0 || my == 6;
            let center = (2..=4).contains(&mx) && (2..=4).contains(&my);
            if border || center {
                draw_module(mx, my);
            }
        }
    }
    draw_module(MODULES - 1, MODULES - 1);

    let mut png = Vec::new();
    img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let art = render_qr_png_for_terminal(&png).unwrap();
    let lines: Vec<&str> = art.lines().collect();
    // 37 modules + 2*2 quiet = 41 rows -> ceil(41 / 2) = 21 half-block lines.
    assert_eq!(lines.len(), 21);
    assert!(lines[0].contains("\x1b[30;107m"));

    // Non-integer-scaled Version 8 (49x49) inside 180px (cw=166, finder_run=24 -> 48.42 -> snaps to 49).
    let mut scaled = GrayImage::from_pixel(166, 166, Luma([255]));
    for y in 0..3 {
        for x in 0..24 {
            scaled.put_pixel(x, y, Luma([0]));
        }
    }
    assert_eq!(detect_qr_module_count(&scaled), Some(49));

    // Transparent-background PNG composites onto white instead of turning solid black.
    let mut rgba_img = image::RgbaImage::from_pixel(40, 40, image::Rgba([0, 0, 0, 0]));
    for y in 8..32 {
        for x in 8..32 {
            if (x + y) % 2 == 0 {
                rgba_img.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
            }
        }
    }
    let mut trans_png = Vec::new();
    rgba_img
        .write_to(&mut Cursor::new(&mut trans_png), ImageFormat::Png)
        .unwrap();
    let trans_art = render_qr_png_for_terminal(&trans_png).unwrap();
    assert!(
        trans_art.contains(' ') || trans_art.contains('▀') || trans_art.contains('▄'),
        "transparent pixels must composite onto white background"
    );
}

#[test]
fn auth_cli_qr_login_rejects_read_only_store_and_honors_stop_event() {
    use w2g_core::credentials::CredentialError;

    #[derive(Debug)]
    struct ReadOnlyStore;
    impl CredentialStore for ReadOnlyStore {
        fn get(&self, _key: CredentialKey) -> Result<Option<String>, CredentialError> {
            Ok(None)
        }
        fn set(&self, _key: CredentialKey, _value: &str) -> Result<(), CredentialError> {
            Err(CredentialError::StoreUnavailable("read-only".to_owned()))
        }
        fn delete(&self, _key: CredentialKey) -> Result<(), CredentialError> {
            Err(CredentialError::StoreUnavailable("read-only".to_owned()))
        }
        fn backend_label(&self) -> &'static str {
            "Linux mounted credential files"
        }
        fn source(&self) -> CredentialSource {
            CredentialSource::CredentialFile
        }
    }

    let stop = StopEvent::new();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let ro_err = cmd_auth_qr_login(&ReadOnlyStore, &stop, None, &mut out, &mut err)
        .unwrap_err()
        .to_string();
    assert!(ro_err.contains("read-only"), "{ro_err}");

    let mut png = Vec::new();
    image::RgbaImage::from_pixel(24, 24, image::Rgba([0, 0, 0, 255]))
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let store = MemoryCredentialStore::new();
    let baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    stop.set();
    let cancel_err = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&baseline, &png, &stop),
        || Ok(QrPollOutcome::Waiting),
        None,
        &mut out,
        &mut err,
    )
    .unwrap_err();
    assert!(cancel_err.to_string().contains("canceled"), "{cancel_err}");
}

#[test]
fn auth_cli_qr_login_discards_stale_result_on_clear_and_replace() {
    use w2g_weibo::qr_login::QrLoginResult;

    let (png, qr_serialized) = sample_qr_png_and_cookie();
    let store = MemoryCredentialStore::new();
    save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25Old").unwrap();
    let clear_baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    let stop = StopEvent::new();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let clear_err = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&clear_baseline, &png, &stop),
        || {
            delete_credential_from(&store, CredentialKey::WeiboCookie).unwrap();
            Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                qr_serialized.clone(),
                vec!["SUB".to_owned()],
            )))
        },
        Some(OutputFormat::Json),
        &mut out,
        &mut err,
    )
    .unwrap_err();
    assert!(clear_err.to_string().contains("discarded"), "{clear_err}");
    assert!(out.is_empty(), "stale QR must not write success JSON");
    assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);

    let replace_baseline =
        snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    let newer = "SUB=_2A25NewerManualLogin";
    out.clear();
    err.clear();
    let replace_err = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&replace_baseline, &png, &stop),
        || {
            save_credential_to(&store, CredentialKey::WeiboCookie, newer).unwrap();
            Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                qr_serialized.clone(),
                vec!["SUB".to_owned()],
            )))
        },
        Some(OutputFormat::Json),
        &mut out,
        &mut err,
    )
    .unwrap_err();
    assert!(
        replace_err.to_string().contains("discarded"),
        "{replace_err}"
    );
    assert!(out.is_empty(), "stale QR must not write success JSON");
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(newer)
    );
}

#[test]
fn auth_cli_qr_login_honors_post_confirm_cancel_and_allows_account_switch() {
    use w2g_weibo::qr_login::QrLoginResult;

    let (png, qr_serialized) = sample_qr_png_and_cookie();
    let store = MemoryCredentialStore::new();
    let newer = "SUB=_2A25ExistingManualAccount";
    save_credential_to(&store, CredentialKey::WeiboCookie, newer).unwrap();
    let cancel_baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    let stop = StopEvent::new();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let cancel_err = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&cancel_baseline, &png, &stop),
        || {
            stop.set();
            Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                qr_serialized.clone(),
                vec!["SUB".to_owned()],
            )))
        },
        Some(OutputFormat::Json),
        &mut out,
        &mut err,
    )
    .unwrap_err();
    assert!(cancel_err.to_string().contains("canceled"), "{cancel_err}");
    assert!(out.is_empty(), "canceled QR must not write success JSON");
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(newer)
    );

    // Deliberate switch to a new account succeeds when baseline stays unchanged.
    let fresh_stop = StopEvent::new();
    let switch_baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
    out.clear();
    err.clear();
    let code = cmd_auth_qr_login_loop(
        &store,
        qr_attempt(&switch_baseline, &png, &fresh_stop),
        || {
            Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                qr_serialized.clone(),
                vec!["SUB".to_owned()],
            )))
        },
        Some(OutputFormat::Json),
        &mut out,
        &mut err,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(qr_serialized.as_str())
    );
}
