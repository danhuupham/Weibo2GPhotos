use super::*;
use std::borrow::Borrow;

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

/// The image's data stream and any existing Internet-zone stream remain guarded.
/// The rename-access handle is the exact object from which the digest was read.
pub(super) struct VerifiedImage<F> {
    image: F,
    zone: Option<ZoneReceipt>,
}

struct ZoneReceipt {
    _file: File,
    digest: [u8; 32],
}

impl<F> VerifiedImage<F> {
    fn zone_digest(&self) -> Option<[u8; 32]> {
        self.zone.as_ref().map(|zone| zone.digest)
    }
}

fn verify<F: Borrow<File>>(
    file: F,
    path: &Path,
    req: &Request,
    zone_share: u32,
) -> io::Result<VerifiedImage<F>> {
    if req.size == 0
        || req.size > super::super::MAX_ARCHIVE
        || file.borrow().metadata()?.len() != req.size
        || hash(file.borrow())? != req.digest
    {
        return Err(invalid(
            "release content no longer matches its verified receipt",
        ));
    }
    // Private in-place staging no longer manufactures a zone stream. If one
    // exists, leave it intact and retain the existing conservative validation.
    // Sharing is per NTFS stream. FILE_SHARE_DELETE permits the handle rename.
    let mut path = path.as_os_str().to_owned();
    path.push(":Zone.Identifier");
    let zone = match OpenOptions::new()
        .read(true)
        .share_mode(zone_share)
        .open(&path)
    {
        Ok(zone) => {
            let mut text = String::new();
            (&zone).take(4097).read_to_string(&mut text)?;
            if text.len() > 4096
                || !matches!(text.lines().next(), Some("[ZoneTransfer]"))
                || !text
                    .lines()
                    .filter_map(|l| l.strip_prefix("ZoneId="))
                    .eq(["3"])
            {
                return Err(invalid("invalid Internet zone on the verified executable"));
            }
            Some(ZoneReceipt {
                _file: zone,
                digest: Sha256::digest(text.as_bytes()).into(),
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    Ok(VerifiedImage { image: file, zone })
}

pub(super) fn verify_new(
    path: &Path,
    req: &Request,
    original: &File,
    directory: &File,
) -> io::Result<VerifiedImage<win::RenameImage>> {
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

fn verify_installed(
    path: &Path,
    req: &Request,
    original_zone: Option<[u8; 32]>,
) -> io::Result<VerifiedImage<File>> {
    let installed = verify(pinned(path)?, path, req, SHARE_READ)?;
    if original_zone.is_some() && installed.zone_digest() != original_zone {
        return Err(invalid(
            "existing Internet zone changed during installation",
        ));
    }
    Ok(installed)
}

pub(super) struct ReadyLaunch {
    pub(super) process: win::Process,
    pub(super) endpoint: crate::ipc::AppEndpoint,
}

fn wait_ready(process: &win::Process, lock: &Path) -> io::Result<Option<crate::ipc::AppEndpoint>> {
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if process.exited(0)? {
            return Ok(None);
        }
        if let Some(endpoint) = crate::ipc::probe_running_app(lock)
            && endpoint.pid == process.id()
        {
            return Ok((!process.exited(0)?).then_some(endpoint));
        }
        if Instant::now() >= until {
            return Ok(None);
        }
        std::thread::sleep(POLL);
    }
}

// Only fixed operation labels and Win32 numeric codes; never record original
// argv, user paths, credentials, provider data or OS-generated error text.
// Diagnostics are best-effort and cannot change the install decision.
struct Diagnostics(Option<File>);

impl Diagnostics {
    fn open(stage: &Path) -> Self {
        Self(File::create_new(stage.join("update-diagnostics.txt")).ok())
    }

    fn event(&mut self, label: &'static str) {
        if let Some(file) = &mut self.0 {
            let _ = writeln!(file, "{label}");
            let _ = file.flush();
        }
    }

    fn check<T>(&mut self, label: &'static str, result: io::Result<T>) -> io::Result<T> {
        if let Some(file) = &mut self.0 {
            let _ = match &result {
                Ok(_) => writeln!(file, "{label}: ok"),
                Err(error) => match error.raw_os_error() {
                    Some(code) => writeln!(file, "{label}: win32={code}"),
                    None => writeln!(file, "{label}: rejected"),
                },
            };
            let _ = file.flush();
        }
        result
    }
}

fn restore(
    target: &Path,
    directory: &File,
    stage: &Path,
    expected_old: [u8; 32],
    req: &Request,
    diagnostics: &mut Diagnostics,
) -> Outcome {
    let rollback = stage.join("restore.exe");
    let result = (|| {
        // Do not overwrite another update or a user's manual repair.
        let installed = diagnostics.check("restore-open-installed", pinned(target))?;
        if diagnostics.check("restore-hash-installed", hash(&installed))? != req.digest {
            diagnostics.event("restore-refused-installed-changed");
            return Err(invalid("installation changed"));
        }
        diagnostics.check(
            "restore-copy",
            win::copy_image_new(&stage.join(PREVIOUS), &rollback),
        )?;
        let source = diagnostics.check("restore-open-copy", win::open_rename_image(&rollback))?;
        if diagnostics.check("restore-hash-copy", hash(&source))? != expected_old
            || diagnostics.check("restore-copy-permissions", win::image_security(&source))?
                != diagnostics.check(
                    "restore-target-permissions",
                    win::image_security(&installed),
                )?
        {
            diagnostics.event("restore-refused-copy-changed");
            return Err(invalid("backup changed or permissions differ"));
        }
        let basename = target
            .file_name()
            .ok_or_else(|| invalid("missing executable name"))?;
        drop(installed);
        diagnostics.check(
            "restore-rename",
            win::replace_image(&source, directory, basename),
        )?;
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
    verified: VerifiedImage<win::RenameImage>,
    old: File,
    req: &Request,
    expected_old: [u8; 32],
) -> (Outcome, Option<ReadyLaunch>) {
    let mut diagnostics = Diagnostics::open(stage);
    // Candidate remained open from verification, through READY and the old
    // process exit. Commit directly from that handle, never re-resolve its
    // staging pathname. The destination directory was pinned before READY.
    let Some(basename) = target.file_name() else {
        return (Outcome::NotInstalled, None);
    };
    if !matches!(
        diagnostics.check(
            "commit-permissions",
            win::image_security(&verified.image).and_then(|s| Ok(s == win::image_security(&old)?)),
        ),
        Ok(true)
    ) {
        diagnostics.event("commit-refused-permissions-changed");
        return (Outcome::InstallationChanged, None);
    }
    drop(old);
    if diagnostics
        .check(
            "commit-rename",
            win::replace_image(&verified.image, directory, basename),
        )
        .is_err()
    {
        return (Outcome::NotInstalled, None);
    }
    let original_zone = verified.zone_digest();
    drop(verified);

    // Reopen the newly named image read-only so the Windows Shell can open
    // it without inheriting the rename access. A later unrelated filesystem
    // change is not authority to execute or overwrite another pathname.
    let Ok(installed) = diagnostics.check(
        "commit-verify-installed",
        verify_installed(target, req, original_zone),
    ) else {
        // No new code was launched. If the image is still our candidate but
        // its existing zone stream could not be confirmed, restore the old one.
        return (
            restore(
                target,
                directory,
                stage,
                expected_old,
                req,
                &mut diagnostics,
            ),
            None,
        );
    };
    let Ok(cwd) = diagnostics.check("restart-working-directory", std::env::current_dir()) else {
        drop(installed);
        return (
            restore(
                target,
                directory,
                stage,
                expected_old,
                req,
                &mut diagnostics,
            ),
            None,
        );
    };
    let args: Vec<_> = req.args.iter().map(|s| OsString::from_wide(s)).collect();
    // Keep the actual verified image open, denying write/delete while
    // Windows Shell decides whether to allow this program.
    let launch_path = target.to_owned();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("update-windows-shell".into())
        .spawn(move || {
            let activation = win::shell_open(&launch_path, &args, &cwd);
            drop(installed);
            let _ = tx.send(activation);
        });
    if diagnostics.check("restart-shell-thread", worker).is_err() {
        return (
            restore(
                target,
                directory,
                stage,
                expected_old,
                req,
                &mut diagnostics,
            ),
            None,
        );
    }
    // An unanswered OS prompt must not hold workspace locks indefinitely.
    // On timeout neither cancel security UI nor guess whether launch happened.
    let Ok(activation) = rx.recv_timeout(Duration::from_secs(120)) else {
        diagnostics.event("restart-shell-unconfirmed-timeout");
        return (Outcome::RestartUnconfirmed, None);
    };
    let db = PathBuf::from(OsString::from_wide(&req.db));
    let endpoint = crate::ipc::app_lock_path_for_db(&db);
    match diagnostics.check("restart-shell-open", activation) {
        Ok(Some(process)) => {
            if let Ok(Some(endpoint)) =
                diagnostics.check("restart-wait-ready", wait_ready(&process, &endpoint))
            {
                diagnostics.event("restart-ready");
                (Outcome::Restarted, Some(ReadyLaunch { process, endpoint }))
            } else {
                diagnostics.event("restart-unconfirmed");
                (Outcome::RestartUnconfirmed, None)
            }
        }
        Ok(None) => {
            diagnostics.event("restart-shell-no-process");
            (Outcome::RestartUnconfirmed, None)
        }
        // A process which crashed before readiness may already have opened
        // or upgraded the library. Never silently downgrade in that case.
        // 1223 = ERROR_CANCELLED, 193 = ERROR_BAD_EXE_FORMAT: Windows
        // refused activation before executing any new instructions.
        Err(error) if matches!(error.raw_os_error(), Some(1223 | 193)) => (
            restore(
                target,
                directory,
                stage,
                expected_old,
                req,
                &mut diagnostics,
            ),
            None,
        ),
        _ => (Outcome::RestartUnconfirmed, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &[u8] = b"synthetic previous image; never executed";
    const NEW: &[u8] = b"synthetic candidate image; never executed";
    const OLD_ZONE: &[u8] =
        b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/old.exe\r\n";
    const NEW_ZONE: &[u8] =
        b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/new.exe\r\n";

    fn zone_path(image: &Path) -> PathBuf {
        let mut name = image.as_os_str().to_owned();
        name.push(":Zone.Identifier");
        PathBuf::from(name)
    }

    fn candidate_receipt() -> Request {
        Request {
            size: NEW.len() as u64,
            digest: Sha256::digest(NEW).into(),
            args: vec![],
            home: vec![],
            db: vec![],
        }
    }

    #[test]
    fn native_verified_commit_preserves_present_zone_and_accepts_verified_unmarked_stage() {
        for mark in [None, Some(NEW_ZONE)] {
            let temp = tempfile::tempdir().unwrap();
            let stage = temp.path().join(".w2g-update-test");
            fs::create_dir(&stage).unwrap();
            let staged = stage.join(TARGET);
            let installed = temp.path().join(TARGET);
            fs::write(&installed, OLD).unwrap();
            fs::write(zone_path(&installed), OLD_ZONE).unwrap();
            let previous = stage.join(PREVIOUS);
            win::copy_image_new(&installed, &previous).unwrap();
            fs::write(&staged, NEW).unwrap();
            if let Some(mark) = mark {
                fs::write(zone_path(&staged), mark).unwrap();
            }
            let directory = win::open_install_directory(temp.path()).unwrap();
            let old = pinned(&installed).unwrap();
            let req = candidate_receipt();
            let candidate = verify_new(&staged, &req, &old, &directory).unwrap();
            let original_zone = candidate.zone_digest();
            assert_eq!(
                original_zone,
                mark.map(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)))
            );
            drop(old);
            win::replace_image(&candidate.image, &directory, installed.file_name().unwrap())
                .unwrap();
            drop(candidate);
            let installed_guard = verify_installed(&installed, &req, original_zone).unwrap();
            assert_eq!(installed_guard.zone_digest(), original_zone);
            if let Some(mark) = mark {
                assert_eq!(fs::read(zone_path(&installed)).unwrap(), mark);
            } else {
                assert!(!zone_path(&installed).try_exists().unwrap());
            }
            assert_eq!(fs::read(&installed).unwrap(), NEW);
            assert_eq!(fs::read(&previous).unwrap(), OLD);
            assert_eq!(fs::read(zone_path(&previous)).unwrap(), OLD_ZONE);
        }
    }

    #[test]
    fn native_verification_rejects_wrong_bytes_and_changed_or_invalid_existing_zone() {
        let temp = tempfile::tempdir().unwrap();
        let installed = temp.path().join(TARGET);
        fs::write(&installed, OLD).unwrap();
        assert!(verify_installed(&installed, &candidate_receipt(), None).is_err());
        fs::write(&installed, NEW).unwrap();
        let original = Some(Sha256::digest(NEW_ZONE).into());
        assert!(verify_installed(&installed, &candidate_receipt(), original).is_err());
        fs::write(zone_path(&installed), OLD_ZONE).unwrap();
        assert!(verify_installed(&installed, &candidate_receipt(), original).is_err());
        fs::write(zone_path(&installed), b"[ZoneTransfer]\r\nZoneId=4\r\n").unwrap();
        assert!(verify_installed(&installed, &candidate_receipt(), None).is_err());
        assert_eq!(
            fs::read(zone_path(&installed)).unwrap(),
            b"[ZoneTransfer]\r\nZoneId=4\r\n"
        );
    }

    #[test]
    fn native_restore_after_simulated_prelaunch_refusal_preserves_backup_and_zone() {
        // Exercise real Windows file copy, verification and handle-bound rename
        // on disposable bytes. Simulate the prelaunch refusal decision only;
        // do not start either file and do not bypass Windows Shell security.
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join(".w2g-update-test");
        fs::create_dir(&stage).unwrap();
        let previous = stage.join(PREVIOUS);
        let installed = temp.path().join(TARGET);
        fs::write(&previous, OLD).unwrap();
        fs::write(zone_path(&previous), OLD_ZONE).unwrap();
        // The actual helper retains this read guard over previous.exe while
        // restoring via a separate verified copy.
        let _previous_guard = pinned(&previous).unwrap();
        fs::write(&installed, NEW).unwrap();
        fs::write(zone_path(&installed), NEW_ZONE).unwrap();
        let original_security = win::image_security(&pinned(&installed).unwrap()).unwrap();
        let sentinel = temp.path().join("unrelated.txt");
        fs::write(&sentinel, b"unchanged").unwrap();

        let directory = win::open_install_directory(temp.path()).unwrap();
        let mut diagnostics = Diagnostics::open(&stage);
        let outcome = restore(
            &installed,
            &directory,
            &stage,
            Sha256::digest(OLD).into(),
            &candidate_receipt(),
            &mut diagnostics,
        );
        assert_eq!(outcome.label(), "previous-restored");
        assert_eq!(fs::read(&installed).unwrap(), OLD);
        assert_eq!(fs::read(zone_path(&installed)).unwrap(), OLD_ZONE);
        assert_eq!(
            win::image_security(&pinned(&installed).unwrap()).unwrap(),
            original_security
        );
        assert_eq!(fs::read(&previous).unwrap(), OLD);
        assert_eq!(fs::read(zone_path(&previous)).unwrap(), OLD_ZONE);
        assert_eq!(fs::read(sentinel).unwrap(), b"unchanged");
        assert!(!stage.join("restore.exe").exists());
    }

    #[test]
    fn native_restore_refuses_a_target_changed_after_install() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join(".w2g-update-test");
        fs::create_dir(&stage).unwrap();
        let previous = stage.join(PREVIOUS);
        let installed = temp.path().join(TARGET);
        fs::write(&previous, OLD).unwrap();
        fs::write(zone_path(&previous), OLD_ZONE).unwrap();
        fs::write(&installed, b"another installation").unwrap();

        let directory = win::open_install_directory(temp.path()).unwrap();
        let mut diagnostics = Diagnostics::open(&stage);
        let outcome = restore(
            &installed,
            &directory,
            &stage,
            Sha256::digest(OLD).into(),
            &candidate_receipt(),
            &mut diagnostics,
        );
        assert_eq!(outcome.label(), "recovery-required");
        assert_eq!(fs::read(&installed).unwrap(), b"another installation");
        assert_eq!(fs::read(&previous).unwrap(), OLD);
        assert_eq!(fs::read(zone_path(&previous)).unwrap(), OLD_ZONE);
        assert!(!stage.join("restore.exe").exists());
    }
}
