//! Google Embedded Setup (Option 1) token exchange and live Google Photos verification.
//!
//! Exchanges a user-supplied `oauth_token` cookie from `https://accounts.google.com/EmbeddedSetup`
//! into a canonical 11-field mobile `GP_AUTH_DATA` payload and verifies it against Google Photos
//! before any caller persists it.

use std::collections::HashMap;
use std::fmt;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use reqwest::blocking::Client as HttpClient;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use url::form_urlencoded;
use w2g_core::shutdown::StopEvent;

use crate::auth::{NormalizedGpAuthData, normalize_gp_auth_data};
use crate::error::RpcError;
use crate::rpc::transport::{
    ApiEndpoints, CONNECT_TIMEOUT_SECS, HttpMethod, HttpResponse, RpcApi, RpcTransport,
};

/// Browser page where the user signs in and copies the `oauth_token` cookie for Option 1 setup.
pub const EMBEDDED_SETUP_URL: &str = "https://accounts.google.com/EmbeddedSetup";

/// Google mobile auth endpoint used to exchange an Embedded Setup `oauth_token` for a master token.
pub const EMBEDDED_SETUP_AUTH_URL: &str = "https://android.clients.google.com/auth";

const EMBEDDED_AUTH_EMAIL_HINT: &str = "oauth-token@example.com";
const GOOGLE_PLAY_SERVICES_SIG: &str = "38918a453d07199354f8b19af05ec6562ced5788";
const GOOGLE_PHOTOS_SIG: &str = "24bb24c05e47e0aefa68a58a766179d9b613a600";
const GOOGLE_PHOTOS_SERVICE: &str = "oauth2:openid https://www.googleapis.com/auth/mobileapps.native https://www.googleapis.com/auth/photos.native";
const GOOGLE_PLAY_SERVICES_VERSION: &str = "240913000";
const EMBEDDED_SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_EMBEDDED_AUTH_RESPONSE_BYTES: usize = 64 * 1024;
const MIN_OAUTH_TOKEN_LEN: usize = 16;
const MAX_OAUTH_TOKEN_LEN: usize = 8_192;
const MAX_EMAIL_LEN: usize = 254;
const VALIDATION_SHA1_HASH: [u8; 20] = [0_u8; 20];

/// Verified Google Photos mobile credential ready for explicit user confirmation and keyring save.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedGooglePhotosAuth {
    email: String,
    serialized: String,
}

impl VerifiedGooglePhotosAuth {
    /// Construct from an already-normalized `GP_AUTH_DATA` payload (primarily for offline tests).
    pub fn from_verified_credential(raw: &str) -> Result<Self, RpcError> {
        let normalized = normalize_gp_auth_data(raw)
            .map_err(RpcError::InvalidAuthData)?
            .ok_or_else(|| RpcError::InvalidAuthData("GP_AUTH_DATA cannot be empty.".to_owned()))?;
        let email = normalized.email.ok_or_else(|| {
            RpcError::InvalidAuthData("GP_AUTH_DATA is missing a valid Email field.".to_owned())
        })?;
        let email = normalize_google_email(&email)?;
        Ok(Self {
            email,
            serialized: normalized.serialized,
        })
    }

    /// Verified Google account email returned by the Embedded Setup exchange.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.email
    }

    /// Canonical 11-field `GP_AUTH_DATA` payload sized for OS keyring storage.
    #[must_use]
    pub fn serialized(&self) -> &str {
        &self.serialized
    }
}

impl fmt::Debug for VerifiedGooglePhotosAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedGooglePhotosAuth")
            .field("email", &self.email)
            .field("bytes", &self.serialized.len())
            .finish()
    }
}

/// Configurable endpoints for Embedded Setup exchange and verification (defaults to production URLs).
#[derive(Debug, Clone)]
pub struct EmbeddedAuthEndpoints {
    pub embedded_auth_url: String,
    pub rpc_endpoints: ApiEndpoints,
}

impl Default for EmbeddedAuthEndpoints {
    fn default() -> Self {
        Self {
            embedded_auth_url: EMBEDDED_SETUP_AUTH_URL.to_owned(),
            rpc_endpoints: ApiEndpoints::default(),
        }
    }
}

