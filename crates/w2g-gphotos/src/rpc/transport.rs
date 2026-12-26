//! Google Photos RPC HTTP transport, bearer token exchange, and low-level RPC calls.
//!
//! Key items: `RpcTransport`, `ReqwestRpcTransport`, `RpcApi`, `HttpResponse`.

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::blocking::Client as HttpClient;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use url::form_urlencoded;
use w2g_core::constants::GOOGLE_AUTH_STATUSES;
use w2g_core::credentials::CredentialKey;
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, parse_retry_after};

use crate::error::{RpcError, has_definitive_auth_marker, is_auth_failure, redact_error_urls};
pub use crate::rpc::gate::{
    BackgroundGuard, PRIORITY_DRAIN_WAIT_SECS, PRIORITY_MUTATION_WAIT_SECS, PriorityGate,
    PriorityGuard, UploadConcurrencyGate, UploadPermit, UploadRetryGuard,
};
use crate::rpc::protocol::{
    CommitItem, DEFAULT_ANDROID_API_VERSION, DEFAULT_CLIENT_VERSION_CODE, DEFAULT_DEVICE_MAKE,
    DEFAULT_DEVICE_MODEL, DocumentCluster, LibraryPage, ScottyTicket, UploadQuality,
    current_unix_secs, decode_batch_commit_upload_response, decode_commit_upload_response,
    decode_create_album_response, decode_find_remote_media_response, decode_library_clusters,
    decode_library_page, decode_scotty_upload_response, encode_add_media_to_album_request,
    encode_batch_commit_upload_request, encode_create_album_request,
    encode_find_remote_media_request, encode_library_clusters_request, encode_library_page_request,
    encode_library_state_request, encode_move_to_trash_request, encode_rename_album_request,
    encode_restore_from_trash_request, encode_set_archived_request, encode_set_caption_request,
    encode_set_favorite_request, encode_set_favorites_request,
};
pub use w2g_core::net::{
    FASTEST_IP_CACHE_TTL, FASTEST_IP_PROBE_TIMEOUT, FastestIpResolver, PROBED_GOOGLE_HOSTS,
};

pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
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
pub const RETRIES: usize = 2;
pub const RETRY_AFTER_MAX_SECS: f64 = 2.0;
pub const TOKEN_EXPIRY_BUFFER: i64 = 60;
/// Bounded TTL applied only when the auth response carries no expiry field.
pub const UNKNOWN_TOKEN_TTL_SECS: i64 = 120;
/// Hard cap on one RPC response body (decompression happens before this read).
pub const MAX_RPC_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

pub const AUTH_TOKEN_URL: &str = "https://android.googleapis.com/auth";
pub const SCOTTY_UPLOAD_URL: &str =
    "https://photos.googleapis.com/data/upload/uploadmedia/interactive";
pub const COMMIT_UPLOAD_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16538846908252377752";
pub const SET_CAPTION_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/1552790390512470739";
pub const CREATE_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/8386163679468898444";
pub const RENAME_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16466587394238175348";
pub const FIND_REMOTE_MEDIA_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5084965799730810217";
pub const MOVE_TO_TRASH_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/17490284929287180316";
pub const ADD_MEDIA_TO_ALBUM_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/484917746253879292";
pub const GET_LIBRARY_STATE_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/18047484249733410717";
pub const SET_FAVORITE_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/5144645502632292153";
pub const SET_ARCHIVED_URL: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/6715446385130606868";
pub const PHOTOS_FE_SEARCH_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSearchItems";
pub const PHOTOS_FE_SEARCH_USER_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSearchUserItems";
pub const PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetSearchAutoComplete";
pub const PHOTOS_FE_GET_USER_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetUserItems";
pub const PHOTOS_FE_GET_USER_TRASH_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetUserTrash";
pub const PHOTOS_FE_GET_COLLECTION_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosGetCollection";
pub const PHOTOS_FE_SET_COLLECTION_COVER_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSetCollectionCover";
pub const PHOTOS_FE_REORDER_COLLECTION_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosReorderCollection";
pub const PHOTOS_FE_REMOVE_COLLECTIONS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosRemoveCollections";
pub const PHOTOS_FE_REMOVE_ITEMS_URL: &str = "https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosRemoveItems";

