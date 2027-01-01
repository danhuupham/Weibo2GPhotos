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

pub(super) fn stage<R: Read>(
    package: &Package,
    folder: &Path,
    fetch: impl FnOnce() -> Result<R, UpdateError>,
) -> Result<PathBuf, UpdateError> {
    stage_verified(package, folder, fetch, true)
}

/// Only the verified, private in-place update path may omit generating a
/// separate Internet-zone stream. Do not modify an existing stream.
#[cfg(any(windows, test))]
pub(super) fn stage_restart<R: Read>(
    package: &Package,
    folder: &Path,
    fetch: impl FnOnce() -> Result<R, UpdateError>,
) -> Result<PathBuf, UpdateError> {
    if package.name != super::WINDOWS || !package.supports_restart() {
        return Err(UpdateError::ManualOnly);
    }
    stage_verified(package, folder, fetch, false)
}

fn stage_verified<R: Read>(
    package: &Package,
    folder: &Path,
    fetch: impl FnOnce() -> Result<R, UpdateError>,
    add_download_zone: bool,
) -> Result<PathBuf, UpdateError> {
    #[cfg(not(windows))]
    let _ = add_download_zone;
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
    if add_download_zone && package.name == super::WINDOWS {
        // A manual EXE download retains its Internet-zone marker. Mark the
        // temporary file before publishing, failing closed on unsupported volumes.
        let mut zone = tmp.path().as_os_str().to_os_string();
        zone.push(":Zone.Identifier");
        let mut stream =
            std::fs::File::create_new(Path::new(&zone)).map_err(|_| UpdateError::InternetZone)?;
        write!(
            stream,
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={}\r\n",
            package.url()
        )
        .and_then(|()| stream.sync_all())
        .map_err(|_| UpdateError::InternetZone)?;
    }
    tmp.persist_noclobber(&final_path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            UpdateError::AlreadyExists
        } else {
            UpdateError::Destination
        }
    })?;
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::cdn;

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
