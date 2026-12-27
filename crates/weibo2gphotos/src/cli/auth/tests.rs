//! Unit tests for `cli::auth`.

use tempfile::TempDir;
use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;

use super::*;

mod basic;
mod google_login;
mod qr_login;

pub(super) fn sample_gp_auth() -> String {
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

pub(super) fn sample_qr_png_and_cookie() -> (Vec<u8>, String) {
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

pub(super) fn sample_gp_auth_for(email: &str, token: &str) -> String {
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

pub(super) fn google_login_args(expect_email: Option<&str>, dry_run: bool) -> AuthGoogleLoginArgs {
    AuthGoogleLoginArgs {
        expect_email: expect_email.map(str::to_owned),
        dry_run,
        output: crate::cli::OutputArgs::default(),
    }
}

pub(super) fn test_google_db(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("state.sqlite3")
}
