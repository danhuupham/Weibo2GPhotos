//! Native Windows acceptance fixture, not shipped with Studio. A real old process exits,
//! its helper replaces a disposable EXE, and a distinct new process claims the same home.
//! Both marked and unmarked EXEs use Windows Shell under its normal consent policy.

#[cfg(any(windows, test))]
use std::ffi::OsString;

#[cfg(any(windows, test))]
const SAFETY_CASES: &[&str] = &[
    "wrong-digest",
    "unmarked-wrong-digest",
    "invalid-zone",
    "occupied-backup",
    "busy",
    "locked",
    "changed-stage",
];

#[cfg(any(windows, test))]
fn attended_cases(args: &[OsString]) -> Option<&'static [&'static str]> {
    match args {
        [_] => Some(&[
            "invalid-image",
            "early-exit",
            "success",
            "unmarked-success",
            "cleanup-unknown-file",
            "cleanup-wrong-old-digest",
            "cleanup-locked-backup",
            "cleanup-legacy-receiver",
        ]),
        [_, flag] if flag == "--hosted-safety-controls" => Some(&[]),
        _ => None,
    }
}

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
            eprintln!(
                "Native update fixture failed: {}",
                fixture::safe_error(&*error)
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod fixture {
    use std::error::Error;
    use std::ffi::{OsStr, OsString};
    use std::fmt;
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
    use std::net::TcpListener;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{self, Command, ExitCode, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};
    use w2g_desktop::ipc::{app_lock_path_for_db, format_app_holder_metadata, probe_running_app};
    use w2g_desktop::updates::native::arm_update_handoff;
    use w2g_platform::lock::{ProcessLock, acquire_run_lock_for_db};
    use w2g_platform::update_native::shell_open;

    type Result<T> = std::result::Result<T, Box<dyn Error>>;
    const APP: &str = "weibo2gphotos.exe";
    const HOME: &str = "Hồ sơ & library";
    const STAGE: &str = ".w2g-update-F1x297";
    const CANCELLED: u8 = 23;
    // The real updater can wait up to 120s in Windows Shell and another 45s
    // for Studio readiness. A shorter fixture deadline conceals its verdict.
    const RECEIPT_WAIT: Duration = Duration::from_secs(180);
    const NEW: &[u8] = b"W2G updater fixture: new PE overlay";
    const CLEANUP_CASES: &[&str] = &[
        "success",
        "unmarked-success",
        "cleanup-unknown-file",
        "cleanup-wrong-old-digest",
        "cleanup-locked-backup",
        "cleanup-legacy-receiver",
    ];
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

    #[derive(Debug)]
    enum FixtureError {
        Assertion(&'static str),
        Timeout(&'static str),
        Cases(Vec<&'static str>),
    }

    impl fmt::Display for FixtureError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Assertion(message) => f.write_str(message),
                Self::Timeout(label) => write!(
                    f,
                    "timeout waiting for {label}; Windows prompts are not bypassed"
                ),
                Self::Cases(cases) => write!(
                    f,
                    "{} fixture cases failed: {}",
                    cases.len(),
                    cases.join(", ")
                ),
            }
        }
    }

    impl Error for FixtureError {}

    // Only controlled fixture labels and numerical OS errors go to CI output.
    // Other errors may carry a temp path or a lock's holder metadata.
    pub(super) fn safe_error(error: &(dyn Error + 'static)) -> String {
        if let Some(error) = error.downcast_ref::<FixtureError>() {
            error.to_string()
        } else if let Some(error) = error.downcast_ref::<std::io::Error>() {
            format!(
                "I/O error {:?} (OS code {:?})",
                error.kind(),
                error.raw_os_error()
            )
        } else {
            "unexpected fixture error (details omitted)".into()
        }
    }

    fn require(test: bool, error: &'static str) -> Result<()> {
        if test {
            Ok(())
        } else {
            Err(FixtureError::Assertion(error).into())
        }
    }

    fn wait<T>(
        limit: Duration,
        label: &'static str,
        mut ready: impl FnMut() -> Result<Option<T>>,
    ) -> Result<T> {
        let start = Instant::now();
        loop {
            if let Some(value) = ready()? {
                return Ok(value);
            }
            if start.elapsed() >= limit {
                return Err(FixtureError::Timeout(label).into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    // Build a separate, unmarked local program alongside this fixture in CI.
    // Never derive the local control from marked, backup or staged bytes.
    fn local_shell_control() -> Result<()> {
        let dir = tempfile::Builder::new()
            .prefix("w2g-local-shell-control-")
            .tempdir()?;
        let root = dir.path();
        let source =
            std::env::current_exe()?.with_file_name("windows-update-local-shell-control.exe");
        let executable = root.join("local-shell-control.exe");
        let cwd = root.join("working folder & thư mục");
        fs::create_dir(&cwd)?;
        require(
            source.symlink_metadata()?.is_file(),
            "missing independently built local control",
        )?;
        require(
            !ads(&source).try_exists()?,
            "built local control unexpectedly has a zone stream",
        )?;
        let original_hash = digest(&source)?;
        fs::copy(&source, &executable)?;
        require(
            digest(&executable)? == original_hash && !ads(&executable).try_exists()?,
            "local control copy differs or has an Internet-zone mark",
        )?;
        let args = ["--fixture", "Hồ sơ", "quoted \"value\"", "trailing\\", ""].map(OsString::from);
        // Match the production read guard and ordinary Shell activation,
        // on exclusively fresh local code. Never execute a marked candidate
        // through this control or strip the mark from any file.
        let guard = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&executable)?;
        let shell_target = executable.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let _worker = thread::Builder::new()
            .name("local-shell-control".into())
            .spawn(move || {
                let result = shell_open(&shell_target, &args, &cwd);
                drop(guard);
                let _ = tx.send(result);
            })?;
        let activation = rx
            .recv_timeout(Duration::from_secs(120))
            .map_err(|_| FixtureError::Timeout("normal local Shell activation"))??;
        let process = activation.ok_or(FixtureError::Assertion(
            "normal local Shell activation returned no process",
        ))?;
        let observed: Result<()> = (|| {
            require(
                process.id() != 0 && !process.exited(0)?,
                "local control not running",
            )?;
            require(
                process.image()?.canonicalize()? == executable.canonicalize()?,
                "local control image differs from spawned image",
            )?;
            let pid = wait(
                Duration::from_secs(20),
                "local control self-reported PID and argv/cwd",
                || {
                    require(
                        !process.exited(0)?,
                        "local control exited before its argv/cwd receipt",
                    )?;
                    Ok(fs::read_to_string(root.join("pid"))
                        .ok()
                        .and_then(|s| s.parse::<u32>().ok()))
                },
            )?;
            require(
                pid == process.id() && pid != process::id(),
                "local control PID does not identify new process",
            )?;
            Ok(())
        })();
        // Release only the private rendezvous marker, even after an assertion
        // fails. Never terminate a process returned by the Windows Shell.
        fs::write(root.join("done"), b"observed")?;
        let exited = process.exited(10_000)?;
        observed?;
        require(
            exited && process.exited_successfully()?,
            "local control did not exit successfully",
        )?;
        require(
            digest(&executable)? == original_hash && !ads(&executable).try_exists()?,
            "local control executable changed or acquired an Internet-zone mark",
        )?;
        Ok(())
    }

    fn final_receipt(path: &Path) -> Result<String> {
        wait(RECEIPT_WAIT, "complete native update receipt", || {
            let text = fs::read_to_string(path);
            // Receipt is published once with a final newline (writeln!).
            // Do not mistake a partially written state for a final outcome.
            Ok(text
                .ok()
                .filter(|s| s.ends_with('\n') && !s.trim().is_empty()))
        })
    }

    pub(super) fn run(args: &[OsString]) -> Result<ExitCode> {
        let exe = std::env::current_exe()?;
        if exe.file_name() != Some(OsStr::new(APP)) {
            let attended = super::attended_cases(args).ok_or(FixtureError::Assertion(
                "fixture controller takes no inputs or --hosted-safety-controls",
            ))?;
            if attended.is_empty() {
                println!(
                    "Hosted safety controls only: eight restart/cleanup cases require attended Windows; this run is not full native acceptance"
                );
            } else if !cfg!(all(feature = "test-support", debug_assertions)) {
                return Err(FixtureError::Assertion(
                    "build attended fixture with --features test-support (debug build)",
                )
                .into());
            }
            let mut failures = Vec::new();
            match local_shell_control() {
                Ok(()) => println!(
                    "Windows local Shell control passed (fresh unmarked EXE, real PID, exact argv/cwd and successful exit; not release acceptance)"
                ),
                Err(error) => {
                    eprintln!(
                        "Windows local Shell control failed: {}",
                        safe_error(&*error)
                    );
                    failures.push("local-shell-control");
                }
            }
            for &case in super::SAFETY_CASES.iter().chain(attended) {
                match check(case) {
                    Ok(()) => println!("Windows update fixture: {case} passed"),
                    Err(error) => {
                        eprintln!(
                            "Windows update fixture: {case} failed: {}",
                            safe_error(&*error)
                        );
                        failures.push(case);
                    }
                }
            }
            if !failures.is_empty() {
                return Err(FixtureError::Cases(failures).into());
            }
            return Ok(ExitCode::SUCCESS);
        }

        let root = exe
            .parent()
            .ok_or(FixtureError::Assertion("missing fixture directory"))?;
        let home = root.join(HOME);
        let parent = root
            .parent()
            .ok_or(FixtureError::Assertion("missing temp directory"))?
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
            require(
                CLEANUP_CASES.contains(&case.as_str()),
                "unexpected replacement was launched",
            )?;
            // Only the restarted process writes this. Keep its real lock held until the
            // controller has observed the correct PID and the helper's startup verdict.
            fs::write(root.join("new-pid"), process::id().to_string())?;
            #[cfg(all(feature = "test-support", debug_assertions))]
            if case != "cleanup-legacy-receiver" {
                let mut expected: [u8; 32] = fs::read(root.join("expected-old-digest"))?
                    .try_into()
                    .map_err(|_| FixtureError::Assertion("invalid synthetic old digest"))?;
                if case == "cleanup-wrong-old-digest" {
                    expected[0] ^= 1;
                }
                let _locked = (case == "cleanup-locked-backup")
                    .then(|| {
                        OpenOptions::new()
                            .read(true)
                            .share_mode(1)
                            .open(stage.join("previous.exe"))
                    })
                    .transpose()?;
                let result =
                    w2g_desktop::updates::native::fixture_recovery_cleanup(&db, "f1297", expected)?
                        .join()
                        .map_err(|_| FixtureError::Assertion("cleanup worker panicked"))?;
                match (case.as_str(), result) {
                    ("success" | "unmarked-success", Ok(())) => {
                        fs::write(root.join("cleanup-result"), b"removed")?;
                    }
                    ("cleanup-unknown-file", Err(error))
                        if error.to_string() == "unexpected file in recovery stage" =>
                    {
                        fs::write(root.join("cleanup-result"), b"retained-unknown")?;
                    }
                    ("cleanup-wrong-old-digest", Err(error))
                        if error.to_string() == "fixture previous digest mismatch" =>
                    {
                        fs::write(root.join("cleanup-result"), b"retained-digest")?;
                    }
                    ("cleanup-locked-backup", Err(error)) if error.raw_os_error() == Some(32) => {
                        fs::write(root.join("cleanup-result"), b"retained-locked")?;
                    }
                    (_, Err(error)) => return Err(error.into()),
                    _ => {
                        return Err(
                            FixtureError::Assertion("cleanup accepted a negative control").into(),
                        );
                    }
                }
            }
            wait(RECEIPT_WAIT, "controller receipt", || {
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
        if matches!(case.as_str(), "wrong-digest" | "unmarked-wrong-digest") {
            trusted[0] ^= 1;
        }
        let arm = arm_update_handoff(stage, staged.metadata()?.len(), trusted, &home, &db);
        if case == "busy" {
            let error = match arm {
                Err(error) => error,
                Ok(()) => return Err(FixtureError::Assertion("busy fixture should not arm").into()),
            };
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
        } else if [
            "wrong-digest",
            "unmarked-wrong-digest",
            "invalid-zone",
            "occupied-backup",
        ]
        .contains(&case.as_str())
        {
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

    // On failure, show the observed state before deleting the disposable
    // directory. Do not print file names/paths, arbitrary receipt text, or hashes.
    struct FailureEvidence<'a> {
        case: &'a str,
        root: &'a Path,
        old_hash: [u8; 32],
        new_hash: [u8; 32],
        passed: bool,
    }

    impl FailureEvidence<'_> {
        fn identity(&self, path: &Path) -> &'static str {
            match digest(path) {
                Ok(hash) if hash == self.old_hash => "original",
                Ok(hash) if hash == self.new_hash => "candidate",
                Ok(_) => "other",
                Err(_) if matches!(path.try_exists(), Ok(false)) => "missing",
                Err(_) => "unreadable",
            }
        }

        fn receipt(path: &Path) -> &'static str {
            const OUTCOMES: &[&str] = &[
                "restarted",
                "parent-still-running",
                "installation-changed",
                "not-installed",
                "previous-restored",
                "restart-unconfirmed",
                "recovery-required",
            ];
            let file = match File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return "missing",
                Err(_) => return "unreadable",
            };
            let mut text = String::new();
            if file.take(128).read_to_string(&mut text).is_err() {
                return "unreadable";
            }
            OUTCOMES
                .iter()
                .copied()
                .find(|code| *code == text.trim())
                .unwrap_or("unrecognized")
        }
        fn report_diagnostics(&self, path: &Path) {
            const EVENTS: &[&str] = &[
                "commit-refused-permissions-changed",
                "restart-shell-unconfirmed-timeout",
                "restart-ready",
                "restart-unconfirmed",
                "restart-shell-no-process",
                "restore-refused-installed-changed",
                "restore-refused-copy-changed",
            ];
            const PHASES: &[&str] = &[
                "commit-permissions",
                "commit-rename",
                "commit-verify-installed",
                "restart-working-directory",
                "restart-shell-thread",
                "restart-shell-open",
                "restart-wait-ready",
                "restore-open-installed",
                "restore-hash-installed",
                "restore-copy",
                "restore-open-copy",
                "restore-hash-copy",
                "restore-copy-permissions",
                "restore-target-permissions",
                "restore-rename",
            ];
            let Ok(file) = File::open(path) else {
                return;
            };
            let mut text = String::new();
            if file.take(4097).read_to_string(&mut text).is_err() || text.len() > 4096 {
                eprintln!(
                    "Windows update diagnostics ({}): unreadable or too large",
                    self.case
                );
                return;
            }
            for line in text.lines() {
                let event = EVENTS.iter().copied().find(|label| *label == line);
                if let Some(event) = event {
                    eprintln!("Windows update diagnostics ({}): {event}", self.case);
                } else if let Some((label, value)) = line.split_once(": ")
                    && let Some(phase) = PHASES.iter().copied().find(|phase| *phase == label)
                {
                    match value {
                        "ok" => {
                            eprintln!("Windows update diagnostics ({}): {phase}: ok", self.case)
                        }
                        "rejected" => eprintln!(
                            "Windows update diagnostics ({}): {phase}: rejected",
                            self.case
                        ),
                        _ => {
                            if let Some(code) = value
                                .strip_prefix("win32=")
                                .and_then(|n| n.parse::<i32>().ok())
                            {
                                eprintln!(
                                    "Windows update diagnostics ({}): {phase}: win32={code}",
                                    self.case
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    impl Drop for FailureEvidence<'_> {
        fn drop(&mut self) {
            if self.passed {
                return;
            }
            let stage = self.root.join(STAGE);
            eprintln!(
                "Windows update evidence ({}): receipt={}, installed={}, backup={}, staged={}, restore={}, candidate-started={:?}, new-ready={:?}",
                self.case,
                Self::receipt(&stage.join("update-result.txt")),
                self.identity(&self.root.join(APP)),
                self.identity(&stage.join("previous.exe")),
                self.identity(&stage.join(APP)),
                self.identity(&stage.join("restore.exe")),
                self.root.join("candidate-started").try_exists().ok(),
                self.root.join("new-pid").try_exists().ok(),
            );
            self.report_diagnostics(&stage.join("update-diagnostics.txt"));
        }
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
            home.to_str()
                .ok_or(FixtureError::Assertion("non-Unicode temp directory"))?,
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
        if case == "invalid-zone" {
            fs::write(ads(&staged), "[ZoneTransfer]\r\nZoneId=4\r\n")?;
        } else if !matches!(case, "unmarked-success" | "unmarked-wrong-digest")
            && !case.starts_with("cleanup-")
        {
            fs::write(ads(&staged), MARK)?;
        }
        if case == "cleanup-unknown-file" {
            fs::write(stage.join("unrelated-sentinel.txt"), b"do not delete")?;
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
        fs::write(root.join("expected-old-digest"), old_hash)?;
        let mut evidence = FailureEvidence {
            case,
            root,
            old_hash,
            new_hash,
            passed: false,
        };
        require(old_hash != new_hash, "fixture images are identical")?;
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
        if CLEANUP_CASES.contains(&case) {
            // Await the helper's real outcome even when the new process never
            // starts. A terminal refusal or timeout fails either acceptance case.
            let code = final_receipt(&result)?;
            require(
                code.trim() == "restarted",
                "native helper did not confirm restart",
            )?;
            let pid = wait(
                Duration::from_secs(15),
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
            require(
                digest(&target)? == new_hash,
                "new image not at original path",
            )?;
            if case != "cleanup-legacy-receiver" {
                let cleanup = wait(Duration::from_secs(60), "cleanup receiver outcome", || {
                    Ok(fs::read_to_string(root.join("cleanup-result")).ok())
                })?;
                let expected = match case {
                    "success" | "unmarked-success" => "removed",
                    "cleanup-unknown-file" => "retained-unknown",
                    "cleanup-wrong-old-digest" => "retained-digest",
                    "cleanup-locked-backup" => "retained-locked",
                    _ => return Err(FixtureError::Assertion("invalid cleanup case").into()),
                };
                require(cleanup == expected, "unexpected cleanup receiver outcome")?;
            }
            // The existing install lock disappears only when the helper releases it.
            // The receiver itself requires the actual helper process handle to signal
            // successful exit, before marking the exact backup for deletion.
            wait(Duration::from_secs(45), "helper completion", || {
                Ok((!root.join(".weibo2gphotos-update.lock").try_exists()?).then_some(()))
            })?;
            if matches!(case, "success" | "unmarked-success") {
                require(
                    !stage.join("previous.exe").try_exists()?,
                    "successful restart retained the old large EXE",
                )?;
            } else {
                require(
                    digest(&stage.join("previous.exe"))? == old_hash,
                    "declined cleanup lost or changed recovery copy",
                )?;
                if case == "cleanup-unknown-file" {
                    require(
                        fs::read(stage.join("unrelated-sentinel.txt"))? == b"do not delete",
                        "cleanup touched unrelated file",
                    )?;
                }
            }
            require(
                final_receipt(&result)?.trim() == "restarted",
                "cleanup removed the restart receipt",
            )?;
            if case == "success" {
                require(
                    fs::read_to_string(ads(&target))? == MARK,
                    "installed EXE lost its internet zone",
                )?;
            } else {
                require(
                    !ads(&target).try_exists()?,
                    "unmarked private candidate acquired a generated internet zone",
                )?;
            }
            fs::write(root.join("done"), b"observed")?;
            wait(Duration::from_secs(10), "new fixture shutdown", || {
                Ok((root.join("new-exiting").try_exists()?
                    && probe_running_app(&app_lock_path_for_db(&db)).is_none())
                .then_some(()))
            })?;
            println!(
                "Observed distinct old/new PIDs {old_pid}/{pid}, unchanged home/arguments and Internet-zone state"
            );
        } else if matches!(case, "early-exit" | "invalid-image") {
            let code = final_receipt(&result)?;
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
                let code = final_receipt(&result)?;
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
        evidence.passed = true;
        Ok(())
    }
}

#[cfg(test)]
mod campaign_tests {
    use super::*;

    #[test]
    fn default_preserves_full_acceptance_and_hosted_omits_only_policy_dependent_cases() {
        let controller = OsString::from("windows-update-fixture");
        assert_eq!(
            SAFETY_CASES,
            [
                "wrong-digest",
                "unmarked-wrong-digest",
                "invalid-zone",
                "occupied-backup",
                "busy",
                "locked",
                "changed-stage",
            ]
        );
        assert_eq!(
            attended_cases(std::slice::from_ref(&controller)),
            Some(
                &[
                    "invalid-image",
                    "early-exit",
                    "success",
                    "unmarked-success",
                    "cleanup-unknown-file",
                    "cleanup-wrong-old-digest",
                    "cleanup-locked-backup",
                    "cleanup-legacy-receiver",
                ][..]
            )
        );
        assert_eq!(
            attended_cases(&[controller.clone(), "--hosted-safety-controls".into()]),
            Some(&[][..])
        );
        assert!(attended_cases(&[]).is_none());
        assert!(attended_cases(&[controller.clone(), "--skip".into()]).is_none());
        assert!(
            attended_cases(&[
                controller,
                "--hosted-safety-controls".into(),
                "extra".into()
            ])
            .is_none()
        );
    }
}
