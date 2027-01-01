//! Explicit Windows portable update handoff. No target, URL, digest or command
//! is accepted on the command line. The helper is a copy of the *old* running
//! executable and remains the recoverable previous image.
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use w2g_platform::update_native as win;

mod cleanup;
mod transaction;

#[cfg(all(feature = "test-support", debug_assertions))]
pub use cleanup::fixture_recovery_cleanup;
pub use cleanup::start_recovery_cleanup;

const TARGET: &str = "weibo2gphotos.exe";
const PREVIOUS: &str = "previous.exe";
const INSTALL_LOCK: &str = ".weibo2gphotos-update.lock";
const HELPER: &str = "--portable-update-handoff";
const MAX_FRAME: usize = 1_048_576;
const PREPARE_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
const BUSY: u8 = 66;
const READY: u8 = b'R';
const ARM: u8 = b'A';
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const REPARSE_POINT: u32 = 0x400;
const SHARE_READ: u32 = 1;
const SHARE_DELETE: u32 = 4;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn regular(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(invalid("expected a regular file, not a reparse point"));
    }
    Ok(())
}

fn pinned(path: &Path) -> io::Result<File> {
    regular(path)?;
    let file = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(invalid("expected a regular file, not a reparse point"));
    }
    Ok(file)
}

fn hash(file: &File) -> io::Result<[u8; 32]> {
    let mut reader = file;
    let mut hash = Sha256::new();
    let mut bytes = [0_u8; 64 * 1024];
    loop {
        let count = reader.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
    }
    Ok(hash.finalize().into())
}

#[derive(Serialize, Deserialize)]
struct Request {
    size: u64,
    digest: [u8; 32],
    // Windows OS strings can contain unpaired surrogates. Never round-trip
    // launch paths/arguments through lossy UTF-8 or cmd.exe syntax.
    args: Vec<Vec<u16>>,
    home: Vec<u16>,
    db: Vec<u16>,
}

fn same_file_path(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(fs::canonicalize(a)? == fs::canonicalize(b)?)
}

fn verify_layout(stage: &Path, target: &Path) -> io::Result<()> {
    let tag = stage
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(".w2g-update-"));
    if tag.is_none_or(|s| s.is_empty() || !s.bytes().all(|c| c.is_ascii_alphanumeric()))
        || !target
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case(TARGET))
        || !same_file_path(
            stage
                .parent()
                .ok_or_else(|| invalid("missing update folder"))?,
            target
                .parent()
                .ok_or_else(|| invalid("missing installed folder"))?,
        )?
    {
        return Err(invalid("install layout does not support in-place update"));
    }
    let meta = stage.symlink_metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(invalid("invalid update folder"));
    }
    if target.symlink_metadata()?.permissions().readonly() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "installed executable is read-only",
        ));
    }
    regular(target)
}

/// Called off the UI thread after explicit consent and official release
/// verification. The caller owns a fresh same-volume staging directory and
/// must transfer its ownership to this handoff before requesting orderly quit.
/// This function does not close Studio or accept a destination executable.
pub fn arm_update_handoff(
    stage_dir: &Path,
    size: u64,
    digest: [u8; 32],
    app_home: &Path,
    db_path: &Path,
) -> io::Result<()> {
    let target = std::env::current_exe()?;
    verify_layout(stage_dir, &target)?;
    let staged = stage_dir.join(TARGET);
    regular(&staged)?;
    let backup = stage_dir.join(PREVIOUS);
    // Never overwrite another file. Windows CopyFileW preserves alternate
    // streams, including the old image's zone information, if any.
    win::copy_image_new(&target, &backup)?;
    let old_handle = pinned(&target)?;
    let backup_handle = pinned(&backup)?;
    if hash(&old_handle)? != hash(&backup_handle)? {
        return Err(invalid("could not verify the previous executable"));
    }

    let request = Request {
        size,
        digest,
        args: std::env::args_os()
            .skip(1)
            .map(|s| s.encode_wide().collect())
            .collect(),
        home: app_home.as_os_str().encode_wide().collect(),
        db: db_path.as_os_str().encode_wide().collect(),
    };
    let frame = serde_json::to_vec(&request)?;
    if frame.len() > MAX_FRAME {
        return Err(invalid("launch settings are too large"));
    }
    let mut child = Command::new(&backup)
        .arg(HELPER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let result = handshake(&mut child, &frame);
    if result.is_err() {
        // EOF cancels a helper which did not receive ARM. Wait for it to
        // release its mapped backup and stage handles before TempDir drops.
        // Never kill a helper or wait indefinitely on a wedged filesystem.
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "update helper cancellation timed out; temporary files may remain",
                ));
            }
            std::thread::sleep(POLL);
        }
    }
    result
}