/// Exchange an Embedded Setup `oauth_token` cookie and verify Google Photos access live.
///
/// Uses a strict no-redirect HTTPS client so token-bearing requests are never forwarded across
/// redirects, never echoes raw tokens in errors, and does not persist anything to the keyring.
pub fn connect_embedded_setup(
    oauth_token: &str,
    proxy: &str,
    stop_event: Option<&StopEvent>,
) -> Result<VerifiedGooglePhotosAuth, RpcError> {
    check_not_aborted(stop_event)?;
    let transport = Arc::new(StrictNoRedirectTransport::new(
        proxy,
        EMBEDDED_SETUP_TIMEOUT,
    )?);
    connect_embedded_setup_with_transport(
        oauth_token,
        proxy,
        transport,
        EmbeddedAuthEndpoints::default(),
        None,
        stop_event,
    )
}

/// Exchange an Embedded Setup `oauth_token` and verify access using an injected [`RpcTransport`].
pub fn connect_embedded_setup_with_transport(
    oauth_token: &str,
    proxy: &str,
    transport: Arc<dyn RpcTransport>,
    endpoints: EmbeddedAuthEndpoints,
    android_id_override: Option<&str>,
    stop_event: Option<&StopEvent>,
) -> Result<VerifiedGooglePhotosAuth, RpcError> {
    check_not_aborted(stop_event)?;
    let token = normalize_oauth_token(oauth_token)?;
    let android_id = match android_id_override {
        Some(id) => validate_android_id(id)?,
        None => generate_android_id(),
    };

    check_not_aborted(stop_event)?;
    let transport: Arc<dyn RpcTransport> = match stop_event {
        Some(stop) => Arc::new(AbortCheckingTransport {
            inner: transport,
            stop_event: stop.clone(),
        }),
        None => transport,
    };
    let exchange = exchange_embedded_setup_token(
        transport.as_ref(),
        &endpoints.embedded_auth_url,
        &token,
        &android_id,
    )?;

    check_not_aborted(stop_event)?;
    let normalized = build_gp_auth_data(&exchange.email, &exchange.master_token, &android_id)?;

    verify_gp_auth_with_transport(
        &normalized,
        proxy,
        transport,
        endpoints.rpc_endpoints,
        stop_event,
    )?;

    Ok(VerifiedGooglePhotosAuth {
        email: exchange.email,
        serialized: normalized.serialized,
    })
}

/// Normalize and validate a pasted `oauth_token` cookie value without echoing the raw secret.
pub fn normalize_oauth_token(raw: &str) -> Result<String, RpcError> {
    const PREFIX: &str = "oauth_token=";
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Err(RpcError::InvalidAuthData(
            "Enter the oauth_token cookie value from Google Embedded Setup.".to_owned(),
        ));
    }

    let mut value = strip_matching_outer_quotes(trimmed);
    if value
        .get(..PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
    {
        value = strip_matching_outer_quotes(value.get(PREFIX.len()..).unwrap_or("").trim());
    }

    if value.len() < MIN_OAUTH_TOKEN_LEN
        || value.len() > MAX_OAUTH_TOKEN_LEN
        || value
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace() || c == ';')
    {
        return Err(RpcError::InvalidAuthData(
            "Enter only the oauth_token cookie value from Google Embedded Setup.".to_owned(),
        ));
    }

    Ok(value.to_owned())
}

fn strip_matching_outer_quotes(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
            return inner.trim();
        }
    }
    s
}

