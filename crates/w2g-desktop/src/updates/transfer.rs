use super::{Package, UpdateError};
use reqwest::blocking::{Client, Response};
use reqwest::{StatusCode, Url};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn cdn(location: &str) -> Result<Url, UpdateError> {
    let u = Url::parse(location).map_err(|_| UpdateError::InvalidRelease)?;
    if u.scheme() != "https"
        || u.host_str() != Some("release-assets.githubusercontent.com")
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || !u.path().starts_with("/github-production-release-asset/")
    {
        return Err(UpdateError::InvalidRelease);
    }
    Ok(u)
}

pub(super) fn download(client: &Client, package: &Package) -> Result<Response, UpdateError> {
    let fetch = |url: Url| {
        client
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .map_err(|_| UpdateError::Network)
    };
    let mut r = fetch(Url::parse(&package.url()).map_err(|_| UpdateError::InvalidRelease)?)?;
    if matches!(
        r.status(),
        StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::MOVED_PERMANENTLY
            | StatusCode::PERMANENT_REDIRECT
    ) {
        let url = cdn(r
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(UpdateError::InvalidRelease)?)?;
        r = fetch(url)?;
    }
    if r.status() != StatusCode::OK {
        return Err(UpdateError::Network);
    }
    if r.content_length()
        .is_some_and(|length| length != package.size)
    {
        return Err(UpdateError::Verification);
    }
    Ok(r)
}

/// Verify and fingerprint the Internet-zone stream without altering it. The
/// hash checks the retained stream, not the identity of the publisher.
#[cfg(any(windows, test))]
pub(super) fn internet_zone_digest(reader: impl Read) -> std::io::Result<[u8; 32]> {
    let mut text = String::new();
    reader.take(4097).read_to_string(&mut text)?;
    let mut zones = text.lines();
    if text.len() > 4096
        || text.contains('\0')
        || zones.next() != Some("[ZoneTransfer]")
        || zones
            .clone()
            .any(|line| line.contains('\r') || line.trim_start().starts_with('['))
        || !zones
            .filter_map(|line| {
                let (key, _) = line.split_once('=')?;
                key.trim().eq_ignore_ascii_case("ZoneId").then_some(line)
            })
            .eq(["ZoneId=3"])
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid Internet zone on the verified executable",
        ));
    }
    Ok(Sha256::digest(text.as_bytes()).into())
}

pub(super) fn stage<R: Read>(
    package: &Package,
    folder: &Path,
    fetch: impl FnOnce() -> Result<R, UpdateError>,
) -> Result<PathBuf, UpdateError> {
    // The installed binary and user data are never destinations. Only validated release
    // tags and compiled-in asset names form the filename; folders come from the OS picker.
    let final_path = folder.join(format!("{}-{}", package.tag, package.name));
    // Reject an occupied destination (including a symlink) before spending the
    // user's bandwidth. persist_noclobber below also covers races after this check.
    match final_path.symlink_metadata() {
        Ok(_) => return Err(UpdateError::AlreadyExists),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(UpdateError::Destination),
    }
    let mut tmp = tempfile::NamedTempFile::new_in(folder).map_err(|_| UpdateError::Destination)?;
    let mut reader = fetch()?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 32 * 1024];
    loop {
        let n = reader.read(&mut buffer).map_err(|_| UpdateError::Network)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > package.size {
            return Err(UpdateError::Verification);
        }
        hasher.update(&buffer[..n]);
        tmp.write_all(&buffer[..n])
            .map_err(|_| UpdateError::Destination)?;
    }
    if size != package.size || <[u8; 32]>::from(hasher.finalize()) != package.digest {
        return Err(UpdateError::Verification);
    }
    tmp.as_file()
        .sync_all()
        .map_err(|_| UpdateError::Destination)?;
    #[cfg(windows)]
    let zone_guard = if package.name == super::WINDOWS {
        use std::os::windows::fs::OpenOptionsExt;
        // Deny concurrent writers while permitting the same-volume rename.
        const SHARE_READ_DELETE: u32 = 1 | 4;
        // A verified hash is not publisher authentication. Both manual and
        // restart downloads retain the Internet-origin security signal.
        // Never replace an existing stream. Failed creation or invalid
        // existing metadata prevents publication rather than downgrading it.
        let mut zone = tmp.path().as_os_str().to_os_string();
        zone.push(":Zone.Identifier");
        Some(
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(SHARE_READ_DELETE)
                .open(Path::new(&zone))
            {
                Ok(mut stream) => {
                    write!(
                        stream,
                        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={}\r\n",
                        package.url()
                    )
                    .and_then(|()| stream.sync_all())
                    .map_err(|_| UpdateError::InternetZone)?;
                    stream
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stream = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(SHARE_READ_DELETE)
                        .open(Path::new(&zone))
                        .map_err(|_| UpdateError::InternetZone)?;
                    internet_zone_digest(&stream).map_err(|_| UpdateError::InternetZone)?;
                    stream
                }
                Err(_) => return Err(UpdateError::InternetZone),
            },
        )
    } else {
        None
    };
    tmp.persist_noclobber(&final_path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            UpdateError::AlreadyExists
        } else {
            UpdateError::Destination
        }
    })?;
    #[cfg(windows)]
    drop(zone_guard);
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::{cdn, internet_zone_digest};
    use sha2::{Digest, Sha256};

    #[test]
    fn internet_zone_validation_requires_a_single_internet_zone_and_bounded_content() {
        let valid = b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/update.exe\r\n";
        assert_eq!(
            internet_zone_digest(valid.as_slice()).unwrap(),
            <[u8; 32]>::from(Sha256::digest(valid))
        );
        for invalid in [
            "",
            "ZoneId=3",
            "[ZoneTransfer]\nZoneId=4",
            "[ZoneTransfer]\nZoneId=0",
            "[ZoneTransfer]\nZoneId=3\nZoneId=4",
            "[ZoneTransfer]\nZoneId=3\n zoneid = 0",
            "[ZoneTransfer]\n\u{00a0}ZoneId=3",
            "[ZoneTransfer]\nZoneId=3\nHostUrl=x\rZoneId=0",
            "[ZoneTransfer]\nZoneId=3\n[ZoneTransfer]\nZoneId=0",
            "[ZoneTransfer]\nZoneId=3\0",
            "[ZoneTransfer]\nHostUrl=https://example.invalid",
        ] {
            assert!(
                internet_zone_digest(invalid.as_bytes()).is_err(),
                "{invalid}"
            );
        }
        let oversized = format!("[ZoneTransfer]\nZoneId=3\nHostUrl={}", "x".repeat(4096));
        assert!(internet_zone_digest(oversized.as_bytes()).is_err());
    }

    #[test]
    fn redirect_must_be_the_exact_github_https_asset_service() {
        let ok = "https://release-assets.githubusercontent.com/github-production-release-asset/42/abc?sig=test";
        assert!(cdn(ok).is_ok());
        for bad in [
            ok.replace("https:", "http:"),
            ok.replace(".com/", ".com.example/"),
            ok.replace(".com/", ".com:123/"),
            ok.replace("https://", "https://secret@"),
            format!("{ok}#fragment"),
            ok.replace("release-asset/", "other/"),
            "/relative".into(),
        ] {
            assert!(cdn(&bad).is_err(), "{bad}");
        }
    }
}
