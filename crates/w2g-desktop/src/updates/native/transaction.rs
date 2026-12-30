use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Restarted,
    ParentStillRunning,
    InstallationChanged,
    NotInstalled,
    PreviousRestored,
    RestartUnconfirmed,
    RecoveryRequired,
}

impl Outcome {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Restarted => "restarted",
            Self::ParentStillRunning => "parent-still-running",
            Self::InstallationChanged => "installation-changed",
            Self::NotInstalled => "not-installed",
            Self::PreviousRestored => "previous-restored",
            Self::RestartUnconfirmed => "restart-unconfirmed",
            Self::RecoveryRequired => "recovery-required",
        }
    }
}

/// The image's data stream and Internet-zone stream remain guarded. The
/// rename-access handle is the exact object from which the digest was read.
pub(super) struct VerifiedImage {
    image: File,
    _zone: File,
}

fn verify(file: File, path: &Path, req: &Request, zone_share: u32) -> io::Result<VerifiedImage> {
    if req.size == 0
        || req.size > super::super::MAX_ARCHIVE
        || file.metadata()?.len() != req.size
        || hash(&file)? != req.digest
    {
        return Err(invalid(
            "release content no longer matches its verified receipt",
        ));
    }
    // Sharing is per NTFS stream. Prevent writes to the Internet-zone stream
    // too; FILE_SHARE_DELETE is necessary during the handle-bound rename.
    let mut zone = path.as_os_str().to_owned();
    zone.push(":Zone.Identifier");
    let zone = OpenOptions::new()
        .read(true)
        .share_mode(zone_share)
        .open(&zone)?;
    let mut text = String::new();
    (&zone).take(4097).read_to_string(&mut text)?;
    if text.len() > 4096
        || !matches!(text.lines().next(), Some("[ZoneTransfer]"))
        || !text
            .lines()
            .filter_map(|l| l.strip_prefix("ZoneId="))
            .eq(["3"])
    {
        return Err(invalid("missing Internet zone on the verified executable"));
    }
    Ok(VerifiedImage {
        image: file,
        _zone: zone,
    })
}

pub(super) fn verify_new(
    path: &Path,
    req: &Request,
    original: &File,
    directory: &File,
) -> io::Result<VerifiedImage> {
    let image = win::open_rename_image(path)?;
    if !win::same_volume(&image, directory)? {
        return Err(invalid("update image is on a different filesystem"));
    }
    // Same-volume rename would otherwise retain staging permissions rather
    // than the installed file's. Custom ACL/owner/label -> manual update.
    if win::image_security(&image)? != win::image_security(original)? {
        return Err(invalid("update image has different filesystem permissions"));
    }
    verify(image, path, req, SHARE_READ | SHARE_DELETE)
}

fn verify_installed(path: &Path, req: &Request) -> io::Result<VerifiedImage> {
    verify(pinned(path)?, path, req, SHARE_READ)
}

fn wait_ready(process: &win::Process, lock: &Path) -> io::Result<bool> {
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if process.exited(0)? {
            return Ok(false);
        }
        if crate::ipc::probe_running_app(lock).is_some_and(|ep| ep.pid == process.id()) {
            return Ok(!process.exited(0)?);
        }
        if Instant::now() >= until {
            return Ok(false);
        }
        std::thread::sleep(POLL);
    }
}

fn restore(
    target: &Path,
    directory: &File,
    stage: &Path,
    expected_old: [u8; 32],
    req: &Request,
) -> Outcome {
    let rollback = stage.join("restore.exe");
    let result = (|| {
        // Do not overwrite another update or a user's manual repair.
        let installed = pinned(target)?;
        if hash(&installed)? != req.digest {
            return Err(invalid("installation changed"));
        }
        win::copy_image_new(&stage.join(PREVIOUS), &rollback)?;
        let source = win::open_rename_image(&rollback)?;
        if hash(&source)? != expected_old
            || win::image_security(&source)? != win::image_security(&installed)?
        {
            return Err(invalid("backup changed or permissions differ"));
        }
        let basename = target
            .file_name()
            .ok_or_else(|| invalid("missing executable name"))?;
        drop(installed);
        win::replace_image(&source, directory, basename)?;
        // Renamed the already verified handle, not a second source lookup.
        Ok(())
    })();
    if result.is_ok() {
        Outcome::PreviousRestored
    } else {
        Outcome::RecoveryRequired
    }
}

pub(super) fn apply(
    target: &Path,
    stage: &Path,
    directory: &File,
    verified: VerifiedImage,
    old: File,
    req: &Request,
    expected_old: [u8; 32],
) -> Outcome {
    // Candidate remained open from verification, through READY and the old
    // process exit. Commit directly from that handle, never re-resolve its
    // staging pathname. The destination directory was pinned before READY.
    let Some(basename) = target.file_name() else {
        return Outcome::NotInstalled;
    };
    if !matches!(
        win::image_security(&verified.image).and_then(|s| Ok(s == win::image_security(&old)?)),
        Ok(true)
    ) {
        return Outcome::InstallationChanged;
    }
    drop(old);
    if win::replace_image(&verified.image, directory, basename).is_err() {
        return Outcome::NotInstalled;
    }
    drop(verified);

    // Reopen the newly named image read-only so the Windows Shell can open
    // it without inheriting the rename access. A later unrelated filesystem
    // change is not authority to execute or overwrite another pathname.
    let Ok(installed) = verify_installed(target, req) else {
        // No new code was launched. If the image is still our candidate but
        // its marked stream could not be confirmed, restore the old one.
        return restore(target, directory, stage, expected_old, req);
    };
    let Ok(cwd) = std::env::current_dir() else {
        drop(installed);
        return restore(target, directory, stage, expected_old, req);
    };
    let args: Vec<_> = req.args.iter().map(|s| OsString::from_wide(s)).collect();
    // Keep the actual verified image open, denying write/delete while
    // Windows Shell decides whether to allow this Internet-marked program.
    let launch_path = target.to_owned();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("update-windows-shell".into())
        .spawn(move || {
            let activation = win::shell_open(&launch_path, &args, &cwd);
            drop(installed);
            let _ = tx.send(activation);
        });
    if worker.is_err() {
        return restore(target, directory, stage, expected_old, req);
    }
    // An unanswered OS prompt must not hold workspace locks indefinitely.
    // On timeout neither cancel security UI nor guess whether launch happened.
    let Ok(activation) = rx.recv_timeout(Duration::from_secs(120)) else {
        return Outcome::RestartUnconfirmed;
    };
    let db = PathBuf::from(OsString::from_wide(&req.db));
    let endpoint = crate::ipc::app_lock_path_for_db(&db);
    match activation {
        Ok(Some(process)) if matches!(wait_ready(&process, &endpoint), Ok(true)) => {
            Outcome::Restarted
        }
        // A process which crashed before readiness may already have opened
        // or upgraded the library. Never silently downgrade in that case.
        // 1223 = ERROR_CANCELLED, 193 = ERROR_BAD_EXE_FORMAT: Windows
        // refused activation before executing any new instructions.
        Err(error) if matches!(error.raw_os_error(), Some(1223 | 193)) => {
            restore(target, directory, stage, expected_old, req)
        }
        _ => Outcome::RestartUnconfirmed,
    }
}
