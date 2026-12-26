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
use crate::desktop::auth_probe::AuthProbe;
use crate::desktop::runtime::{
    GoogleAccountDecision, acquire_google_auth_write_locks, evaluate_google_account_decision,
    probe_google_auth_locks_busy,
};
use crate::desktop::types::ConnectionStatus;
use crate::error::AppError;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    replaced_email: Option<&'a str>,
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
/// access, enforce account-state/lock guards, and save atomically to `store` (unless `--dry-run`).
pub(crate) fn cmd_auth_google_login_with_reader(
    store: &dyn CredentialStore,
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    args: &AuthGoogleLoginArgs,
    reader: &mut dyn BufRead,
    stop: &StopEvent,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    cmd_auth_google_login_with(
        store,
        GoogleLoginPaths {
            app_home,
            config_path,
            db_path,
        },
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
    config_path: &'a Path,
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
    existing_email: Option<&str>,
    verified: &VerifiedGooglePhotosAuth,
    allow_replace: bool,
    stop: &StopEvent,
) -> Result<(String, Option<String>), AppError> {
    let _write_locks = acquire_google_auth_write_locks(paths.db_path, paths.app_home)
        .map_err(AppError::InvalidInput)?;
    let replaced_email = match evaluate_google_account_decision(
        existing_email,
        verified.email(),
        paths.db_path,
        paths.config_path,
        false,
    ) {
        GoogleAccountDecision::Blocked(reason) => return Err(AppError::InvalidInput(reason)),
        GoogleAccountDecision::ReplaceCleanLibrary { previous_email } => {
            if !allow_replace {
                return Err(AppError::InvalidInput(format!(
                    "Google Photos is already connected as {previous_email}, not {}. Re-run with --replace to switch accounts on this clean library.",
                    verified.email()
                )));
            }
            Some(previous_email)
        }
        GoogleAccountDecision::ConnectFresh | GoogleAccountDecision::RefreshSameAccount => None,
    };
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
    let msg = match replaced_email.as_deref() {
        Some(previous) => format!(
            "Connected Google Photos ({}, replaced {previous}) and saved to {}.",
            verified.email(),
            store.backend_label()
        ),
        None => format!(
            "Connected Google Photos ({}) and saved to {}.",
            verified.email(),
            store.backend_label()
        ),
    };
    Ok((msg, replaced_email))
}

fn write_google_login_output(
    store: &dyn CredentialStore,
    verified: &VerifiedGooglePhotosAuth,
    replaced_email: Option<&str>,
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
                replaced_email,
                dry_run,
                message: msg,
            },
        )?;
    } else {
        writeln!(out, "{msg}")?;
    }
    Ok(())
}

