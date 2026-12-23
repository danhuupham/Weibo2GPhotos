//! CLI handlers for `weibo2gphotos auth` (credential status, stdin set, and clear).

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use w2g_core::credentials::{
    CredentialKey, CredentialSource, CredentialStore, delete_credential_from, save_credential_to,
};
use w2g_gphotos::auth::normalize_gp_auth_data;
use w2g_weibo::session::prepare_weibo_cookie_for_save;

use crate::cli::{AuthClearTargetArg, AuthTargetArg, OutputFormat};
use crate::desktop::auth_probe::AuthProbe;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    sso_auto_renew: Option<bool>,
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
                        sso_auto_renew: None,
                        dropped_count: norm.dropped_count,
                        message: &msg,
                    },
                )?;
            } else {
                writeln!(out, "{msg}")?;
            }
        }
        AuthTargetArg::WeiboCookie => {
            let norm = prepare_weibo_cookie_for_save(trimmed)
                .map_err(|e| {
                    if e.is_login_required() {
                        AppError::InvalidInput(e.to_string())
                    } else {
                        AppError::Weibo(e)
                    }
                })?
                .ok_or_else(|| {
                    AppError::InvalidInput(
                        "WEIBO_COOKIE is empty. Use `weibo2gphotos auth clear weibo-cookie` to remove it."
                            .to_owned(),
                    )
                })?;
            save_credential_to(store, CredentialKey::WeiboCookie, &norm.serialized)?;
            let kept = norm.kept_names.join(", ");
            let sso_suffix = if norm.sso_auto_renew {
                "; SSO auto-renew enabled"
            } else {
                ""
            };
            let msg = if norm.dropped_count > 0 {
                format!(
                    "Saved Weibo cookie ({kept}{sso_suffix}) to {} (stripped {} non-essential cookie(s)).",
                    store.backend_label(),
                    norm.dropped_count
                )
            } else {
                format!(
                    "Saved Weibo cookie ({kept}{sso_suffix}) to {}.",
                    store.backend_label()
                )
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
                        sso_auto_renew: Some(norm.sso_auto_renew),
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
    fn auth_cli_set_accepts_devtools_cookie_table_with_sso_auto_renew() {
        let store = MemoryCredentialStore::new();
        let mut out = Vec::new();
        let table = concat!(
            "SUB\t_2A25CliWeiboSub\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t16\t✓\t✓\tNone\n",
            "ALC\tALC-CliLoginSecret\t.login.sina.com.cn\t/\t2037-01-21T00:00:00.000Z\t18\t✓\t✓\tNone\n",
            "SCF\tCliSinaScfSecret\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t16\t✓\t✓\tNone\n",
            "ALF\t1900000000\t.sina.com.cn\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
            "UOR\t,,example.invalid\t.weibo.com\t/\t2037-08-01T00:00:00.000Z\t17\t\t\t\n",
        );
        let mut reader = Cursor::new(table);
        let code = cmd_auth_set_with_reader(
            &store,
            AuthTargetArg::WeiboCookie,
            &mut reader,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap();
        assert_eq!(code, 0);
        let txt = String::from_utf8(out).unwrap();
        assert!(!txt.contains("_2A25CliWeiboSub"));
        assert!(!txt.contains("ALC-CliLoginSecret"));
        assert!(!txt.contains("CliSinaScfSecret"));
        let json: Value = serde_json::from_str(&txt).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["sso_auto_renew"], true);
        assert_eq!(json["dropped_count"], 1);
        assert!(
            json["message"]
                .as_str()
                .unwrap_or("")
                .contains("SSO auto-renew enabled")
        );
    }
}
