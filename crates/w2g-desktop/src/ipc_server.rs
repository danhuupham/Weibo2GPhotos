//! Pure-`std` authenticated loopback NDJSON IPC server (`127.0.0.1:0`) for Desktop Studio.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use w2g_core::logging::log_warn;

use crate::types::{
    ActionRespDto, AppStateDto, BackendError, BackendErrorKind, SyncStartReq, SyncStopReq,
};

/// Upper bound on a single NDJSON IPC request line (64 KiB).
pub(crate) const MAX_IPC_REQUEST_BYTES: u64 = 64 * 1024;
/// Upper bound on a single NDJSON IPC response line (4 MiB).
pub(crate) const MAX_IPC_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of concurrent IPC handler threads.
const MAX_CONCURRENT_IPC_CONNS: usize = 8;
/// Read/write timeout for one loopback IPC connection.
const IPC_CONN_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Timeout used when dialing the loopback listener to wake `accept()` on shutdown.
const SHUTDOWN_WAKE_TIMEOUT: Duration = Duration::from_millis(200);

/// Synchronous backend powering the 5 loopback Desktop Studio control commands.
pub trait AppBackend: Send + Sync + 'static {
    fn app_state(&self) -> Result<AppStateDto, BackendError>;
    fn start_sync(&self, req: SyncStartReq) -> Result<ActionRespDto, BackendError>;
    fn stop_sync(&self, req: SyncStopReq) -> Result<ActionRespDto, BackendError>;
    fn show_window(&self) -> Result<ActionRespDto, BackendError>;
    fn quit(&self) -> Result<ActionRespDto, BackendError>;
}

/// Wire request envelope sent as one newline-terminated JSON object over `127.0.0.1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IpcRequest {
    pub(crate) token: String,
    #[serde(flatten)]
    pub(crate) command: IpcCommand,
}

/// The 5 supported loopback Desktop Studio IPC commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub(crate) enum IpcCommand {
    State,
    SyncStart(SyncStartReq),
    SyncStop(SyncStopReq),
    Show,
    Quit,
}

/// Wire response envelope returned as one newline-terminated JSON object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum IpcResponse {
    Ok {
        data: serde_json::Value,
    },
    Err {
        kind: BackendErrorKind,
        error: String,
    },
}

/// Constant-time byte slice equality for loopback session tokens.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

struct ActiveConnGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Running pure-`std` loopback IPC server bound to `127.0.0.1:<port>`.
pub struct IpcServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for IpcServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcServer")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl IpcServer {
    /// Bind a loopback `127.0.0.1:0` TCP listener and spawn the IPC accept loop.
    pub fn bind(session_token: &str, backend: Arc<dyn AppBackend>) -> io::Result<Self> {
        let listener =
            TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_ref = Arc::clone(&shutdown);
        let token: Arc<str> = Arc::from(session_token);

        let thread = thread::Builder::new()
            .name("w2g-desktop-ipc".to_owned())
            .spawn(move || accept_loop(&listener, &token, &backend, &shutdown_ref))?;

        Ok(Self {
            port,
            shutdown,
            thread: Some(thread),
        })
    }

    /// Return the bound ephemeral loopback TCP port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Signal the accept loop to stop, wake `accept()`, and join the server thread.
    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port));
        let _ = TcpStream::connect_timeout(&addr, SHUTDOWN_WAKE_TIMEOUT);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn accept_loop(
    listener: &TcpListener,
    session_token: &Arc<str>,
    backend: &Arc<dyn AppBackend>,
    shutdown: &Arc<AtomicBool>,
) {
    let active_conns = Arc::new(AtomicUsize::new(0));
    while !shutdown.load(Ordering::Acquire) {
        let stream = match listener.accept() {
            Ok((stream, _peer)) => stream,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                if !shutdown.load(Ordering::Acquire) {
                    log_warn(
                        "desktop.ipc",
                        Some("accept_failed"),
                        &[],
                        &format!("Loopback IPC accept failed: {err}"),
                    );
                }
                break;
            }
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let prev = active_conns.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_IPC_CONNS {
            active_conns.fetch_sub(1, Ordering::AcqRel);
            let mut stream = stream;
            let _ = stream.set_write_timeout(Some(IPC_CONN_IO_TIMEOUT));
            let _ = write_response(
                &mut stream,
                &IpcResponse::Err {
                    kind: BackendErrorKind::Unavailable,
                    error: "too many concurrent IPC requests".to_owned(),
                },
            );
            continue;
        }
        let guard = ActiveConnGuard {
            counter: Arc::clone(&active_conns),
        };
        let token_ref = Arc::clone(session_token);
        let backend_ref = Arc::clone(backend);
        if let Err(err) = thread::Builder::new()
            .name("w2g-ipc-conn".to_owned())
            .spawn(move || {
                let _guard = guard;
                handle_connection(stream, &token_ref, backend_ref.as_ref());
            })
        {
            log_warn(
                "desktop.ipc",
                Some("spawn_conn_failed"),
                &[],
                &format!("Failed to spawn loopback IPC handler thread: {err}"),
            );
        }
    }
}

