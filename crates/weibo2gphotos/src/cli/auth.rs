//! CLI handlers for `weibo2gphotos auth` (status, stdin set, clear, Weibo QR login, and Google Embedded Setup login).

use std::io::{BufRead, Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::{ImageDecoder, ImageReader, Limits};
use serde::Serialize;
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, CredentialSource, CredentialStore,
    ResolvedCredential, delete_credential_from, save_credential_if_unchanged, save_credential_to,
    snapshot_credential_baseline,
};
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::auth::{extract_gp_auth_email, normalize_gp_auth_data};
use w2g_gphotos::embedded_auth::{
    EMBEDDED_SETUP_URL, VerifiedGooglePhotosAuth, connect_embedded_setup, normalize_oauth_token,
};
use w2g_weibo::qr_login::{
    DEFAULT_QR_POLL_INTERVAL, DEFAULT_QR_TIMEOUT, QrPollOutcome, WeiboQrSession,
};
use w2g_weibo::session::{normalize_weibo_cookie, personal_cookies, personal_login_id};

use crate::cli::{AuthClearTargetArg, AuthGoogleLoginArgs, AuthTargetArg, OutputFormat};
use crate::error::AppError;
use w2g_desktop::auth_probe::AuthProbe;
use w2g_desktop::runtime::{
    GoogleAccountDecision, GoogleCredentialSnapshot, acquire_google_auth_write_locks,
    evaluate_google_account_decision, probe_google_auth_locks_busy,
};
use w2g_desktop::types::ConnectionStatus;

/// Cap stdin reads for `auth set` so accidentally piping a large file fails safely.
const MAX_AUTH_STDIN_BYTES: u64 = 64 * 1024;

#[derive(Serialize)]
struct AuthServiceStatusJson<'a> {
    ok: bool,
    status: ConnectionStatus,
    source: CredentialSource,
    keyring_configured: bool,
    detail: &'a str,
}

#[derive(Serialize)]
struct AuthStatusJson<'a> {
    ok: bool,
    backend: &'a str,
    writable: bool,
    weibo: AuthServiceStatusJson<'a>,
    google_photos: AuthServiceStatusJson<'a>,
}

#[derive(Serialize)]
struct AuthSetJson<'a> {
    ok: bool,
    key: &'a str,
    backend: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kept_cookies: Option<&'a [String]>,
    dropped_count: usize,
    message: &'a str,
}

#[derive(Serialize)]
struct AuthClearJson<'a> {
    ok: bool,
    cleared: &'a [&'static str],
    backend: &'a str,
    message: &'a str,
}

#[derive(Serialize)]
struct AuthGoogleLoginJson<'a> {
    ok: bool,
    key: &'a str,
    backend: &'a str,
    email: &'a str,
    dry_run: bool,
    message: &'a str,
}

/// Inspect local credential readiness without sending credentials to either service.
pub(crate) fn cmd_auth_status(
    app_home: &Path,
    store: Arc<dyn CredentialStore>,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let writable = store.source() == CredentialSource::Keyring;
    let probe = AuthProbe::with_credential_store(app_home.to_path_buf(), store);
    let auth = probe.check_cached();
    if let Some(format) = format {
        let payload = AuthStatusJson {
            ok: true,
            backend: &auth.keyring_backend,
            writable,
            weibo: AuthServiceStatusJson {
                ok: auth.weibo_ok,
                status: auth.weibo_status,
                source: auth.weibo_source,
                keyring_configured: auth.weibo_keyring_configured,
                detail: &auth.weibo_detail,
            },
            google_photos: AuthServiceStatusJson {
                ok: auth.gp_auth_ok,
                status: auth.gp_auth_status,
                source: auth.gp_auth_source,
                keyring_configured: auth.gp_auth_keyring_configured,
                detail: &auth.gp_auth_detail,
            },
        };
        format.write(out, &payload)?;
    } else {
        let weibo_state = auth.weibo_status.label();
        let gp_state = auth.gp_auth_status.label();
        let access = if writable { "writable" } else { "not writable" };
        writeln!(
            out,
            "Credential backend: {} ({access})",
            auth.keyring_backend
        )?;
        writeln!(
            out,
            "Weibo           : {weibo_state} [{}] — {}",
            auth.weibo_source.label(),
            auth.weibo_detail
        )?;
        writeln!(
            out,
            "Google Photos   : {gp_state} [{}] — {}",
            auth.gp_auth_source.label(),
            auth.gp_auth_detail
        )?;
    }
    Ok(0)
}

