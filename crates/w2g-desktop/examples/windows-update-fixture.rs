//! Hosted Windows acceptance fixture, not shipped with Studio. A real old process exits,
//! its helper replaces a disposable EXE, and a distinct new process claims the same home.
//! The marked EXE is opened by Windows Shell under its normal consent policy.

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("This fixture needs a Windows desktop and NTFS.");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let args: Vec<_> = std::env::args_os().collect();
    if let Some(result) = w2g_desktop::updates::native::startup(&args) {
        return result;
    }
    match fixture::run(&args) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("Native update fixture failed: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod fixture {
    use std::error::Error;
    use std::ffi::{OsStr, OsString};
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::net::TcpListener;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{self, Command, ExitCode, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};
    use w2g_desktop::ipc::{app_lock_path_for_db, format_app_holder_metadata, probe_running_app};
    use w2g_desktop::updates::native::arm_update_handoff;
    use w2g_platform::lock::{ProcessLock, acquire_run_lock_for_db};

    type Result<T> = std::result::Result<T, Box<dyn Error>>;
    const APP: &str = "weibo2gphotos.exe";
    const HOME: &str = "Hồ sơ & library";
    const STAGE: &str = ".w2g-update-F1x297";
    const CANCELLED: u8 = 23;
    const NEW: &[u8] = b"W2G updater fixture: new PE overlay";
    const MARK: &str = "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://github.com/danhuupham/Weibo2GPhotos/releases/download/v9.9.9/weibo2gphotos.exe\r\n";

    fn digest(path: &Path) -> Result<[u8; 32]> {
        let mut hash = Sha256::new();
        let mut file = File::open(path)?;
        let mut buffer = [0; 64 * 1024];
        loop {
            let chunk = file.read(&mut buffer)?;
            if chunk == 0 {
                break;
            }
            hash.update(&buffer[..chunk]);
        }
        Ok(hash.finalize().into())
    }

    fn ads(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(":Zone.Identifier");
        PathBuf::from(name)
    }

    fn require(test: bool, error: &'static str) -> Result<()> {
        if test { Ok(()) } else { Err(error.into()) }
    }

    fn wait<T>(
        limit: Duration,
        label: &str,
        mut ready: impl FnMut() -> Result<Option<T>>,
    ) -> Result<T> {
        let start = Instant::now();
        loop {
            if let Some(value) = ready()? {
                return Ok(value);
            }
            if start.elapsed() >= limit {
                return Err(format!(
                    "timeout waiting for {label}; Windows prompts are not bypassed"
                )
                .into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub(super) fn run(args: &[OsString]) -> Result<ExitCode> {
        let exe = std::env::current_exe()?;
        if exe.file_name() != Some(OsStr::new(APP)) {
            require(args.len() == 1, "fixture controller takes no inputs")?;
            for case in [
                "wrong-digest",
                "missing-zone",
                "occupied-backup",
                "busy",
                "locked",
                "changed-stage",
                "invalid-image",
                "early-exit",
                "success",
            ] {
                check(case)?;
                println!("Windows update fixture: {case} passed");
            }
            return Ok(ExitCode::SUCCESS);
        }

        let root = exe.parent().ok_or("missing fixture directory")?;
        let home = root.join(HOME);
        let parent = root
            .parent()
            .ok_or("missing temp directory")?
            .canonicalize()?;
        require(
            parent == std::env::temp_dir().canonicalize()?,
            "not in fixture temp directory",
        )?;
        require(
            root.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|s| s.starts_with("w2g-update-fixture-")),
            "not a fixture installation",
        )?;
        // Include the actual launch spelling, not an equivalent canonicalized path.
        let expected_home = fs::read_to_string(root.join("expected-home-argument"))?;
        let argv = [
            OsStr::new("--home"),
            OsStr::new(&expected_home),
            OsStr::new("app"),
        ];
        require(
            args[1..] == argv,
            "restart did not preserve original arguments",
        )?;
        require(
            home.canonicalize()? == Path::new(&expected_home).canonicalize()?,
            "unexpected app home",
        )?;
        require(
            std::env::current_dir()?.canonicalize()? == root.join("cwd").canonicalize()?,
            "restart did not preserve working directory",
        )?;
        let db = home.join("state.sqlite3");
        let stage = root.join(STAGE);
        let case = fs::read_to_string(root.join("scenario"))?;
        let mut image = File::open(&exe)?;
        image.seek(SeekFrom::End(-(NEW.len() as i64)))?;
        let mut marker = [0; NEW.len()];
        image.read_exact(&mut marker)?;
        drop(image);
        if marker == NEW {
            fs::write(root.join("candidate-started"), process::id().to_string())?;
        }
        if marker == NEW && case == "early-exit" {
            fs::write(root.join("exited-before-ready"), process::id().to_string())?;
            return Ok(ExitCode::SUCCESS);
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let mut instance = ProcessLock::new(app_lock_path_for_db(&db));
        instance.acquire_with_metadata(&format_app_holder_metadata(
            listener.local_addr()?.port(),
            "f1297",
        ))?;
        if marker == NEW {
            require(case == "success", "unexpected replacement was launched")?;
            // Only the restarted process writes this. Keep its real lock held until the
            // controller has observed the correct PID and the helper's startup verdict.
            fs::write(root.join("new-pid"), process::id().to_string())?;
            wait(Duration::from_secs(90), "controller receipt", || {
                Ok(root.join("done").try_exists()?.then_some(()))
            })?;
            fs::write(root.join("new-exiting"), b"ok")?;
            return Ok(ExitCode::SUCCESS);
        }

        // Real PreparedUpdate owns a TempDir in the old Studio. The helper
        // must finish releasing all mapped images before Drop on a refusal.
        let owned_stage = if case == "busy" {
            let dir = tempfile::Builder::new()
                .prefix(".w2g-update-")
                .tempdir_in(root)?;
            fs::rename(stage.join(APP), dir.path().join(APP))?;
            fs::remove_dir(&stage)?;
            Some(dir)
        } else {
            None
        };
        let stage = owned_stage
            .as_ref()
            .map_or(stage.as_path(), tempfile::TempDir::path);
        let staged = stage.join(APP);
        let mut trusted = digest(&staged)?;
        if case == "wrong-digest" {
            trusted[0] ^= 1;
        }
        let arm = arm_update_handoff(stage, staged.metadata()?.len(), trusted, &home, &db);
        if case == "busy" {
            let error = arm.expect_err("busy fixture should not arm");
            require(
                error.kind() == ErrorKind::WouldBlock,
                "did not reach busy helper handshake",
            )?;
            let stage_path = stage.to_owned();
            drop(owned_stage);
            require(
                !stage_path.try_exists()?,
                "declined helper still maps previous.exe after stage Drop",
            )?;
            fs::write(
                root.join("rejected"),
                b"busy stage removed during parent lifetime",
            )?;
        } else if case == "changed-stage" {
            arm?;
            fs::write(root.join("armed"), b"READY received")?;
            wait(
                Duration::from_secs(15),
                "guard checks and fixture cancellation",
                || Ok(root.join("cancel").try_exists()?.then_some(())),
            )?;
            return Ok(ExitCode::from(CANCELLED));
        } else if ["wrong-digest", "missing-zone", "occupied-backup"].contains(&case.as_str()) {
            require(
                arm.is_err(),
                "invalid update was armed; original app would have quit",
            )?;
            fs::write(root.join("rejected"), b"old process still running")?;
        } else if case == "locked" && arm.is_err() {
            fs::write(root.join("rejected"), b"target lock rejected before quit")?;
        } else {
            arm?;
        }
        Ok(ExitCode::SUCCESS) // normal exit, not taskkill
    }

    fn check(case: &str) -> Result<()> {
        let dir = tempfile::Builder::new()
            .prefix("w2g-update-fixture-")
            .tempdir()?;
        let root = dir.path();
        let cwd = root.join("cwd");
        let home = root.join(HOME);
        let stage = root.join(STAGE);
        for folder in [&cwd, &home, &stage] {
            fs::create_dir(folder)?;
        }
        let target = root.join(APP);
        let staged = stage.join(APP);
        let db = home.join("state.sqlite3");
        let settings = home.join("config.toml");
        fs::write(&db, b"synthetic sentinel: never open or rewrite this file")?;
        fs::write(&settings, b"# disposable settings")?;
        let data_before = [digest(&db)?, digest(&settings)?];
        fs::write(root.join("scenario"), case)?;
        fs::write(
            root.join("expected-home-argument"),
            home.to_str().ok_or("non-Unicode temp directory")?,
        )?;
        fs::copy(std::env::current_exe()?, &target)?;
        require(
            !ads(&target).try_exists()?,
            "only a freshly built local fixture is supported",
        )?;
        fs::copy(&target, &staged)?;
        if case == "occupied-backup" {
            fs::write(stage.join("previous.exe"), b"unrelated existing backup")?;
        }
        if case == "invalid-image" {
            fs::write(&staged, b"MZ: this is not a valid PE executable")?;
        } else {
            OpenOptions::new()
                .append(true)
                .open(&staged)?
                .write_all(NEW)?;
        }
        if case != "missing-zone" {
            fs::write(ads(&staged), MARK)?;
        }
        if case == "changed-stage" {
            // Positive controls: same file is writable and renameable before
            // arming. This distinguishes the updater's guard from unrelated ACLs.
            drop(OpenOptions::new().append(true).open(&staged)?);
            drop(OpenOptions::new().append(true).open(ads(&staged))?);
            let renamed = stage.join("rename-check.exe");
            fs::rename(&staged, &renamed)?;
            fs::rename(&renamed, &staged)?;
        }
        let old_hash = digest(&target)?;
        let new_hash = digest(&staged)?;
        assert_ne!(old_hash, new_hash);
        let _busy = (case == "busy")
            .then(|| acquire_run_lock_for_db(&db, &home))
            .transpose()?;
        // FILE_SHARE_READ | FILE_SHARE_WRITE, deliberately excluding FILE_SHARE_DELETE.
        let _locked = (case == "locked")
            .then(|| OpenOptions::new().read(true).share_mode(3).open(&target))
            .transpose()?;
        let mut old = Command::new(&target)
            .arg("--home")
            .arg(&home)
            .arg("app")
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .spawn()?;
        let old_pid = old.id();
        let guard_result = if case == "changed-stage" {
            let checked: Result<()> = (|| {
                wait(Duration::from_secs(60), "armed helper", || {
                    require(
                        old.try_wait()?.is_none(),
                        "old process exited before armed marker",
                    )?;
                    Ok(root.join("armed").try_exists()?.then_some(()))
                })?;
                require(
                    probe_running_app(&app_lock_path_for_db(&db))
                        .is_some_and(|ep| ep.pid == old_pid),
                    "old fixture lost ownership before guard checks",
                )?;
                require(
                    OpenOptions::new().append(true).open(&staged).is_err(),
                    "verified candidate writable after READY",
                )?;
                require(
                    OpenOptions::new().append(true).open(ads(&staged)).is_err(),
                    "candidate internet-zone stream writable after READY",
                )?;
                require(
                    fs::rename(&staged, stage.join("rename-check.exe")).is_err(),
                    "verified candidate renameable after READY",
                )?;
                require(
                    digest(&staged)? == new_hash && digest(&target)? == old_hash,
                    "armed helper changed either image early",
                )?;
                require(
                    fs::read_to_string(ads(&staged))? == MARK,
                    "candidate lost its internet zone",
                )?;
                Ok(())
            })();
            // Let the fixture exit with explicit refusal even when a guard fails;
            // never wait for an unsafe activation in this negative case.
            fs::write(root.join("cancel"), b"guard test finished")?;
            checked
        } else {
            Ok(())
        };
        let exited = wait(Duration::from_secs(60), "old fixture exit", || {
            Ok(old.try_wait()?)
        });
        if exited.is_err() {
            // This handle belongs exclusively to our disposable fixture.
            let _ = old.kill();
            let _ = old.wait();
        }
        let status = exited?;
        guard_result?;
        if case == "changed-stage" {
            require(
                status.code() == Some(i32::from(CANCELLED)),
                "guard fixture did not cancel the handoff",
            )?;
        } else {
            require(status.success(), "old fixture failed")?;
        }
        let result = stage.join("update-result.txt");
        if case == "success" {
            let pid = wait(
                Duration::from_secs(60),
                "verified restart/ready PID",
                || {
                    let current = probe_running_app(&app_lock_path_for_db(&db));
                    let observed = fs::read_to_string(root.join("new-pid"))
                        .ok()
                        .and_then(|s| s.parse::<u32>().ok());
                    Ok(current
                        .filter(|ep| Some(ep.pid) == observed && ep.pid != old_pid)
                        .map(|ep| ep.pid))
                },
            )?;
            let code = wait(Duration::from_secs(15), "native update receipt", || {
                Ok(fs::read_to_string(&result)
                    .ok()
                    .filter(|text| !text.trim().is_empty()))
            })?;
            require(
                code.trim() == "restarted",
                "native helper did not confirm restart",
            )?;
            require(
                digest(&target)? == new_hash,
                "new image not at original path",
            )?;
            require(
                digest(&stage.join("previous.exe"))? == old_hash,
                "original backup missing or corrupt",
            )?;
            require(
                fs::read_to_string(ads(&target))? == MARK,
                "installed EXE lost its internet zone",
            )?;
            fs::write(root.join("done"), b"observed")?;
            wait(Duration::from_secs(10), "new fixture shutdown", || {
                Ok((root.join("new-exiting").try_exists()?
                    && probe_running_app(&app_lock_path_for_db(&db)).is_none())
                .then_some(()))
            })?;
            println!(
                "Observed distinct old/new PIDs {old_pid}/{pid}, unchanged home/arguments and MOTW"
            );
        } else if matches!(case, "early-exit" | "invalid-image") {
            let code = wait(
                Duration::from_secs(60),
                "unconfirmed restart receipt",
                || {
                    Ok(fs::read_to_string(&result)
                        .ok()
                        .filter(|text| !text.trim().is_empty()))
                },
            )?;
            if case == "early-exit" {
                require(
                    root.join("exited-before-ready").is_file(),
                    "new process never reached the synthetic failure",
                )?;
                require(
                    code.trim() == "restart-unconfirmed",
                    "early exit was misreported",
                )?;
                require(
                    digest(&target)? == new_hash,
                    "updater downgraded after replacement process started",
                )?;
            } else {
                require(
                    code.trim() == "previous-restored",
                    "loader refusal should restore the old executable",
                )?;
                require(
                    digest(&target)? == old_hash,
                    "original image was not restored after prelaunch refusal",
                )?;
                require(
                    !root.join("new-pid").try_exists()?,
                    "invalid image was reported ready",
                )?;
            }
            require(
                digest(&stage.join("previous.exe"))? == old_hash,
                "failed restart lost the recoverable backup",
            )?;
        } else {
            if case == "changed-stage" || case == "locked" && !root.join("rejected").try_exists()? {
                let code = wait(Duration::from_secs(60), "armed update refusal", || {
                    Ok(fs::read_to_string(&result)
                        .ok()
                        .filter(|text| !text.trim().is_empty()))
                })?;
                require(
                    code.trim() == "not-installed",
                    "armed refusal was misreported",
                )?;
            } else {
                require(
                    root.join("rejected").is_file(),
                    "expected failure before old process exit",
                )?;
            }
            if case == "changed-stage" {
                require(
                    digest(&staged)? == new_hash,
                    "aborted update changed protected candidate",
                )?;
                require(
                    digest(&stage.join("previous.exe"))? == old_hash,
                    "aborted update lost backup",
                )?;
            }
            if case == "busy" {
                for entry in fs::read_dir(root)? {
                    let entry = entry?;
                    require(
                        !entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".w2g-update-"),
                        "busy refusal left a staged directory",
                    )?;
                }
            }
            if case == "occupied-backup" {
                require(
                    fs::read(stage.join("previous.exe"))? == b"unrelated existing backup",
                    "existing backup overwritten",
                )?;
            }
            require(
                digest(&target)? == old_hash,
                "failed update changed original EXE",
            )?;
            require(
                !root.join("candidate-started").try_exists()?,
                "failed update ran replacement",
            )?;
        }
        require(
            data_before == [digest(&db)?, digest(&settings)?],
            "updater changed fixture library/settings",
        )?;
        Ok(())
    }
}