fn handle_connection(mut stream: TcpStream, session_token: &str, backend: &dyn AppBackend) {
    let _ = stream.set_read_timeout(Some(IPC_CONN_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_CONN_IO_TIMEOUT));

    let resp = match read_request_line(&stream) {
        Ok(line) => dispatch_request_line(&line, session_token, backend),
        Err(resp) => resp,
    };
    let _ = write_response(&mut stream, &resp);
}

fn read_request_line(stream: &TcpStream) -> Result<String, IpcResponse> {
    let mut limited = BufReader::new(stream.take(MAX_IPC_REQUEST_BYTES + 1));
    let mut line = String::new();
    match limited.read_line(&mut line) {
        Ok(0) => Err(IpcResponse::Err {
            kind: BackendErrorKind::BadRequest,
            error: "empty IPC request".to_owned(),
        }),
        Ok(_) if line.len() as u64 > MAX_IPC_REQUEST_BYTES => Err(IpcResponse::Err {
            kind: BackendErrorKind::BadRequest,
            error: "IPC request exceeds size limit".to_owned(),
        }),
        Ok(_) => Ok(line),
        Err(err) => Err(IpcResponse::Err {
            kind: BackendErrorKind::BadRequest,
            error: format!("failed to read IPC request: {err}"),
        }),
    }
}

fn dispatch_request_line(line: &str, session_token: &str, backend: &dyn AppBackend) -> IpcResponse {
    let req: IpcRequest = match serde_json::from_str(line.trim()) {
        Ok(req) => req,
        Err(err) => {
            return IpcResponse::Err {
                kind: BackendErrorKind::BadRequest,
                error: format!("invalid IPC request: {err}"),
            };
        }
    };

    if session_token.is_empty() || !constant_time_eq(req.token.as_bytes(), session_token.as_bytes())
    {
        return IpcResponse::Err {
            kind: BackendErrorKind::BadRequest,
            error: "invalid or missing session token".to_owned(),
        };
    }

    match req.command {
        IpcCommand::State => encode_result(backend.app_state()),
        IpcCommand::SyncStart(args) => encode_result(backend.start_sync(args)),
        IpcCommand::SyncStop(args) => encode_result(backend.stop_sync(args)),
        IpcCommand::Show => encode_result(backend.show_window()),
        IpcCommand::Quit => encode_result(backend.quit()),
    }
}

fn encode_result<T: Serialize>(res: Result<T, BackendError>) -> IpcResponse {
    match res {
        Ok(payload) => match serde_json::to_value(payload) {
            Ok(data) => IpcResponse::Ok { data },
            Err(err) => IpcResponse::Err {
                kind: BackendErrorKind::Internal,
                error: format!("failed to encode IPC response: {err}"),
            },
        },
        Err(err) => IpcResponse::Err {
            kind: err.kind,
            error: err.message,
        },
    }
}

