//! Portable in-place updates have stricter eligibility than manual downloads.
//! A tag, filename, or version string alone is not proof of an official installation.
use super::{Package, UpdateError};
#[cfg(any(windows, test))]
use super::{Release, WINDOWS, select_asset};
use crate::runtime::DesktopRuntime;
#[cfg(any(windows, test))]
use sha2::{Digest, Sha256};
#[cfg(any(windows, test))]
use std::io::Read;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(any(windows, test))]
use std::time::Duration;

// Bound the interval between a verified download and the handoff.
// The helper independently rechecks the candidate on disk at the commit boundary.
#[cfg(any(windows, test))]
const MAX_STAGE_AGE: Duration = Duration::from_secs(15 * 60);

/// An owned, ephemeral stage. Only the official, verified download path constructs one.
/// Dropping it before an accepted handoff removes only this private staging directory.
#[derive(Debug)]
pub struct PreparedUpdate {
    #[cfg(windows)]
    stage: tempfile::TempDir,
    #[cfg(windows)]
    package: Package,
    // Prevent the OS path used for our recovery helper from being replaced between
    // official-source verification and the helper taking its own read guard.
    #[cfg(windows)]
    _installed: std::fs::File,
    #[cfg(windows)]
    created: std::time::Instant,
    #[cfg(not(windows))]
    _private: (),
}

#[cfg(any(windows, test))]
pub(super) fn source_package(body: &[u8], installed_version: &str) -> Result<Package, UpdateError> {
    let r: Release = serde_json::from_slice(body).map_err(|_| UpdateError::InvalidRelease)?;
    if r.draft
        || r.prerelease
        || r.tag_name.strip_prefix('v') != Some(installed_version)
        || super::version(installed_version).is_none()
    {
        return Err(UpdateError::ManualOnly);
    }
    select_asset(r.tag_name, r.assets, WINDOWS)
}

#[cfg(any(windows, test))]
pub(super) fn matches_artifact(mut reader: impl Read, package: &Package) -> std::io::Result<bool> {
    let mut bytes = 0_u64;
    let mut hasher = Sha256::new();
    let mut block = [0; 32 * 1024];
    loop {
        let n = reader.read(&mut block)?;
        if n == 0 {
            return Ok(
                bytes == package.size && <[u8; 32]>::from(hasher.finalize()) == package.digest
            );
        }
        bytes += n as u64;
        if bytes > package.size {
            return Ok(false);
        }
        hasher.update(&block[..n]);
    }
}

/// Same-volume temporary directory generated for this request. Failed preparation or
/// cancellation owns no files outside this directory; handoff success retains it.
#[cfg(any(windows, test))]
fn stage_candidate<R: Read>(
    target: &std::path::Path,
    candidate: &Package,
    fetch: impl FnOnce() -> Result<R, UpdateError>,
) -> Result<tempfile::TempDir, UpdateError> {
    if candidate.name != WINDOWS || !candidate.supports_restart() {
        return Err(UpdateError::ManualOnly);
    }
    let stage = tempfile::Builder::new()
        .prefix(".w2g-update-")
        .tempdir_in(target.parent().ok_or(UpdateError::ManualOnly)?)
        .map_err(|_| UpdateError::Destination)?;
    let path = super::transfer::stage_restart(candidate, stage.path(), fetch)?;
    // Same volume, private new directory. Renaming retains any existing alternate streams.
    std::fs::rename(path, stage.path().join(WINDOWS)).map_err(|_| UpdateError::Destination)?;
    Ok(stage)
}

