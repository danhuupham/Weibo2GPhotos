use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, HeaderValue, REFERER, USER_AGENT};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use super::url_validation::validate_qr_image_url;
use super::{
    DEFAULT_PASSPORT_BASE_URL, HTML_ACCEPT_VALUE, JSON_ACCEPT_VALUE, QR_RETCODE_SUCCESS,
    QrPollOutcome, WeiboQrSession, XHR_HEADER_VALUE, check_not_stopped,
};
use crate::client::{DEFAULT_WEIBO_BASE_URL, handle_response};
use crate::models::WeiboError;
use crate::session::{WeiboCookieJar, is_valid_auth_cookie_value};

const DEFAULT_QR_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_QR_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const QR_IMAGE_SIZE: &str = "180";
const QR_API_VERSION: &str = "20250520";
const QR_ENTRY: &str = "miniblog";
const QR_SAVE_STATE_DAYS: &str = "365";
const QR_RETCODE_WAITING: i64 = 50_114_001;
const QR_RETCODE_SCANNED: i64 = 50_114_002;
const QR_RETCODE_EXPIRED_CODES: [i64; 4] = [50_114_003, 50_114_004, 50_114_008, 50_114_015];
const MAX_QR_IMAGE_BYTES: usize = 512 * 1024;

impl WeiboQrSession {
    /// Request a fresh Weibo QR code image and initialize an isolated sign-in session.
    pub fn start(stop_event: Option<&StopEvent>) -> Result<Self, WeiboError> {
        Self::start_with_timeouts(
            DEFAULT_QR_CONNECT_TIMEOUT,
            DEFAULT_QR_REQUEST_TIMEOUT,
            stop_event,
        )
    }

    /// Request a fresh Weibo QR code with explicit connect and request timeouts.
    pub fn start_with_timeouts(
        connect_timeout: Duration,
        request_timeout: Duration,
        stop_event: Option<&StopEvent>,
    ) -> Result<Self, WeiboError> {
        Self::start_inner(
            DEFAULT_PASSPORT_BASE_URL,
            DEFAULT_WEIBO_BASE_URL,
            connect_timeout,
            request_timeout,
            stop_event,
            #[cfg(test)]
            false,
        )
    }

    #[cfg(test)]
    pub(crate) fn start_for_test(
        passport_base_url: &str,
        weibo_base_url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Self, WeiboError> {
        Self::start_inner(
            passport_base_url,
            weibo_base_url,
            Duration::from_secs(5),
            Duration::from_secs(5),
            stop_event,
            true,
        )
    }

    fn start_inner(
        passport_base_url: &str,
        weibo_base_url: &str,
        connect_timeout: Duration,
        request_timeout: Duration,
        stop_event: Option<&StopEvent>,
        #[cfg(test)] allow_loopback: bool,
    ) -> Result<Self, WeiboError> {
        check_not_stopped(stop_event)?;
        let passport_base = passport_base_url.trim_end_matches('/').to_owned();
        let weibo_base = weibo_base_url.trim_end_matches('/').to_owned();
        let jar = Arc::new(WeiboCookieJar::new());

        #[cfg(test)]
        let use_custom_dns = !allow_loopback;
        #[cfg(not(test))]
        let use_custom_dns = true;

        let mut builder = Client::builder()
            .cookie_provider(Arc::clone(&jar))
            .redirect(Policy::none())
            .connect_timeout(connect_timeout.min(request_timeout))
            .timeout(request_timeout);
        if use_custom_dns {
            builder = builder.dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()));
        }
        let http = builder.build().map_err(|e| {
            WeiboError::network(format!("Failed to build Weibo QR HTTP client: {e}"))
        })?;

        let return_url = format!("{weibo_base}/");
        let mut referer_url = Url::parse(&format!("{passport_base}/sso/signin"))
            .map_err(|e| WeiboError::network(format!("Invalid passport sign-in URL: {e}")))?;
        referer_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("source", QR_ENTRY)
            .append_pair("savestate", QR_SAVE_STATE_DAYS)
            .append_pair("url", &return_url);
        let signin_referer = referer_url.to_string();

