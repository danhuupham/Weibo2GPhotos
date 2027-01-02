//! Optional OpenCode ACP client. One process and one session per panel. The
//! installed companion and its model provider remain outside Studio's trust boundary.
mod policy;
#[cfg(test)]
mod tests;
mod wire;

use async_channel::{Receiver, Sender};
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::time::{Instant, timeout};

const START: Duration = Duration::from_secs(90);
const TURN: Duration = Duration::from_secs(600);
const STOP: Duration = Duration::from_secs(4);
const PROMPT_LIMIT: usize = 128 * 1024; // instructions, scoped binding and user text
const EVENT_CAPACITY: usize = 128;
const MAX_WORKERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentError {
    Missing,
    Auth,
    Unavailable,
    Protocol,
    Timeout,
    Busy,
    Limit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    Ready { model: String },
    Text(String),
    Permission { id: u64, description: String },
    TurnComplete,
    Cancelled,
    Failed(AgentError),
}

enum Input {
    Prompt(String),
    Cancel,
    Permission(u64, bool),
}

/// Owned by Studio's runtime, not the transient Agent sheet. Closing a sheet
/// only requests stop; orderly application exit waits for every owned worker.
#[derive(Default)]
pub struct AgentSessions {
    workers: Mutex<Workers>,
}

#[derive(Default)]
struct Workers {
    shutdown: bool,
    running: Vec<Worker>,
}

struct Worker {
    input: Sender<Input>,
    thread: JoinHandle<()>,
}

struct WorkerChannels {
    input: Sender<Input>,
    rx: Receiver<Input>,
    out: Sender<AgentEvent>,
    ready: Arc<AtomicBool>,
}

impl AgentSessions {
    /// Start the installed native program by absolute path, never via a shell.
    /// A closed event stream means the session is no longer usable.
    pub fn spawn(
        &self,
        workspace: &Path,
    ) -> Result<(AgentSession, Receiver<AgentEvent>), AgentError> {
        let path = std::env::var_os("PATH").ok_or(AgentError::Missing)?;
        let name = if cfg!(windows) {
            "opencode.exe"
        } else {
            "opencode"
        };
        let directories = installed_paths(&path, workspace)?;
        let exe = directories
            .iter()
            .find_map(|dir| {
                let file = dir.join(name).canonicalize().ok()?;
                if is_in_workspace(&file, workspace) || !file.is_file() {
                    return None;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if file.metadata().ok()?.permissions().mode() & 0o111 == 0 {
                        return None;
                    }
                }
                Some(file)
            })
            .ok_or(AgentError::Missing)?;
        self.launch(exe, vec![OsString::from("acp")], workspace, START)
    }

    fn launch(
        &self,
        exe: PathBuf,
        args: Vec<OsString>,
        workspace: &Path,
        startup: Duration,
    ) -> Result<(AgentSession, Receiver<AgentEvent>), AgentError> {
        if !workspace.is_absolute() || !workspace.is_dir() || !exe.is_absolute() {
            return Err(AgentError::Unavailable);
        }
        let mut workers = w2g_core::lock_mutex(&self.workers);
        if workers.shutdown {
            return Err(AgentError::Unavailable);
        }
        workers
            .running
            .retain(|worker| !worker.thread.is_finished());
        if workers.running.len() >= MAX_WORKERS {
            return Err(AgentError::Busy);
        }
        let workspace = workspace.to_owned();
        let (input, rx) = async_channel::bounded(8);
        let (out, events) = async_channel::bounded(EVENT_CAPACITY);
        let ready = Arc::new(AtomicBool::new(false));
        let channels = WorkerChannels {
            input: input.clone(),
            rx,
            out,
            ready: ready.clone(),
        };
        // Register before releasing the admission lock. Shutdown cannot miss a
        // worker that is starting but has not yet acquired its child handle.
        let thread = std::thread::Builder::new()
            .name("studio-opencode".into())
            .spawn(move || {
                let run = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| AgentError::Unavailable)
                    .and_then(|rt| rt.block_on(run(exe, args, workspace, startup, &channels)));
                channels.ready.store(false, Ordering::Release);
                if let Err(err) = run {
                    let _ = channels.out.try_send(AgentEvent::Failed(err));
                }
            })
            .map_err(|_| AgentError::Unavailable)?;
        workers.running.push(Worker {
            input: input.clone(),
            thread,
        });
        Ok((AgentSession { input, ready }, events))
    }

    /// No more workers can start. Close all inboxes first, then join each
    /// worker; ordinary sheet closes never call this blocking exit path.
    pub fn shutdown_blocking(&self) {
        let mut workers = w2g_core::lock_mutex(&self.workers);
        workers.shutdown = true;
        for worker in &workers.running {
            worker.input.close();
        }
        for worker in workers.running.drain(..) {
            let _ = worker.thread.join();
        }
    }
}

