//! Optional removal of the one confirmed old executable after its helper
//! exits. No scanning, arbitrary paths, old receipts or public deletion IPC.
use super::*;
use crate::ipc::{AppEndpoint, app_lock_path_for_db, probe_running_app};
use std::fmt::Write as _;
use transaction::ReadyLaunch;

const MAX_OFFER: usize = 1024;
const CONNECT_WAIT: Duration = Duration::from_secs(10);
const PROOF_WAIT: Duration = Duration::from_secs(30);
const FRAME_WAIT: Duration = Duration::from_secs(5);
const EXIT_WAIT_MS: u32 = 15_000;
const ACK: u8 = b'C';
const COMMIT: u8 = b'K';

#[derive(Serialize, Deserialize)]
struct Offer {
    old_version: String,
    new_size: u64,
    new_digest: [u8; 32],
}

fn pipe_name(token: &str) -> PathBuf {
    // Do not expose the existing IPC bearer in the enumerable pipe namespace.
    let mut hash = Sha256::new();
    Digest::update(&mut hash, b"Weibo2GPhotos/recovery-cleanup/v1\0");
    Digest::update(&mut hash, token.as_bytes());
    let mut name = String::from(r"\\.\pipe\weibo2gphotos-recovery-");
    for byte in hash.finalize() {
        let _ = write!(name, "{byte:02x}");
    }
    PathBuf::from(name)
}

pub(super) fn offer(ready: &ReadyLaunch, req: &Request) -> io::Result<()> {
    let pipe = win::CleanupPipe::create(pipe_name(&ready.endpoint.token).as_os_str())?;
    // The held Shell process handle authenticates the exact launched client,
    // not a replacement PID, and never waits indefinitely.
    pipe.connect(&ready.process, CONNECT_WAIT)?;
    let frame = serde_json::to_vec(&Offer {
        old_version: super::super::CURRENT_VERSION.to_owned(),
        new_size: req.size,
        new_digest: req.digest,
    })?;
    if frame.is_empty() || frame.len() > MAX_OFFER {
        return Err(invalid("invalid cleanup offer"));
    }
    let mut bytes = (frame.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&frame);
    pipe.send(&bytes)?;
    let mut ack = [0];
    pipe.receive(&mut ack, PROOF_WAIT)?;
    if ack != [ACK] {
        return Err(invalid("cleanup receiver declined"));
    }
    // A receiver cannot infer consent from a zero exit: this optional offer
    // may have timed out. Commit explicitly only after the exact ACK.
    pipe.send(&[COMMIT])?;
    // Give the receiver a bounded chance to consume the committed byte
    // before the server handle closes. Authority is already committed;
    // missing confirmation here cannot grant any new authority.
    let _ = pipe.receive(&mut ack, FRAME_WAIT);
    Ok(())
}

fn ready_workspace(lock: &Path, token: &str) -> bool {
    probe_running_app(lock).is_some_and(
        |AppEndpoint {
             pid,
             token: endpoint_token,
             ..
         }| { pid == std::process::id() && endpoint_token == token },
    )
}

fn existing_offer(pipe: &File) -> io::Result<Offer> {
    let mut length = [0; 4];
    win::read_pipe_exact(pipe, &mut length, FRAME_WAIT)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_OFFER {
        return Err(invalid("invalid cleanup offer bounds"));
    }
    let mut frame = vec![0; length];
    win::read_pipe_exact(pipe, &mut frame, FRAME_WAIT)?;
    serde_json::from_slice(&frame).map_err(io::Error::from)
}