        // Warm up `/sso/signin` so passport can issue `X-CSRF-TOKEN` before the QR request.
        let _ = http
            .get(referer_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, HTML_ACCEPT_VALUE)
            .send();

        check_not_stopped(stop_event)?;
        let mut image_api_url = Url::parse(&format!("{passport_base}/sso/v2/qrcode/image"))
            .map_err(|e| WeiboError::network(format!("Invalid QR image API URL: {e}")))?;
        image_api_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("size", QR_IMAGE_SIZE);

        let mut req = http
            .get(image_api_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, JSON_ACCEPT_VALUE)
            .header(REFERER, signin_referer.as_str())
            .header("X-Requested-With", XHR_HEADER_VALUE);
        if let Some(csrf) = passport_csrf_token(&jar, &passport_base) {
            req = req.header("X-CSRF-TOKEN", csrf);
        }
        let mut resp = req.send().map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Weibo QR code request failed: {clean}"), clean)
        })?;
        let body = handle_response(&mut resp, "QR code image metadata")?;
        let payload: Value = serde_json::from_str(&body)
            .map_err(|_err| WeiboError::network("Weibo QR code endpoint returned invalid JSON"))?;
        let retcode = payload
            .get("retcode")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        if retcode != QR_RETCODE_SUCCESS {
            return Err(WeiboError::login_required(format!(
                "Weibo rejected QR code creation (retcode={retcode})"
            )));
        }
        let data = payload
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing data object"))?;
        let qrid = data
            .get("qrid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && is_valid_auth_cookie_value(s))
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing valid qrid"))?
            .to_owned();
        let raw_image_url = data
            .get("image")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing image URL"))?;
        let image_url = Url::parse(raw_image_url).map_err(|_err| {
            WeiboError::network("Weibo QR code response returned malformed image URL")
        })?;
        validate_qr_image_url(
            &image_url,
            #[cfg(test)]
            allow_loopback,
        )?;

        check_not_stopped(stop_event)?;
        let qr_image_bytes = fetch_qr_image_bytes(&http, &image_url, &signin_referer)?;

        Ok(Self {
            http,
            jar,
            qrid,
            qr_image_bytes,
            passport_base_url: passport_base,
            weibo_base_url: weibo_base,
            signin_referer,
            #[cfg(test)]
            allow_loopback,
        })
    }

    /// Raw PNG/image bytes for the active Weibo QR code.
    #[must_use]
    pub fn qr_image_bytes(&self) -> &[u8] {
        &self.qr_image_bytes
    }

    /// Poll Weibo once for scan/confirmation status, completing cookie handoff on confirmation.
    pub fn poll(&self, stop_event: Option<&StopEvent>) -> Result<QrPollOutcome, WeiboError> {
        check_not_stopped(stop_event)?;
        let return_url = format!("{}/", self.weibo_base_url);
        let mut check_url = Url::parse(&format!("{}/sso/v2/qrcode/check", self.passport_base_url))
            .map_err(|e| WeiboError::network(format!("Invalid QR check URL: {e}")))?;
        check_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("source", QR_ENTRY)
            .append_pair("url", &return_url)
            .append_pair("qrid", &self.qrid)
            .append_pair("rid", "norid")
            .append_pair("ver", QR_API_VERSION);

        let mut req = self
            .http
            .get(check_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, JSON_ACCEPT_VALUE)
            .header(REFERER, self.signin_referer.as_str())
            .header("X-Requested-With", XHR_HEADER_VALUE);
        if let Some(csrf) = passport_csrf_token(&self.jar, &self.passport_base_url) {
            req = req.header("X-CSRF-TOKEN", csrf);
        }
        let mut resp = req.send().map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Weibo QR status check failed: {clean}"), clean)
        })?;
        let body = handle_response(&mut resp, "QR sign-in check")?;
        let payload: Value = serde_json::from_str(&body)
            .map_err(|_err| WeiboError::network("Weibo QR status check returned invalid JSON"))?;
        let retcode = payload
            .get("retcode")
            .and_then(Value::as_i64)
            .ok_or_else(|| WeiboError::network("Weibo QR status check missing retcode"))?;

        if retcode == QR_RETCODE_WAITING {
            return Ok(QrPollOutcome::Waiting);
        }
        if retcode == QR_RETCODE_SCANNED {
            return Ok(QrPollOutcome::Scanned);
        }
        if QR_RETCODE_EXPIRED_CODES.contains(&retcode) {
            return Ok(QrPollOutcome::Expired);
        }
        if retcode != QR_RETCODE_SUCCESS {
            return Err(WeiboError::login_required(format!(
                "Weibo QR sign-in failed (retcode={retcode})"
            )));
        }

        let data = payload
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| WeiboError::login_required("Weibo QR sign-in missing callback data"))?;
        let handoff_url = if let Some(raw_url) = data
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Url::parse(raw_url).map_err(|_err| {
                WeiboError::login_required("Weibo QR sign-in returned invalid URL")
            })?
        } else if let Some(alt) = data
            .get("alt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut login_url = Url::parse(&format!("{}/sso/v2/login", self.passport_base_url))
                .map_err(|e| WeiboError::network(format!("Invalid QR login URL: {e}")))?;
            login_url
                .query_pairs_mut()
                .append_pair("entry", QR_ENTRY)
                .append_pair("source", QR_ENTRY)
                .append_pair("type", "3")
                .append_pair("savestate", QR_SAVE_STATE_DAYS)
                .append_pair("alt", alt)
                .append_pair("url", &return_url);
            login_url
        } else {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in succeeded without a session callback URL",
            ));
        };

        let result = self.complete_handoff(handoff_url, stop_event)?;
        Ok(QrPollOutcome::Confirmed(result))
    }
}

