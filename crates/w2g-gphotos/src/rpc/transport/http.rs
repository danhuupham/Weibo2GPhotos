use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::Client as HttpClient;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use w2g_core::credentials::CredentialKey;
use w2g_core::net::FastestIpResolver;
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, parse_retry_after};

use super::{DEFAULT_TIMEOUT_SECS, HttpMethod, HttpResponse, RpcApi, RpcTransport};
use crate::error::{RpcError, is_auth_failure};

pub const CONNECT_TIMEOUT_SECS: u64 = 15;
pub const POOL_IDLE_TIMEOUT_SECS: u64 = 30;
pub const TCP_KEEPALIVE_SECS: u64 = 30;
pub const TCP_KEEPALIVE_INTERVAL_SECS: u64 = 10;
pub const TCP_KEEPALIVE_RETRIES: u32 = 3;
pub const H2_KEEP_ALIVE_INTERVAL_SECS: u64 = 15;
pub const H2_KEEP_ALIVE_TIMEOUT_SECS: u64 = 5;
pub const UPLOAD_POOL_MAX_IDLE_PER_HOST: usize = 32;
pub const UPLOAD_TIMEOUT_BASE_SECS: u64 = 90;
pub const UPLOAD_TIMEOUT_SECS_PER_MIB: u64 = 10;
pub const UPLOAD_TIMEOUT_MIN_SECS: u64 = 120;
pub const UPLOAD_TIMEOUT_MAX_SECS: u64 = 300;

/// Hard cap on one RPC response body (decompression happens before this read).
pub const MAX_RPC_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const EXT_HEADER_1: (&str, &str) = ("x-goog-ext-173412678-bin", "CgcIAhClARgC");
const EXT_HEADER_2: (&str, &str) = ("x-goog-ext-174067345-bin", "CgIIAg==");
pub(super) const PROTO_CONTENT_TYPE: &str = "application/x-protobuf";
const JSPB_CONTENT_TYPE: &str = "application/json+protobuf; charset=UTF-8";
const RETRY_STATUSES: [u16; 6] = [409, 429, 500, 502, 503, 504];

impl HttpResponse {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[must_use]
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn raise_for_status(&self) -> Result<(), RpcError> {
        self.raise_for_status_with_retry_limit(MAX_RETRY_AFTER_SECONDS)
    }

    pub(super) fn raise_for_status_with_retry_limit(
        &self,
        max_seconds: f64,
    ) -> Result<(), RpcError> {
        if (200..300).contains(&self.status) {
            return Ok(());
        }
        let body = self.text_lossy();
        let retry_after = self
            .header("retry-after")
            .and_then(|raw| parse_retry_after(raw, max_seconds));
        Err(RpcError::HttpStatus {
            status: self.status,
            url: self.url.clone(),
            body,
            retry_after,
        })
    }
}

/// Compute payload-scaled timeout for Scotty raw `PUT` uploads.
#[must_use]
pub fn upload_timeout_for_bytes(file_size: usize, base_timeout: Duration) -> Duration {
    if base_timeout < Duration::from_secs(DEFAULT_TIMEOUT_SECS) {
        return base_timeout;
    }
    let mib = (file_size as u64).div_ceil(1024 * 1024);
    let secs = UPLOAD_TIMEOUT_BASE_SECS
        .saturating_add(mib.saturating_mul(UPLOAD_TIMEOUT_SECS_PER_MIB))
        .clamp(UPLOAD_TIMEOUT_MIN_SECS, UPLOAD_TIMEOUT_MAX_SECS);
    Duration::from_secs(secs).max(base_timeout)
}

/// Follow redirects only within the original origin (same host + scheme):
/// a cross-host or downgrade redirect must never replay secret-bearing
/// auth bodies or photo uploads to a third party.
pub(super) fn same_origin_redirect(original: &url::Url, next: &url::Url) -> bool {
    original.host_str() == next.host_str() && original.scheme() == next.scheme()
}

fn same_host_redirect_policy() -> Policy {
    Policy::custom(|attempt| match attempt.previous().first() {
        Some(original)
            if attempt.previous().len() < 10 && same_origin_redirect(original, attempt.url()) =>
        {
            attempt.follow()
        }
        _ => attempt.stop(),
    })
}

