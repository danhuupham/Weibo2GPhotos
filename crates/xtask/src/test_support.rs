use std::ops::Deref;
use std::path::Path;
use std::process::Command;

/// Temp directory that derefs to its path (removed on drop).
pub(crate) struct TempDir(tempfile::TempDir);

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

/// Create a labeled temp directory (removed on drop).
pub(crate) fn temp_dir(label: &str) -> TempDir {
    TempDir(
        tempfile::Builder::new()
            .prefix(&format!("w2g-xtask-{label}-"))
            .tempdir()
            .unwrap(),
    )
}

pub(crate) fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir);
    crate::runner::strip_git_hook_env(&mut cmd);
    cmd
}

pub(crate) fn run_git(dir: &Path, args: &[&str]) {
    let status = git_cmd(dir).args(args).status().unwrap();
    assert!(status.success(), "git {args:?} failed");
}

pub(crate) fn init_git_repo(label: &str) -> TempDir {
    let dir = temp_dir(label);
    run_git(&dir, &["init", "-q"]);
    run_git(&dir, &["config", "user.email", "test@example.com"]);
    run_git(&dir, &["config", "user.name", "Test"]);
    dir
}