fn official_previous(offer: &Offer, backup: &File) -> io::Result<()> {
    use super::super::{
        CURRENT_VERSION, REPO, bounded_body, client, get_metadata, restart, version,
    };
    let old_version =
        version(&offer.old_version).ok_or_else(|| invalid("invalid previous version"))?;
    let current = version(CURRENT_VERSION).ok_or_else(|| invalid("invalid current version"))?;
    if old_version >= current {
        return Err(invalid("previous version is not an older stable release"));
    }
    let metadata = format!(
        "https://api.github.com/repos/{REPO}/releases/tags/v{}",
        offer.old_version
    );
    // Public release identity only; never touch provider credentials or the DB.
    let result = (|| {
        let response = get_metadata(&client()?, &metadata)?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(super::super::UpdateError::Verification);
        }
        restart::source_package(&bounded_body(response)?, &offer.old_version)
    })()
    .map_err(|_| invalid("previous official release cannot be verified"))?;
    if !restart::matches_artifact(backup, &result)? {
        return Err(invalid(
            "cleanup peer is not the exact previous official release",
        ));
    }
    Ok(())
}

fn known_stage(stage: &Path) -> io::Result<()> {
    // Unexpected names make ownership uncertain even though we remove only
    // the old EXE. Keep all recovery data.
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        let metadata = entry.path().symlink_metadata()?;
        if !matches!(
            entry.file_name().to_str(),
            Some(PREVIOUS | "update-result.txt" | "update-diagnostics.txt")
        ) || !metadata.is_file()
            || metadata.file_attributes() & REPARSE_POINT != 0
        {
            return Err(invalid("unexpected file in recovery stage"));
        }
    }
    Ok(())
}

fn pinned_for_cleanup(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ | SHARE_DELETE)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(invalid("invalid recovery executable"));
    }
    Ok(file)
}

fn receive(
    target: PathBuf,
    lock: PathBuf,
    token: String,
    verify_previous: impl FnOnce(&Offer, &File) -> io::Result<()>,
) -> io::Result<()> {
    if !ready_workspace(&lock, &token) {
        return Err(invalid("cleanup workspace not ready"));
    }
    let pipe = win::cleanup_client(&pipe_name(&token), CONNECT_WAIT)?;
    // Resolve the actual server process before receiving a frame. The path
    // comes from the native process handle, never from the request.
    let helper = win::pipe_creator(&pipe)?;
    let backup_path = helper.image()?;
    let stage = backup_path
        .parent()
        .ok_or_else(|| invalid("missing recovery directory"))?;
    if backup_path.file_name().is_none_or(|name| name != PREVIOUS) || helper.exited(0)? {
        return Err(invalid("not the live recovery helper"));
    }
    verify_layout(stage, &target)?;
    let directory = win::open_install_directory(
        target
            .parent()
            .ok_or_else(|| invalid("missing installation folder"))?,
    )?;
    let _stage = win::open_install_directory(stage)?;
    known_stage(stage)?;
    let backup = pinned_for_cleanup(&backup_path)?;
    let identity = win::file_identity(&backup)?;
    if !win::same_volume(&backup, &directory)? {
        return Err(invalid("recovery copy outside installation volume"));
    }
    let installed = pinned(&target)?;
    let offer = existing_offer(&pipe)?;
    if offer.new_size == 0
        || offer.new_size > super::super::MAX_ARCHIVE
        || installed.metadata()?.len() != offer.new_size
        || hash(&installed)? != offer.new_digest
    {
        return Err(invalid("cleanup offer does not match running installation"));
    }
    verify_previous(&offer, &backup)?;
    let receipt = pinned(&stage.join("update-result.txt"))?;
    let mut text = String::new();
    (&receipt).take(32).read_to_string(&mut text)?;
    if text != "restarted\n" || helper.exited(0)? {
        return Err(invalid("restart not confirmed by the live helper"));
    }
    // The actual helper has authenticated us by its Shell-launched process
    // handle. Retain our process handle and exact file identities across ACK.
    (&pipe).write_all(&[ACK])?;
    let mut commit = [0];
    win::read_pipe_exact(&pipe, &mut commit, FRAME_WAIT)?;
    if commit != [COMMIT] {
        return Err(invalid("cleanup offer was not committed"));
    }
    (&pipe).write_all(&[ACK])?;
    drop(pipe);
    if !helper.exited(EXIT_WAIT_MS)? || !helper.exited_successfully()? {
        return Err(invalid("recovery helper did not exit successfully"));
    }
    if !ready_workspace(&lock, &token) || target.with_file_name(INSTALL_LOCK).try_exists()? {
        return Err(invalid("cleanup workspace or install lock changed"));
    }
    known_stage(stage)?;
    // Keep the original handle open (SHARE_DELETE but not WRITE) while
    // verifying the delete-capable handle's exact identity. No recursion,
    // alternate-stream removal, or deletion of failed/legacy stages.
    win::delete_verified_file(&backup_path, identity, &helper)?;
    drop(backup);
    Ok(())
}