fn configure_base_client(
    proxy: &str,
    pool_max_idle: usize,
    connect_timeout: Duration,
    dns_resolver: Option<Arc<FastestIpResolver>>,
) -> Result<reqwest::blocking::ClientBuilder, RpcError> {
    let mut builder = HttpClient::builder()
        .pool_max_idle_per_host(pool_max_idle)
        .pool_idle_timeout(Duration::from_secs(POOL_IDLE_TIMEOUT_SECS))
        .connect_timeout(connect_timeout)
        .redirect(same_host_redirect_policy())
        .gzip(true)
        .tcp_keepalive(Some(Duration::from_secs(TCP_KEEPALIVE_SECS)))
        .tcp_nodelay(true);
    if !proxy.trim().is_empty() {
        let p = reqwest::Proxy::all(proxy.trim())
            .map_err(|e| RpcError::Other(format!("Invalid proxy URL: {e}")))?;
        builder = builder.proxy(p);
    } else if let Some(resolver) = dns_resolver {
        builder = builder.dns_resolver(resolver);
    }
    Ok(builder)
}

fn collect_reqwest_causes(err: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = std::error::Error::source(err);
    while let Some(src) = cur {
        let text = src.to_string();
        let trimmed = text.trim();
        if !trimmed.is_empty() && parts.last().is_none_or(|prev| prev != trimmed) {
            parts.push(trimmed.to_owned());
        }
        cur = src.source();
    }
    parts.join(": ")
}

fn format_timeout_duration(timeout: Duration) -> String {
    if timeout.as_secs() >= 1 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

fn map_reqwest_error(
    err: &reqwest::Error,
    url: &str,
    timeout: Duration,
    connect_timeout: Duration,
) -> RpcError {
    let causes = collect_reqwest_causes(err);
    let message = if err.is_timeout() {
        let (label, dur) = if err.is_connect() {
            (
                "connect timed out",
                format_timeout_duration(connect_timeout),
            )
        } else {
            ("request timed out", format_timeout_duration(timeout))
        };
        if causes.is_empty() {
            format!("{label} after {dur}")
        } else {
            format!("{label} after {dur}: {causes}")
        }
    } else if causes.is_empty() {
        err.to_string()
    } else {
        causes
    };
    RpcError::Transport {
        message,
        is_timeout: err.is_timeout(),
        url: Some(url.to_owned()),
    }
}

/// Pooled `reqwest::blocking::Client` transport with keep-alive connections.
#[derive(Debug)]
pub struct ReqwestRpcTransport {
    rpc_client: HttpClient,
    upload_client: HttpClient,
    connect_timeout: Duration,
}

impl ReqwestRpcTransport {
    pub fn new(proxy: &str, timeout: Duration) -> Result<Self, RpcError> {
        let connect_timeout = timeout.min(Duration::from_secs(CONNECT_TIMEOUT_SECS));
        let dns_resolver = proxy
            .trim()
            .is_empty()
            .then(|| Arc::new(FastestIpResolver::for_google_photos()));
        let rpc_client = configure_base_client(proxy, 64, connect_timeout, dns_resolver.clone())?
            .timeout(timeout)
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(H2_KEEP_ALIVE_INTERVAL_SECS)))
            .http2_keep_alive_timeout(Duration::from_secs(H2_KEEP_ALIVE_TIMEOUT_SECS))
            .http2_keep_alive_while_idle(true)
            .build()
            .map_err(|e| RpcError::Other(format!("Failed to build reqwest client: {e}")))?;
        let upload_client = configure_base_client(
            proxy,
            UPLOAD_POOL_MAX_IDLE_PER_HOST,
            connect_timeout,
            dns_resolver,
        )?
        .http1_only()
        .tcp_keepalive_interval(Some(Duration::from_secs(TCP_KEEPALIVE_INTERVAL_SECS)))
        .tcp_keepalive_retries(Some(TCP_KEEPALIVE_RETRIES))
        .build()
        .map_err(|e| RpcError::Other(format!("Failed to build reqwest upload client: {e}")))?;
        Ok(Self {
            rpc_client,
            upload_client,
            connect_timeout,
        })
    }
}

