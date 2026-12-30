//! Independently built, disposable local-code control for ordinary Windows Shell
//! activation. Never receives an Internet-zone mark or acts as an updater.

#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(windows)]
use std::ffi::{OsStr, OsString};
#[cfg(windows)]
use std::{
    env, fs, io, process, thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
fn run() -> io::Result<bool> {
    let exe = env::current_exe()?;
    let Some(root) = exe.parent() else {
        return Ok(false);
    };
    let Some(parent) = root.parent() else {
        return Ok(false);
    };
    if exe.file_name() != Some(OsStr::new("local-shell-control.exe"))
        || !root
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|s| s.starts_with("w2g-local-shell-control-"))
        || parent.canonicalize()? != env::temp_dir().canonicalize()?
    {
        return Ok(false);
    }
    let expected = ["--fixture", "Hồ sơ", "quoted \"value\"", "trailing\\", ""].map(OsString::from);
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args != expected
        || env::current_dir()?.canonicalize()?
            != root.join("working folder & thư mục").canonicalize()?
    {
        return Ok(false);
    }
    fs::write(root.join("pid"), process::id().to_string())?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let done = root.join("done");
    while Instant::now() < deadline {
        if done.try_exists()? {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(false)
}

#[cfg(windows)]
fn main() -> ExitCode {
    if matches!(run(), Ok(true)) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("This fixture needs Windows.");
    ExitCode::FAILURE
}