fn generate_android_id() -> String {
    let raw: [u8; 8] = rand::rng().random();
    let mut out = String::with_capacity(16);
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn validate_android_id(id: &str) -> Result<String, RpcError> {
    let trimmed = id.trim();
    if trimmed.len() != 16 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::InvalidAuthData(
            "Android ID must be 16 hexadecimal characters.".to_owned(),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn normalize_google_email(raw: &str) -> Result<String, RpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_EMAIL_LEN
        || trimmed
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace() || matches!(c, '<' | '>' | '"'))
    {
        return Err(RpcError::Other(
            "Google authentication response did not contain a valid account email.".to_owned(),
        ));
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err(RpcError::Other(
            "Google authentication response did not contain a valid account email.".to_owned(),
        ));
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return Err(RpcError::Other(
            "Google authentication response did not contain a valid account email.".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

struct EmbeddedAuthExchange {
    email: String,
    master_token: String,
}

fn build_embedded_exchange_form(oauth_token: &str, android_id: &str) -> String {
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("accountType", "HOSTED_OR_GOOGLE");
    form.append_pair("Email", EMBEDDED_AUTH_EMAIL_HINT);
    form.append_pair("has_permission", "1");
    form.append_pair("add_account", "1");
    form.append_pair("ACCESS_TOKEN", "1");
    form.append_pair("Token", oauth_token);
    form.append_pair("service", "ac2dm");
    form.append_pair("source", "android");
    form.append_pair("androidId", android_id);
    form.append_pair("device_country", "us");
    form.append_pair("operatorCountry", "us");
    form.append_pair("lang", "en");
    form.append_pair("sdk_version", "17");
    form.append_pair("google_play_services_version", GOOGLE_PLAY_SERVICES_VERSION);
    form.append_pair("client_sig", GOOGLE_PLAY_SERVICES_SIG);
    form.append_pair("callerSig", GOOGLE_PLAY_SERVICES_SIG);
    form.append_pair("droidguard_results", "dummy123");
    form.finish()
}

fn parse_embedded_exchange_response(
    endpoint: &str,
    resp: &HttpResponse,
) -> Result<EmbeddedAuthExchange, RpcError> {
    if resp.body.len() > MAX_EMBEDDED_AUTH_RESPONSE_BYTES {
        return Err(RpcError::Other(format!(
            "Google authentication response exceeded the {MAX_EMBEDDED_AUTH_RESPONSE_BYTES}-byte safety cap."
        )));
    }
    if (300..400).contains(&resp.status) {
        return Err(RpcError::GoogleAuthExpired {
            message: format!(
                "Google authentication returned an unexpected redirect (HTTP {}).",
                resp.status
            ),
            status_code: Some(resp.status),
        });
    }

    let values = parse_kv_auth_response(&resp.text_lossy());
    if let Some(code) = values
        .get("Error")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
    {
        return Err(map_embedded_auth_error(code, Some(resp.status)));
    }
    if !(200..300).contains(&resp.status) {
        return Err(RpcError::HttpStatus {
            status: resp.status,
            url: endpoint.to_owned(),
            body: String::new(),
            retry_after: None,
        });
    }

    let master_token = values
        .get("Token")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            RpcError::Other(
                "Google authentication response did not contain a master token.".to_owned(),
            )
        })?
        .to_owned();
    let email = values
        .get("Email")
        .map(String::as_str)
        .ok_or_else(|| {
            RpcError::Other(
                "Google authentication response did not contain an account email.".to_owned(),
            )
        })
        .and_then(normalize_google_email)?;

    Ok(EmbeddedAuthExchange {
        email,
        master_token,
    })
}

fn exchange_embedded_setup_token(
    transport: &dyn RpcTransport,
    endpoint: &str,
    oauth_token: &str,
    android_id: &str,
) -> Result<EmbeddedAuthExchange, RpcError> {
    let body = build_embedded_exchange_form(oauth_token, android_id);
    let headers = [
        ("Accept-Encoding", "identity"),
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("User-Agent", "GoogleAuth/1.4"),
    ];
    let resp = transport.execute(
        HttpMethod::Post,
        endpoint,
        &headers,
        body.as_bytes(),
        EMBEDDED_SETUP_TIMEOUT,
    )?;
    parse_embedded_exchange_response(endpoint, &resp)
}

fn parse_kv_auth_response(body: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            result.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    result
}

fn map_embedded_auth_error(code: &str, status: Option<u16>) -> RpcError {
    let status_code = status.filter(|code| !(200..300).contains(code));
    let message = match code {
        "BadAuthentication" => {
            "Google rejected the oauth_token cookie. Sign in again and copy a fresh oauth_token."
                .to_owned()
        }
        "NeedsBrowser" => {
            "Google requires a fresh Embedded Setup sign-in in your browser.".to_owned()
        }
        "MissingDroidguard" => "Google rejected the device verification parameters.".to_owned(),
        other => {
            let safe: String = other
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .take(64)
                .collect();
            if safe.is_empty() {
                "Google authentication failed.".to_owned()
            } else {
                format!("Google authentication failed ({safe}).")
            }
        }
    };
    RpcError::GoogleAuthExpired {
        message,
        status_code,
    }
}

fn build_gp_auth_data(
    email: &str,
    master_token: &str,
    android_id: &str,
) -> Result<NormalizedGpAuthData, RpcError> {
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("androidId", android_id);
    form.append_pair("client_sig", GOOGLE_PHOTOS_SIG);
    form.append_pair("callerSig", GOOGLE_PHOTOS_SIG);
    form.append_pair("device_country", "us");
    form.append_pair("Email", email);
    form.append_pair("google_play_services_version", GOOGLE_PLAY_SERVICES_VERSION);
    form.append_pair("lang", "en_US");
    form.append_pair("oauth2_foreground", "1");
    form.append_pair("sdk_version", "33");
    form.append_pair("service", GOOGLE_PHOTOS_SERVICE);
    form.append_pair("Token", master_token);
    let raw = form.finish();

    normalize_gp_auth_data(&raw)
        .map_err(RpcError::InvalidAuthData)?
        .ok_or_else(|| {
            RpcError::InvalidAuthData("Generated GP_AUTH_DATA payload was empty.".to_owned())
        })
}

fn verify_gp_auth_with_transport(
    normalized: &NormalizedGpAuthData,
    proxy: &str,
    transport: Arc<dyn RpcTransport>,
    rpc_endpoints: ApiEndpoints,
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    check_not_aborted(stop_event)?;
    let api = RpcApi::with_transport(
        &normalized.serialized,
        proxy,
        "en_US",
        EMBEDDED_SETUP_TIMEOUT.as_secs(),
        transport,
        rpc_endpoints,
    );
    let _bearer = api.bearer_token()?;
    check_not_aborted(stop_event)?;
    let remote_match = api.find_remote_media_by_hash(&VALIDATION_SHA1_HASH)?;
    check_not_aborted(stop_event)?;
    if remote_match.is_some() {
        return Err(RpcError::Other(
            "Google Photos returned an unexpected match for the validation hash.".to_owned(),
        ));
    }
    Ok(())
}

/// Transport wrapper that checks `stop_event` before and after each request so verification
/// cancellation aborts immediately without triggering `RpcApi` retry backoff.
struct AbortCheckingTransport {
    inner: Arc<dyn RpcTransport>,
    stop_event: StopEvent,
}

impl RpcTransport for AbortCheckingTransport {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        check_not_aborted(Some(&self.stop_event))?;
        let res = self.inner.execute(method, url, headers, body, timeout);
        check_not_aborted(Some(&self.stop_event))?;
        res
    }
}

fn check_not_aborted(stop_event: Option<&StopEvent>) -> Result<(), RpcError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(RpcError::Aborted(
            "Google Photos connection canceled.".to_owned(),
        ));
    }
    Ok(())
}

