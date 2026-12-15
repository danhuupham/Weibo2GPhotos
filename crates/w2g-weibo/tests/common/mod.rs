#![expect(dead_code, reason = "shared integration test support module")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use w2g_core::lock_mutex;

#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) raw_query: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: String,
}

impl RecordedRequest {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub(crate) fn query_pairs(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(self.raw_query.as_bytes())
            .into_owned()
            .collect()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MockResponse {
    pub(crate) status: u16,
    pub(crate) reason: &'static str,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

impl MockResponse {
    pub(crate) fn json(val: impl std::borrow::Borrow<serde_json::Value>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: val.borrow().to_string(),
        }
    }

    pub(crate) fn html(html: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            body: html.into(),
        }
    }

    pub(crate) fn status(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: String::new(),
        }
    }

    pub(crate) fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

pub(crate) type ResponseFn = Box<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

pub(crate) struct MockHttpServer {
    addr: String,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockHttpServer {
    pub(crate) fn from_queue(responses: Vec<MockResponse>) -> Self {
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(responses)));
        Self::with_handler(move |_req| {
            lock_mutex(&queue)
                .pop_front()
                .unwrap_or_else(|| MockResponse::status(500, "Queue Exhausted"))
        })
    }

    #[expect(clippy::expect_used, reason = "loopback test server must bind")]
    pub(crate) fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("set nonblocking");
        let port = listener.local_addr().expect("local addr").port();
        let addr = format!("http://127.0.0.1:{port}");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_bg = Arc::clone(&recorded);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handler: Arc<ResponseFn> = Arc::new(Box::new(handler));

        let handle = thread::spawn(move || {
            let mut conn_handles: Vec<JoinHandle<()>> = Vec::new();
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let recorded_conn = Arc::clone(&recorded_bg);
                        let handler_conn = Arc::clone(&handler);
                        let stop_conn = Arc::clone(&stop_bg);
                        conn_handles.push(thread::spawn(move || {
                            handle_conn(&stream, &recorded_conn, &handler_conn, &stop_conn);
                        }));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for conn in conn_handles {
                let _ = conn.join();
            }
        });

        Self {
            addr,
            recorded,
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn base_url(&self) -> &str {
        &self.addr
    }

    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        lock_mutex(&self.recorded).clone()
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_line_until_stop(
    reader: &mut BufReader<&TcpStream>,
    line: &mut String,
    stop: &AtomicBool,
) -> Option<usize> {
    loop {
        match reader.read_line(line) {
            Ok(n) => return Some(n),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

fn read_exact_until_stop(
    reader: &mut BufReader<&TcpStream>,
    mut buf: &mut [u8],
    stop: &AtomicBool,
) -> bool {
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => return false,
            Ok(n) => buf = &mut buf[n..],
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

fn handle_conn(
    stream: &TcpStream,
    recorded: &Arc<Mutex<Vec<RecordedRequest>>>,
    handler: &Arc<ResponseFn>,
    stop: &AtomicBool,
) {
    let mut reader = BufReader::new(stream);
    while !stop.load(Ordering::Relaxed) {
        let mut request_line = String::new();
        let Some(n) = read_line_until_stop(&mut reader, &mut request_line, stop) else {
            break;
        };
        if n == 0 {
            break;
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let target = parts.next().unwrap_or("/");
        let (path, raw_query) = match target.split_once('?') {
            Some((p, q)) => (p.to_owned(), q.to_owned()),
            None => (target.to_owned(), String::new()),
        };

        let mut headers = HashMap::new();
        let mut content_length = 0_usize;
        loop {
            let mut line = String::new();
            let Some(read_n) = read_line_until_stop(&mut reader, &mut line, stop) else {
                return;
            };
            if read_n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_owned();
                if key == "content-length" {
                    content_length = val.parse::<usize>().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }

        let mut body_bytes = vec![0_u8; content_length];
        if content_length > 0 && !read_exact_until_stop(&mut reader, &mut body_bytes, stop) {
            break;
        }
        let body = String::from_utf8_lossy(&body_bytes).into_owned();
        let client_wants_close = headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));

        let req = RecordedRequest {
            method,
            path,
            raw_query,
            headers,
            body,
        };
        lock_mutex(recorded).push(req.clone());

        let resp = handler(&req);
        let conn_hdr = if client_wants_close {
            "close"
        } else {
            "keep-alive"
        };
        let mut raw_resp = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: {conn_hdr}\r\n",
            resp.status,
            resp.reason,
            resp.body.len()
        );
        for (k, v) in &resp.headers {
            use std::fmt::Write as _;
            let _ = write!(raw_resp, "{k}: {v}\r\n");
        }
        raw_resp.push_str("\r\n");
        raw_resp.push_str(&resp.body);
        let mut writer = stream;
        if writer.write_all(raw_resp.as_bytes()).is_err() || writer.flush().is_err() {
            break;
        }
        if client_wants_close {
            break;
        }
    }
}
