use std::collections::HashMap;

use url::form_urlencoded;
use w2g_core::constants::GOOGLE_AUTH_STATUSES;
use w2g_core::credentials::CredentialKey;

use super::{HttpMethod, RpcApi};
use crate::auth::{missing_auth_keys, parse_auth_data_map};
use crate::error::{RpcError, has_definitive_auth_marker};
use crate::rpc::protocol::current_unix_secs;

pub const TOKEN_EXPIRY_BUFFER: i64 = 60;

/// Bounded TTL applied only when the auth response carries no expiry field.
pub const UNKNOWN_TOKEN_TTL_SECS: i64 = 120;

#[derive(Debug, Default)]
pub(super) struct AuthCache {
    expiry: i64,
    token: String,
    auth_error: Option<RpcError>,
}

impl RpcApi {
    /// Prime cached bearer token (primarily for offline tests).
    pub fn prime_bearer_token(&self, token: &str, expiry_unix: i64) {
        let mut cache = w2g_core::lock_mutex(&self.auth_cache);
        token.clone_into(&mut cache.token);
        cache.expiry = expiry_unix;
        cache.auth_error = None;
    }

    /// Validate `GP_AUTH_DATA` and exchange it for a bearer token at `android.googleapis.com/auth`.
    pub fn fetch_auth_token(&self) -> Result<HashMap<String, String>, RpcError> {
        self.fetch_auth_token_with_retry(true)
    }

    fn fetch_auth_token_with_retry(
        &self,
        allow_retry: bool,
    ) -> Result<HashMap<String, String>, RpcError> {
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
            allow_retry,
        )?;
        let status = if allow_retry {
            resp.raise_for_status()
        } else {
            resp.raise_for_status_with_retry_limit(f64::MAX)
        };
        if let Err(err) = status {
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
        self.bearer_token_with_retry(true)
    }

    pub(super) fn bearer_token_with_retry(&self, allow_retry: bool) -> Result<String, RpcError> {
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
        let auth_resp = match self.fetch_auth_token_with_retry(allow_retry) {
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

    pub(super) fn invalidate_bearer_token(&self, rejected_token: &str) {
        let mut cache = w2g_core::lock_mutex(&self.auth_cache);
        if cache.token == rejected_token {
            cache.token.clear();
            cache.expiry = 0;
        }
    }
}