fn format_dry_run_google_login(
    verified_email: &str,
    decision: GoogleAccountDecision,
) -> (String, Option<String>) {
    match decision {
        GoogleAccountDecision::ReplaceCleanLibrary { previous_email } => (
            format!(
                "Verified Google Photos access for {verified_email} (dry run; would replace {previous_email}, keyring unchanged)."
            ),
            Some(previous_email),
        ),
        GoogleAccountDecision::Blocked(reason) => (
            format!(
                "Verified Google Photos access for {verified_email} (dry run; saving currently blocked: {reason})"
            ),
            None,
        ),
        GoogleAccountDecision::ConnectFresh | GoogleAccountDecision::RefreshSameAccount => (
            format!(
                "Verified Google Photos access for {verified_email} (dry run; keyring unchanged)."
            ),
            None,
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
    let (baseline, existing_email) = if args.dry_run {
        let email = store
            .get(CredentialKey::GpAuthData)?
            .and_then(|saved| extract_gp_auth_email(&saved));
        (None, email)
    } else {
        let baseline = snapshot_credential_baseline(store, CredentialKey::GpAuthData)?;
        let email = baseline.map_value(extract_gp_auth_email).flatten();
        (Some(baseline), email)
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

    let (msg, replaced_email) = match baseline.as_ref() {
        None => {
            let decision = evaluate_google_account_decision(
                existing_email.as_deref(),
                verified.email(),
                paths.db_path,
                paths.config_path,
                probe_google_auth_locks_busy(paths.db_path, paths.app_home),
            );
            format_dry_run_google_login(verified.email(), decision)
        }
        Some(baseline) => persist_google_login(
            store,
            paths,
            baseline,
            existing_email.as_deref(),
            &verified,
            args.replace,
            stop,
        )?,
    };

    write_google_login_output(
        store,
        &verified,
        replaced_email.as_deref(),
        args.dry_run,
        &msg,
        format,
        out,
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::Value;
    use tempfile::TempDir;
    use w2g_core::credentials::MemoryCredentialStore;
    use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;

    use super::*;

    fn sample_gp_auth() -> String {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|k| {
                if *k == "Email" {
                    "Email=sample%40example.com".to_owned()
                } else {
                    format!("{k}=v")
                }
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    #[test]
    fn auth_cli_set_status_and_clear_roundtrip_without_leaking_secrets() {
        let dir = TempDir::new().unwrap();
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());

        // Set Weibo cookie with extra tracking cookies via stdin.
        let mut out = Vec::new();
        let mut reader = Cursor::new(
            "Cookie: SINAGLOBAL=1; SUB=_2A25SecretSub; SUBP=0033SecretSubp; UOR=ref; WBPSESS=sess1;\n",
        );
        let code = cmd_auth_set_with_reader(
            store.as_ref(),
            AuthTargetArg::WeiboCookie,
            &mut reader,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap();
        assert_eq!(code, 0);
        let txt = String::from_utf8(out).unwrap();
        assert!(!txt.contains("_2A25SecretSub"), "leaked secret: {txt}");
        let json: Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["key"], "WEIBO_COOKIE");
        assert_eq!(json["dropped_count"], 2);
        assert_eq!(
            json["kept_cookies"],
            serde_json::json!(["SUB", "SUBP", "WBPSESS"])
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25SecretSub; SUBP=0033SecretSubp; WBPSESS=sess1")
        );

        // Set GP_AUTH_DATA with extra unused query key via stdin.
        let mut gp_out = Vec::new();
        let gp_input = format!("{}&unused=dropme\n", sample_gp_auth());
        let mut gp_reader = Cursor::new(gp_input);
        let gp_code = cmd_auth_set_with_reader(
            store.as_ref(),
            AuthTargetArg::GpAuth,
            &mut gp_reader,
            Some(OutputFormat::Json),
            &mut gp_out,
        )
        .unwrap();
        assert_eq!(gp_code, 0);
        let gp_json: Value = serde_json::from_slice(&gp_out).unwrap();
        assert_eq!(gp_json["ok"], true);
        assert_eq!(gp_json["email"], "sample@example.com");
        assert_eq!(gp_json["dropped_count"], 1);

        // Inspect status JSON.
        let mut status_out = Vec::new();
        let status_code = cmd_auth_status(
            dir.path(),
            Arc::clone(&store),
            Some(OutputFormat::Json),
            &mut status_out,
        )
        .unwrap();
        assert_eq!(status_code, 0);
        let status_txt = String::from_utf8(status_out).unwrap();
        assert!(!status_txt.contains("_2A25SecretSub"));
        let status_json: Value = serde_json::from_str(&status_txt).unwrap();
        assert_eq!(status_json["ok"], true);
        assert_eq!(status_json["writable"], true);
        assert_eq!(status_json["weibo"]["source"], "keyring");
        assert_eq!(status_json["weibo"]["keyring_configured"], true);
        assert_eq!(status_json["google_photos"]["keyring_configured"], true);

        // Clear all credentials.
        let mut clear_out = Vec::new();
        let clear_code = cmd_auth_clear(
            store.as_ref(),
            AuthClearTargetArg::All,
            Some(OutputFormat::Json),
            &mut clear_out,
        )
        .unwrap();
        assert_eq!(clear_code, 0);
        let clear_json: Value = serde_json::from_slice(&clear_out).unwrap();
        assert_eq!(
            clear_json["cleared"],
            serde_json::json!(["GP_AUTH_DATA", "WEIBO_COOKIE"])
        );
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);
        assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);
    }

    #[test]
    fn auth_status_uses_the_same_states_in_text_and_json() {
        if std::env::var_os("WEIBO_COOKIE").is_some() || std::env::var_os("GP_AUTH_DATA").is_some()
        {
            return;
        }
        let dir = TempDir::new().unwrap();
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        store
            .set(CredentialKey::WeiboCookie, "SUB=example_cli")
            .unwrap();
        store
            .set(CredentialKey::GpAuthData, "Token=partial")
            .unwrap();
        let mut out = Vec::new();
        cmd_auth_status(
            dir.path(),
            Arc::clone(&store),
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap();
        let status: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(status["weibo"]["status"], "configured");
        assert_eq!(status["google_photos"]["status"], "invalid");
        out.clear();
        cmd_auth_status(dir.path(), store, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Configured [Keyring]"));
        assert!(text.contains("Invalid [Keyring]"));
        assert!(!text.contains("example_cli"));
    }

    #[test]
    fn auth_cli_set_rejects_empty_invalid_and_oversized_stdin() {
        let store = MemoryCredentialStore::new();
        let mut out = Vec::new();

        let mut empty = Cursor::new("   \n");
        let empty_err = cmd_auth_set_with_reader(
            &store,
            AuthTargetArg::WeiboCookie,
            &mut empty,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap_err();
        assert!(empty_err.to_string().contains("No credential received"));

        let mut bad_wb = Cursor::new("SUBP=0033only_no_sub\n");
        let bad_err = cmd_auth_set_with_reader(
            &store,
            AuthTargetArg::WeiboCookie,
            &mut bad_wb,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap_err();
        assert!(bad_err.to_string().contains("Invalid WEIBO_COOKIE"));

        let huge = "a".repeat((MAX_AUTH_STDIN_BYTES + 16) as usize);
        let mut huge_reader = Cursor::new(huge);
        let huge_err = cmd_auth_set_with_reader(
            &store,
            AuthTargetArg::GpAuth,
            &mut huge_reader,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap_err();
        assert!(huge_err.to_string().contains("safety limit"));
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

    fn sample_qr_png_and_cookie() -> (Vec<u8>, String) {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(24, 24, image::Rgba([0, 0, 0, 255]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let serialized = serde_json::json!([
            {
                "name": "SUB",
                "value": "_2A25CliQrNewSession",
                "domain": ".weibo.com",
                "path": "/",
                "expires": 4_102_444_800.0,
                "secure": true,
                "httpOnly": true
            }
        ])
        .to_string();
        (png, serialized)
    }

    #[test]
    fn auth_cli_qr_login_discards_stale_result_on_clear_and_replace() {
        use w2g_weibo::qr_login::QrLoginResult;

        let (png, qr_serialized) = sample_qr_png_and_cookie();
        let store = MemoryCredentialStore::new();
        save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25Old").unwrap();
        let clear_baseline =
            snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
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
        let cancel_baseline =
            snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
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
        let switch_baseline =
            snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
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

    fn sample_gp_auth_for(email: &str, token: &str) -> String {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|k| match *k {
                "Email" => format!("Email={}", email.replace('@', "%40")),
                "Token" => format!("Token={token}"),
                other => format!("{other}=v"),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    fn google_login_args(
        expect_email: Option<&str>,
        replace: bool,
        dry_run: bool,
    ) -> AuthGoogleLoginArgs {
        AuthGoogleLoginArgs {
            expect_email: expect_email.map(str::to_owned),
            replace,
            dry_run,
            output: crate::cli::OutputArgs::default(),
        }
    }

    fn test_google_paths(dir: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
        (
            dir.path().join("config.toml"),
            dir.path().join("state.sqlite3"),
        )
    }

    #[test]
    fn auth_cli_google_login_verifies_dry_run_saves_and_formats_toon() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliCanaryToken123";
        const MASTER_CANARY: &str = "aas_et/SyntheticCliMasterToken987";

        let dir = TempDir::new().unwrap();
        let (config_path, db_path) = test_google_paths(&dir);
        let paths = GoogleLoginPaths {
            app_home: dir.path(),
            config_path: &config_path,
            db_path: &db_path,
        };
        let store = MemoryCredentialStore::new();
        let stop = StopEvent::new();
        let first_cred = sample_gp_auth_for("first@example.com", MASTER_CANARY);
        let verified_first =
            VerifiedGooglePhotosAuth::from_verified_credential(&first_cred).unwrap();

        // 1. Dry-run verifies without modifying keyring or leaking secrets.
        let mut out = Vec::new();
        let mut reader = Cursor::new(format!("oauth_token={OAUTH_CANARY}\n"));
        let dry_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(Some("FIRST@example.com"), false, true),
            &mut reader,
            &stop,
            |token, _| {
                assert_eq!(token, OAUTH_CANARY);
                Ok(verified_first.clone())
            },
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap();
        assert_eq!(dry_code, 0);
        let dry_txt = String::from_utf8(out).unwrap();
        assert!(!dry_txt.contains(OAUTH_CANARY), "{dry_txt}");
        assert!(!dry_txt.contains(MASTER_CANARY), "{dry_txt}");
        let dry_json: Value = serde_json::from_str(&dry_txt).unwrap();
        assert_eq!(dry_json["ok"], true);
        assert_eq!(dry_json["dry_run"], true);
        assert_eq!(dry_json["email"], "first@example.com");
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

        // 2. Real save stores canonical credential and clears any previous rejection marker.
        let login = CredentialKey::GpAuthData.login_id(verified_first.serialized());
        login.set_rejected(true);
        let mut save_out = Vec::new();
        let mut save_reader = Cursor::new(OAUTH_CANARY);
        let save_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut save_reader,
            &stop,
            |_, _| Ok(verified_first.clone()),
            Some(OutputFormat::Json),
            &mut save_out,
        )
        .unwrap();
        assert_eq!(save_code, 0);
        assert!(!login.is_rejected());
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(verified_first.serialized())
        );

        // 3. TOON output emits structured report without leaking tokens.
        let mut toon_out = Vec::new();
        let mut toon_reader = Cursor::new(OAUTH_CANARY);
        let toon_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, true),
            &mut toon_reader,
            &stop,
            |_, _| Ok(verified_first.clone()),
            Some(OutputFormat::Toon),
            &mut toon_out,
        )
        .unwrap();
        assert_eq!(toon_code, 0);
        let toon_txt = String::from_utf8(toon_out).unwrap();
        assert!(toon_txt.contains("first@example.com"), "{toon_txt}");
        assert!(!toon_txt.contains(OAUTH_CANARY), "{toon_txt}");
        assert!(!toon_txt.contains(MASTER_CANARY), "{toon_txt}");
    }

    #[test]
    fn auth_cli_google_login_enforces_expect_email_and_replace_guards() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliGuardToken123";

        let dir = TempDir::new().unwrap();
        let (config_path, db_path) = test_google_paths(&dir);
        let paths = GoogleLoginPaths {
            app_home: dir.path(),
            config_path: &config_path,
            db_path: &db_path,
        };
        let store = MemoryCredentialStore::new();
        let stop = StopEvent::new();
        let first_cred = sample_gp_auth_for("first@example.com", "aas_et/FirstToken");
        let verified_first =
            VerifiedGooglePhotosAuth::from_verified_credential(&first_cred).unwrap();
        save_credential_to(
            &store,
            CredentialKey::GpAuthData,
            verified_first.serialized(),
        )
        .unwrap();

        // 1. Mismatched --expect-email leaves existing credential untouched.
        let mut mismatch_out = Vec::new();
        let mut mismatch_reader = Cursor::new(OAUTH_CANARY);
        let mismatch_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(Some("expected@example.com"), true, false),
            &mut mismatch_reader,
            &stop,
            |_, _| Ok(verified_first.clone()),
            Some(OutputFormat::Json),
            &mut mismatch_out,
        )
        .unwrap_err()
        .to_string();
        assert!(
            mismatch_err.contains("does not match --expect-email"),
            "{mismatch_err}"
        );
        assert_eq!(mismatch_out, b"");

        // 2. Switching to a different account on a clean library requires --replace.
        let second_cred = sample_gp_auth_for("second@example.com", "aas_et/SecondToken");
        let verified_second =
            VerifiedGooglePhotosAuth::from_verified_credential(&second_cred).unwrap();
        let mut blocked_out = Vec::new();
        let mut blocked_reader = Cursor::new(OAUTH_CANARY);
        let blocked_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut blocked_reader,
            &stop,
            |_, _| Ok(verified_second.clone()),
            Some(OutputFormat::Json),
            &mut blocked_out,
        )
        .unwrap_err()
        .to_string();
        assert!(blocked_err.contains("--replace"), "{blocked_err}");
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(verified_first.serialized())
        );

        // 3. Passing --replace switches accounts on a clean library and records replaced_email.
        let mut switch_out = Vec::new();
        let mut switch_reader = Cursor::new(OAUTH_CANARY);
        let switch_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut switch_reader,
            &stop,
            |_, _| Ok(verified_second.clone()),
            Some(OutputFormat::Json),
            &mut switch_out,
        )
        .unwrap();
        assert_eq!(switch_code, 0);
        let switch_json: Value = serde_json::from_slice(&switch_out).unwrap();
        assert_eq!(switch_json["email"], "second@example.com");
        assert_eq!(switch_json["replaced_email"], "first@example.com");
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(verified_second.serialized())
        );
    }

    #[test]
    fn auth_cli_google_login_blocks_unproven_switch_on_populated_library_schedule_or_lock() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliStateGuard123";

        let dir = TempDir::new().unwrap();
        let (config_path, db_path) = test_google_paths(&dir);
        let paths = GoogleLoginPaths {
            app_home: dir.path(),
            config_path: &config_path,
            db_path: &db_path,
        };
        let store = MemoryCredentialStore::new();
        let stop = StopEvent::new();
        let first = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
            "first@example.com",
            "aas_et/first_1",
        ))
        .unwrap();
        let first_refresh = VerifiedGooglePhotosAuth::from_verified_credential(
            &sample_gp_auth_for("first@example.com", "aas_et/first_2"),
        )
        .unwrap();
        let second = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
            "second@example.com",
            "aas_et/second_1",
        ))
        .unwrap();
        save_credential_to(&store, CredentialKey::GpAuthData, first.serialized()).unwrap();

        // 1. Clean library with enabled auto_sync blocks --replace.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = true\nauto_sync_interval_hours = 6\n",
        )
        .unwrap();
        let mut out = Vec::new();
        let mut r1 = Cursor::new(OAUTH_CANARY);
        let sched_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut r1,
            &stop,
            |_, _| Ok(second.clone()),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(sched_err.contains("Disable scheduled"), "{sched_err}");

        // 2. Populated library blocks --replace to a different account and Clear-then-Connect.
        std::fs::write(&config_path, "[desktop]\nauto_sync_enabled = false\n").unwrap();
        let db = w2g_db::SyncDatabase::open(&db_path).unwrap();
        db.albums.set_album_id("Bound", "ga-bound-1").unwrap();
        db.close();

        let mut r2 = Cursor::new(OAUTH_CANARY);
        let pop_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut r2,
            &stop,
            |_, _| Ok(second.clone()),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(
            pop_err.contains("saved Google Photos bindings"),
            "{pop_err}"
        );

        // 3. Active run lock blocks even proven same-account refresh; releasing lock allows it.
        let held = crate::platform::lock::acquire_run_lock_for_db(&db_path, dir.path()).unwrap();
        let mut r3 = Cursor::new(OAUTH_CANARY);
        let lock_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut r3,
            &stop,
            |_, _| Ok(first_refresh.clone()),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(lock_err.contains("Stop active sync"), "{lock_err}");
        drop(held);

        let mut r4 = Cursor::new(OAUTH_CANARY);
        let ok_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut r4,
            &stop,
            |_, _| Ok(first_refresh.clone()),
            None,
            &mut out,
        )
        .unwrap();
        assert_eq!(ok_code, 0);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(first_refresh.serialized())
        );

        // 4. Clear-then-Connect on populated library is blocked.
        delete_credential_from(&store, CredentialKey::GpAuthData).unwrap();
        let mut r5 = Cursor::new(OAUTH_CANARY);
        let clear_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut r5,
            &stop,
            |_, _| Ok(second),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(clear_err.contains("Cannot prove"), "{clear_err}");
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);
    }

    #[test]
    fn auth_cli_google_login_blocks_live_watch_schedule_and_foreground_watch() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliWatchGuard123";

        let dir = TempDir::new().unwrap();
        let (config_path, db_path) = test_google_paths(&dir);
        let paths = GoogleLoginPaths {
            app_home: dir.path(),
            config_path: &config_path,
            db_path: &db_path,
        };
        let store = MemoryCredentialStore::default();
        let stop = StopEvent::new();
        let first = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
            "first@example.com",
            "aas_et/first_1",
        ))
        .unwrap();
        let second = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
            "second@example.com",
            "aas_et/second_1",
        ))
        .unwrap();
        save_credential_to(&store, CredentialKey::GpAuthData, first.serialized()).unwrap();

        // 1. live_watch_enabled alone blocks --replace on a clean library.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = true\n",
        )
        .unwrap();
        let mut out = Vec::new();
        let mut r1 = Cursor::new(OAUTH_CANARY);
        let watch_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut r1,
            &stop,
            |_, _| Ok(second.clone()),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(watch_err.contains("Live Feed Watch"), "{watch_err}");

        // 2. Running foreground `mode=watch` blocks even same-account refresh when config schedules are off.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n",
        )
        .unwrap();
        let mut fg_lock = crate::platform::lock::ProcessLock::new(
            crate::desktop::ipc::app_lock_path_for_db(&db_path),
        );
        fg_lock.acquire_with_metadata("mode=watch").unwrap();
        let mut r2 = Cursor::new(OAUTH_CANARY);
        let fg_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut r2,
            &stop,
            |_, _| Ok(first),
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(fg_err.contains("foreground watch/scheduler"), "{fg_err}");
        drop(fg_lock);

        // 3. Releasing the foreground watch lock lets clean-library --replace succeed.
        let mut r3 = Cursor::new(OAUTH_CANARY);
        let ok_code = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true, false),
            &mut r3,
            &stop,
            |_, _| Ok(second.clone()),
            None,
            &mut out,
        )
        .unwrap();
        assert_eq!(ok_code, 0);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(second.serialized())
        );
    }

    #[test]
    fn auth_cli_google_login_discards_stale_changes_and_rejects_readonly_or_canceled() {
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

        const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticStaleTestToken123";
        let dir = TempDir::new().unwrap();
        let (config_path, db_path) = test_google_paths(&dir);
        let paths = GoogleLoginPaths {
            app_home: dir.path(),
            config_path: &config_path,
            db_path: &db_path,
        };
        let stop = StopEvent::new();
        let mut out = Vec::new();
        let mut reader = Cursor::new(OAUTH_TOKEN);
        let mut verify_called = false;
        let ro_err = cmd_auth_google_login_with(
            &ReadOnlyStore,
            paths,
            &google_login_args(None, false, false),
            &mut reader,
            &stop,
            |_, _| {
                verify_called = true;
                Err(w2g_gphotos::error::RpcError::Other(
                    "unexpected verify".to_owned(),
                ))
            },
            None,
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(!verify_called);
        assert!(ro_err.contains("read-only"), "{ro_err}");

        // Concurrent keyring replacement during verification discards pending save.
        let store = MemoryCredentialStore::new();
        let existing = sample_gp_auth_for("user@example.com", "aas_et/old_token");
        let newer_manual = sample_gp_auth_for("user@example.com", "aas_et/manual_new");
        let verified_new = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
            "user@example.com",
            "aas_et/embedded_new",
        ))
        .unwrap();
        save_credential_to(&store, CredentialKey::GpAuthData, &existing).unwrap();
        let mut stale_reader = Cursor::new(OAUTH_TOKEN);
        let stale_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut stale_reader,
            &stop,
            |_, _| {
                save_credential_to(&store, CredentialKey::GpAuthData, &newer_manual).unwrap();
                Ok(verified_new.clone())
            },
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(stale_err.contains("discarded"), "{stale_err}");
        assert_eq!(out, b"");
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(newer_manual.as_str())
        );

        // Cancel during verification discards save and preserves keyring.
        let cancel_stop = StopEvent::new();
        let mut cancel_reader = Cursor::new(OAUTH_TOKEN);
        let cancel_err = cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false, false),
            &mut cancel_reader,
            &cancel_stop,
            |_, s| {
                s.set();
                Ok(verified_new.clone())
            },
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap_err()
        .to_string();
        assert!(cancel_err.contains("canceled"), "{cancel_err}");
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(newer_manual.as_str())
        );
    }
}