/// Read one credential from `reader` (stdin), validate & normalize it, and save to `store`.
pub(crate) fn cmd_auth_set_with_reader(
    store: &dyn CredentialStore,
    target: AuthTargetArg,
    reader: &mut dyn BufRead,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let mut raw = String::new();
    let read_bytes = reader
        .take(MAX_AUTH_STDIN_BYTES + 1)
        .read_to_string(&mut raw)?;
    if read_bytes as u64 > MAX_AUTH_STDIN_BYTES {
        return Err(AppError::InvalidInput(format!(
            "Credential input on stdin exceeded the {MAX_AUTH_STDIN_BYTES}-byte safety limit."
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "No credential received on stdin. Pipe the value into stdin, or use `weibo2gphotos auth clear` to remove it."
                .to_owned(),
        ));
    }

    match target {
        AuthTargetArg::GpAuth => {
            let norm = normalize_gp_auth_data(trimmed)
                .map_err(AppError::InvalidInput)?
                .ok_or_else(|| {
                    AppError::InvalidInput(
                        "GP_AUTH_DATA is empty. Use `weibo2gphotos auth clear gp-auth` to remove it."
                            .to_owned(),
                    )
                })?;
            save_credential_to(store, CredentialKey::GpAuthData, &norm.serialized)?;
            let account = norm.email.as_deref().map_or_else(
                || "Google Photos".to_owned(),
                |e| format!("Google Photos ({e})"),
            );
            let msg = if norm.dropped_count > 0 {
                format!(
                    "Saved {account} to {} (stripped {} extra field(s)).",
                    store.backend_label(),
                    norm.dropped_count
                )
            } else {
                format!("Saved {account} to {}.", store.backend_label())
            };
            if let Some(format) = format {
                format.write(
                    out,
                    &AuthSetJson {
                        ok: true,
                        key: CredentialKey::GpAuthData.env_var(),
                        backend: store.backend_label(),
                        email: norm.email.as_deref(),
                        kept_cookies: None,
                        dropped_count: norm.dropped_count,
                        message: &msg,
                    },
                )?;
            } else {
                writeln!(out, "{msg}")?;
            }
        }
        AuthTargetArg::WeiboCookie => {
            let norm = normalize_weibo_cookie(trimmed)
                .map_err(|e| AppError::InvalidInput(e.to_string()))?
                .ok_or_else(|| {
                    AppError::InvalidInput(
                        "WEIBO_COOKIE is empty. Use `weibo2gphotos auth clear weibo-cookie` to remove it."
                            .to_owned(),
                    )
                })?;
            save_credential_to(store, CredentialKey::WeiboCookie, &norm.serialized)?;
            let kept = norm.kept_names.join(", ");
            let msg = if norm.dropped_count > 0 {
                format!(
                    "Saved Weibo cookie ({kept}) to {} (stripped {} non-essential cookie(s)).",
                    store.backend_label(),
                    norm.dropped_count
                )
            } else {
                format!("Saved Weibo cookie ({kept}) to {}.", store.backend_label())
            };
            if let Some(format) = format {
                format.write(
                    out,
                    &AuthSetJson {
                        ok: true,
                        key: CredentialKey::WeiboCookie.env_var(),
                        backend: store.backend_label(),
                        email: None,
                        kept_cookies: Some(&norm.kept_names),
                        dropped_count: norm.dropped_count,
                        message: &msg,
                    },
                )?;
            } else {
                writeln!(out, "{msg}")?;
            }
        }
    }
    Ok(0)
}

/// Remove one or both credentials from the OS keyring.
pub(crate) fn cmd_auth_clear(
    store: &dyn CredentialStore,
    target: AuthClearTargetArg,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let keys: &[CredentialKey] = match target {
        AuthClearTargetArg::GpAuth => &[CredentialKey::GpAuthData],
        AuthClearTargetArg::WeiboCookie => &[CredentialKey::WeiboCookie],
        AuthClearTargetArg::All => &[CredentialKey::GpAuthData, CredentialKey::WeiboCookie],
    };
    let mut cleared = Vec::with_capacity(keys.len());
    for &key in keys {
        delete_credential_from(store, key)?;
        cleared.push(key.env_var());
    }
    let msg = format!(
        "Cleared {} from {}.",
        cleared.join(", "),
        store.backend_label()
    );
    if let Some(format) = format {
        format.write(
            out,
            &AuthClearJson {
                ok: true,
                cleared: &cleared,
                backend: store.backend_label(),
                message: &msg,
            },
        )?;
    } else {
        writeln!(out, "{msg}")?;
    }
    Ok(0)
}

/// Render a QR PNG/image into Unicode half-block rows (`▀`, `▄`, `█`, ` `) for terminal scanning.
///
/// Uses ANSI black-on-bright-white styling with a clean quiet zone so phone cameras scan
/// reliably on both dark and light terminals without extra crate dependencies.
fn render_qr_png_for_terminal(bytes: &[u8]) -> Result<String, AppError> {
    const QUIET: usize = 2;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| AppError::InvalidInput(format!("Could not decode Weibo QR image: {e}")))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| AppError::InvalidInput(format!("Could not decode Weibo QR image: {e}")))?;
    limits.reserve(decoder.total_bytes()).map_err(|e| {
        AppError::InvalidInput(format!("Weibo QR image exceeded memory limit: {e}"))
    })?;
    decoder
        .set_limits(limits)
        .map_err(|e| AppError::InvalidInput(format!("Could not decode Weibo QR image: {e}")))?;
    let rgba = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| AppError::InvalidInput(format!("Could not decode Weibo QR image: {e}")))?
        .to_rgba8();
    let (width, height) = rgba.dimensions();
    let img = image::GrayImage::from_fn(width, height, |px_x, px_y| {
        let [red, green, blue, alpha] = rgba.get_pixel(px_x, px_y).0;
        let luma = (u32::from(red) * 299 + u32::from(green) * 587 + u32::from(blue) * 114) / 1000;
        let alpha_u32 = u32::from(alpha);
        let composited = (luma * alpha_u32 + 255 * (255 - alpha_u32)) / 255;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "composited luminance is strictly within 0..=255"
        )]
        image::Luma([composited as u8])
    });

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0_u32, 0_u32);
    for (x, y, px) in img.enumerate_pixels() {
        if px.0[0] < 160 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let cropped = if min_x < max_x && min_y < max_y {
        image::imageops::crop_imm(&img, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
            .to_image()
    } else {
        img
    };

    let (cw, ch) = cropped.dimensions();
    let modules = detect_qr_module_count(&cropped).unwrap_or(41);
    let side = modules + QUIET * 2;
    let mut matrix = vec![vec![false; side]; side];
    let step_x = f64::from(cw) / modules as f64;
    let step_y = f64::from(ch) / modules as f64;
    for y in 0..modules {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "module center coordinate is strictly within [0, ch)"
        )]
        let py = (((y as f64) + 0.5) * step_y).floor().min(f64::from(ch - 1)) as u32;
        for x in 0..modules {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "module center coordinate is strictly within [0, cw)"
            )]
            let px = (((x as f64) + 0.5) * step_x).floor().min(f64::from(cw - 1)) as u32;
            matrix[y + QUIET][x + QUIET] = cropped.get_pixel(px, py).0[0] < 150;
        }
    }

    let mut out = String::new();
    let mut y = 0;
    while y < side {
        out.push_str("\x1b[30;107m");
        for x in 0..side {
            let top = matrix[y][x];
            let bottom = y + 1 < side && matrix[y + 1][x];
            let ch = match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push_str("\x1b[0m\n");
        y += 2;
    }
    Ok(out)
}