/// Strict HTTPS transport that refuses all HTTP redirects so token-bearing requests are never
/// forwarded to an untrusted target.
struct StrictNoRedirectTransport {
    client: HttpClient,
    connect_timeout: Duration,
}

impl StrictNoRedirectTransport {
    fn new(proxy: &str, timeout: Duration) -> Result<Self, RpcError> {
        let connect_timeout = timeout.min(Duration::from_secs(CONNECT_TIMEOUT_SECS));
        let mut builder = HttpClient::builder()
            .connect_timeout(connect_timeout)
            .timeout(timeout)
            .redirect(Policy::none())
            .gzip(true);
        if !proxy.trim().is_empty() {
            let parsed = reqwest::Proxy::all(proxy.trim())
                .map_err(|e| RpcError::Other(format!("Invalid proxy URL: {e}")))?;
            builder = builder.proxy(parsed);
        }
        let client = builder.build().map_err(|e| {
            RpcError::Other(format!("Failed to build Google auth HTTP client: {e}"))
        })?;
        Ok(Self {
            client,
            connect_timeout,
        })
    }
}

impl RpcTransport for StrictNoRedirectTransport {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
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
        let mut resp = self
            .client
            .request(req_method, url)
            .headers(hmap)
            .body(body.to_vec())
            .timeout(timeout)
            .send()
            .map_err(|e| RpcError::Transport {
                message: if e.is_timeout() {
                    if e.is_connect() {
                        format!(
                            "Google auth connection timed out after {}s",
                            self.connect_timeout.as_secs()
                        )
                    } else {
                        format!("Google auth request timed out after {}s", timeout.as_secs())
                    }
                } else {
                    "Could not contact Google authentication endpoint".to_owned()
                },
                is_timeout: e.is_timeout(),
                url: Some(url.to_owned()),
            })?;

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
            .take((MAX_EMBEDDED_AUTH_RESPONSE_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| RpcError::Other(format!("Failed to read Google auth response: {e}")))?;
        if buf.len() > MAX_EMBEDDED_AUTH_RESPONSE_BYTES {
            return Err(RpcError::Other(format!(
                "Google auth response exceeded {MAX_EMBEDDED_AUTH_RESPONSE_BYTES}-byte cap."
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use w2g_core::credentials::CredentialKey;

    use super::*;
    use crate::auth::{extract_gp_auth_email, parse_auth_data_map, validate_gp_auth_locally};

    #[derive(Debug)]
    struct RecordedRequest {
        method: HttpMethod,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    struct MockTransport {
        responses: Mutex<VecDeque<Result<HttpResponse, RpcError>>>,
        requests: Mutex<Vec<RecordedRequest>>,
    }

    impl MockTransport {
        fn new(responses: Vec<Result<HttpResponse, RpcError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| RecordedRequest {
                    method: r.method,
                    url: r.url.clone(),
                    headers: r.headers.clone(),
                    body: r.body.clone(),
                })
                .collect()
        }
    }

    impl RpcTransport for MockTransport {
        fn execute(
            &self,
            method: HttpMethod,
            url: &str,
            headers: &[(&str, &str)],
            body: &[u8],
            _timeout: Duration,
        ) -> Result<HttpResponse, RpcError> {
            self.requests.lock().unwrap().push(RecordedRequest {
                method,
                url: url.to_owned(),
                headers: headers
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                body: body.to_vec(),
            });
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(RpcError::Other("no mocked response left".to_owned())))
        }
    }

    fn ok_response(url: &str, body: Vec<u8>) -> HttpResponse {
        HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body,
        }
    }

    #[test]
    fn normalize_oauth_token_accepts_cookie_prefix_and_quotes_and_redacts_errors() {
        let token = "oauth2_4/0ASyntheticValidToken12345";
        assert_eq!(normalize_oauth_token(token).unwrap(), token);
        assert_eq!(
            normalize_oauth_token(&format!("  oauth_token=\"{token}\"  ")).unwrap(),
            token
        );
        assert_eq!(
            normalize_oauth_token(&format!("\u{FEFF}OAUTH_TOKEN='{token}'")).unwrap(),
            token
        );

        for invalid in [
            "",
            "   ",
            "short_tok",
            "oauth2_4/0ASecretCanary\nINJECT=1",
            "oauth2_4/0ASecretCanary; other=1",
            "oauth2_4/0ASecretCanary with_space",
        ] {
            let err = normalize_oauth_token(invalid).unwrap_err().to_string();
            assert!(!err.contains("SecretCanary"), "leaked secret: {err}");
        }
    }

    #[test]
    fn connect_embedded_setup_exchanges_builds_canonical_gp_auth_and_verifies_access() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticEmbeddedToken987654";
        const MASTER_CANARY: &str = "aas_et/SyntheticMasterTokenValue123456";
        const BEARER_CANARY: &str = "ya29.SyntheticBearerTokenValue";
        const ANDROID_ID: &str = "0123456789abcdef";

        let transport = Arc::new(MockTransport::new(vec![
            Ok(ok_response(
                EMBEDDED_SETUP_AUTH_URL,
                format!("Email=user@example.com\nToken={MASTER_CANARY}\n").into_bytes(),
            )),
            Ok(ok_response(
                crate::rpc::transport::AUTH_TOKEN_URL,
                format!("Auth={BEARER_CANARY}\nExpiry=9999999999\n").into_bytes(),
            )),
            // Empty protobuf FindRemoteMediaByHash response means no match -> verified.
            Ok(ok_response(
                crate::rpc::transport::FIND_REMOTE_MEDIA_URL,
                Vec::new(),
            )),
        ]));

        let cloned = Arc::clone(&transport);
        let dyn_transport: Arc<dyn RpcTransport> = cloned;
        let verified = connect_embedded_setup_with_transport(
            &format!("oauth_token={OAUTH_CANARY}"),
            "",
            dyn_transport,
            EmbeddedAuthEndpoints::default(),
            Some(ANDROID_ID),
            None,
        )
        .unwrap();

        assert_eq!(verified.email(), "user@example.com");
        let (local_ok, _) = validate_gp_auth_locally(verified.serialized());
        assert!(local_ok);
        assert_eq!(
            extract_gp_auth_email(verified.serialized()).as_deref(),
            Some("user@example.com")
        );
        let dbg = format!("{verified:?}");
        assert!(!dbg.contains(MASTER_CANARY), "{dbg}");
        assert!(!dbg.contains(OAUTH_CANARY), "{dbg}");

        let saved_map = parse_auth_data_map(verified.serialized());
        assert_eq!(saved_map.len(), crate::auth::REQUIRED_AUTH_KEYS.len());
        assert_eq!(
            saved_map.get("androidId").map(String::as_str),
            Some(ANDROID_ID)
        );
        assert_eq!(
            saved_map.get("Token").map(String::as_str),
            Some(MASTER_CANARY)
        );
        assert_eq!(
            saved_map.get("client_sig").map(String::as_str),
            Some(GOOGLE_PHOTOS_SIG)
        );
        assert_eq!(
            saved_map.get("service").map(String::as_str),
            Some(GOOGLE_PHOTOS_SERVICE)
        );

        let recorded = transport.requests();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].method, HttpMethod::Post);
        assert_eq!(recorded[0].url, EMBEDDED_SETUP_AUTH_URL);
        let exchange_form =
            parse_auth_data_map(&String::from_utf8(recorded[0].body.clone()).unwrap());
        assert_eq!(
            exchange_form.get("Token").map(String::as_str),
            Some(OAUTH_CANARY)
        );
        assert_eq!(
            exchange_form.get("service").map(String::as_str),
            Some("ac2dm")
        );
        assert_eq!(
            exchange_form.get("client_sig").map(String::as_str),
            Some(GOOGLE_PLAY_SERVICES_SIG)
        );
        assert_eq!(recorded[1].url, crate::rpc::transport::AUTH_TOKEN_URL);
        assert_eq!(
            recorded[2].url,
            crate::rpc::transport::FIND_REMOTE_MEDIA_URL
        );
    }

