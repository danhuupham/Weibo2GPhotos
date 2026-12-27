use std::io::Cursor;

use serde_json::Value;
use tempfile::TempDir;
use w2g_core::credentials::MemoryCredentialStore;

use super::*;

#[test]
fn auth_cli_google_login_verifies_dry_run_saves_and_formats_toon() {
    const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliCanaryToken123";
    const MASTER_CANARY: &str = "aas_et/SyntheticCliMasterToken987";

    let dir = TempDir::new().unwrap();
    let db_path = test_google_db(&dir);
    let paths = GoogleLoginPaths {
        app_home: dir.path(),
        db_path: &db_path,
    };
    let store = MemoryCredentialStore::new();
    let stop = StopEvent::new();
    let first_cred = sample_gp_auth_for("first@example.com", MASTER_CANARY);
    let verified_first = VerifiedGooglePhotosAuth::from_verified_credential(&first_cred).unwrap();

    // 1. Dry-run verifies without modifying keyring or leaking secrets.
    let mut out = Vec::new();
    let mut reader = Cursor::new(format!("oauth_token={OAUTH_CANARY}\n"));
    let dry_code = cmd_auth_google_login_with(
        &store,
        paths,
        &google_login_args(Some("FIRST@example.com"), true),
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
        &google_login_args(None, false),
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
        &google_login_args(None, true),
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
fn auth_cli_google_login_shared_store_blocks_cross_home_switch_and_clear_then_connect() {
    const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliTwoHomeGuard1";

    // Two synthetic homes (populated Home A and clean secondary Home B) share one store.
    let home_a = TempDir::new().unwrap();
    let home_b = TempDir::new().unwrap();
    let db_a = test_google_db(&home_a);
    let db_b = test_google_db(&home_b);
    let paths_a = GoogleLoginPaths {
        app_home: home_a.path(),
        db_path: &db_a,
    };
    let paths_b = GoogleLoginPaths {
        app_home: home_b.path(),
        db_path: &db_b,
    };
    let store = MemoryCredentialStore::new();
    let stop = StopEvent::new();
    let alice = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
        "alice@example.com",
        "aas_et/alice_1",
    ))
    .unwrap();
    let bob = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
        "bob@example.com",
        "aas_et/bob_1",
    ))
    .unwrap();
    save_credential_to(&store, CredentialKey::GpAuthData, alice.serialized()).unwrap();
    let db = w2g_db::SyncDatabase::open(&db_a).unwrap();
    db.albums.set_album_id("Bound", "ga-bound-a").unwrap();
    db.close();

    // 1. Mismatched --expect-email leaves existing credential untouched.
    let mut out = Vec::new();
    let mut r0 = Cursor::new(OAUTH_CANARY);
    let mismatch_err = cmd_auth_google_login_with(
        &store,
        paths_a,
        &google_login_args(Some("expected@example.com"), false),
        &mut r0,
        &stop,
        |_, _| Ok(alice.clone()),
        Some(OutputFormat::Json),
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(mismatch_err.contains("--expect-email"), "{mismatch_err}");
    assert_eq!(out, b"");

    // 2. Clean secondary Home B cannot replace shared credential with Bob (and dry-run warns).
    let mut dry_out = Vec::new();
    let mut r_dry = Cursor::new(OAUTH_CANARY);
    assert_eq!(
        cmd_auth_google_login_with(
            &store,
            paths_b,
            &google_login_args(None, true),
            &mut r_dry,
            &stop,
            |_, _| Ok(bob.clone()),
            None,
            &mut dry_out,
        )
        .unwrap(),
        0
    );
    assert!(
        String::from_utf8(dry_out)
            .unwrap()
            .contains("saving currently blocked")
    );

    let mut r1 = Cursor::new(OAUTH_CANARY);
    let switch_err = cmd_auth_google_login_with(
        &store,
        paths_b,
        &google_login_args(None, false),
        &mut r1,
        &stop,
        |_, _| Ok(bob.clone()),
        None,
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(switch_err.contains("shared GP_AUTH_DATA"), "{switch_err}");
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice.serialized())
    );

    // 3. Clear-then-Connect from clean secondary Home B is blocked (revision > 0).
    delete_credential_from(&store, CredentialKey::GpAuthData).unwrap();
    let mut r2 = Cursor::new(OAUTH_CANARY);
    let clear_err = cmd_auth_google_login_with(
        &store,
        paths_b,
        &google_login_args(None, false),
        &mut r2,
        &stop,
        |_, _| Ok(bob.clone()),
        None,
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(clear_err.contains("previously cleared"), "{clear_err}");
    assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

    // 4. Populated Home A on an untouched store (revision == 0) also rejects unproven connect.
    let fresh_store = MemoryCredentialStore::new();
    let mut r3 = Cursor::new(OAUTH_CANARY);
    let pop_err = cmd_auth_google_login_with(
        &fresh_store,
        paths_a,
        &google_login_args(None, false),
        &mut r3,
        &stop,
        |_, _| Ok(bob),
        None,
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(
        pop_err.contains("saved Google Photos bindings"),
        "{pop_err}"
    );
}

#[test]
fn auth_cli_google_login_blocks_active_run_and_foreground_watch_locks() {
    const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticCliLockGuard123";

    let dir = TempDir::new().unwrap();
    let db_path = test_google_db(&dir);
    let paths = GoogleLoginPaths {
        app_home: dir.path(),
        db_path: &db_path,
    };
    let store = MemoryCredentialStore::new();
    let stop = StopEvent::new();
    let alice = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
        "alice@example.com",
        "aas_et/alice_1",
    ))
    .unwrap();
    let alice_refresh = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
        "alice@example.com",
        "aas_et/alice_2",
    ))
    .unwrap();
    save_credential_to(&store, CredentialKey::GpAuthData, alice.serialized()).unwrap();

    let mut out = Vec::new();
    let held = w2g_platform::lock::acquire_run_lock_for_db(&db_path, dir.path()).unwrap();
    let mut r1 = Cursor::new(OAUTH_CANARY);
    let lock_err = cmd_auth_google_login_with(
        &store,
        paths,
        &google_login_args(None, false),
        &mut r1,
        &stop,
        |_, _| Ok(alice_refresh.clone()),
        None,
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(lock_err.contains("Stop active sync"), "{lock_err}");
    drop(held);

    let mut fg_watch =
        w2g_platform::lock::ProcessLock::new(w2g_desktop::ipc::app_lock_path_for_db(&db_path));
    fg_watch.acquire_with_metadata("mode=watch").unwrap();
    let mut r2 = Cursor::new(OAUTH_CANARY);
    let fg_err = cmd_auth_google_login_with(
        &store,
        paths,
        &google_login_args(None, false),
        &mut r2,
        &stop,
        |_, _| Ok(alice_refresh.clone()),
        None,
        &mut out,
    )
    .unwrap_err()
    .to_string();
    assert!(fg_err.contains("foreground watch/scheduler"), "{fg_err}");
    drop(fg_watch);

    // Once locks are released, proven same-account refresh succeeds.
    let mut r3 = Cursor::new(OAUTH_CANARY);
    assert_eq!(
        cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, false),
            &mut r3,
            &stop,
            |_, _| Ok(alice_refresh.clone()),
            None,
            &mut out,
        )
        .unwrap(),
        0
    );
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice_refresh.serialized())
    );

    // Post-Clear --dry-run reports that saving is blocked due to prior keyring history.
    delete_credential_from(&store, CredentialKey::GpAuthData).unwrap();
    let mut dry_out = Vec::new();
    let mut r4 = Cursor::new(OAUTH_CANARY);
    assert_eq!(
        cmd_auth_google_login_with(
            &store,
            paths,
            &google_login_args(None, true),
            &mut r4,
            &stop,
            |_, _| Ok(alice_refresh),
            None,
            &mut dry_out,
        )
        .unwrap(),
        0
    );
    assert!(
        String::from_utf8(dry_out)
            .unwrap()
            .contains("previously cleared")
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
    let db_path = test_google_db(&dir);
    let paths = GoogleLoginPaths {
        app_home: dir.path(),
        db_path: &db_path,
    };
    let stop = StopEvent::new();
    let mut out = Vec::new();
    let mut reader = Cursor::new(OAUTH_TOKEN);
    let mut verify_called = false;
    let ro_err = cmd_auth_google_login_with(
        &ReadOnlyStore,
        paths,
        &google_login_args(None, false),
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

    // --dry-run on a read-only CredentialFile store succeeds without calling key_revision().
    let verified_ro = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_auth_for(
        "user@example.com",
        "aas_et/readonly_dry",
    ))
    .unwrap();
    let mut ro_dry_out = Vec::new();
    let mut ro_dry_reader = Cursor::new(OAUTH_TOKEN);
    assert_eq!(
        cmd_auth_google_login_with(
            &ReadOnlyStore,
            paths,
            &google_login_args(None, true),
            &mut ro_dry_reader,
            &stop,
            |_, _| Ok(verified_ro),
            None,
            &mut ro_dry_out,
        )
        .unwrap(),
        0
    );
    assert!(String::from_utf8(ro_dry_out).unwrap().contains("dry run"));
}

#[test]
fn auth_cli_google_login_discards_stale_changes_and_canceled_verification() {
    const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticStaleTestToken123";
    let dir = TempDir::new().unwrap();
    let db_path = test_google_db(&dir);
    let paths = GoogleLoginPaths {
        app_home: dir.path(),
        db_path: &db_path,
    };
    let stop = StopEvent::new();
    let mut out = Vec::new();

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
        &google_login_args(None, false),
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
        &google_login_args(None, false),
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
