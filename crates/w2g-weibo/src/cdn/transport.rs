//! Reqwest-backed Sina CDN transport and streamed HTTP response.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION, RETRY_AFTER};
use reqwest::redirect::Policy;
use tokio::runtime::Runtime;
use w2g_core::net::dns::FastestIpResolver;
use w2g_core::net::sina_cdn::sina_redirect_policy;
use w2g_core::pacing::RETRY_LIVE_CLIP_PACED;
use w2g_core::shutdown::StopEvent;

use super::fetch::{
    GIF_MAGIC_LEN, fetch_image_bytes_inner, fetch_live_video_inner,
    fetch_preview_bytes_checked_inner, fetch_preview_bytes_inner, fetch_thumbnail_bytes_inner,
    initial_capped_capacity, is_gif_content_type, starts_with_gif_magic,
};
use super::{
    HttpResponseStream, LIVE_CLIP_MAX_BYTES, MediaFetchError, MediaTransport, PreviewFetch,
};
use crate::live_clip_gate::LiveClipGate;
use crate::shard_selector::SinaShardSelector;

const CDN_CONNECT_TIMEOUT_SECS: u64 = 5;
const CDN_READ_TIMEOUT_SECS: u64 = 10;
const CDN_POOL_IDLE_TIMEOUT_SECS: u64 = 180;
const CDN_H2_KEEP_ALIVE_INTERVAL_SECS: u64 = 15;
const CDN_H2_KEEP_ALIVE_TIMEOUT_SECS: u64 = 5;
const CDN_H2_STREAM_WINDOW_BYTES: u32 = 4 * 1024 * 1024;
const CDN_H2_CONN_WINDOW_BYTES: u32 = 16 * 1024 * 1024;
const CDN_H2_MAX_FRAME_SIZE_BYTES: u32 = 65_536;
const CDN_TCP_KEEPALIVE_SECS: u64 = 30;
const CDN_IO_RUNTIME_THREADS: usize = 2;

fn build_cdn_client(
    follow_redirects: bool,
    dns_resolver: Arc<FastestIpResolver>,
) -> Result<Client, MediaFetchError> {
    let mut builder = Client::builder()
        .dns_resolver(dns_resolver)
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(CDN_POOL_IDLE_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(CDN_CONNECT_TIMEOUT_SECS))
        .read_timeout(Duration::from_secs(CDN_READ_TIMEOUT_SECS))
        .http2_initial_stream_window_size(CDN_H2_STREAM_WINDOW_BYTES)
        .http2_initial_connection_window_size(CDN_H2_CONN_WINDOW_BYTES)
        .http2_max_frame_size(CDN_H2_MAX_FRAME_SIZE_BYTES)
        .http2_keep_alive_interval(Some(Duration::from_secs(CDN_H2_KEEP_ALIVE_INTERVAL_SECS)))
        .http2_keep_alive_timeout(Duration::from_secs(CDN_H2_KEEP_ALIVE_TIMEOUT_SECS))
        .http2_keep_alive_while_idle(true)
        .tcp_keepalive(Some(Duration::from_secs(CDN_TCP_KEEPALIVE_SECS)))
        .tcp_nodelay(true)
        .no_gzip();
    if follow_redirects {
        builder = builder.redirect(sina_redirect_policy());
    } else {
        builder = builder.redirect(Policy::none());
    }
    builder.build().map_err(|err| MediaFetchError::Network {
        message: err.to_string(),
        status_code: None,
        retry_after_secs: None,
        source: Some(Arc::new(err)),
    })
}

/// Real async `reqwest::Client` transport backed by one shared Tokio I/O runtime for Sina CDN
/// images, thumbnails, and Live Photo clips.
#[derive(Debug)]
pub struct ReqwestTransport {
    client: Client,
    no_redirect_client: Client,
    shard_selector: SinaShardSelector,
    live_gate: Arc<LiveClipGate>,
    runtime: Arc<Runtime>,
}