    #[test]
    fn connect_embedded_setup_rejects_auth_errors_redirects_and_unexpected_hash_match() {
        const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticBadToken123456789";

        // 1. BadAuthentication from Google auth endpoint.
        let bad_auth = Arc::new(MockTransport::new(vec![Ok(HttpResponse {
            status: 403,
            url: EMBEDDED_SETUP_AUTH_URL.to_owned(),
            headers: Vec::new(),
            body: b"Error=BadAuthentication\n".to_vec(),
        })]));
        let err = connect_embedded_setup_with_transport(
            OAUTH_CANARY,
            "",
            bad_auth,
            EmbeddedAuthEndpoints::default(),
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("rejected the oauth_token"), "{err}");
        assert!(!err.contains(OAUTH_CANARY), "{err}");

        // 2. Unexpected redirect must be rejected without leaking redirect target.
        let redirect = Arc::new(MockTransport::new(vec![Ok(HttpResponse {
            status: 302,
            url: EMBEDDED_SETUP_AUTH_URL.to_owned(),
            headers: vec![(
                "location".to_owned(),
                "https://evil.example/steal?token=leak".to_owned(),
            )],
            body: Vec::new(),
        })]));
        let redirect_err = connect_embedded_setup_with_transport(
            OAUTH_CANARY,
            "",
            redirect,
            EmbeddedAuthEndpoints::default(),
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(redirect_err.contains("redirect"), "{redirect_err}");
        assert!(!redirect_err.contains("evil.example"), "{redirect_err}");

        // 3. Bearer token rejected during live verification leaves existing LoginId unaffected.
        let existing_cred =
            "androidId=ffffffffffffffff&Email=existing@example.com&Token=aas_et/existing";
        let existing_login = CredentialKey::GpAuthData.login_id(existing_cred);
        existing_login.set_rejected(false);

        let verify_rejected = Arc::new(MockTransport::new(vec![
            Ok(ok_response(
                EMBEDDED_SETUP_AUTH_URL,
                b"Email=new@example.com\nToken=aas_et/NewCandidateMasterToken\n".to_vec(),
            )),
            Ok(HttpResponse {
                status: 401,
                url: crate::rpc::transport::AUTH_TOKEN_URL.to_owned(),
                headers: Vec::new(),
                body: b"Error=BadAuthentication".to_vec(),
            }),
        ]));
        let verify_err = connect_embedded_setup_with_transport(
            OAUTH_CANARY,
            "",
            verify_rejected,
            EmbeddedAuthEndpoints::default(),
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err();
        assert!(crate::error::is_auth_failure(&verify_err), "{verify_err}");
        assert!(!existing_login.is_rejected());

        // 4. Unexpected match for all-zero validation hash fails verification.
        let encode_len_delim = |field: u8, payload: &[u8]| {
            let mut out = vec![(field << 3) | 2, u8::try_from(payload.len()).unwrap()];
            out.extend_from_slice(payload);
            out
        };
        let match_body = encode_len_delim(
            1,
            &encode_len_delim(
                2,
                &encode_len_delim(2, &encode_len_delim(1, b"unexpected_media_key")),
            ),
        );
        let unexpected_match = Arc::new(MockTransport::new(vec![
            Ok(ok_response(
                EMBEDDED_SETUP_AUTH_URL,
                b"Email=user@example.com\nToken=aas_et/MasterTokenForHashCheck\n".to_vec(),
            )),
            Ok(ok_response(
                crate::rpc::transport::AUTH_TOKEN_URL,
                b"Auth=ya29.ValidBearer\nExpiry=9999999999\n".to_vec(),
            )),
            Ok(ok_response(
                crate::rpc::transport::FIND_REMOTE_MEDIA_URL,
                match_body,
            )),
        ]));
        let hash_err = connect_embedded_setup_with_transport(
            OAUTH_CANARY,
            "",
            unexpected_match,
            EmbeddedAuthEndpoints::default(),
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(hash_err.contains("validation hash"), "{hash_err}");
    }

    #[test]
    fn connect_embedded_setup_honors_stop_event_before_network_calls() {
        let stop = StopEvent::new();
        stop.set();
        let transport = Arc::new(MockTransport::new(Vec::new()));
        let cloned = Arc::clone(&transport);
        let dyn_transport: Arc<dyn RpcTransport> = cloned;
        let err = connect_embedded_setup_with_transport(
            "oauth2_4/0ASyntheticCanceledToken123456",
            "",
            dyn_transport,
            EmbeddedAuthEndpoints::default(),
            Some("0123456789abcdef"),
            Some(&stop),
        )
        .unwrap_err();
        assert!(matches!(err, RpcError::Aborted(_)), "{err:?}");
        assert!(transport.requests().is_empty());
    }

    #[test]
    fn connect_embedded_setup_aborts_during_verification_without_retrying() {
        struct CancelOnStepTransport {
            stop: StopEvent,
            cancel_on_call: usize,
            calls: Mutex<usize>,
            responses: Mutex<VecDeque<Result<HttpResponse, RpcError>>>,
        }

        impl RpcTransport for CancelOnStepTransport {
            fn execute(
                &self,
                _method: HttpMethod,
                _url: &str,
                _headers: &[(&str, &str)],
                _body: &[u8],
                _timeout: Duration,
            ) -> Result<HttpResponse, RpcError> {
                let mut calls = self.calls.lock().unwrap();
                let current = *calls;
                *calls += 1;
                if current == self.cancel_on_call {
                    self.stop.set();
                }
                self.responses.lock().unwrap().pop_front().unwrap()
            }
        }

        let assert_aborts_after =
            |cancel_on_call: usize,
             expected_calls: usize,
             responses: Vec<Result<HttpResponse, RpcError>>| {
                let stop = StopEvent::new();
                let transport = Arc::new(CancelOnStepTransport {
                    stop: stop.clone(),
                    cancel_on_call,
                    calls: Mutex::new(0),
                    responses: Mutex::new(responses.into()),
                });
                let cloned = Arc::clone(&transport);
                let dyn_transport: Arc<dyn RpcTransport> = cloned;
                let err = connect_embedded_setup_with_transport(
                    "oauth2_4/0ASyntheticVerifyCancel12345",
                    "",
                    dyn_transport,
                    EmbeddedAuthEndpoints::default(),
                    Some("0123456789abcdef"),
                    Some(&stop),
                )
                .unwrap_err();
                assert!(matches!(err, RpcError::Aborted(_)), "{err:?}");
                assert_eq!(*transport.calls.lock().unwrap(), expected_calls);
            };

        let exchange_ok = || {
            Ok(ok_response(
                EMBEDDED_SETUP_AUTH_URL,
                b"Email=user@example.com\nToken=aas_et/MasterTokenForCancel\n".to_vec(),
            ))
        };

        // 1. Cancel on retryable 503 during bearer verification aborts immediately with no retries.
        assert_aborts_after(
            1,
            2,
            vec![
                exchange_ok(),
                Ok(HttpResponse {
                    status: 503,
                    url: crate::rpc::transport::AUTH_TOKEN_URL.to_owned(),
                    headers: Vec::new(),
                    body: b"Service Unavailable".to_vec(),
                }),
            ],
        );

        // 2. Cancel arriving while final hash check succeeds still returns Aborted instead of Ok.
        assert_aborts_after(
            2,
            3,
            vec![
                exchange_ok(),
                Ok(ok_response(
                    crate::rpc::transport::AUTH_TOKEN_URL,
                    b"Auth=ya29.ValidBearer\nExpiry=9999999999\n".to_vec(),
                )),
                Ok(ok_response(
                    crate::rpc::transport::FIND_REMOTE_MEDIA_URL,
                    Vec::new(),
                )),
            ],
        );

        // 3. Cancel arriving while an in-flight call fails with a transport error aborts without retry.
        assert_aborts_after(
            1,
            2,
            vec![
                exchange_ok(),
                Err(RpcError::Transport {
                    message: "simulated reset".to_owned(),
                    is_timeout: false,
                    url: Some(crate::rpc::transport::AUTH_TOKEN_URL.to_owned()),
                }),
            ],
        );
    }

    #[test]
    fn strict_no_redirect_transport_refuses_redirects_and_caps_response_size() {
        use std::io::Write as _;
        use std::net::TcpListener;

        let spawn_once = |raw_response: Vec<u8>| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0_u8; 4096];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(&raw_response);
                let _ = stream.flush();
            });
            (format!("http://{addr}/auth"), handle)
        };