fn write_response(stream: &mut TcpStream, resp: &IpcResponse) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(resp).map_err(io::Error::other)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::ipc::{
        AppEndpoint, IpcError, fetch_app_state, send_app_show, send_app_sync_start,
        send_app_sync_stop,
    };
    use crate::types::{AuthStatusDto, LiveWatchStatusDto, ScheduleDto};

    struct MockBackend {
        calls: Mutex<Vec<String>>,
        fail_start_conflict: bool,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_start_conflict: false,
            }
        }

        fn record(&self, call: impl Into<String>) {
            self.calls.lock().expect("lock").push(call.into());
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl AppBackend for MockBackend {
        fn app_state(&self) -> Result<AppStateDto, BackendError> {
            self.record("state");
            Ok(AppStateDto {
                active_job: None,
                maintenance_job: None,
                active_jobs: Vec::new(),
                last_outcome: None,
                external_lock_holder: None,
                sync_start_blocked: None,
                db_exists: true,
                db_path: "state.sqlite3".to_owned(),
                config_path: "config.toml".to_owned(),
                config_error: None,
                auth: AuthStatusDto::default(),
                schedule: ScheduleDto::default(),
                live_watch: LiveWatchStatusDto::default(),
                album_count: 3,
                rev: 7,
                db_version: "v7".to_owned(),
            })
        }

        fn start_sync(&self, req: SyncStartReq) -> Result<ActionRespDto, BackendError> {
            self.record(format!("start:{:?}:dry={}", req.album, req.dry_run));
            if self.fail_start_conflict {
                return Err(BackendError::conflict("already running"));
            }
            Ok(ActionRespDto {
                ok: true,
                message: "Sync started".to_owned(),
            })
        }

        fn stop_sync(&self, req: SyncStopReq) -> Result<ActionRespDto, BackendError> {
            self.record(format!("stop:force={}", req.force));
            Ok(ActionRespDto {
                ok: true,
                message: "Stop requested".to_owned(),
            })
        }

        fn show_window(&self) -> Result<ActionRespDto, BackendError> {
            self.record("show");
            Ok(ActionRespDto {
                ok: true,
                message: "Window shown".to_owned(),
            })
        }

        fn quit(&self) -> Result<ActionRespDto, BackendError> {
            self.record("quit");
            Ok(ActionRespDto {
                ok: true,
                message: "Quit requested".to_owned(),
            })
        }
    }

    #[test]
    fn loopback_ipc_handles_all_commands_and_rejects_bad_tokens_and_oversized_frames() {
        let backend = Arc::new(MockBackend::new());
        let token = "secret-session-token-0123456789".to_owned();
        let backend_dyn: Arc<dyn AppBackend> = Arc::<MockBackend>::clone(&backend);
        let server = IpcServer::bind(&token, backend_dyn).expect("bind IPC server");
        let ep = AppEndpoint {
            pid: std::process::id(),
            port: server.port(),
            token,
        };

        let state = fetch_app_state(&ep).expect("fetch state");
        assert_eq!(state.album_count, 3);
        assert_eq!(state.rev, 7);

        let started = send_app_sync_start(
            &ep,
            &SyncStartReq {
                album: Some("Alb".to_owned()),
                uids: None,
                wall_pages: Some(2),
                dry_run: true,
            },
        )
        .expect("start sync");
        assert!(started.ok);

        let stopped = send_app_sync_stop(&ep, true).expect("stop sync");
        assert!(stopped.ok);

        send_app_show(&ep).expect("show window");

        // Wrong token must be rejected without touching backend.
        let bad_ep = AppEndpoint {
            pid: ep.pid,
            port: ep.port,
            token: "wrong-token".to_owned(),
        };
        let err = fetch_app_state(&bad_ep).expect_err("wrong token must fail");
        assert!(matches!(err, IpcError::Api(msg) if msg.contains("session token")));

        // Send exactly one byte over the limit, leaving no unread bytes when the server closes.
        let mut raw = TcpStream::connect(("127.0.0.1", ep.port)).expect("raw connect");
        let mut oversized = serde_json::to_vec(&IpcRequest {
            token: ep.token,
            command: IpcCommand::State,
        })
        .expect("encode oversized request");
        oversized.resize(MAX_IPC_REQUEST_BYTES as usize, b' ');
        oversized.push(b'\n');
        raw.write_all(&oversized).expect("write oversized request");
        let mut expected = serde_json::to_vec(&IpcResponse::Err {
            kind: BackendErrorKind::BadRequest,
            error: "IPC request exceeds size limit".to_owned(),
        })
        .expect("encode expected error");
        expected.push(b'\n');
        let mut reply = vec![0; expected.len()];
        raw.read_exact(&mut reply).expect("read error frame");
        assert_eq!(reply, expected);

        assert_eq!(
            backend.calls(),
            vec![
                "state".to_owned(),
                "start:Some(\"Alb\"):dry=true".to_owned(),
                "stop:force=true".to_owned(),
                "show".to_owned(),
            ]
        );
        server.shutdown();
    }

    #[test]
    fn loopback_ipc_propagates_backend_errors() {
        let mut mock = MockBackend::new();
        mock.fail_start_conflict = true;
        let backend = Arc::new(mock);
        let token = "tok-conflict".to_owned();
        let server = IpcServer::bind(&token, backend).expect("bind IPC server");
        let ep = AppEndpoint {
            pid: std::process::id(),
            port: server.port(),
            token,
        };
        let err = send_app_sync_start(&ep, &SyncStartReq::default())
            .expect_err("conflict must propagate");
        assert!(matches!(err, IpcError::Api(msg) if msg == "already running"));
        server.shutdown();
    }
}