impl ReqwestTransport {
    /// Construct a transport with a shared HTTP/2 connection pool, smart shard selector,
    /// and shared [`LiveClipGate`].
    ///
    /// # Errors
    /// Returns [`MediaFetchError::Network`] if initializing the Tokio runtime or TLS/HTTP clients fails.
    pub fn new() -> Result<Self, MediaFetchError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(CDN_IO_RUNTIME_THREADS)
            .thread_name("w2g-cdn-io")
            .enable_all()
            .build()
            .map_err(|err| MediaFetchError::Network {
                message: err.to_string(),
                status_code: None,
                retry_after_secs: None,
                source: Some(Arc::new(err)),
            })?;
        let dns_resolver = Arc::new(FastestIpResolver::for_weibo());
        let (client, no_redirect_client) = {
            let _enter = runtime.enter();
            (
                build_cdn_client(true, Arc::clone(&dns_resolver))?,
                build_cdn_client(false, dns_resolver)?,
            )
        };
        Ok(Self {
            client,
            no_redirect_client,
            shard_selector: SinaShardSelector::new(),
            live_gate: Arc::new(LiveClipGate::new()),
            runtime: Arc::new(runtime),
        })
    }

    fn send_with_client(
        &self,
        client: &Client,
        url: &str,
        referer: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<ReqwestStreamResponse, MediaFetchError> {
        let resp = self
            .runtime
            .block_on(async {
                client
                    .get(url)
                    .header("Referer", referer)
                    .header("User-Agent", user_agent)
                    .timeout(timeout)
                    .send()
                    .await
            })
            .map_err(|e| MediaFetchError::Network {
                message: e.to_string(),
                status_code: e.status().map(|s| s.as_u16()),
                retry_after_secs: None,
                source: Some(Arc::new(e)),
            })?;
        let status = resp.status().as_u16();
        let content_length = resp.content_length().or_else(|| {
            resp.headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
        });
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok(ReqwestStreamResponse {
            resp,
            status,
            content_length,
            retry_after,
            content_type,
            location,
            pending: Vec::new(),
            pending_offset: 0,
            runtime: Arc::clone(&self.runtime),
        })
    }

    /// Fetch an original `/large` image using smart shard health routing across `wx1..wx4`.
    ///
    /// # Errors
    /// Returns [`MediaFetchError`] on disallowed host, exhausted retries, or shutdown abort.
    pub fn fetch_image_bytes_routed(
        &self,
        url: &str,
        max_bytes: usize,
        stop_event: Option<&StopEvent>,
    ) -> Result<Option<Vec<u8>>, MediaFetchError> {
        fetch_image_bytes_inner(
            self,
            url,
            max_bytes,
            Some(&self.shard_selector),
            stop_event,
            None,
        )
    }

    /// Fetch a preview (`mw1024`) image using smart shard health routing across `wx1..wx4`.
    #[must_use]
    pub fn fetch_preview_bytes_routed(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Option<Vec<u8>> {
        fetch_preview_bytes_inner(self, url, Some(&self.shard_selector), stop_event, None)
    }

    /// Fetch a preview (`mw1024`) image with optional early abort on GIF payloads.
    #[must_use]
    pub fn fetch_preview_bytes_routed_checked(
        &self,
        url: &str,
        reject_gif: bool,
        stop_event: Option<&StopEvent>,
    ) -> PreviewFetch {
        fetch_preview_bytes_checked_inner(
            self,
            url,
            reject_gif,
            Some(&self.shard_selector),
            stop_event,
            None,
        )
    }

    /// Fetch a companion Live Photo clip through the shared [`LiveClipGate`] with paced retries.
    ///
    /// # Errors
    /// Returns [`MediaFetchError`] on disallowed host, gone/oversized clip, network exhaustion,
    /// or shutdown abort.
    pub fn fetch_live_video_gated(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Vec<u8>, MediaFetchError> {
        fetch_live_video_inner(
            self,
            url,
            LIVE_CLIP_MAX_BYTES,
            RETRY_LIVE_CLIP_PACED,
            Some(&self.live_gate),
            stop_event,
            None,
        )
    }

    /// Fetch a small Sina CDN thumbnail (capped at [`THUMBNAIL_MAX_BYTES`](super::THUMBNAIL_MAX_BYTES)) with smart shard routing.
    ///
    /// # Errors
    /// Returns [`MediaFetchError`] on disallowed host, oversized payload, exhausted retries,
    /// or shutdown abort.
    pub fn fetch_thumbnail_bytes(
        &self,
        url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Vec<u8>, MediaFetchError> {
        fetch_thumbnail_bytes_inner(self, url, Some(&self.shard_selector), stop_event, None)
    }
}

/// Streamed HTTP response backed by async `reqwest::Response` on [`ReqwestTransport`]'s shared runtime.
#[derive(Debug)]
pub struct ReqwestStreamResponse {
    resp: reqwest::Response,
    status: u16,
    content_length: Option<u64>,
    retry_after: Option<String>,
    content_type: Option<String>,
    location: Option<String>,
    pending: Vec<u8>,
    pending_offset: usize,
    runtime: Arc<Runtime>,
}

impl HttpResponseStream for ReqwestStreamResponse {
    fn status_code(&self) -> u16 {
        self.status
    }

    fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    fn retry_after(&self) -> Option<&str> {
        self.retry_after.as_deref()
    }

    fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending_offset < self.pending.len() {
            let remaining = &self.pending[self.pending_offset..];
            let n = buf.len().min(remaining.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pending_offset += n;
            if self.pending_offset >= self.pending.len() {
                self.pending.clear();
                self.pending_offset = 0;
            }
            return Ok(n);
        }
        let next = self
            .runtime
            .block_on(async { self.resp.chunk().await })
            .map_err(io::Error::other)?;
        let Some(chunk) = next else {
            return Ok(0);
        };
        let n = buf.len().min(chunk.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            self.pending.clear();
            self.pending.extend_from_slice(&chunk[n..]);
            self.pending_offset = 0;
        }
        Ok(n)
    }

    fn read_all_capped(
        &mut self,
        max_bytes: usize,
        reject_gif: bool,
        stop_event: Option<&StopEvent>,
    ) -> Result<Vec<u8>, MediaFetchError> {
        if reject_gif && is_gif_content_type(self.content_type.as_deref()) {
            return Err(MediaFetchError::GifPayload(
                "CDN response Content-Type is image/gif".to_owned(),
            ));
        }
        let initial_cap = initial_capped_capacity(self.content_length, max_bytes)?;
        let mut buf = Vec::with_capacity(initial_cap);
        if self.pending_offset < self.pending.len() {
            buf.extend_from_slice(&self.pending[self.pending_offset..]);
            self.pending.clear();
            self.pending_offset = 0;
            if buf.len() > max_bytes {
                return Err(MediaFetchError::ResponseTooLarge(format!(
                    "CDN response exceeds {max_bytes}-byte cap"
                )));
            }
        }
        let mut gif_magic_checked = false;
        if reject_gif && buf.len() >= GIF_MAGIC_LEN {
            gif_magic_checked = true;
            if starts_with_gif_magic(&buf) {
                return Err(MediaFetchError::GifPayload(
                    "CDN response body starts with GIF header".to_owned(),
                ));
            }
        }
        let runtime = Arc::clone(&self.runtime);
        let resp = &mut self.resp;
        runtime.block_on(async {
            loop {
                if stop_event.is_some_and(StopEvent::is_set) {
                    return Err(MediaFetchError::Aborted);
                }
                let Some(chunk) = resp.chunk().await.map_err(|err| MediaFetchError::Network {
                    message: err.to_string(),
                    status_code: None,
                    retry_after_secs: None,
                    source: Some(Arc::new(err)),
                })?
                else {
                    break;
                };
                buf.extend_from_slice(&chunk);
                if buf.len() > max_bytes {
                    return Err(MediaFetchError::ResponseTooLarge(format!(
                        "CDN response exceeds {max_bytes}-byte cap"
                    )));
                }
                if reject_gif && !gif_magic_checked && buf.len() >= GIF_MAGIC_LEN {
                    gif_magic_checked = true;
                    if starts_with_gif_magic(&buf) {
                        return Err(MediaFetchError::GifPayload(
                            "CDN response body starts with GIF header".to_owned(),
                        ));
                    }
                }
            }
            Ok(buf)
        })
    }
}

impl MediaTransport for ReqwestTransport {
    type Response = ReqwestStreamResponse;

    fn get_stream(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError> {
        self.send_with_client(&self.client, url, referer, user_agent, timeout)
    }

    fn get_stream_no_redirect(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError> {
        self.send_with_client(&self.no_redirect_client, url, referer, user_agent, timeout)
    }
}