fn cleanup_target() -> Option<PathBuf> {
    let target = std::env::current_exe().ok()?;
    if !target.file_name()?.eq_ignore_ascii_case(TARGET)
        || win::running_elevated().unwrap_or(true)
        || !target.with_file_name(INSTALL_LOCK).try_exists().ok()?
    {
        return None;
    }
    Some(target)
}

/// Called only after the new Studio publishes its real ready endpoint.
/// Older helpers and ordinary launches do not offer cleanup. Keep receipts
/// and all unconfirmed recovery copies; only the exact old EXE is eligible.
pub fn start_recovery_cleanup(db_path: &Path, token: &str) {
    let Some(target) = cleanup_target() else {
        return;
    };
    let lock = app_lock_path_for_db(db_path);
    let token = token.to_owned();
    let _ = std::thread::Builder::new()
        .name("update-recovery-cleanup".into())
        .spawn(move || {
            let _ = receive(target, lock, token, official_previous);
        });
}

/// The disposable fixture has synthetic EXEs, not official release digests.
/// Production builds cannot select this verifier using environment or argv.
#[cfg(all(feature = "test-support", debug_assertions))]
pub fn fixture_recovery_cleanup(
    db_path: &Path,
    token: &str,
    old_digest: [u8; 32],
) -> io::Result<std::thread::JoinHandle<io::Result<()>>> {
    let target = cleanup_target().ok_or_else(|| invalid("fixture has no update handoff"))?;
    let lock = app_lock_path_for_db(db_path);
    let token = token.to_owned();
    std::thread::Builder::new()
        .name("update-fixture-cleanup".into())
        .spawn(move || {
            receive(target, lock, token, |_, backup| {
                if hash(backup)? != old_digest {
                    return Err(invalid("fixture previous digest mismatch"));
                }
                Ok(())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_pipe_name_never_exposes_ipc_bearer() {
        let token = "fixture-private-bearer";
        let name = pipe_name(token);
        assert!(!name.to_string_lossy().contains(token));
        assert_eq!(name, pipe_name(token));
        assert_ne!(name, pipe_name("different-token"));
    }

    #[test]
    fn cleanup_refuses_unknown_stage_and_nonolder_release_before_network() {
        let temp = tempfile::tempdir().unwrap();
        let backup = temp.path().join(PREVIOUS);
        fs::write(&backup, b"synthetic").unwrap();
        fs::write(temp.path().join("update-result.txt"), b"restarted\n").unwrap();
        assert!(known_stage(temp.path()).is_ok());
        fs::write(temp.path().join("sentinel.txt"), b"preserve").unwrap();
        assert!(known_stage(temp.path()).is_err());
        fs::remove_file(temp.path().join("sentinel.txt")).unwrap();
        fs::create_dir(temp.path().join("update-diagnostics.txt")).unwrap();
        assert!(known_stage(temp.path()).is_err());
        let backup = pinned_for_cleanup(&backup).unwrap();
        for version in ["../other", "v0.0.1", super::super::super::CURRENT_VERSION] {
            let offer = Offer {
                old_version: version.into(),
                new_size: 1,
                new_digest: [0; 32],
            };
            assert!(official_previous(&offer, &backup).is_err());
        }
    }
}
