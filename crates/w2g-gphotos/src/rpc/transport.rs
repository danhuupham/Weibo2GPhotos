//! Google Photos RPC HTTP transport, bearer token exchange, and low-level RPC calls.
//!
//! Key items: `RpcTransport`, `ReqwestRpcTransport`, `RpcApi`, `HttpResponse`.

mod auth_cache;
mod endpoints;
mod http;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use url::form_urlencoded;

use crate::error::RpcError;
use crate::rpc::protocol::{
    DEFAULT_ANDROID_API_VERSION, DEFAULT_CLIENT_VERSION_CODE, DEFAULT_DEVICE_MAKE,
    DEFAULT_DEVICE_MODEL,
};
use auth_cache::AuthCache;

pub use crate::auth::REQUIRED_AUTH_KEYS;
pub use crate::rpc::gate::{
    BackgroundGuard, PRIORITY_DRAIN_WAIT_SECS, PRIORITY_MUTATION_WAIT_SECS, PriorityGate,
    PriorityGuard, UploadConcurrencyGate, UploadPermit, UploadRetryGuard,
};
pub use auth_cache::{TOKEN_EXPIRY_BUFFER, UNKNOWN_TOKEN_TTL_SECS};
pub use endpoints::{
    ADD_MEDIA_TO_ALBUM_URL, AUTH_TOKEN_URL, ApiEndpoints, COMMIT_UPLOAD_URL, CREATE_ALBUM_URL,
    FIND_REMOTE_MEDIA_URL, GET_LIBRARY_STATE_URL, MOVE_TO_TRASH_URL, PHOTOS_FE_GET_COLLECTION_URL,
    PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL, PHOTOS_FE_GET_USER_ITEMS_URL,
    PHOTOS_FE_GET_USER_TRASH_URL, PHOTOS_FE_REMOVE_COLLECTIONS_URL, PHOTOS_FE_REMOVE_ITEMS_URL,
    PHOTOS_FE_REORDER_COLLECTION_URL, PHOTOS_FE_SEARCH_ITEMS_URL, PHOTOS_FE_SEARCH_USER_ITEMS_URL,
    PHOTOS_FE_SET_COLLECTION_COVER_URL, RENAME_ALBUM_URL, SCOTTY_UPLOAD_URL, SET_ARCHIVED_URL,
    SET_CAPTION_URL, SET_FAVORITE_URL,
};
pub use http::{
    CONNECT_TIMEOUT_SECS, H2_KEEP_ALIVE_INTERVAL_SECS, H2_KEEP_ALIVE_TIMEOUT_SECS,
    MAX_RPC_RESPONSE_BYTES, POOL_IDLE_TIMEOUT_SECS, ReqwestRpcTransport,
    TCP_KEEPALIVE_INTERVAL_SECS, TCP_KEEPALIVE_RETRIES, TCP_KEEPALIVE_SECS,
    UPLOAD_POOL_MAX_IDLE_PER_HOST, UPLOAD_TIMEOUT_BASE_SECS, UPLOAD_TIMEOUT_MAX_SECS,
    UPLOAD_TIMEOUT_MIN_SECS, UPLOAD_TIMEOUT_SECS_PER_MIB, upload_timeout_for_bytes,
};
pub use w2g_core::net::{
    FASTEST_IP_CACHE_TTL, FASTEST_IP_PROBE_TIMEOUT, FastestIpResolver, PROBED_GOOGLE_HOSTS,
};

pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const RETRIES: usize = 2;
pub const RETRY_AFTER_MAX_SECS: f64 = 2.0;

/// HTTP response returned by [`RpcTransport`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// HTTP method for [`RpcTransport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
}

enum UploadPayload<'a> {
    Borrowed(&'a [u8]),
    Shared(Arc<[u8]>),
}

/// Abstraction over the pooled HTTP client for offline unit testing and live requests.
pub trait RpcTransport: Send + Sync {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError>;

