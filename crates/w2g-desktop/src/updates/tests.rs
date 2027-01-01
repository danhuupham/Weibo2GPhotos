use super::*;
use serde_json::{Value, json};
use std::fs;

const DATA: &[u8] = b"offline portable package";

fn asset(name: &str) -> Value {
    json!({"name":name,"state":"uploaded","size":DATA.len(),
        "digest":"sha256:071e9c78d599b7da9191f5e86a4f42b12c0a0081d4c33eb6131755a3c202af01",
        "browser_download_url":asset_url("v1.10.0",name)})
}
fn release() -> Value {
    json!({"tag_name":"v1.10.0","draft":false,"prerelease":false,"assets":[
        asset(WINDOWS),asset(LEGACY),asset(LINUX),asset("weibo2gphotos-linux-x86_64.tar.gz")]})
}
fn decode(r: &Value, installed: &str, target: &'static str) -> Result<UpdateCheck, UpdateError> {
    interpret(&serde_json::to_vec(r).unwrap(), installed, target)
}
fn package() -> Package {
    let UpdateCheck::Available(p) = decode(&release(), "1.9.9", LINUX).unwrap() else {
        panic!("expected update")
    };
    p
}

#[test]
fn target_selection_preserves_legacy_launchers() {
    for build in [None, Some(22_000), Some(26_099)] {
        assert_eq!(windows_asset(build, Some(false)), LEGACY);
    }
    for sibling in [None, Some(true)] {
        assert_eq!(windows_asset(Some(26_100), sibling), LEGACY);
    }
    assert_eq!(windows_asset(Some(26_100), Some(false)), WINDOWS);
    assert_eq!(windows_asset(Some(26_300), Some(false)), WINDOWS);
}
#[test]
fn modern_windows_only_trusts_the_exe_not_the_ci_carrier_or_legacy_package() {
    let mut r = release();
    let mut exe = asset(WINDOWS);
    exe["digest"] = Value::Null;
    let carrier = asset("weibo2gphotos-windows-x86_64.zip");
    r["assets"] = json!([carrier, exe]);
    assert_eq!(decode(&r, "1.0.0", WINDOWS), Err(UpdateError::Verification));
    r["assets"] = json!([carrier, asset(LEGACY)]);
    assert_eq!(decode(&r, "1.0.0", WINDOWS), Err(UpdateError::NoPackage));
}
#[test]
fn selects_only_exact_stable_version_and_native_studio_archive() {
    for target in [WINDOWS, LEGACY, LINUX] {
        let UpdateCheck::Available(p) = decode(&release(), "1.9.99", target).unwrap() else {
            panic!()
        };
        assert_eq!(p.tag(), "v1.10.0");
        assert_eq!(p.name, target);
        assert_eq!(p.url(), asset_url("v1.10.0", target));
    }
    for installed in ["1.10.0", "1.11.0", "2.0.0"] {
        assert_eq!(
            decode(&release(), installed, WINDOWS),
            Ok(UpdateCheck::Current)
        );
    }
    for tag in [
        "1.10.0",
        "v1.10.0-rc.1",
        "v1.10.0+build",
        "v+1.10.0",
        "v1.010.0",
        "v1.10",
        "v1.10.0/../../file",
        "v18446744073709551616.1.0",
    ] {
        let mut r = release();
        r["tag_name"] = json!(tag);
        assert_eq!(
            decode(&r, "0.1.0", LINUX),
            Err(UpdateError::InvalidRelease),
            "{tag}"
        );
    }
    for flag in ["draft", "prerelease"] {
        let mut r = release();
        r[flag] = json!(true);
        assert_eq!(decode(&r, "0.1.0", LINUX), Err(UpdateError::InvalidRelease));
    }
}
#[test]
fn missing_duplicate_wrong_repo_truncated_and_unverifiable_assets_fail_closed() {
    let mut r = release();
    r["assets"] = json!([asset(WINDOWS)]);
    assert_eq!(decode(&r, "0.1.0", LINUX), Err(UpdateError::NoPackage));
    let mut r = release();
    r["assets"] = json!([asset(LINUX), asset(LINUX)]);
    assert_eq!(decode(&r, "0.1.0", LINUX), Err(UpdateError::InvalidRelease));
    for (field, value) in [
        ("size", json!(0)),
        ("size", json!(MAX_ARCHIVE + 1)),
        ("state", json!("new")),
        (
            "browser_download_url",
            json!("https://github.com/other/repo/releases/download/v1.10.0/file"),
        ),
        ("browser_download_url", json!(asset_url("v1.9.9", LINUX))),
        ("browser_download_url", json!(asset_url("v1.10.0", WINDOWS))),
    ] {
        let mut a = asset(LINUX);
        a[field] = value;
        let mut r = release();
        r["assets"] = json!([a]);
        assert_eq!(
            decode(&r, "0.1.0", LINUX),
            Err(UpdateError::InvalidRelease),
            "{field}"
        );
    }
    for digest in [
        Value::Null,
        json!(""),
        json!("md5:1234"),
        json!(format!("sha256:{}", "g".repeat(64))),
    ] {
        let mut a = asset(LINUX);
        a["digest"] = digest;
        let mut r = release();
        r["assets"] = json!([a]);
        assert_eq!(decode(&r, "0.1.0", LINUX), Err(UpdateError::Verification));
    }
    assert_eq!(
        interpret(b"not json", "0.1.0", LINUX),
        Err(UpdateError::InvalidRelease)
    );
}
#[test]
fn publish_verified_bytes_only_and_never_clobber() {
    let p = package();
    let dir = tempfile::tempdir().unwrap();
    let path = transfer::stage(&p, dir.path(), || Ok(DATA)).unwrap();
    assert_eq!(
        path.file_name().unwrap(),
        format!("v1.10.0-{LINUX}").as_str()
    );
    assert_eq!(fs::read(&path).unwrap(), DATA);
    fs::write(&path, b"the user's existing file").unwrap();
    assert_eq!(
        transfer::stage::<&[u8]>(&p, dir.path(), || panic!(
            "must not fetch when destination exists"
        )),
        Err(UpdateError::AlreadyExists)
    );
    assert_eq!(fs::read(&path).unwrap(), b"the user's existing file");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
#[cfg(windows)]
#[test]
fn verified_executable_stays_in_the_internet_zone_after_staging() {
    let UpdateCheck::Available(p) = decode(&release(), "1.9.9", WINDOWS).unwrap() else {
        panic!("expected a standalone EXE")
    };
    let dir = tempfile::tempdir().unwrap();
    let path = transfer::stage(&p, dir.path(), || Ok(DATA)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), DATA);
    let mut zone = path.into_os_string();
    zone.push(":Zone.Identifier");
    assert_eq!(
        fs::read_to_string(zone).unwrap(),
        format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={}\r\n", p.url())
    );
}
#[cfg(windows)]
#[test]
fn executable_is_not_published_if_internet_zone_cannot_be_set() {
    let UpdateCheck::Available(p) = decode(&release(), "1.9.9", WINDOWS).unwrap() else {
        panic!("expected a standalone EXE")
    };
    let dir = tempfile::tempdir().unwrap();
    let result = transfer::stage(&p, dir.path(), || {
        // Occupy the staging file's zone stream to simulate a volume refusing
        // exclusive creation. No network access or filesystem setup required.
        let staging = fs::read_dir(dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut zone = staging.into_os_string();
        zone.push(":Zone.Identifier");
        fs::write(zone, b"[ZoneTransfer]\r\nZoneId=4\r\n").unwrap();
        Ok(DATA)
    });
    assert_eq!(result, Err(UpdateError::InternetZone));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
#[cfg(windows)]
#[test]
fn occupied_zone_writer_prevents_publishing_a_download() {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    let UpdateCheck::Available(p) = decode(&release(), "1.9.9", WINDOWS).unwrap() else {
        panic!("expected a standalone EXE");
    };
    let dir = tempfile::tempdir().unwrap();
    let mut writer = None;
    let result = transfer::stage(&p, dir.path(), || {
        let staging = fs::read_dir(dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut zone = staging.into_os_string();
        zone.push(":Zone.Identifier");
        // Keep an existing writer open, with a valid initial Internet-zone
        // stream. Validation must deny incompatible sharing before publishing.
        let mut stream = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(1 | 2 | 4)
            .open(zone)
            .unwrap();
        stream.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        stream.sync_all().unwrap();
        writer = Some(stream);
        Ok(DATA)
    });
    assert_eq!(result, Err(UpdateError::InternetZone));
    assert!(!dir.path().join(format!("{}-{WINDOWS}", p.tag)).exists());
    drop(writer);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn failed_verification_never_leaves_a_partial_archive() {
    let p = package();
    let dir = tempfile::tempdir().unwrap();
    let mut corrupted = DATA.to_vec();
    corrupted[0] ^= 1;
    for wrong in [&DATA[..3], &corrupted, [DATA, b"extra"].concat().as_slice()] {
        assert_eq!(
            transfer::stage(&p, dir.path(), || Ok(wrong)),
            Err(UpdateError::Verification)
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
#[cfg(feature = "demo")]
#[test]
fn demo_cannot_check_or_write_any_package() {
    let home = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::demo(home.path(), w2g_db::demo::Scenario::Empty);
    assert_eq!(runtime.check_studio_update(), Err(UpdateError::Demo));
    assert_eq!(
        runtime.download_studio_update(&package(), target.path()),
        Err(UpdateError::Demo)
    );
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
}

#[test]
fn metadata_status_and_body_limits_are_checked_without_touching_the_network() {
    let request = |status, data: &[u8]| read_metadata(status, data, "0.1.0", LINUX);
    assert_eq!(
        request(StatusCode::NOT_FOUND, b""),
        Ok(UpdateCheck::NoRelease)
    );
    for status in [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS] {
        assert_eq!(request(status, b""), Err(UpdateError::RetryLater));
    }
    for status in [
        StatusCode::FOUND,
        StatusCode::UNAUTHORIZED,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        assert_eq!(request(status, b""), Err(UpdateError::Network));
    }
    assert_eq!(
        request(StatusCode::OK, &vec![b' '; MAX_METADATA as usize + 1]),
        Err(UpdateError::InvalidRelease)
    );
    assert_eq!(
        request(StatusCode::OK, &serde_json::to_vec(&release()).unwrap()),
        Ok(UpdateCheck::Available(package()))
    );
}

#[test]
fn destination_collision_during_transfer_preserves_other_writer() {
    let p = package();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}-{}", p.tag, p.name));
    let result = transfer::stage(&p, dir.path(), || {
        fs::write(&path, b"other writer won").unwrap();
        Ok(DATA)
    });
    assert_eq!(result, Err(UpdateError::AlreadyExists));
    assert_eq!(fs::read(path).unwrap(), b"other writer won");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}