impl Drop for AgentSessions {
    fn drop(&mut self) {
        self.shutdown_blocking();
    }
}

pub struct AgentSession {
    input: Sender<Input>,
    ready: Arc<AtomicBool>,
}

impl AgentSession {
    pub fn prompt(&self, text: String) -> Result<(), AgentError> {
        // OpenCode strips JavaScript whitespace, including a BOM, before
        // routing slash commands. Recognize that superset while preserving the
        // original text; a chat request must never become a companion command.
        let head = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if head.is_empty() {
            return Err(AgentError::Limit);
        }
        let text = if head.starts_with('/') {
            format!("Message: {text}")
        } else {
            text
        };
        if text.len() > PROMPT_LIMIT {
            return Err(AgentError::Limit);
        }
        if !self.ready.swap(false, Ordering::AcqRel) {
            return Err(AgentError::Busy);
        }
        let sent = self.send(Input::Prompt(text));
        if sent.is_err() {
            self.ready.store(true, Ordering::Release);
        }
        sent
    }
    pub fn cancel(&self) -> Result<(), AgentError> {
        self.send(Input::Cancel)
    }
    pub fn permission(&self, id: u64, allow_once: bool) -> Result<(), AgentError> {
        self.send(Input::Permission(id, allow_once))
    }
    fn send(&self, input: Input) -> Result<(), AgentError> {
        self.input.try_send(input).map_err(|err| {
            if err.is_closed() {
                AgentError::Unavailable
            } else {
                AgentError::Busy
            }
        })
    }
}

// Canonicalise both operands. On Windows a canonical path may have the
// verbatim prefix and the original spelling may not; a symlink can point back
// into the agent workspace. Neither form should become a trusted PATH entry.
fn is_in_workspace(path: &Path, workspace: &Path) -> bool {
    workspace
        .canonicalize()
        .map_or(true, |cwd| path.starts_with(cwd))
}

fn installed_paths(path: &std::ffi::OsStr, workspace: &Path) -> Result<Vec<PathBuf>, AgentError> {
    let workspace = workspace
        .canonicalize()
        .map_err(|_| AgentError::Unavailable)?;
    let launch_cwd = std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.canonicalize().ok());
    Ok(std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| !p.starts_with(&workspace) && Some(p.as_path()) != launch_cwd.as_deref())
        .collect())
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        self.input.close();
    }
}