fn passport_csrf_token(jar: &WeiboCookieJar, passport_base_url: &str) -> Option<String> {
    let host = Url::parse(passport_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))?;
    jar.snapshot().into_iter().find_map(|c| {
        let cookie_host = c.domain.trim_start_matches('.').to_ascii_lowercase();
        (c.name.eq_ignore_ascii_case("X-CSRF-TOKEN")
            && !c.value.is_empty()
            && is_valid_auth_cookie_value(&c.value)
            && (cookie_host == host || host.ends_with(&format!(".{cookie_host}"))))
        .then_some(c.value)
    })
}

fn fetch_qr_image_bytes(
    http: &Client,
    image_url: &Url,
    referer: &str,
) -> Result<Vec<u8>, WeiboError> {
    let mut resp = http
        .get(image_url.clone())
        .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
        .header(REFERER, referer)
        .send()
        .map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Failed downloading Weibo QR image: {clean}"), clean)
        })?;
    if !resp.status().is_success() {
        return Err(WeiboError::network_with(
            format!(
                "Weibo QR image download failed with HTTP {}",
                resp.status().as_u16()
            ),
            None,
            Some(resp.status().as_u16()),
        ));
    }
    let mut bytes = Vec::new();
    resp.by_ref()
        .take((MAX_QR_IMAGE_BYTES as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| WeiboError::transport(format!("Failed reading Weibo QR image: {e}"), e))?;
    if bytes.is_empty() || bytes.len() > MAX_QR_IMAGE_BYTES {
        return Err(WeiboError::network(
            "Weibo QR image response was empty or exceeded size limit",
        ));
    }
    if !has_valid_image_magic(&bytes) {
        return Err(WeiboError::network(
            "Weibo QR image endpoint did not return a valid PNG, JPEG, or WebP image",
        ));
    }
    Ok(bytes)
}

fn has_valid_image_magic(bytes: &[u8]) -> bool {
    let is_png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let is_jpeg = bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF];
    let is_webp = bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    is_png || is_jpeg || is_webp
}
