//! Google Photos mobile `GP_AUTH_DATA` validation helpers.

use std::collections::HashMap;

use url::form_urlencoded;

/// Required form-encoded keys in `GP_AUTH_DATA`.
pub const REQUIRED_AUTH_KEYS: [&str; 11] = [
    "androidId",
    "client_sig",
    "callerSig",
    "device_country",
    "Email",
    "google_play_services_version",
    "lang",
    "oauth2_foreground",
    "sdk_version",
    "service",
    "Token",
];

/// Parse form-encoded `GP_AUTH_DATA` into a key-value map.
#[must_use]
pub fn parse_auth_data_map(raw: &str) -> HashMap<String, String> {
    form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Return any required `GP_AUTH_DATA` keys missing or whitespace-only in `auth_map`.
#[must_use]
pub fn missing_auth_keys(auth_map: &HashMap<String, String>) -> Vec<&'static str> {
    REQUIRED_AUTH_KEYS
        .iter()
        .copied()
        .filter(|k| auth_map.get(*k).is_none_or(|v| v.trim().is_empty()))
        .collect()
}

/// Validate `GP_AUTH_DATA` form-encoded key completeness without making network calls.
#[must_use]
pub fn validate_gp_auth_locally(raw: &str) -> (bool, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (
            false,
            "GP_AUTH_DATA missing from .env or environment".to_owned(),
        );
    }
    let auth_map = parse_auth_data_map(trimmed);
    let missing = missing_auth_keys(&auth_map);
    let email = auth_map
        .get("Email")
        .filter(|v| !v.trim().is_empty())
        .cloned();
    if missing.is_empty() {
        let detail = match email {
            Some(addr) => format!("Token configured ({addr})"),
            None => "Mobile auth token configured".to_owned(),
        };
        (true, detail)
    } else {
        (
            false,
            format!("GP_AUTH_DATA missing: {}", missing.join(", ")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete_auth_str() -> String {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|k| {
                if *k == "Email" {
                    "Email=test%40example.com".to_owned()
                } else {
                    format!("{k}=v")
                }
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    #[test]
    fn validate_gp_auth_locally_checks_required_keys_and_extracts_email() {
        assert!(!validate_gp_auth_locally("").0);
        let partial = "androidId=1&Email=user%40example.com";
        let (ok, detail) = validate_gp_auth_locally(partial);
        assert!(!ok);
        assert!(detail.contains("missing"));

        let full = complete_auth_str();
        let (ok_full, detail_full) = validate_gp_auth_locally(&full);
        assert!(ok_full);
        assert!(detail_full.contains("test@example.com"));
    }

    #[test]
    fn validate_gp_auth_locally_rejects_trailing_empty_override_and_whitespace_values() {
        let full = complete_auth_str();
        let trailing_empty = format!("{full}&Token=");
        let (ok_empty, detail_empty) = validate_gp_auth_locally(&trailing_empty);
        assert!(!ok_empty);
        assert!(detail_empty.contains("Token"));

        let whitespace_token = format!("{full}&Token=%20%09");
        let (ok_ws, detail_ws) = validate_gp_auth_locally(&whitespace_token);
        assert!(!ok_ws);
        assert!(detail_ws.contains("Token"));
    }
}
