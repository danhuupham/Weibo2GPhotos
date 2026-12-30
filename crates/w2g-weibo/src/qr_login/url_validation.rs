use url::Url;

use super::handoff::has_rejected_retcode;
use crate::models::WeiboError;

const ALLOWED_QR_IMAGE_HOSTS: [&str; 3] = ["v2.qr.weibo.cn", "qr.weibo.cn", "passport.weibo.com"];
const ALLOWED_HANDOFF_HOSTS: [&str; 5] = [
    "passport.weibo.com",
    "login.sina.com.cn",
    "weibo.com",
    "www.weibo.com",
    "passport.weibo.cn",
];

pub(super) fn validate_handoff_url(
    url: &Url,
    is_initial_hop: bool,
    #[cfg(test)] allow_loopback: bool,
) -> Result<(), WeiboError> {
    let path_lower = validate_common_handoff_url(url)?;
    #[cfg(test)]
    if allow_loopback {
        if !matches!(url.scheme(), "http" | "https") || !is_loopback_url(url) {
            return Err(WeiboError::network(
                "Blocked non-loopback redirect during test QR sign-in handoff",
            ));
        }
        if !is_initial_hop && path_lower.starts_with("/login.php") {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in redirected to login page",
            ));
        }
        return Ok(());
    }

    validate_production_handoff_url(url, &path_lower, is_initial_hop)
}

pub(crate) fn validate_common_handoff_url(url: &Url) -> Result<String, WeiboError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WeiboError::network(
            "Blocked QR sign-in redirect URL with embedded credentials",
        ));
    }
    if let Some(retcode) = has_rejected_retcode(url) {
        return Err(WeiboError::login_required(format!(
            "Weibo QR sign-in handoff rejected (retcode={retcode})"
        )));
    }
    let path_lower = url.path().to_ascii_lowercase();
    if path_lower.starts_with("/sso/signin") || path_lower.starts_with("/visitor/") {
        return Err(WeiboError::login_required(
            "Weibo QR sign-in redirected back to sign-in or visitor challenge",
        ));
    }
    Ok(path_lower)
}

pub(crate) fn validate_production_handoff_url(
    url: &Url,
    path_lower: &str,
    is_initial_hop: bool,
) -> Result<(), WeiboError> {
    if url.scheme() != "https" || url.port().is_some() {
        return Err(WeiboError::network(
            "Blocked non-HTTPS or non-standard-port redirect during Weibo QR sign-in",
        ));
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let Some(host_str) = host.as_deref() else {
        return Err(WeiboError::network(
            "Blocked redirect without host during Weibo QR sign-in",
        ));
    };
    if !ALLOWED_HANDOFF_HOSTS.contains(&host_str) {
        return Err(WeiboError::network(
            "Blocked unexpected redirect host during Weibo QR sign-in",
        ));
    }
    if !is_initial_hop
        && matches!(host_str, "weibo.com" | "www.weibo.com")
        && path_lower.starts_with("/login.php")
    {
        return Err(WeiboError::login_required(
            "Weibo QR sign-in redirected to login page",
        ));
    }
    Ok(())
}

pub(super) fn validate_qr_image_url(
    url: &Url,
    #[cfg(test)] allow_loopback: bool,
) -> Result<(), WeiboError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WeiboError::network(
            "Blocked QR image URL with embedded credentials",
        ));
    }
    #[cfg(test)]
    if allow_loopback {
        if matches!(url.scheme(), "http" | "https") && is_loopback_url(url) {
            return Ok(());
        }
        return Err(WeiboError::network(
            "Blocked non-loopback QR image URL in test mode",
        ));
    }
    if url.scheme() != "https" || url.port().is_some() {
        return Err(WeiboError::network(
            "Blocked non-HTTPS or non-standard-port Weibo QR image URL",
        ));
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let Some(host_str) = host.as_deref() else {
        return Err(WeiboError::network("Blocked QR image URL without host"));
    };
    if ALLOWED_QR_IMAGE_HOSTS.contains(&host_str) || host_str.ends_with(".qr.weibo.cn") {
        Ok(())
    } else {
        Err(WeiboError::network(
            "Blocked unexpected host for Weibo QR image",
        ))
    }
}

#[cfg(test)]
fn is_loopback_url(url: &Url) -> bool {
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}