/// Infer the exact QR module count (`4 * version + 17`) from the 7-module top-left finder pattern.
fn detect_qr_module_count(cropped: &image::GrayImage) -> Option<usize> {
    let (cw, ch) = cropped.dimensions();
    if cw < 21 || ch < 21 || cw.abs_diff(ch) > 2 {
        return None;
    }
    let scan_rows = ch.min(4);
    let finder_run = (0..scan_rows)
        .map(|y| {
            let start = (0..cw.min(2))
                .find(|&x| cropped.get_pixel(x, y).0[0] < 160)
                .unwrap_or(cw);
            (start..cw)
                .take_while(|&x| cropped.get_pixel(x, y).0[0] < 160)
                .count()
        })
        .max()
        .unwrap_or(0);
    if finder_run < 7 || finder_run >= cw as usize {
        return None;
    }
    let module_px = finder_run as f64 / 7.0;
    let estimated = f64::from(cw) / module_px;
    let snapped = 17.0 + 4.0 * ((estimated - 17.0) / 4.0).round();
    if !(21.0..=77.0).contains(&snapped) || (estimated - snapped).abs() > 2.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "snapped is already range-checked to 21.0..=77.0"
    )]
    Some(snapped as usize)
}

/// Sign in to Weibo by scanning a QR code and save the resulting personal cookies to `store`.
pub(crate) fn cmd_auth_qr_login(
    store: &dyn CredentialStore,
    stop: &StopEvent,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, AppError> {
    if store.source() != CredentialSource::Keyring {
        return Err(AppError::InvalidInput(format!(
            "{} is read-only; update WEIBO_COOKIE at its source instead.",
            store.backend_label()
        )));
    }
    if stop.is_set() {
        return Err(AppError::Weibo(w2g_weibo::models::WeiboError::aborted(
            "Weibo QR sign-in canceled.",
        )));
    }
    let baseline = snapshot_credential_baseline(store, CredentialKey::WeiboCookie)?;
    let session = WeiboQrSession::start(Some(stop))?;
    let qr_bytes = session.qr_image_bytes().to_vec();
    cmd_auth_qr_login_loop(
        store,
        QrLoginAttempt {
            baseline: &baseline,
            qr_image_bytes: &qr_bytes,
            stop,
            poll_interval: DEFAULT_QR_POLL_INTERVAL,
            timeout: DEFAULT_QR_TIMEOUT,
        },
        || session.poll(Some(stop)),
        format,
        out,
        err,
    )
}

#[derive(Clone, Copy)]
struct QrLoginAttempt<'a> {
    baseline: &'a CredentialBaseline,
    qr_image_bytes: &'a [u8],
    stop: &'a StopEvent,
    poll_interval: Duration,
    timeout: Duration,
}

