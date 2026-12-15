//! Sino-Vietnamese reading lookup via `hvdic.thivien.net` and CLI output formatting.

use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Error returned when parsing a [`HanMode`] string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("hanmode must be 'trad' or 'simp', got {0:?}")]
pub struct ParseHanModeError(pub String);

/// Chinese character script selector for reverse Sino-Vietnamese lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HanMode {
    Trad,
    Simp,
}

impl HanMode {
    /// Return the wire form expected by `hvdic.thivien.net`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trad => "trad",
            Self::Simp => "simp",
        }
    }
}

impl fmt::Display for HanMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HanMode {
    type Err = ParseHanModeError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "trad" => Ok(Self::Trad),
            "simp" => Ok(Self::Simp),
            other => Err(ParseHanModeError(other.to_owned())),
        }
    }
}

/// Single token entry from a forward (`trans`) Sino-Vietnamese lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HanTokenEntry {
    pub t: Option<i64>,
    pub input: String,
    pub readings: Vec<String>,
}

/// Forward Sino-Vietnamese transcript response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HanTranscriptResult {
    pub input: String,
    pub result: Vec<HanTokenEntry>,
    pub text: String,
    pub unmatched: Vec<String>,
}

/// Single token entry from a reverse (`han`) Sino-Vietnamese lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseTokenEntry {
    pub t: Option<i64>,
    pub syllable: String,
    pub candidates: Vec<String>,
}

/// Reverse Sino-Vietnamese Han candidate response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseHanResult {
    pub input: String,
    pub hanmode: HanMode,
    pub result: Vec<ReverseTokenEntry>,
    pub unmatched: Vec<String>,
}

/// Request payload for Sino-Vietnamese lookup actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinoLookupReq {
    pub text: String,
    #[serde(default)]
    pub reverse: bool,
    #[serde(default)]
    pub hanmode: Option<HanMode>,
}

/// Typed response DTO for forward or reverse Sino-Vietnamese lookups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SinoLookupRespDto {
    Forward(HanTranscriptResult),
    Reverse(ReverseHanResult),
}

/// Upstream transcript API endpoint.
pub const API_URL: &str = "https://hvdic.thivien.net/transcript-query.json.php";
/// Request timeout in seconds.
pub const TIMEOUT_SECS: u64 = 15;
/// Upstream dictionary token type representing a matched character or syllable.
pub const TOKEN_MATCHED: i64 = 3;

/// Errors returned by Sino-Vietnamese lookup helpers.
#[derive(Debug, thiserror::Error)]
pub enum SinoVietnameseError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("hvdic.thivien.net is unavailable: {0}")]
    UpstreamUnavailable(#[from] reqwest::Error),
    #[error("{0}")]
    UpstreamError(String),
}

