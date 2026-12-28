//! Subprocess execution, PATH probing, timing, and concise failure tails for `xtask`.

use std::env;
use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const MAX_FAILURE_TAIL_LINES: usize = 40;

#[derive(Debug)]
pub(crate) struct StepOutcome {
    pub(crate) ok: bool,
    pub(crate) elapsed_ms: u128,
    pub(crate) detail: Option<String>,
}

pub(crate) fn workspace_root() -> Result<PathBuf, String> {
    // Cargo can reuse a binary built in a different worktree.
    let start = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .map_or_else(env::current_dir, Ok)
        .map_err(|err| format!("failed to resolve workspace root: {err}"))?;
    start
        .ancestors()
        .find(|dir| {
            dir.join("crates/xtask/Cargo.toml").is_file() && dir.join("Cargo.toml").is_file()
        })
        .map(Path::to_owned)
        .ok_or_else(|| format!("no Weibo2GPhotos workspace found from {}", start.display()))
}

pub(crate) fn cargo_bin() -> PathBuf {
    env::var_os("CARGO")
        .filter(|val| !val.is_empty())
        .map_or_else(|| PathBuf::from("cargo"), PathBuf::from)
}

pub(crate) fn command_exists(program: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for dir in env::split_paths(&paths) {
        for ext in exts {
            let candidate = if ext.is_empty() {
                dir.join(program)
            } else {
                dir.join(format!("{program}{ext}"))
            };
            if candidate.is_file() {
                return true;
            }
        }
    }
    false
}

pub(crate) fn write_stdout_line(line: &str) {
    let _ = writeln!(io::stdout().lock(), "{line}");
}

pub(crate) fn write_stderr_line(line: &str) {
    let _ = writeln!(io::stderr().lock(), "{line}");
}

pub(crate) fn tail_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = String::new();
    let out_str = String::from_utf8_lossy(stdout);
    let err_str = String::from_utf8_lossy(stderr);
    if !out_str.trim().is_empty() {
        combined.push_str(out_str.trim_end());
    }
    if !err_str.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(err_str.trim_end());
    }
    let lines: Vec<&str> = combined.lines().collect();
    let start = lines.len().saturating_sub(MAX_FAILURE_TAIL_LINES);
    lines[start..].join("\n")
}

pub(crate) const GIT_HOOK_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

pub(crate) fn strip_git_hook_env(cmd: &mut Command) -> &mut Command {
    for var in GIT_HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

pub(crate) fn run_step_command(
    root: &Path,
    program: &Path,
    args: &[impl AsRef<OsStr>],
    extra_env: &[(&str, &str)],
    capture: bool,
) -> StepOutcome {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.current_dir(root).args(args);
    strip_git_hook_env(&mut cmd);
    for &(key, val) in extra_env {
        cmd.env(key, val);
    }

    if capture {
        match cmd.output() {
            Ok(out) => {
                let elapsed_ms = started.elapsed().as_millis();
                if out.status.success() {
                    StepOutcome {
                        ok: true,
                        elapsed_ms,
                        detail: None,
                    }
                } else {
                    let tail = tail_output(&out.stdout, &out.stderr);
                    let detail = if tail.is_empty() {
                        format!("exited with status {}", out.status)
                    } else {
                        tail
                    };
                    StepOutcome {
                        ok: false,
                        elapsed_ms,
                        detail: Some(detail),
                    }
                }
            }
            Err(err) => StepOutcome {
                ok: false,
                elapsed_ms: started.elapsed().as_millis(),
                detail: Some(format!("failed to spawn {}: {err}", program.display())),
            },
        }
    } else {
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        match cmd.status() {
            Ok(status) => {
                let elapsed_ms = started.elapsed().as_millis();
                if status.success() {
                    StepOutcome {
                        ok: true,
                        elapsed_ms,
                        detail: None,
                    }
                } else {
                    StepOutcome {
                        ok: false,
                        elapsed_ms,
                        detail: Some(format!("exited with status {status}")),
                    }
                }
            }
            Err(err) => StepOutcome {
                ok: false,
                elapsed_ms: started.elapsed().as_millis(),
                detail: Some(format!("failed to spawn {}: {err}", program.display())),
            },
        }
    }
}

pub(crate) fn format_elapsed(ms: u128) -> String {
    let secs = ms / 1000;
    let hundredths = (ms % 1000) / 10;
    format!("{secs}.{hundredths:02}s")
}

#[cfg(test)]
mod tests {
    use super::{format_elapsed, tail_output};

    #[test]
    fn formats_elapsed_seconds() {
        assert_eq!(format_elapsed(0), "0.00s");
        assert_eq!(format_elapsed(1250), "1.25s");
        assert_eq!(format_elapsed(10_040), "10.04s");
    }

    #[test]
    fn trims_long_failure_tails() {
        use std::fmt::Write as _;

        let mut many = String::new();
        for idx in 1..=60 {
            let _ = writeln!(many, "line-{idx}");
        }
        let tail = tail_output(many.as_bytes(), b"");
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), 40);
        assert_eq!(lines.first().copied(), Some("line-21"));
        assert_eq!(lines.last().copied(), Some("line-60"));
    }
}