fn cmd_auth_qr_login_loop(
    store: &dyn CredentialStore,
    attempt: QrLoginAttempt<'_>,
    mut poll_once: impl FnMut() -> Result<QrPollOutcome, w2g_weibo::models::WeiboError>,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, AppError> {
    if store.source() != CredentialSource::Keyring {
        return Err(AppError::InvalidInput(format!(
            "{} is read-only; update WEIBO_COOKIE at its source instead.",
            store.backend_label()
        )));
    }
    let qr_art = render_qr_png_for_terminal(attempt.qr_image_bytes)?;
    writeln!(
        err,
        "Open the Weibo mobile app and scan this QR code to sign in (Ctrl+C to cancel):\n"
    )?;
    write!(err, "{qr_art}")?;
    writeln!(err, "\nWaiting for scan...")?;
    let _ = err.flush();

    let deadline = Instant::now() + attempt.timeout;
    let mut announced_scanned = false;
    let result = loop {
        if attempt.stop.is_set() {
            return Err(AppError::Weibo(w2g_weibo::models::WeiboError::aborted(
                "Weibo QR sign-in canceled.",
            )));
        }
        if Instant::now() >= deadline {
            return Err(AppError::InvalidInput(
                "Weibo QR sign-in timed out before confirmation. Run `weibo2gphotos auth qr-login` again."
                    .to_owned(),
            ));
        }
        match poll_once()? {
            QrPollOutcome::Waiting => {}
            QrPollOutcome::Scanned => {
                if !announced_scanned {
                    writeln!(err, "QR scanned. Confirm sign-in on your phone...")?;
                    let _ = err.flush();
                    announced_scanned = true;
                }
            }
            QrPollOutcome::Expired => {
                return Err(AppError::InvalidInput(
                    "Weibo QR code expired before confirmation. Run `weibo2gphotos auth qr-login` again."
                        .to_owned(),
                ));
            }
            QrPollOutcome::Confirmed(result) => break result,
        }
        if attempt.stop.wait_timeout(attempt.poll_interval) {
            return Err(AppError::Weibo(w2g_weibo::models::WeiboError::aborted(
                "Weibo QR sign-in canceled.",
            )));
        }
    };

    if attempt.stop.is_set() {
        return Err(AppError::Weibo(w2g_weibo::models::WeiboError::aborted(
            "Weibo QR sign-in canceled.",
        )));
    }
    let cookies = personal_cookies(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: Some(result.serialized().to_owned()),
    })
    .map_err(|e| AppError::InvalidInput(e.to_string()))?;
    match save_credential_if_unchanged(
        store,
        CredentialKey::WeiboCookie,
        attempt.baseline,
        result.serialized(),
        Some(attempt.stop),
    )? {
        ConditionalSaveOutcome::Saved => {}
        ConditionalSaveOutcome::Stale => {
            return Err(AppError::InvalidInput(
                "Weibo credentials changed while QR sign-in was in progress. The pending QR sign-in was discarded."
                    .to_owned(),
            ));
        }
        ConditionalSaveOutcome::Canceled => {
            return Err(AppError::Weibo(w2g_weibo::models::WeiboError::aborted(
                "Weibo QR sign-in canceled.",
            )));
        }
    }
    if let Some(login) = personal_login_id(&cookies) {
        login.set_rejected(false);
    }

    let kept = result.kept_names().join(", ");
    let msg = format!(
        "Signed in to Weibo via QR ({kept}) and saved to {}.",
        store.backend_label()
    );
    if let Some(format) = format {
        format.write(
            out,
            &AuthSetJson {
                ok: true,
                key: CredentialKey::WeiboCookie.env_var(),
                backend: store.backend_label(),
                email: None,
                kept_cookies: Some(result.kept_names()),
                dropped_count: 0,
                message: &msg,
            },
        )?;
    } else {
        writeln!(out, "{msg}")?;
    }
    Ok(0)
}