impl From<ParseHanModeError> for SinoVietnameseError {
    fn from(err: ParseHanModeError) -> Self {
        Self::InvalidInput(err.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct UpstreamResponse {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    result: Option<Vec<UpstreamToken>>,
}

#[derive(Debug, Deserialize)]
struct UpstreamToken {
    #[serde(default)]
    t: Option<i64>,
    #[serde(default)]
    i: String,
    #[serde(default)]
    o: Option<RawReadings>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawReadings {
    List(Vec<String>),
    ByViews {
        #[serde(default)]
        by_views: Vec<String>,
    },
    Other(serde::de::IgnoredAny),
}

impl RawReadings {
    fn into_non_empty(self) -> Vec<String> {
        let items = match self {
            Self::List(arr) => arr,
            Self::ByViews { by_views } => by_views,
            Self::Other(_) => return Vec::new(),
        };
        items.into_iter().filter(|s| !s.is_empty()).collect()
    }
}

fn validate_text(text: &str) -> Result<(), SinoVietnameseError> {
    if text.trim().is_empty() {
        return Err(SinoVietnameseError::InvalidInput(
            "text must not be blank".to_owned(),
        ));
    }
    Ok(())
}

fn extract_upstream_tokens(
    resp: UpstreamResponse,
) -> Result<Vec<UpstreamToken>, SinoVietnameseError> {
    if resp.message.as_deref() != Some("OK") {
        let detail = resp
            .message
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or("unknown upstream error")
            .to_owned();
        return Err(SinoVietnameseError::UpstreamError(detail));
    }
    resp.result.ok_or_else(|| {
        SinoVietnameseError::UpstreamError(
            "hvdic.thivien.net returned an unexpected payload".to_owned(),
        )
    })
}

fn build_han_result(
    text: &str,
    resp: UpstreamResponse,
) -> Result<HanTranscriptResult, SinoVietnameseError> {
    let raw_items = extract_upstream_tokens(resp)?;
    let mut entries = Vec::new();
    let mut matched = Vec::new();
    let mut unmatched = Vec::new();

    for item in raw_items {
        let readings = item.o.map_or_default(RawReadings::into_non_empty);
        if item.t == Some(TOKEN_MATCHED) && !readings.is_empty() {
            matched.push(readings[0].clone());
        } else if !item.i.trim().is_empty() {
            unmatched.push(item.i.clone());
        }
        entries.push(HanTokenEntry {
            t: item.t,
            input: item.i,
            readings,
        });
    }

    Ok(HanTranscriptResult {
        input: text.to_owned(),
        result: entries,
        text: matched.join(" "),
        unmatched,
    })
}

fn build_reverse_result(
    text: &str,
    hanmode: HanMode,
    resp: UpstreamResponse,
) -> Result<ReverseHanResult, SinoVietnameseError> {
    let raw_items = extract_upstream_tokens(resp)?;
    let mut entries = Vec::new();
    let mut unmatched = Vec::new();

    for item in raw_items {
        let candidates = item.o.map_or_default(RawReadings::into_non_empty);
        let is_matched = item.t == Some(TOKEN_MATCHED) && !candidates.is_empty();
        if !is_matched && !item.i.trim().is_empty() {
            unmatched.push(item.i.clone());
        }
        entries.push(ReverseTokenEntry {
            t: item.t,
            syllable: item.i,
            candidates,
        });
    }

    Ok(ReverseHanResult {
        input: text.to_owned(),
        hanmode,
        result: entries,
        unmatched,
    })
}

/// Build a [`HanTranscriptResult`] from raw upstream JSON text.
pub fn build_han_result_from_payload(
    text: &str,
    raw_json: &str,
) -> Result<HanTranscriptResult, SinoVietnameseError> {
    let resp: UpstreamResponse = serde_json::from_str(raw_json).map_err(|err| {
        SinoVietnameseError::UpstreamError(format!(
            "hvdic.thivien.net returned an unexpected payload: {err}"
        ))
    })?;
    build_han_result(text, resp)
}

/// Build a [`ReverseHanResult`] from raw upstream JSON text.
pub fn build_reverse_result_from_payload(
    text: &str,
    hanmode: HanMode,
    raw_json: &str,
) -> Result<ReverseHanResult, SinoVietnameseError> {
    let resp: UpstreamResponse = serde_json::from_str(raw_json).map_err(|err| {
        SinoVietnameseError::UpstreamError(format!(
            "hvdic.thivien.net returned an unexpected payload: {err}"
        ))
    })?;
    build_reverse_result(text, hanmode, resp)
}

static HVDIC_CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();

fn hv_client() -> Result<&'static reqwest::blocking::Client, SinoVietnameseError> {
    if let Some(client) = HVDIC_CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(TIMEOUT_SECS))
        .build()?;
    Ok(HVDIC_CLIENT.get_or_init(|| client))
}

fn query_upstream(
    mode: &str,
    text: &str,
    hanmode: Option<HanMode>,
) -> Result<UpstreamResponse, SinoVietnameseError> {
    let client = hv_client()?;

    let mut form = vec![("mode", mode), ("lang", "1"), ("input", text)];
    if let Some(hm) = hanmode {
        form.push(("hanmode", hm.as_str()));
    }

    let response = client
        .post(API_URL)
        .form(&form)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)?;

    Ok(response.json::<UpstreamResponse>()?)
}

/// Convert each Chinese character to its Sino-Vietnamese reading via `hvdic.thivien.net`.
pub fn han_to_sino_vietnamese(text: &str) -> Result<HanTranscriptResult, SinoVietnameseError> {
    validate_text(text)?;
    let resp = query_upstream("trans", text, None)?;
    build_han_result(text, resp)
}

/// List Chinese character candidates for each Sino-Vietnamese syllable via `hvdic.thivien.net`.
pub fn sino_vietnamese_to_han(
    text: &str,
    hanmode: HanMode,
) -> Result<ReverseHanResult, SinoVietnameseError> {
    validate_text(text)?;
    let resp = query_upstream("han", text, Some(hanmode))?;
    build_reverse_result(text, hanmode, resp)
}

/// Format a forward lookup result as a readable multi-line CLI summary.
#[must_use]
pub fn format_han_result(payload: &HanTranscriptResult) -> String {
    let mut lines = Vec::new();
    lines.push(if payload.text.is_empty() {
        "(no readings)".to_owned()
    } else {
        payload.text.clone()
    });
    for entry in &payload.result {
        if entry.t == Some(TOKEN_MATCHED) && !entry.readings.is_empty() {
            lines.push(format!("  {}: {}", entry.input, entry.readings.join(", ")));
        } else if !entry.input.trim().is_empty() {
            lines.push(format!("  {}: (unmatched)", entry.input));
        }
    }
    if !payload.unmatched.is_empty() {
        lines.push(format!("unmatched: {}", payload.unmatched.join(", ")));
    }
    lines.join("\n")
}

/// Format a reverse lookup result as a readable multi-line CLI summary.
#[must_use]
pub fn format_reverse_result(payload: &ReverseHanResult) -> String {
    let mut lines = Vec::new();
    for entry in &payload.result {
        if entry.t == Some(TOKEN_MATCHED) && !entry.candidates.is_empty() {
            lines.push(format!(
                "  {}: {}",
                entry.syllable,
                entry.candidates.join(", ")
            ));
        } else if !entry.syllable.trim().is_empty() {
            lines.push(format!("  {}: (unmatched)", entry.syllable));
        }
    }
    if !payload.unmatched.is_empty() {
        lines.push(format!("unmatched: {}", payload.unmatched.join(", ")));
    }
    lines.join("\n")
}
