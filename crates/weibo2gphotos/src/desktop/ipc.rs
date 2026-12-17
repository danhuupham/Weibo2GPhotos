//! Pure-`std` loopback IPC client and `.weibo2gphotos.app.lock` discovery for the Desktop App.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::desktop::ipc_server::{IpcCommand, IpcRequest, IpcResponse, MAX_IPC_RESPONSE_BYTES};
use crate::desktop::types::{ActionRespDto, AppStateDto, SyncStartReq, SyncStopReq};
use crate::platform::lock::ProcessLock;

/// Lock file next to `state.sqlite3` advertising the active Desktop App's loopback endpoint.
pub const APP_LOCK_FILENAME: &str = ".weibo2gphotos.app.lock";

const IPC_TIMEOUT: Duration = Duration::from_secs(5);
const STARTING_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HOLDER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const HOLDER_POLL_ATTEMPTS: u8 = 3;

/// Errors returned while discovering, launching, or communicating with the Desktop App over IPC.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("No active Weibo2GPhotos Desktop App is running.")]
    NoActiveApp,
    #[error("{context}: {source}")]
    Transport {
        context: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("Failed to read Desktop App response: {0}")]
    ResponseRead(#[source] io::Error),
    #[error("{0}")]
    Api(String),
    #[error("Invalid JSON from Desktop App: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("Failed to locate executable: {0}")]
    LocateExecutable(#[source] io::Error),
    #[error("Failed to launch Desktop Studio app: {0}")]
    LaunchApp(#[source] io::Error),
    #[error("Desktop Studio exited early with status {0}.")]
    ExitedEarly(ExitStatus),
    #[error("Timed out waiting for {} to become ready.", .0.display())]
    ReadyTimeout(PathBuf),
}

/// Loopback endpoint advertised by a running Desktop App instance.
#[derive(Clone, PartialEq, Eq)]
pub struct AppEndpoint {
    pub pid: u32,
    pub port: u16,
    pub token: String,
}

impl fmt::Debug for AppEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppEndpoint")
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl AppEndpoint {
    /// Loopback TCP address (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn socket_addr(&self) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port))
    }
}

/// Resolve `.weibo2gphotos.app.lock` next to `db_path`.
#[must_use]
pub fn app_lock_path_for_db(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(APP_LOCK_FILENAME)
}

/// Format metadata stored alongside `pid=<pid>` inside `.weibo2gphotos.app.lock`.
#[must_use]
pub fn format_app_holder_metadata(port: u16, token: &str) -> String {
    format!("port={port} token={token}")
}

/// Parse `pid=<pid> port=<port> token=<hex>` from `.weibo2gphotos.app.lock` holder text.
#[must_use]
pub fn parse_app_holder(holder: &str) -> Option<AppEndpoint> {
    let mut pid: Option<u32> = None;
    let mut port: Option<u16> = None;
    let mut token: Option<String> = None;

    for part in holder.split_whitespace() {
        if let Some(raw) = part.strip_prefix("pid=") {
            pid = raw.parse::<u32>().ok().filter(|&v| v > 0);
        } else if let Some(raw) = part.strip_prefix("port=") {
            port = raw.parse::<u16>().ok().filter(|&v| v > 0);
        } else if let Some(raw) = part.strip_prefix("token=")
            && !raw.is_empty()
        {
            token = Some(raw.to_owned());
        }
    }

    Some(AppEndpoint {
        pid: pid?,
        port: port?,
        token: token?,
    })
}

/// Probe `lock_path` and return the running Desktop App's endpoint if actively held.
#[must_use]
pub fn probe_running_app(lock_path: &Path) -> Option<AppEndpoint> {
    let lock = ProcessLock::new(lock_path);
    if !lock.probe() {
        return None;
    }
    // A holder written just before this probe can still be partial for a few milliseconds.
    for attempt in 0..=HOLDER_POLL_ATTEMPTS {
        if let Some(ep) = parse_app_holder(&lock.read_holder()) {
            return Some(ep);
        }
        if attempt < HOLDER_POLL_ATTEMPTS {
            std::thread::sleep(HOLDER_POLL_INTERVAL);
        }
    }
    None
}

/// Probe `lock_path`, waiting up to 2s while the app lock is held but its endpoint is unpublished.
#[must_use]
pub fn probe_or_wait_starting_app(lock_path: &Path) -> Option<AppEndpoint> {
    if let Some(ep) = probe_running_app(lock_path) {
        return Some(ep);
    }
    let lock = ProcessLock::new(lock_path);
    if !lock.probe() {
        return None;
    }
    let holder = lock.read_holder();
    if let Some(ep) = parse_app_holder(&holder) {
        return Some(ep);
    }

    let deadline = std::time::Instant::now() + STARTING_WAIT_TIMEOUT;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(STARTING_POLL_INTERVAL);
        if let Some(ep) = probe_running_app(lock_path) {
            return Some(ep);
        }
        if !lock.probe() {
            return None;
        }
    }
    None
}