/// Exchange a Google Embedded Setup `oauth_token` read from `reader`, verify live Google Photos
/// access, enforce shared-keyring/lock guards, and save atomically to `store` (unless `--dry-run`).
pub(crate) fn cmd_auth_google_login_with_reader(
    store: &dyn CredentialStore,
    app_home: &Path,
    db_path: &Path,
    args: &AuthGoogleLoginArgs,
    reader: &mut dyn BufRead,
    stop: &StopEvent,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    cmd_auth_google_login_with(
        store,
        GoogleLoginPaths { app_home, db_path },
        args,
        reader,
        stop,
        |oauth_token, stop_event| connect_embedded_setup(oauth_token, "", Some(stop_event)),
        format,
        out,
    )
}

#[derive(Clone, Copy)]
struct GoogleLoginPaths<'a> {
    app_home: &'a Path,
    db_path: &'a Path,
}

fn read_oauth_token_from_stdin(reader: &mut dyn BufRead) -> Result<String, AppError> {
    let mut raw = String::new();
    let read_bytes = reader
        .take(MAX_AUTH_STDIN_BYTES + 1)
        .read_to_string(&mut raw)?;
    if read_bytes as u64 > MAX_AUTH_STDIN_BYTES {
        return Err(AppError::InvalidInput(format!(
            "Credential input on stdin exceeded the {MAX_AUTH_STDIN_BYTES}-byte safety limit."
        )));
    }
    if raw.trim().is_empty() {
        return Err(AppError::InvalidInput(format!(
            "No oauth_token received on stdin. Sign in at {EMBEDDED_SETUP_URL}, copy the oauth_token cookie value from accounts.google.com, and pipe it into `weibo2gphotos auth google-login`."
        )));
    }
    normalize_oauth_token(&raw).map_err(|err| AppError::InvalidInput(err.to_string()))
}

fn persist_google_login(
    store: &dyn CredentialStore,
    paths: GoogleLoginPaths<'_>,
    baseline: &CredentialBaseline,
    verified: &VerifiedGooglePhotosAuth,
    stop: &StopEvent,
) -> Result<String, AppError> {
    let _write_locks = acquire_google_auth_write_locks(paths.db_path, paths.app_home)
        .map_err(AppError::InvalidInput)?;
    let snapshot = GoogleCredentialSnapshot::from_baseline(baseline);
    if let GoogleAccountDecision::Blocked(reason) =
        evaluate_google_account_decision(&snapshot, verified.email(), paths.db_path, false)
    {
        return Err(AppError::InvalidInput(reason));
    }
    match save_credential_if_unchanged(
        store,
        CredentialKey::GpAuthData,
        baseline,
        verified.serialized(),
        Some(stop),
    )? {
        ConditionalSaveOutcome::Saved => {}
        ConditionalSaveOutcome::Stale => {
            return Err(AppError::InvalidInput(
                "Google Photos credentials changed while sign-in was in progress. The pending sign-in was discarded."
                    .to_owned(),
            ));
        }
        ConditionalSaveOutcome::Canceled => {
            return Err(AppError::GPhotos(w2g_gphotos::error::RpcError::Aborted(
                "Google Photos connection canceled.".to_owned(),
            )));
        }
    }
    CredentialKey::GpAuthData
        .login_id(verified.serialized())
        .set_rejected(false);
    Ok(format!(
        "Connected Google Photos ({}) and saved to {}.",
        verified.email(),
        store.backend_label()
    ))
}

