//! Google Photos mobile `GP_AUTH_DATA` validation and normalization helpers.

use std::collections::HashMap;
use std::fmt;

use url::form_urlencoded;
use w2g_core::credentials::MAX_KEYRING_SECRET_BYTES;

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

/// Return the decoded `Email` field from a `GP_AUTH_DATA` payload when present and non-empty.
#[must_use]
pub fn extract_gp_auth_email(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_auth_data_map(trimmed)
        .remove("Email")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The result of inspecting the required fields on this device, not a provider login.
pub enum LocalTokenStatus {
    NotConfigured,
    MissingFields(Vec<&'static str>),
    Configured { email: Option<String> },
}

/// Inspect the saved token without contacting Google or exposing credential values.
/// Only the optional account identifier and the names of missing fields are returned.
#[must_use]
pub fn inspect_gp_auth_locally(raw: &str) -> LocalTokenStatus {
    if raw.trim().is_empty() {
        return LocalTokenStatus::NotConfigured;
    }
    let mut fields = parse_auth_data_map(raw.trim());
    let missing = missing_auth_keys(&fields);
    if missing.is_empty() {
        LocalTokenStatus::Configured {
            email: fields.remove("Email").filter(|v| !v.trim().is_empty()),
        }
    } else {
        LocalTokenStatus::MissingFields(missing)
    }
}

/// Validate `GP_AUTH_DATA` form-encoded key completeness without making network calls.
#[must_use]
pub fn validate_gp_auth_locally(raw: &str) -> (bool, String) {
    match inspect_gp_auth_locally(raw) {
        LocalTokenStatus::NotConfigured => (false, "GP_AUTH_DATA not configured".to_owned()),
        LocalTokenStatus::MissingFields(keys) => {
            (false, format!("GP_AUTH_DATA missing: {}", keys.join(", ")))
        }
        LocalTokenStatus::Configured { email: Some(addr) } => {
            (true, format!("Token configured ({addr})"))
        }
        LocalTokenStatus::Configured { email: None } => {
            (true, "Mobile auth token configured".to_owned())
        }
    }
}

/// Normalized `GP_AUTH_DATA` payload retaining only [`REQUIRED_AUTH_KEYS`].
#[derive(Clone, PartialEq, Eq)]
pub struct NormalizedGpAuthData {
    /// Canonical `application/x-www-form-urlencoded` string with only required fields.
    pub serialized: String,
    /// Decoded Google account email extracted from the `Email` field.
    pub email: Option<String>,
    /// Number of extra non-required keys stripped during normalization.
    pub dropped_count: usize,
}

impl fmt::Debug for NormalizedGpAuthData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedGpAuthData")
            .field("email", &self.email)
            .field("dropped_count", &self.dropped_count)
            .field("bytes", &self.serialized.len())
            .finish()
    }
}

fn strip_matching_outer_quotes(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
            return inner.trim();
        }
    }
    s
}

/// Validate and normalize `raw` into canonical [`REQUIRED_AUTH_KEYS`] form for OS keyring storage.
///
/// Accepts empty text (`Ok(None)`), a raw query string, or a pasted `GP_AUTH_DATA=...` line.
/// Never echoes raw token values in error messages.
pub fn normalize_gp_auth_data(raw: &str) -> Result<Option<NormalizedGpAuthData>, String> {
    const PREFIX: &str = "gp_auth_data=";

    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|c| c.is_ascii_control()) {
        return Err("GP_AUTH_DATA cannot contain control characters or newlines.".to_owned());
    }

    let mut body = strip_matching_outer_quotes(trimmed);
    if body
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        body = strip_matching_outer_quotes(body.get(PREFIX.len()..).unwrap_or("").trim());
    }
    if body.is_empty() {
        return Ok(None);
    }

    let auth_map = parse_auth_data_map(body);
    let missing = missing_auth_keys(&auth_map);
    if !missing.is_empty() {
        return Err(format!(
            "GP_AUTH_DATA missing required key(s): {}",
            missing.join(", ")
        ));
    }

    let dropped_count = auth_map
        .keys()
        .filter(|k| !REQUIRED_AUTH_KEYS.contains(&k.as_str()))
        .count();
    let email = auth_map
        .get("Email")
        .filter(|v| !v.trim().is_empty())
        .cloned();

    let mut form_encoder = form_urlencoded::Serializer::new(String::new());
    for key in REQUIRED_AUTH_KEYS {
        if let Some(val) = auth_map.get(key) {
            form_encoder.append_pair(key, val);
        }
    }
    let serialized = form_encoder.finish();
    if serialized.len() > MAX_KEYRING_SECRET_BYTES {
        return Err(format!(
            "GP_AUTH_DATA is {} bytes, exceeding the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit.",
            serialized.len()
        ));
    }

    Ok(Some(NormalizedGpAuthData {
        serialized,
        email,
        dropped_count,
    }))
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

    #[test]
    fn normalize_gp_auth_data_strips_extra_keys_and_assignment_prefix() {
        assert_eq!(normalize_gp_auth_data("   ").unwrap(), None);
        assert_eq!(normalize_gp_auth_data("GP_AUTH_DATA=\"\"").unwrap(), None);

        let full = complete_auth_str();
        let noisy = format!("GP_AUTH_DATA=\"{full}&extra_param=ignored&debug=1\"");
        let norm = normalize_gp_auth_data(&noisy).unwrap().unwrap();
        assert_eq!(norm.email.as_deref(), Some("test@example.com"));
        assert_eq!(norm.dropped_count, 2);
        assert!(!norm.serialized.contains("extra_param"));
        assert!(!norm.serialized.contains("debug=1"));
        assert!(validate_gp_auth_locally(&norm.serialized).0);
        assert!(!format!("{norm:?}").contains("Token=v"));

        let bad_ctrl = format!("{full}\nINJECT=1");
        assert!(normalize_gp_auth_data(&bad_ctrl).is_err());

        let huge = format!("{full}&Token=SecretMarker_{}", "a".repeat(3000));
        let err = normalize_gp_auth_data(&huge).expect_err("oversized payload must fail");
        assert!(!err.contains("SecretMarker"));
    }
}