pub use crate::auth::REQUIRED_AUTH_KEYS;
use crate::auth::{missing_auth_keys, parse_auth_data_map};

const EXT_HEADER_1: (&str, &str) = ("x-goog-ext-173412678-bin", "CgcIAhClARgC");
const EXT_HEADER_2: (&str, &str) = ("x-goog-ext-174067345-bin", "CgIIAg==");
const PROTO_CONTENT_TYPE: &str = "application/x-protobuf";
const JSPB_CONTENT_TYPE: &str = "application/json+protobuf; charset=UTF-8";
const RETRY_STATUSES: [u16; 6] = [409, 429, 500, 502, 503, 504];

/// HTTP response returned by [`RpcTransport`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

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
        if (200..300).contains(&self.status) {
            return Ok(());
        }
        let body = self.text_lossy();
        let retry_after = self
            .header("retry-after")
            .and_then(|raw| parse_retry_after(raw, MAX_RETRY_AFTER_SECONDS));
        Err(RpcError::HttpStatus {
            status: self.status,
            url: self.url.clone(),
            body,
            retry_after,
        })
    }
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
fn same_origin_redirect(original: &url::Url, next: &url::Url) -> bool {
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

/// Configurable endpoint URLs (defaults to production Google Photos endpoints).
#[derive(Debug, Clone)]
pub struct ApiEndpoints {
    pub auth_token_url: String,
    pub scotty_upload_url: String,
    pub commit_upload_url: String,
    pub set_caption_url: String,
    pub create_album_url: String,
    pub rename_album_url: String,
    pub find_remote_media_url: String,
    pub move_to_trash_url: String,
    pub add_media_to_album_url: String,
    pub get_library_state_url: String,
    pub set_favorite_url: String,
    pub set_archived_url: String,
    pub search_items_url: String,
    pub get_user_items_url: String,
    pub get_user_trash_url: String,
    pub get_collection_url: String,
    pub set_collection_cover_url: String,
    pub reorder_collection_url: String,
    pub remove_collections_url: String,
    pub remove_items_url: String,
}

impl Default for ApiEndpoints {
    fn default() -> Self {
        Self {
            auth_token_url: AUTH_TOKEN_URL.to_owned(),
            scotty_upload_url: SCOTTY_UPLOAD_URL.to_owned(),
            commit_upload_url: COMMIT_UPLOAD_URL.to_owned(),
            set_caption_url: SET_CAPTION_URL.to_owned(),
            create_album_url: CREATE_ALBUM_URL.to_owned(),
            rename_album_url: RENAME_ALBUM_URL.to_owned(),
            find_remote_media_url: FIND_REMOTE_MEDIA_URL.to_owned(),
            move_to_trash_url: MOVE_TO_TRASH_URL.to_owned(),
            add_media_to_album_url: ADD_MEDIA_TO_ALBUM_URL.to_owned(),
            get_library_state_url: GET_LIBRARY_STATE_URL.to_owned(),
            set_favorite_url: SET_FAVORITE_URL.to_owned(),
            set_archived_url: SET_ARCHIVED_URL.to_owned(),
            search_items_url: PHOTOS_FE_SEARCH_ITEMS_URL.to_owned(),
            get_user_items_url: PHOTOS_FE_GET_USER_ITEMS_URL.to_owned(),
            get_user_trash_url: PHOTOS_FE_GET_USER_TRASH_URL.to_owned(),
            get_collection_url: PHOTOS_FE_GET_COLLECTION_URL.to_owned(),
            set_collection_cover_url: PHOTOS_FE_SET_COLLECTION_COVER_URL.to_owned(),
            reorder_collection_url: PHOTOS_FE_REORDER_COLLECTION_URL.to_owned(),
            remove_collections_url: PHOTOS_FE_REMOVE_COLLECTIONS_URL.to_owned(),
            remove_items_url: PHOTOS_FE_REMOVE_ITEMS_URL.to_owned(),
        }
    }
}

#[derive(Debug, Default)]
struct AuthCache {
    expiry: i64,
    token: String,
    auth_error: Option<RpcError>,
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

    /// Prime cached bearer token (primarily for offline tests).
    pub fn prime_bearer_token(&self, token: &str, expiry_unix: i64) {
        let mut cache = w2g_core::lock_mutex(&self.auth_cache);
        token.clone_into(&mut cache.token);
        cache.expiry = expiry_unix;
        cache.auth_error = None;
    }

    /// Enter the priority mutation gate, draining active background metadata calls up to 4s.
    pub fn priority_mutation(&self) -> PriorityGuard<'_> {
        self.gate.enter_priority()
    }

    /// Validate `GP_AUTH_DATA` and exchange it for a bearer token at `android.googleapis.com/auth`.
    pub fn fetch_auth_token(&self) -> Result<HashMap<String, String>, RpcError> {
        let auth_map = parse_auth_data_map(&self.auth_data);
        let missing = missing_auth_keys(&auth_map);
        if !missing.is_empty() {
            return Err(RpcError::InvalidAuthData(format!(
                "GP_AUTH_DATA is missing required key(s): {}.",
                missing.join(", ")
            )));
        }

        let android_id = &auth_map["androidId"];
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        serializer.append_pair("androidId", android_id);
        serializer.append_pair("app", "com.google.android.apps.photos");
        serializer.append_pair("client_sig", &auth_map["client_sig"]);
        serializer.append_pair("callerPkg", "com.google.android.apps.photos");
        serializer.append_pair("callerSig", &auth_map["callerSig"]);
        serializer.append_pair("device_country", &auth_map["device_country"]);
        serializer.append_pair("Email", &auth_map["Email"]);
        serializer.append_pair(
            "google_play_services_version",
            &auth_map["google_play_services_version"],
        );
        serializer.append_pair("lang", &auth_map["lang"]);
        serializer.append_pair("oauth2_foreground", &auth_map["oauth2_foreground"]);
        serializer.append_pair("sdk_version", &auth_map["sdk_version"]);
        serializer.append_pair("service", &auth_map["service"]);
        serializer.append_pair("Token", &auth_map["Token"]);
        let form_body = serializer.finish();

        let headers = [
            ("Accept-Encoding", "gzip"),
            ("app", "com.google.android.apps.photos"),
            ("Connection", "Keep-Alive"),
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("device", android_id.as_str()),
            (
                "User-Agent",
                "GoogleAuth/1.4 (Pixel XL PQ2A.190205.001); gzip",
            ),
        ];

        let resp = self.send_with_retry(
            HttpMethod::Post,
            &self.endpoints.auth_token_url,
            &headers,
            form_body.as_bytes(),
            true,
        )?;
        if let Err(err) = resp.raise_for_status() {
            if GOOGLE_AUTH_STATUSES.contains(&resp.status) {
                // 401 always means rejected credentials; 400/403 are definitive
                // only with a credential-refusal marker in the body. A bare
                // transient status stays an uncached HttpStatus error.
                let definitive =
                    resp.status == 401 || has_definitive_auth_marker(&resp.text_lossy());
                if definitive {
                    return Err(RpcError::GoogleAuthExpired {
                        message: format!(
                            "Google auth token refresh failed with HTTP {}",
                            resp.status
                        ),
                        status_code: Some(resp.status),
                    });
                }
            }
            return Err(err);
        }

        let mut parsed = HashMap::new();
        for line in resp.text_lossy().lines() {
            if let Some((k, v)) = line.split_once('=') {
                parsed.insert(k.to_owned(), v.to_owned());
            }
        }
        Ok(parsed)
    }

    /// Return a valid bearer token, checking the cache under lock and
    /// fetching outside it when stale (concurrent callers may duplicate an
    /// exchange; the last store wins), requiring freshness within
    /// `TOKEN_EXPIRY_BUFFER = 60`s.
    pub fn bearer_token(&self) -> Result<String, RpcError> {
        let now_unix = current_unix_secs();
        let threshold = now_unix + TOKEN_EXPIRY_BUFFER;
        {
            let cache = w2g_core::lock_mutex(&self.auth_cache);
            if let Some(err) = &cache.auth_error {
                return Err(err.clone());
            }
            if cache.expiry > threshold && !cache.token.is_empty() {
                return Ok(cache.token.clone());
            }
        }

        let login = CredentialKey::GpAuthData.login_id(&self.auth_data);
        let auth_resp = match self.fetch_auth_token() {
            Ok(resp) => resp,
            Err(err @ RpcError::GoogleAuthExpired { .. }) => {
                login.set_rejected(true);
                w2g_core::lock_mutex(&self.auth_cache).auth_error = Some(err.clone());
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        let auth_val = auth_resp.get("Auth").cloned().unwrap_or_default();
        if auth_val.is_empty() {
            if let Some(err_str) = auth_resp.get("Error").filter(|s| !s.is_empty()) {
                if has_definitive_auth_marker(err_str) {
                    login.set_rejected(true);
                    let exc = RpcError::GoogleAuthExpired {
                        message: format!("Google auth response rejected credentials: {err_str}"),
                        status_code: None,
                    };
                    w2g_core::lock_mutex(&self.auth_cache).auth_error = Some(exc.clone());
                    return Err(exc);
                }
                return Err(RpcError::Other(format!(
                    "Google auth response error: {err_str}"
                )));
            }
            return Err(RpcError::Other(
                "Auth response does not contain bearer token".to_owned(),
            ));
        }
        login.set_rejected(false);
        let expiry = auth_resp
            .get("Expiry")
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| {
                auth_resp
                    .get("ExpiresInDurationSec")
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|secs| now_unix + secs)
            })
            .unwrap_or(now_unix + UNKNOWN_TOKEN_TTL_SECS);
        let mut cache = w2g_core::lock_mutex(&self.auth_cache);
        cache.token = auth_val;
        cache.expiry = expiry;
        cache.auth_error = None;
        Ok(cache.token.clone())
    }

    fn invalidate_bearer_token(&self, rejected_token: &str) {
        let mut cache = w2g_core::lock_mutex(&self.auth_cache);
        if cache.token == rejected_token {
            cache.token.clear();
            cache.expiry = 0;
        }
    }

    fn send_with_retry(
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

    fn send_with_fresh_token(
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
    fn check_authenticated_response(&self, resp: &HttpResponse) -> Result<(), RpcError> {
        let result = resp.raise_for_status();
        if result.is_ok() || result.as_ref().is_err_and(is_auth_failure) {
            CredentialKey::GpAuthData
                .login_id(&self.auth_data)
                .set_rejected(result.is_err());
        }
        result
    }

    fn post_rpc(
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

    fn post_proto(
        &self,
        url: &str,
        serialized: &[u8],
        ext_headers: bool,
    ) -> Result<HttpResponse, RpcError> {
        self.post_rpc(url, PROTO_CONTENT_TYPE, serialized, ext_headers, true)
    }

    /// Post a commit protobuf with no transport retry and no fresh-token 401 replay: a rejected
    /// reply may follow a server-side commit, so replaying the same tickets would duplicate items.
    fn post_proto_commit(&self, url: &str, serialized: &[u8]) -> Result<HttpResponse, RpcError> {
        let token = self.bearer_token()?;
        let resp =
            self.post_rpc_with_token(url, PROTO_CONTENT_TYPE, serialized, true, false, &token)?;
        self.check_authenticated_response(&resp)?;
        Ok(resp)
    }

    fn post_jspb_with_retry(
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

    fn post_jspb(
        &self,
        url: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb_with_retry(url, args, true)
    }

    /// Check the library for a remote media item matching `sha1_hash` (20 raw bytes).
    pub fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
        let payload = encode_find_remote_media_request(sha1_hash)?;
        let resp = self.post_proto(&self.endpoints.find_remote_media_url, &payload, false)?;
        decode_find_remote_media_response(&resp.body)
    }

    fn send_upload_file(
        &self,
        payload: UploadPayload<'_>,
        sha_hash_b64: &str,
        file_size: usize,
        token: &str,
    ) -> Result<HttpResponse, RpcError> {
        let bearer = format!("Bearer {token}");
        let goog_hash = format!("sha1={sha_hash_b64}");
        let content_length = file_size.to_string();
        let headers = [
            ("Accept-Encoding", "gzip"),
            ("Accept-Language", self.language.as_str()),
            ("User-Agent", self.user_agent.as_str()),
            (AUTHORIZATION.as_str(), bearer.as_str()),
            (CONTENT_TYPE.as_str(), "application/octet-stream"),
            ("X-Goog-Hash", goog_hash.as_str()),
            ("X-Goog-Upload-Command", "upload, finalize"),
            ("X-Goog-Upload-Protocol", "raw"),
            ("X-Upload-Content-Length", content_length.as_str()),
        ];

        let timeout = upload_timeout_for_bytes(file_size, self.timeout);
        // Never retry PUT (Scotty upload): a response timeout can follow a server-side write.
        let res = match payload {
            UploadPayload::Borrowed(data) => self.transport.execute(
                HttpMethod::Put,
                &self.endpoints.scotty_upload_url,
                &headers,
                data,
                timeout,
            ),
            UploadPayload::Shared(data) => self.transport.execute_shared(
                HttpMethod::Put,
                &self.endpoints.scotty_upload_url,
                &headers,
                data,
                timeout,
            ),
        };
        res.map_err(|mut err| {
            redact_error_urls(&mut err);
            err
        })
    }

    fn upload_file_payload<'a>(
        &self,
        make_payload: impl Fn() -> UploadPayload<'a>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        let resp = self.send_with_fresh_token(|token| {
            self.send_upload_file(make_payload(), sha_hash_b64, file_size, token)
        })?;
        if let Err(mut err) = self.check_authenticated_response(&resp) {
            redact_error_urls(&mut err);
            return Err(err);
        }
        decode_scotty_upload_response(&resp.body)
    }

    /// Upload media bytes to Scotty in one raw 1-RTT `PUT` request (0 retries).
    pub fn upload_file(
        &self,
        data: &[u8],
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_file_payload(|| UploadPayload::Borrowed(data), sha_hash_b64, file_size)
    }

    /// Upload a shared media buffer to Scotty without copying its bytes (0 retries).
    pub fn upload_file_shared(
        &self,
        data: &Arc<[u8]>,
        sha_hash_b64: &str,
        file_size: usize,
    ) -> Result<ScottyTicket, RpcError> {
        self.upload_file_payload(
            || UploadPayload::Shared(Arc::clone(data)),
            sha_hash_b64,
            file_size,
        )
    }

    /// Commit a single Scotty-uploaded item and return its resulting media key.
    pub fn commit_upload(
        &self,
        item: &CommitItem,
        quality: UploadQuality,
        make: Option<&str>,
        model: Option<&str>,
    ) -> Result<String, RpcError> {
        let payload = encode_batch_commit_upload_request(
            std::slice::from_ref(item),
            quality,
            model.unwrap_or(&self.model),
            make.unwrap_or(&self.make),
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto_commit(&self.endpoints.commit_upload_url, &payload)?
        };
        decode_commit_upload_response(&resp.body)
    }

    /// Commit a batch of Scotty-uploaded items in one RPC, preserving order.
    pub fn commit_uploads(
        &self,
        items: &[CommitItem],
        quality: UploadQuality,
        make: Option<&str>,
        model: Option<&str>,
    ) -> Result<Vec<Option<String>>, RpcError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let payload = encode_batch_commit_upload_request(
            items,
            quality,
            model.unwrap_or(&self.model),
            make.unwrap_or(&self.make),
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto_commit(&self.endpoints.commit_upload_url, &payload)?
        };
        decode_batch_commit_upload_response(&resp.body, items.len())
    }

    /// Move remote media items to the trash using deduplication keys.
    pub fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_move_to_trash_request(
            dedup_keys,
            self.client_version_code,
            self.android_api_version,
        )?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.move_to_trash_url, &payload, false)?;
        Ok(())
    }

    /// Create a new album and fill it with `media_keys` (0 HTTP retries).
    pub fn create_album(
        &self,
        album_name: &str,
        media_keys: &[String],
    ) -> Result<String, RpcError> {
        let payload = encode_create_album_request(
            album_name,
            media_keys,
            current_unix_secs(),
            &self.model,
            &self.make,
            self.android_api_version,
        )?;
        let resp = {
            let _guard = self.priority_mutation();
            self.post_proto(&self.endpoints.create_album_url, &payload, true)?
        };
        decode_create_album_response(&resp.body)
    }

    /// Rename an album (change its title). Idempotent: setting the same title again is harmless.
    pub fn rename_album(&self, album_key: &str, new_name: &str) -> Result<(), RpcError> {
        let payload = encode_rename_album_request(album_key, new_name)?;
        let _guard = self.priority_mutation();
        self.post_proto(&self.endpoints.rename_album_url, &payload, true)?;
        Ok(())
    }

    /// Add `media_keys` to an existing album.
    pub fn add_media_to_album(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        let payload = encode_add_media_to_album_request(
            album_media_key,
            media_keys,
            current_unix_secs(),
            &self.model,
            &self.make,
            self.android_api_version,
        )?;
        let _guard = self.priority_mutation();
        self.post_proto(&self.endpoints.add_media_to_album_url, &payload, true)?;
        Ok(())
    }

    /// Fetch the library state (`sync_token = ""` for initial sync).
    pub fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
        let payload = encode_library_state_request(sync_token)?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_page(&resp.body)
    }

    /// Fetch a page of the library state during initial-sync pagination.
    pub fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
        let payload = encode_library_page_request(resume_token)?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_page(&resp.body)
    }

    /// Fetch utility/document collection filter descriptors from `GET_LIBRARY_STATE`.
    pub fn get_document_cluster_filters(
        &self,
    ) -> Result<HashMap<String, DocumentCluster>, RpcError> {
        let payload = encode_library_clusters_request()?;
        let resp = self.post_proto(&self.endpoints.get_library_state_url, &payload, true)?;
        decode_library_clusters(&resp.body)
    }

    /// Set the caption of a single item.
    pub fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        let payload = encode_set_caption_request(dedup_key, caption)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_caption_url, &payload, true)?;
        Ok(())
    }

    /// Set or clear the favorite flag of a single item.
    pub fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        let payload = encode_set_favorite_request(dedup_key, is_favorite)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_favorite_url, &payload, true)?;
        Ok(())
    }

    /// Set or clear the favorite flag of multiple items in one RPC.
    pub fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_set_favorites_request(dedup_keys, is_favorite)?;
        let _bg_guard = self.gate.enter_background();
        self.post_proto(&self.endpoints.set_favorite_url, &payload, true)?;
        Ok(())
    }

    /// Execute a JSPB-encoded `PhotosSearchItems` call (keyword search; single-attempt for 1-to-1 `RpcBudget` accounting).
    pub fn search_items_jspb(
        &self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb_with_retry(&self.endpoints.search_items_url, args, false)
    }

    /// Execute a binary-Protobuf `PhotosSearchItems` call (utility `/documents/...` collections; single-attempt for 1-to-1 `RpcBudget` accounting).
    pub fn search_items_proto(&self, proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        let resp = self.post_rpc(
            &self.endpoints.search_items_url,
            PROTO_CONTENT_TYPE,
            proto_bytes,
            true,
            false,
        )?;
        Ok(resp.body)
    }

    /// Read one page of the Google Photos trash bin via `PhotosGetUserTrash`.
    pub fn get_user_trash_page(
        &self,
        page_token: Option<&str>,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.get_user_trash_url,
            &serde_json::json!([page_token]),
        )
    }

    /// Restore remote media items from the Google Photos trash bin using deduplication keys.
    pub fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_restore_from_trash_request(
            dedup_keys,
            self.client_version_code,
            self.android_api_version,
        )?;
        self.post_proto(&self.endpoints.move_to_trash_url, &payload, false)?;
        Ok(())
    }

    /// Archive (`is_archived = true`) or unarchive (`false`) media items via `PhotosSetArchiveState`.
    pub fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let payload = encode_set_archived_request(dedup_keys, is_archived)?;
        self.post_proto(&self.endpoints.set_archived_url, &payload, false)?;
        Ok(())
    }

    /// Read one page of archived Google Photos items via `PhotosGetUserItems` (`sourceCode = 2`).
    pub fn get_user_archive_page(
        &self,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.get_user_items_url,
            &serde_json::json!([
                page_token,
                serde_json::Value::Null,
                page_size,
                serde_json::Value::Null,
                1,
                2
            ]),
        )
    }

    /// Read one page of items and album metadata from `PhotosGetCollection`.
    pub fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        let tok = (!page_token.is_empty()).then_some(page_token);
        self.post_jspb(
            &self.endpoints.get_collection_url,
            &serde_json::json!([
                album_id,
                tok,
                serde_json::Value::Null,
                serde_json::Value::Null,
                1
            ]),
        )
    }

    /// Set the cover photo of an album via `PhotosSetCollectionCover`.
    pub fn set_collection_cover(
        &self,
        album_id: &str,
        thumbnail_url: &str,
        photo_id: &str,
        dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.set_collection_cover_url,
            &serde_json::json!([
                album_id,
                serde_json::Value::Null,
                thumbnail_url,
                [[photo_id], dedup_key]
            ]),
        )
    }

    /// Set persistent album sort order by capture/timestamp via `PhotosReorderCollection`.
    pub fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.post_jspb(
            &self.endpoints.reorder_collection_url,
            &serde_json::json!([
                album_id,
                serde_json::Value::Null,
                4,
                serde_json::Value::Null,
                serde_json::Value::Null,
                serde_json::Value::Null,
                serde_json::Value::Null,
                [2, descending]
            ]),
        )
    }

    /// Delete one or more collections (albums) via `PhotosRemoveCollections`.
    pub fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        if album_ids.is_empty() {
            return Ok(());
        }
        let _ = self.post_jspb(
            &self.endpoints.remove_collections_url,
            &serde_json::json!([album_ids]),
        )?;
        Ok(())
    }

    /// Remove items from their album(s) via `PhotosRemoveItems`.
    /// `album_item_keys` are the album-scoped item keys (`arr[0]` of `PhotosGetCollection`
    /// rows), not library media keys; the photos themselves survive in the library.
    /// Verified live on a throwaway album: item vanishes from the collection read-back
    /// while remaining findable in the library by dedup key.
    pub fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        if album_item_keys.is_empty() {
            return Ok(());
        }
        let _ = self.post_jspb(
            &self.endpoints.remove_items_url,
            &serde_json::json!([album_item_keys]),
        )?;
        Ok(())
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

/// Extract the `lang` parameter from a `GP_AUTH_DATA` query string.
#[must_use]
pub fn parse_language(auth_data: &str) -> String {
    form_urlencoded::parse(auth_data.as_bytes())
        .find(|(k, _)| k == "lang")
        .map_or_default(|(_, v)| v.into_owned())
}

#[cfg(test)]
mod tests {
    use super::same_origin_redirect;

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