        // 1. 302 redirect is never followed and Location canary never leaks.
        let (redirect_url, redirect_srv) = spawn_once(
            b"HTTP/1.1 302 Found\r\nLocation: https://redirect-canary.invalid/steal?t=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        );
        let transport =
            Arc::new(StrictNoRedirectTransport::new("", Duration::from_secs(5)).unwrap());
        let cloned1 = Arc::clone(&transport);
        let dyn1: Arc<dyn RpcTransport> = cloned1;
        let redirect_err = connect_embedded_setup_with_transport(
            "oauth2_4/0ASyntheticLoopbackRedirect1",
            "",
            dyn1,
            EmbeddedAuthEndpoints {
                embedded_auth_url: redirect_url,
                rpc_endpoints: ApiEndpoints::default(),
            },
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err()
        .to_string();
        redirect_srv.join().unwrap();
        assert!(redirect_err.contains("redirect"), "{redirect_err}");
        assert!(!redirect_err.contains("redirect-canary"), "{redirect_err}");

        // 2. Oversized (> 64 KiB) auth response is rejected by streaming read cap.
        let big_body = "x".repeat(MAX_EMBEDDED_AUTH_RESPONSE_BYTES + 128);
        let big_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{big_body}",
            big_body.len()
        )
        .into_bytes();
        let (big_url, big_srv) = spawn_once(big_response);
        let cloned2 = Arc::clone(&transport);
        let dyn2: Arc<dyn RpcTransport> = cloned2;
        let cap_err = connect_embedded_setup_with_transport(
            "oauth2_4/0ASyntheticLoopbackBigBody12",
            "",
            dyn2,
            EmbeddedAuthEndpoints {
                embedded_auth_url: big_url,
                rpc_endpoints: ApiEndpoints::default(),
            },
            Some("0123456789abcdef"),
            None,
        )
        .unwrap_err()
        .to_string();
        big_srv.join().unwrap();
        assert!(cap_err.contains("cap"), "{cap_err}");
    }
}
