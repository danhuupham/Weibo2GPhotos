//! Explicit, credential-free Studio updates. Only stage a verified portable package;
//! never extract it, run it, or modify the current installation.
use crate::runtime::DesktopRuntime;
use reqwest::StatusCode;
use reqwest::blocking::Client;
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(test)]
mod tests;
mod transfer;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "danhuupham/Weibo2GPhotos";
const LATEST: &str = "https://api.github.com/repos/danhuupham/Weibo2GPhotos/releases/latest";
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const LINUX: &str = "weibo2gphotos-studio-linux-x86_64.tar.gz";
#[cfg(any(windows, test))]
const WINDOWS: &str = "weibo2gphotos.exe";
#[cfg(any(windows, test))]
const LEGACY: &str = "weibo2gphotos-windows-legacy-x86_64.zip";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Demo,
    UnsupportedSystem,
    Network,
    RetryLater,
    InvalidRelease,
    NoPackage,
    Verification,
    InternetZone,
    Destination,
    AlreadyExists,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    NoRelease,
    Current,
    Available(Package),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    tag: String,
    name: &'static str,
    size: u64,
    digest: [u8; 32],
}

impl Package {
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    fn url(&self) -> String {
        asset_url(&self.tag, self.name)
    }
}

fn asset_url(tag: &str, name: &str) -> String {
    format!("https://github.com/{REPO}/releases/download/{tag}/{name}")
}

#[cfg(any(windows, test))]
fn windows_asset(build: Option<u32>, sibling: Option<bool>) -> &'static str {
    if build.is_some_and(|n| n >= 26_100) && sibling == Some(false) {
        WINDOWS
    } else {
        LEGACY
    }
}

fn platform_asset() -> Result<&'static str, UpdateError> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(LINUX),
        #[cfg(windows)]
        ("windows", "x86_64") => {
            use winreg::RegKey;
            use winreg::enums::HKEY_LOCAL_MACHINE;
            let build = RegKey::predef(HKEY_LOCAL_MACHINE)
                .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
                .ok()
                .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber").ok())
                .and_then(|s| s.parse().ok());
            // Preserve the launcher on existing installations; do not break their shortcuts.
            let sibling = std::env::current_exe().ok().and_then(|exe| {
                exe.parent()?
                    .join("weibo2gphotos-studio.exe")
                    .try_exists()
                    .ok()
            });
            Ok(windows_asset(build, sibling))
        }
        _ => Err(UpdateError::UnsupportedSystem),
    }
}

fn client() -> Result<Client, UpdateError> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("Weibo2GPhotos-Studio/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| UpdateError::Network)
}

impl DesktopRuntime {
    /// All network and file work must be scheduled off the UI thread by the caller.
    pub fn check_studio_update(&self) -> Result<UpdateCheck, UpdateError> {
        if self.is_demo() {
            return Err(UpdateError::Demo);
        }
        let name = platform_asset()?;
        let response = client()?
            .get(LATEST)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .timeout(Duration::from_secs(20))
            .send()
            .map_err(|_| UpdateError::Network)?;
        read_metadata(response.status(), response, CURRENT_VERSION, name)
    }

    /// Download into a folder explicitly selected by the user; never overwrite an existing file.
    pub fn download_studio_update(
        &self,
        package: &Package,
        folder: &Path,
    ) -> Result<PathBuf, UpdateError> {
        if self.is_demo() {
            return Err(UpdateError::Demo);
        }
        transfer::stage(package, folder, || transfer::download(&client()?, package))
    }
}

fn read_metadata(
    status: StatusCode,
    reader: impl Read,
    installed: &str,
    name: &'static str,
) -> Result<UpdateCheck, UpdateError> {
    match status {
        StatusCode::NOT_FOUND => return Ok(UpdateCheck::NoRelease),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            return Err(UpdateError::RetryLater);
        }
        StatusCode::OK => {}
        _ => return Err(UpdateError::Network),
    }
    let mut body = Vec::new();
    reader
        .take(MAX_METADATA + 1)
        .read_to_end(&mut body)
        .map_err(|_| UpdateError::Network)?;
    if body.len() as u64 > MAX_METADATA {
        return Err(UpdateError::InvalidRelease);
    }
    interpret(&body, installed, name)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

// Published tags use stable SemVer triples only; reject ambiguous or noncanonical forms.
fn version(s: &str) -> Option<[u64; 3]> {
    let mut parts = s.split('.');
    let mut result = [0; 3];
    for item in &mut result {
        let n = parts.next()?;
        if n.is_empty()
            || !n.bytes().all(|b| b.is_ascii_digit())
            || (n.len() > 1 && n.starts_with('0'))
        {
            return None;
        }
        *item = n.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn interpret(
    bytes: &[u8],
    installed: &str,
    name: &'static str,
) -> Result<UpdateCheck, UpdateError> {
    let release: Release =
        serde_json::from_slice(bytes).map_err(|_| UpdateError::InvalidRelease)?;
    let version_of = |s: &str| version(s).ok_or(UpdateError::InvalidRelease);
    if release.draft || release.prerelease {
        return Err(UpdateError::InvalidRelease);
    }
    let tag = release.tag_name;
    if version_of(tag.strip_prefix('v').ok_or(UpdateError::InvalidRelease)?)?
        <= version_of(installed)?
    {
        return Ok(UpdateCheck::Current);
    }
    let mut matches = release.assets.into_iter().filter(|a| a.name == name);
    let asset = matches.next().ok_or(UpdateError::NoPackage)?;
    if matches.next().is_some()
        || asset.state != "uploaded"
        || !(1..=MAX_ARCHIVE).contains(&asset.size)
        || asset.browser_download_url != asset_url(&tag, name)
    {
        return Err(UpdateError::InvalidRelease);
    }
    let text = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .ok_or(UpdateError::Verification)?;
    let mut digest = [0; 32];
    if text.len() != 64 || !text.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdateError::Verification);
    }
    for (i, n) in digest.iter_mut().enumerate() {
        *n = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
            .map_err(|_| UpdateError::Verification)?;
    }
    Ok(UpdateCheck::Available(Package {
        tag,
        name,
        size: asset.size,
        digest,
    }))
}