fn write_google_login_output(
    store: &dyn CredentialStore,
    verified: &VerifiedGooglePhotosAuth,
    dry_run: bool,
    msg: &str,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<(), AppError> {
    if let Some(format) = format {
        format.write(
            out,
            &AuthGoogleLoginJson {
                ok: true,
                key: CredentialKey::GpAuthData.env_var(),
                backend: store.backend_label(),
                email: verified.email(),
                dry_run,
                message: msg,
            },
        )?;
    } else {
        writeln!(out, "{msg}")?;
    }
    Ok(())
}

fn format_dry_run_google_login(verified_email: &str, decision: GoogleAccountDecision) -> String {
    match decision {
        GoogleAccountDecision::Blocked(reason) => format!(
            "Verified Google Photos access for {verified_email} (dry run; saving currently blocked: {reason})"
        ),
        GoogleAccountDecision::ConnectFresh | GoogleAccountDecision::RefreshSameAccount => format!(
            "Verified Google Photos access for {verified_email} (dry run; keyring unchanged)."
        ),
    }
}

fn cmd_auth_google_login_with(
    store: &dyn CredentialStore,
    paths: GoogleLoginPaths<'_>,
    args: &AuthGoogleLoginArgs,
    reader: &mut dyn BufRead,
    stop: &StopEvent,
    verify: impl FnOnce(
        &str,
        &StopEvent,
    ) -> Result<VerifiedGooglePhotosAuth, w2g_gphotos::error::RpcError>,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    if !args.dry_run && store.source() != CredentialSource::Keyring {
        return Err(AppError::InvalidInput(format!(
            "{} is read-only; update GP_AUTH_DATA at its source instead.",
            store.backend_label()
        )));
    }
    if stop.is_set() {
        return Err(AppError::GPhotos(w2g_gphotos::error::RpcError::Aborted(
            "Google Photos connection canceled.".to_owned(),
        )));
    }

    let normalized_token = read_oauth_token_from_stdin(reader)?;
    let (baseline, snapshot) = if args.dry_run {
        let saved = store
            .get(CredentialKey::GpAuthData)?
            .filter(|value| !value.is_empty());
        let prior_history = store.source() == CredentialSource::Keyring
            && store.key_revision(CredentialKey::GpAuthData)? > 0;
        let snapshot = GoogleCredentialSnapshot {
            existing_email: saved.as_deref().and_then(extract_gp_auth_email),
            has_existing_value: saved.is_some(),
            prior_history,
        };
        (None, snapshot)
    } else {
        let baseline = snapshot_credential_baseline(store, CredentialKey::GpAuthData)?;
        let snapshot = GoogleCredentialSnapshot::from_baseline(&baseline);
        (Some(baseline), snapshot)
    };

    let verified = verify(&normalized_token, stop)?;
    if stop.is_set() {
        return Err(AppError::GPhotos(w2g_gphotos::error::RpcError::Aborted(
            "Google Photos connection canceled.".to_owned(),
        )));
    }

    if let Some(expected) = args
        .expect_email
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && !expected.eq_ignore_ascii_case(verified.email())
    {
        return Err(AppError::InvalidInput(format!(
            "Verified Google Photos account is {}, which does not match --expect-email {expected}. Existing credentials were left unchanged.",
            verified.email()
        )));
    }

    let msg = match baseline.as_ref() {
        None => {
            let decision = evaluate_google_account_decision(
                &snapshot,
                verified.email(),
                paths.db_path,
                probe_google_auth_locks_busy(paths.db_path, paths.app_home),
            );
            format_dry_run_google_login(verified.email(), decision)
        }
        Some(baseline) => persist_google_login(store, paths, baseline, &verified, stop)?,
    };

    write_google_login_output(store, &verified, args.dry_run, &msg, format, out)?;
    Ok(0)
}

#[cfg(test)]
mod tests;