async fn run(
    exe: PathBuf,
    args: Vec<OsString>,
    cwd: PathBuf,
    startup: Duration,
    channels: &WorkerChannels,
) -> Result<(), AgentError> {
    if channels.input.is_closed() {
        return Ok(());
    }
    let mode = format!("w2g-{:032x}", rand::random::<u128>());
    // Preserve OpenCode's ordinary account store, never inherit developer tokens,
    // server overrides, user plug-ins, or policy overrides from the host process.
    let config = tempfile::tempdir().map_err(|_| AgentError::Unavailable)?;
    // OpenCode's instructions loader ascends to HOME even when project config
    // loading is off. Limit it to this workspace, but leave OpenCode itself in
    // charge of its existing account database. No credentials are copied.
    let home = std::env::home_dir().ok_or(AgentError::Unavailable)?;
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    if !data.is_absolute() {
        return Err(AgentError::Unavailable);
    }
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::env::join_paths(installed_paths(&paths, &cwd)?)
        .map_err(|_| AgentError::Unavailable)?;
    let mut command = CommandWrap::with_new(exe, |cmd| {
        cmd.env_clear()
            .env("PATH", paths)
            .env("HOME", &cwd)
            .env("USERPROFILE", &cwd)
            .env("XDG_DATA_HOME", data)
            .env("XDG_STATE_HOME", config.path().join("state"))
            .env("XDG_CACHE_HOME", config.path().join("cache"))
            .env("XDG_CONFIG_HOME", config.path().join("xdg-config"))
            .env("OPENCODE_CONFIG_DIR", config.path().join("config"))
            .env("OPENCODE_DISABLE_CLAUDE_CODE", "1");
        for key in [
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_RUNTIME_DIR",
            "TMP",
            "TEMP",
            "TMPDIR",
            "SystemRoot",
            "WINDIR",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.args(args)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env(
                "OPENCODE_CONFIG_CONTENT",
                policy::settings(&mode).to_string(),
            )
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1")
            .env("OPENCODE_DISABLE_PROJECT_CONFIG", "1");
    });
    #[cfg(unix)]
    command.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    command
        .wrap(process_wrap::tokio::CreationFlags(0x0800_0000))
        .wrap(process_wrap::tokio::JobObject);
    if channels.input.is_closed() {
        return Ok(());
    }
    let mut child = command
        .wrap(KillOnDrop)
        .spawn()
        .map_err(|_| AgentError::Unavailable)?;
    let mut input = child.stdin().take().ok_or(AgentError::Unavailable)?;
    let output = child.stdout().take().ok_or(AgentError::Unavailable)?;
    let (frames, incoming) = async_channel::bounded(4);
    let reader = tokio::spawn(async move {
        let mut buf = BufReader::new(output);
        loop {
            let frame = wire::frame(&mut buf).await;
            let last = frame.is_err();
            if frames.send(frame).await.is_err() || last {
                break;
            }
        }
    });
    let mut state = wire::Protocol::new(&mode, &cwd, startup, &channels.ready, &channels.out);
    // Observe channel closure even while a peer is failing to read a partly
    // written frame. Cancel the protocol future; kill the owned process tree.
    let protocol = async {
        send(
            &mut input,
            &wire::request(
                1,
                "initialize",
                json!({
                    "protocolVersion":1,"clientCapabilities":{},
                    "clientInfo":{"name":"Weibo2GPhotos","version":env!("CARGO_PKG_VERSION")}
                }),
            ),
        )
        .await?;
        loop {
            let deadline = state.deadline;
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => return Err(AgentError::Timeout),
                action = channels.rx.recv() => {
                    // Dropping the handle must not run queued work any further.
                    if channels.rx.is_closed() { return Ok(()); }
                    state.input(action.map_err(|_| AgentError::Unavailable)?, &mut input).await?;
                }
                frame = incoming.recv() => {
                    state.frame(frame.map_err(|_| AgentError::Unavailable)??, &mut input).await?;
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        () = channels.input.closed() => Ok(()),
        result = protocol => result,
    };
    reader.abort();
    drop(input); // ACP EOF also ends OpenCode's private server lease.
    // Kill the whole process group/job, even when a stalled agent ignores EOF.
    let _ = child.start_kill();
    let _ = timeout(STOP, child.wait()).await;
    result
}

async fn send(pipe: &mut ChildStdin, value: &Value) -> Result<(), AgentError> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| AgentError::Protocol)?;
    bytes.push(b'\n');
    timeout(STOP, pipe.write_all(&bytes))
        .await
        .map_err(|_| AgentError::Timeout)?
        .map_err(|_| AgentError::Unavailable)
}
