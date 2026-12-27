use std::io::Cursor;

use serde_json::Value;
use tempfile::TempDir;
use w2g_core::credentials::MemoryCredentialStore;

use super::*;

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
    if std::env::var_os("WEIBO_COOKIE").is_some() || std::env::var_os("GP_AUTH_DATA").is_some() {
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