#[cfg(windows)]
pub(crate) fn allow_foreground_window(pid: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    // SAFETY: `AllowSetForegroundWindow` accepts any Win32 process ID with no pointer arguments;
    // failures are benign and intentionally ignored.
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
}

fn send_command<T: DeserializeOwned>(
    ep: &AppEndpoint,
    command: IpcCommand,
    context: &'static str,
) -> Result<T, IpcError> {
    let mut stream = TcpStream::connect_timeout(&ep.socket_addr(), IPC_TIMEOUT)
        .map_err(|source| IpcError::Transport { context, source })?;
    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let req = IpcRequest {
        token: ep.token.clone(),
        command,
    };
    let mut payload = serde_json::to_vec(&req)?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .and_then(|()| stream.flush())
        .map_err(|source| IpcError::Transport { context, source })?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_IPC_RESPONSE_BYTES + 1));
    let n = reader
        .read_line(&mut line)
        .map_err(IpcError::ResponseRead)?;
    if n == 0 {
        return Err(IpcError::ResponseRead(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Desktop App closed IPC connection without replying",
        )));
    }
    if line.len() as u64 > MAX_IPC_RESPONSE_BYTES {
        return Err(IpcError::Api("IPC response exceeded size limit".to_owned()));
    }
    let resp: IpcResponse = serde_json::from_str(line.trim())?;
    match resp {
        IpcResponse::Ok { data } => Ok(serde_json::from_value(data)?),
        IpcResponse::Err { error, .. } => Err(IpcError::Api(error)),
    }
}

/// Ask a running Desktop App instance to restore and focus its studio window.
pub fn send_app_show(ep: &AppEndpoint) -> Result<(), IpcError> {
    #[cfg(windows)]
    allow_foreground_window(ep.pid);
    let _: ActionRespDto = send_command(ep, IpcCommand::Show, "Could not reach Desktop App")?;
    Ok(())
}

/// Fetch live [`AppStateDto`] telemetry from a running Desktop App instance.
pub fn fetch_app_state(ep: &AppEndpoint) -> Result<AppStateDto, IpcError> {
    send_command(ep, IpcCommand::State, "Could not query Desktop App state")
}

/// Trigger a sync job inside the running Desktop App over authenticated loopback IPC.
pub fn send_app_sync_start(
    ep: &AppEndpoint,
    req: &SyncStartReq,
) -> Result<ActionRespDto, IpcError> {
    send_command(
        ep,
        IpcCommand::SyncStart(req.clone()),
        "Could not start sync in Desktop App",
    )
}

/// Request the running Desktop App to stop its active sync job (gracefully or with `--force`).
pub fn send_app_sync_stop(ep: &AppEndpoint, force: bool) -> Result<ActionRespDto, IpcError> {
    send_command(
        ep,
        IpcCommand::SyncStop(SyncStopReq {
            force,
            job_id: None,
        }),
        "Could not stop sync in Desktop App",
    )
}

/// Probe `lock_path` for a running Desktop App and request sync stop.
pub fn send_app_stop(lock_path: &Path, force: bool) -> Result<ActionRespDto, IpcError> {
    let ep = probe_running_app(lock_path).ok_or(IpcError::NoActiveApp)?;
    send_app_sync_stop(&ep, force)
}

/// Ask a running Desktop App instance to shut down gracefully.
pub fn send_app_quit(lock_path: &Path) -> Result<ActionRespDto, IpcError> {
    let ep = probe_running_app(lock_path).ok_or(IpcError::NoActiveApp)?;
    send_command(&ep, IpcCommand::Quit, "Could not quit Desktop App")
}

#[cfg(test)]
mod tests {
    use super::AppEndpoint;

    #[test]
    fn endpoint_debug_redacts_token() {
        let ep = AppEndpoint {
            pid: 1,
            port: 1234,
            token: "secret-token-value".to_owned(),
        };
        let rendered = format!("{ep:?}");
        assert!(!rendered.contains("secret-token-value"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }
}