/// Local layout hint for choosing the initial control; it does not authorize a replacement.
#[must_use]
pub fn offers_in_place_updates() -> bool {
    #[cfg(windows)]
    {
        super::platform_asset() == Ok(WINDOWS) && candidate_install_path().is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
fn candidate_install_path() -> Result<PathBuf, UpdateError> {
    let path = std::env::current_exe().map_err(|_| UpdateError::ManualOnly)?;
    if cfg!(debug_assertions)
        || w2g_platform::update_native::running_elevated().unwrap_or(true)
        || !path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(WINDOWS))
        || !path.is_absolute()
    {
        return Err(UpdateError::ManualOnly);
    }
    Ok(path)
}

// A normal source/debug build or a snapshot sharing the stable version must never be replaced.
// Only a byte-exact official stable EXE, in the supported layout, qualifies.
#[cfg(windows)]
pub(super) fn verified_install(
    http: &reqwest::blocking::Client,
    candidate: &Package,
) -> Result<(PathBuf, std::fs::File), UpdateError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    if candidate.name != WINDOWS {
        return Err(UpdateError::ManualOnly);
    }
    let path = candidate_install_path()?;
    // Inspect the actual open object rather than following a mutable final symlink.
    // FILE_SHARE_READ denies writes/deletes; FILE_FLAG_OPEN_REPARSE_POINT opens the link itself.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(&path)
        .map_err(|_| UpdateError::ManualOnly)?;
    let metadata = file.metadata().map_err(|_| UpdateError::ManualOnly)?;
    // Do not replace an executable symlink or other reparse-point alias.
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 {
        return Err(UpdateError::ManualOnly);
    }
    let url = format!(
        "https://api.github.com/repos/{}/releases/tags/v{}",
        super::REPO,
        super::CURRENT_VERSION
    );
    let response = super::get_metadata(http, &url)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(UpdateError::ManualOnly);
    }
    let installed = source_package(&super::bounded_body(response)?, super::CURRENT_VERSION)?;
    if metadata.len() != installed.size
        || !matches_artifact(&file, &installed).map_err(|_| UpdateError::ManualOnly)?
    {
        return Err(UpdateError::ManualOnly);
    }
    Ok((path, file))
}

#[cfg(any(windows, test))]
fn require_same_offer(expected: &Package, actual: super::UpdateCheck) -> Result<(), UpdateError> {
    match actual {
        super::UpdateCheck::Available(p)
            if p.tag == expected.tag
                && p.name == expected.name
                && p.size == expected.size
                && p.digest == expected.digest =>
        {
            Ok(())
        }
        _ => Err(UpdateError::ReleaseChanged),
    }
}

#[cfg(any(windows, test))]
fn require_fresh_stage(age: Duration) -> Result<(), UpdateError> {
    if age <= MAX_STAGE_AGE {
        Ok(())
    } else {
        Err(UpdateError::ReleaseChanged)
    }
}

impl DesktopRuntime {
    /// Stage only the currently offered stable update alongside the official running EXE.
    /// No job is interrupted and no installed file is touched during this operation.
    pub fn prepare_studio_update(&self, package: &Package) -> Result<PreparedUpdate, UpdateError> {
        if self.is_demo() {
            return Err(UpdateError::Demo);
        }
        if !package.supports_restart() {
            return Err(UpdateError::ManualOnly);
        }
        #[cfg(not(windows))]
        {
            Err(UpdateError::ManualOnly)
        }
        #[cfg(windows)]
        {
            let http = super::client()?;
            let name = super::platform_asset()?;
            let response = super::get_metadata(&http, super::LATEST)?;
            require_same_offer(
                package,
                super::read_metadata(response.status(), response, super::CURRENT_VERSION, name)?,
            )?;
            let (target, installed) = verified_install(&http, package)?;
            let stage = stage_candidate(&target, package, || {
                super::transfer::download(&http, package)
            })?;
            Ok(PreparedUpdate {
                stage,
                package: package.clone(),
                _installed: installed,
                created: std::time::Instant::now(),
            })
        }
    }

    /// Reserve idle Studio, arm the helper, then (and only then) commit to an orderly quit.
    pub fn start_studio_restart(&self, prepared: PreparedUpdate) -> Result<(), UpdateError> {
        if self.is_demo() {
            return Err(UpdateError::Demo);
        }
        #[cfg(not(windows))]
        {
            let _ = prepared;
            Err(UpdateError::ManualOnly)
        }
        #[cfg(windows)]
        {
            require_fresh_stage(prepared.created.elapsed())?;
            // A maintainer may withdraw or supersede an offer during the download.
            // Fail before requesting quit, not after replacing the EXE.
            let http = super::client()?;
            let response = super::get_metadata(&http, super::LATEST)?;
            require_same_offer(
                &prepared.package,
                super::read_metadata(
                    response.status(),
                    response,
                    super::CURRENT_VERSION,
                    super::platform_asset()?,
                )?,
            )?;
            let reservation = self
                .reserve_update_restart()
                .map_err(|_| UpdateError::Busy)?;
            super::native::arm_update_handoff(
                prepared.stage.path(),
                prepared.package.size,
                prepared.package.digest,
                self.update_home(),
                self.db_path(),
            )
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    UpdateError::Busy
                } else {
                    UpdateError::Handoff
                }
            })?;
            // The armed helper owns its private stage and recovery copy past this point.
            let _dir = prepared.stage.keep();
            reservation.request_quit();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
