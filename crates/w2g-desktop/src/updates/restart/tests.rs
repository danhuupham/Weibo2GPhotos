use super::*;
use crate::updates::{UpdateCheck, interpret};
use serde_json::{Value, json};

fn metadata(tag: &str, content: &[u8]) -> Value {
    use std::fmt::Write as _;
    let mut digest = String::from("sha256:");
    for byte in Sha256::digest(content) {
        write!(&mut digest, "{byte:02x}").unwrap();
    }
    json!({"tag_name":tag,"draft":false,"prerelease":false,"assets":[{"name":WINDOWS,
        "state":"uploaded","size":content.len(),"digest":digest,
        "browser_download_url":crate::updates::asset_url(tag,WINDOWS)}]})
}

#[test]
fn version_string_alone_is_not_official_installed_provenance() {
    let bytes = b"synthetic installed official v1";
    let installed = metadata("v1.0.0", bytes);
    let data = serde_json::to_vec(&installed).unwrap();
    let pkg = source_package(&data, "1.0.0").unwrap();
    assert!(matches_artifact(bytes.as_slice(), &pkg).unwrap());
    for other in [
        b"synthetic installed snapshot v1".as_slice(),
        &bytes[..10],
        &[0; 80],
    ] {
        assert!(!matches_artifact(other, &pkg).unwrap());
    }
    assert!(!pkg.supports_restart());
    assert_eq!(source_package(&data, "2.0.0"), Err(UpdateError::ManualOnly));
    for flag in ["draft", "prerelease"] {
        let mut unstable = installed.clone();
        unstable[flag] = json!(true);
        assert_eq!(
            source_package(&serde_json::to_vec(&unstable).unwrap(), "1.0.0"),
            Err(UpdateError::ManualOnly)
        );
    }
}

#[test]
fn changing_or_withdrawn_offer_cannot_install_even_after_successful_check() {
    let bytes = b"synthetic replacement v2";
    let decode = |r: &Value| interpret(&serde_json::to_vec(r).unwrap(), "1.0.0", WINDOWS).unwrap();
    let original = metadata("v2.0.0", bytes);
    let UpdateCheck::Available(expected) = decode(&original) else {
        panic!("expected offer")
    };
    assert_eq!(require_same_offer(&expected, decode(&original)), Ok(()));
    let mut different_size = original.clone();
    different_size["assets"][0]["size"] = json!(1);
    for offer in [
        UpdateCheck::Current,
        UpdateCheck::NoRelease,
        decode(&metadata("v3.0.0", bytes)),
        decode(&metadata("v2.0.0", b"changed")),
        decode(&different_size),
    ] {
        assert_eq!(
            require_same_offer(&expected, offer),
            Err(UpdateError::ReleaseChanged)
        );
    }
    assert_eq!(require_fresh_stage(Duration::ZERO), Ok(()));
    assert_eq!(
        require_fresh_stage(MAX_STAGE_AGE + Duration::from_secs(1)),
        Err(UpdateError::ReleaseChanged)
    );
}

#[test]
fn preparing_canceling_and_failing_an_update_never_writes_to_the_installed_exe() {
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let exe = home.path().join(WINDOWS);
    fs::write(&exe, b"old synthetic exe").unwrap();
    let candidate = b"new synthetic exe";
    let pkg = source_package(
        &serde_json::to_vec(&metadata("v2.0.0", candidate)).unwrap(),
        "2.0.0",
    )
    .unwrap();
    let stage = stage_candidate(&exe, &pkg, || Ok(candidate.as_slice())).unwrap();
    assert_eq!(fs::read(stage.path().join(WINDOWS)).unwrap(), candidate);
    assert_eq!(fs::read(&exe).unwrap(), b"old synthetic exe");
    let saved = stage.path().to_owned();
    drop(stage);
    assert!(!saved.exists());
    assert_eq!(
        stage_candidate(&exe, &pkg, || Ok(b"corrupt".as_slice())).unwrap_err(),
        UpdateError::Verification
    );
    // File in place of the parent: deterministic unwritable layout even as root.
    assert_eq!(
        stage_candidate::<&[u8]>(&exe.join(WINDOWS), &pkg, || panic!(
            "must fail before download"
        ))
        .unwrap_err(),
        UpdateError::Destination
    );
    assert_eq!(home.path().read_dir().unwrap().count(), 1);
    assert_eq!(fs::read(&exe).unwrap(), b"old synthetic exe");
}