impl ReqwestRpcTransport {
    fn send_request(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: reqwest::blocking::Body,
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        let mut hmap = HeaderMap::new();
        for (k, v) in headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| RpcError::Other(format!("Invalid HTTP header name {k:?}: {e}")))?;
            let val = HeaderValue::from_str(v).map_err(|e| {
                RpcError::Other(format!("Invalid HTTP header value for {k:?}: {e}"))
            })?;
            hmap.insert(name, val);
        }
        let req_method = match method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Put => reqwest::Method::PUT,
        };
        let client = if method == HttpMethod::Put {
            &self.upload_client
        } else {
            &self.rpc_client
        };
        let mut resp = client
            .request(req_method, url)
            .headers(hmap)
            .body(body)
            .timeout(timeout)
            .send()
            .map_err(|e| map_reqwest_error(&e, url, timeout, self.connect_timeout))?;

        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let resp_headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|val| (k.as_str().to_owned(), val.to_owned()))
            })
            .collect();
        let mut buf = Vec::new();
        resp.by_ref()
            .take((MAX_RPC_RESPONSE_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::TimedOut {
                    RpcError::Transport {
                        message: format!("RPC response body read timed out: {e}"),
                        is_timeout: true,
                        url: Some(url.to_owned()),
                    }
                } else {
                    RpcError::Other(format!("Failed to read RPC response body: {e}"))
                }
            })?;
        if buf.len() > MAX_RPC_RESPONSE_BYTES {
            return Err(RpcError::Other(format!(
                "RPC response exceeds {MAX_RPC_RESPONSE_BYTES}-byte cap"
            )));
        }
        Ok(HttpResponse {
            status,
            url: final_url,
            headers: resp_headers,
            body: buf,
        })
    }
}

impl RpcTransport for ReqwestRpcTransport {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        self.send_request(method, url, headers, body.to_vec().into(), timeout)
    }

    fn execute_shared(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Arc<[u8]>,
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        let len = body.len() as u64;
        let stream = reqwest::blocking::Body::sized(std::io::Cursor::new(body), len);
        self.send_request(method, url, headers, stream, timeout)
    }
}

impl RpcApi {
    pub(super) fn send_with_retry(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        allow_retry: bool,
    ) -> Result<HttpResponse, RpcError> {
        self.send_with_retry_timeout(method, url, headers, body, allow_retry, self.timeout)
    }