    /// Execute a request whose body is already reference-counted, avoiding a payload copy.
    fn execute_shared(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Arc<[u8]>,
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        self.execute(method, url, headers, &body, timeout)
    }
}

/// First-party Google Photos RPC transport client.
pub struct RpcApi {
    pub auth_data: String,
    pub proxy: String,
    pub language: String,
    pub timeout: Duration,
    pub android_api_version: i64,
    pub model: String,
    pub make: String,
    pub client_version_code: i64,
    pub user_agent: String,
    pub endpoints: ApiEndpoints,
    transport: Arc<dyn RpcTransport>,
    auth_cache: Mutex<AuthCache>,
    gate: PriorityGate,
    retries: usize,
    retry_after_max: f64,
}

impl std::fmt::Debug for RpcApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcApi")
            .field("auth_data", &"<redacted>")
            .field("language", &self.language)
            .field("timeout", &self.timeout)
            .field("model", &self.model)
            .field("make", &self.make)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

impl RpcApi {
    pub fn new(
        auth_data: &str,
        proxy: &str,
        language: &str,
        timeout_secs: u64,
    ) -> Result<Self, RpcError> {
        let timeout = Duration::from_secs(timeout_secs);
        let transport = Arc::new(ReqwestRpcTransport::new(proxy, timeout)?);
        Ok(Self::with_transport(
            auth_data,
            proxy,
            language,
            timeout_secs,
            transport,
            ApiEndpoints::default(),
        ))
    }

    pub fn with_transport(
        auth_data: &str,
        proxy: &str,
        language: &str,
        timeout_secs: u64,
        transport: Arc<dyn RpcTransport>,
        endpoints: ApiEndpoints,
    ) -> Self {
        let client_version_code = DEFAULT_CLIENT_VERSION_CODE;
        let user_agent = format!(
            "com.google.android.apps.photos/{client_version_code} (Linux; U; Android 9; en_US; Pixel XL; Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)"
        );
        let lang = if language.is_empty() {
            "en_US".to_owned()
        } else {
            language.to_owned()
        };
        Self {
            auth_data: auth_data.trim().to_owned(),
            proxy: proxy.to_owned(),
            language: lang,
            timeout: Duration::from_secs(timeout_secs),
            android_api_version: DEFAULT_ANDROID_API_VERSION,
            model: DEFAULT_DEVICE_MODEL.to_owned(),
            make: DEFAULT_DEVICE_MAKE.to_owned(),
            client_version_code,
            user_agent,
            endpoints,
            transport,
            auth_cache: Mutex::new(AuthCache::default()),
            gate: PriorityGate::default(),
            retries: RETRIES,
            retry_after_max: RETRY_AFTER_MAX_SECS,
        }
    }

    /// Enter the priority mutation gate, draining active background metadata calls up to 4s.
    pub fn priority_mutation(&self) -> PriorityGuard<'_> {
        self.gate.enter_priority()
    }
}

/// Extract the `lang` parameter from a `GP_AUTH_DATA` query string.
#[must_use]
pub fn parse_language(auth_data: &str) -> String {
    form_urlencoded::parse(auth_data.as_bytes())
        .find(|(k, _)| k == "lang")
        .map_or_default(|(_, v)| v.into_owned())
}

#[cfg(test)]
mod tests {
    use super::http::same_origin_redirect;

    #[test]
    fn same_origin_redirect_only_within_host_and_scheme() {
        let original = url::Url::parse("https://android.googleapis.com/auth").unwrap();
        let same = url::Url::parse("https://android.googleapis.com/auth2").unwrap();
        let other_host = url::Url::parse("https://evil.example/auth").unwrap();
        let downgrade = url::Url::parse("http://android.googleapis.com/auth").unwrap();
        let subdomain = url::Url::parse("https://x.android.googleapis.com/auth").unwrap();
        assert!(same_origin_redirect(&original, &same));
        assert!(!same_origin_redirect(&original, &other_host));
        assert!(!same_origin_redirect(&original, &downgrade));
        assert!(!same_origin_redirect(&original, &subdomain));
    }
}