fn handshake(child: &mut Child, frame: &[u8]) -> io::Result<()> {
    let mut control = child
        .stdin
        .take()
        .ok_or_else(|| invalid("no handoff pipe"))?;
    let mut response = child
        .stdout
        .take()
        .ok_or_else(|| invalid("no handoff reply"))?;
    control.write_all(&(frame.len() as u32).to_le_bytes())?;
    control.write_all(frame)?;
    let until = Instant::now() + PREPARE_TIMEOUT;
    while !win::pipe_has_data(&response)? {
        if child.try_wait()?.is_some() || Instant::now() >= until {
            return Err(invalid(
                "the updater was not ready; Studio will remain open",
            ));
        }
        std::thread::sleep(POLL);
    }
    let mut ready = [0];
    response.read_exact(&mut ready)?;
    if ready == [BUSY] {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "workspace is busy",
        ));
    }
    if ready != [READY] {
        return Err(invalid("the updater declined the handoff"));
    }
    // EOF, an early parent error or timeout BEFORE this commit leaves the
    // installed EXE untouched. The helper still requires an observed exit.
    control.write_all(&[ARM])?;
    Ok(())
}

/// Handle the private helper mode before normal CLI dispatch/keyring setup.
/// There is deliberately no form that accepts a path, URL or shell arguments.
pub fn startup(args: &[OsString]) -> Option<ExitCode> {
    if args.len() != 2 || args[1] != HELPER {
        return None;
    }
    Some(if run_helper().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn run_helper() -> io::Result<()> {
    let me = std::env::current_exe()?;
    if me.file_name().is_none_or(|s| s != PREVIOUS) {
        return Err(invalid("not an update helper"));
    }
    let stage = me
        .parent()
        .ok_or_else(|| invalid("missing staging directory"))?;
    let input = io::stdin();
    // Authenticate the origin before reading even the frame length. Direct
    // invocation by a console, script, a redirected file or a different pipe
    // creator must never be able to select bytes to install or jobs to lock.
    let parent = win::pipe_creator(&input)?;
    let target = parent.image()?;
    verify_layout(stage, &target)?;
    let old = pinned(&target)?;
    let previous = pinned(&me)?;
    let expected_old = hash(&previous)?;
    if hash(&old)? != expected_old {
        return Err(invalid("updater does not match its parent"));
    }

    let mut input = input.lock();
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(invalid("invalid handoff frame"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    let req: Request = serde_json::from_slice(&bytes)?;
    let home = PathBuf::from(OsString::from_wide(&req.home));
    let db = PathBuf::from(OsString::from_wide(&req.db));
    if !home.is_absolute() || !db.is_absolute() {
        return Err(invalid("missing launch context"));
    }
    let endpoint = crate::ipc::app_lock_path_for_db(&db);
    if crate::ipc::probe_running_app(&endpoint).is_none_or(|ep| ep.pid != parent.id()) {
        return Err(invalid("another Studio owns this workspace"));
    }
    // Across all app homes there is still only one executable to replace.
    // CREATE_NEW + DELETE_ON_CLOSE neither touches an existing file nor
    // leaves a stale mutex behind on an abrupt process exit.
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let install_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE)
        .open(target.with_file_name(INSTALL_LOCK))?;
    let locks = match crate::runtime::acquire_update_workspace_locks(&db, &home) {
        Ok(locks) => locks,
        Err(w2g_platform::lock::LockError::Contended(message)) => {
            io::stdout().lock().write_all(&[BUSY])?;
            io::stdout().lock().flush()?;
            return Err(io::Error::new(io::ErrorKind::WouldBlock, message));
        }
        Err(err) => return Err(io::Error::other(err)),
    };
    let directory = win::open_install_directory(
        target
            .parent()
            .ok_or_else(|| invalid("missing installation folder"))?,
    )?;
    // Keep the private stage directory identity stable while verifying its
    // image and any existing zone stream, through the final receipt.
    let _stage_directory = win::open_install_directory(stage)?;
    let staged = stage.join(TARGET);
    let verified = transaction::verify_new(&staged, &req, &old, &directory)?;
    // Neither side will change the target while Studio is still live.
    io::stdout().lock().write_all(&[READY])?;
    io::stdout().lock().flush()?;
    let mut arm = [0];
    input.read_exact(&mut arm)?;
    if arm != [ARM] {
        return Err(invalid("handoff cancelled"));
    }

    let (receipt, ready) = if !parent.exited(45_000)? {
        (transaction::Outcome::ParentStillRunning, None)
    } else if !parent.exited_successfully()?
        || w2g_platform::lock::ProcessLock::new(&endpoint).probe()
    {
        // A crash is not orderly consent to replace the installation. Do not
        // disturb a second Studio which already took the instance lock either.
        (transaction::Outcome::NotInstalled, None)
    } else {
        transaction::apply(
            &target,
            stage,
            &directory,
            verified,
            old,
            &req,
            expected_old,
        )
    };
    let ok = receipt == transaction::Outcome::Restarted;
    drop(locks);
    let mut result = File::create_new(stage.join("update-result.txt"))?;
    writeln!(&mut result, "{}", receipt.label())?;
    result.sync_all()?;
    drop(result);
    if let Some(ready) = ready {
        // Optional, backwards-compatible cleanup. The helper still owns its
        // exact backup and installation lock. A missing/older receiver or
        // failed proof must never turn an already successful restart into failure.
        let _ = cleanup::offer(&ready, &req);
    }
    drop(install_lock);
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(receipt.label()))
    }
}