    fn send_with_retry_timeout(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        allow_retry: bool,
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        // Never retry CREATE_ALBUM_URL, PUT (Scotty upload), or commits: a response timeout can
        // follow a server-side commit, so replaying it would create duplicate library items.
        let max_retries = if !allow_retry
            || method == HttpMethod::Put
            || url == self.endpoints.create_album_url
            || url == self.endpoints.commit_upload_url
        {
            0
        } else {
            self.retries
        };

        let mut attempt = 0usize;
        loop {
            let res = self.transport.execute(method, url, headers, body, timeout);
            match res {
                Ok(resp) => {
                    if attempt < max_retries && RETRY_STATUSES.contains(&resp.status) {
                        attempt += 1;
                        let delay = retry_sleep_duration(
                            attempt,
                            resp.header("retry-after"),
                            self.retry_after_max,
                        );
                        if !delay.is_zero() {
                            std::thread::sleep(delay);
                        }
                        continue;
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    if attempt < max_retries && !matches!(err, RpcError::Aborted(_)) {
                        attempt += 1;
                        let delay = retry_sleep_duration(attempt, None, self.retry_after_max);
                        if !delay.is_zero() {
                            std::thread::sleep(delay);
                        }
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    fn post_rpc_with_token(
        &self,
        url: &str,
        content_type: &str,
        body: &[u8],
        ext_headers: bool,
        allow_retry: bool,
        token: &str,
    ) -> Result<HttpResponse, RpcError> {
        let bearer = format!("Bearer {token}");
        let all_headers = [
            ("Accept-Encoding", "gzip"),
            ("Accept-Language", self.language.as_str()),
            ("User-Agent", self.user_agent.as_str()),
            (AUTHORIZATION.as_str(), bearer.as_str()),
            (CONTENT_TYPE.as_str(), content_type),
            EXT_HEADER_1,
            EXT_HEADER_2,
        ];
        let headers = if ext_headers {
            &all_headers[..]
        } else {
            &all_headers[..5]
        };
        self.send_with_retry(HttpMethod::Post, url, headers, body, allow_retry)
    }

    pub(super) fn send_with_fresh_token(
        &self,
        mut send: impl FnMut(&str) -> Result<HttpResponse, RpcError>,
    ) -> Result<HttpResponse, RpcError> {
        let token = self.bearer_token()?;
        let resp = send(&token)?;
        if resp.status == 401 {
            self.invalidate_bearer_token(&token);
            let refreshed = self.bearer_token()?;
            send(&refreshed)
        } else {
            Ok(resp)
        }
    }

    // Inspect the final response only, after any permitted bearer refresh.
    pub(super) fn check_authenticated_response(&self, resp: &HttpResponse) -> Result<(), RpcError> {
        let result = resp.raise_for_status();
        if result.is_ok() || result.as_ref().is_err_and(is_auth_failure) {
            CredentialKey::GpAuthData
                .login_id(&self.auth_data)
                .set_rejected(result.is_err());
        }
        result
    }

    pub(super) fn post_rpc(
        &self,
        url: &str,
        content_type: &str,
        body: &[u8],
        ext_headers: bool,
        allow_retry: bool,
    ) -> Result<HttpResponse, RpcError> {
        let resp = self.send_with_fresh_token(|token| {
            self.post_rpc_with_token(url, content_type, body, ext_headers, allow_retry, token)
        })?;
        self.check_authenticated_response(&resp)?;
        Ok(resp)
    }

    pub(super) fn post_proto(
        &self,
        url: &str,
        serialized: &[u8],
        ext_headers: bool,
    ) -> Result<HttpResponse, RpcError> {
        self.post_rpc(url, PROTO_CONTENT_TYPE, serialized, ext_headers, true)
    }

    /// Post a commit protobuf with no transport retry and no fresh-token 401 replay: a rejected
    /// reply may follow a server-side commit, so replaying the same tickets would duplicate items.
    pub(super) fn post_proto_commit(
        &self,
        url: &str,
        serialized: &[u8],
    ) -> Result<HttpResponse, RpcError> {
        let token = self.bearer_token()?;
        let resp =
            self.post_rpc_with_token(url, PROTO_CONTENT_TYPE, serialized, true, false, &token)?;
        self.check_authenticated_response(&resp)?;
        Ok(resp)
    }

    pub(super) fn post_jspb_with_retry(
        &self,
        url: &str,
        args: &serde_json::Value,
        allow_retry: bool,
    ) -> Result<serde_json::Value, RpcError> {
        let body = serde_json::to_vec(args)
            .map_err(|err| RpcError::Other(format!("Failed to serialize JSPB request: {err}")))?;
        let resp = self.post_rpc(url, JSPB_CONTENT_TYPE, &body, true, allow_retry)?;
        serde_json::from_slice(&resp.body)
            .map_err(|err| RpcError::WireDecode(format!("Failed to parse JSPB response: {err}")))
    }

    /// Background observation: attempt auth exchange and RPC once each; never refresh/replay a
    /// rejected token. Preserve the provider's full cooldown rather than capping a retry sleep.
    pub(super) fn post_jspb_once(
        &self,
        url: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        let body = serde_json::to_vec(args)
            .map_err(|err| RpcError::Other(format!("Failed to serialize JSPB request: {err}")))?;
        let token = self.bearer_token_with_retry(false)?;
        let resp = self.post_rpc_with_token(url, JSPB_CONTENT_TYPE, &body, true, false, &token)?;
        resp.raise_for_status_with_retry_limit(f64::MAX)?;
        serde_json::from_slice(&resp.body)
            .map_err(|err| RpcError::WireDecode(format!("Failed to parse JSPB response: {err}")))
    }

    pub(super) fn post_jspb(
        &self,
        url: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb_with_retry(url, args, true)
    }
}

fn retry_sleep_duration(
    attempt: usize,
    retry_after_header: Option<&str>,
    retry_after_max: f64,
) -> Duration {
    if let Some(raw) = retry_after_header
        && let Some(ra) = parse_retry_after(raw, retry_after_max)
    {
        return Duration::from_secs_f64(ra);
    }
    // Exponential backoff matching urllib3 Retry(backoff_factor=0.5, backoff_max=8.0)
    let exp = i32::try_from(attempt.saturating_sub(1)).unwrap_or(i32::MAX);
    let base = (0.5 * 2.0_f64.powi(exp)).min(8.0);
    Duration::from_secs_f64(base)
}
