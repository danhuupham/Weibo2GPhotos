use std::sync::LazyLock;

use regex::{Captures, Regex};

const MAX_ERR_CHARS: usize = 300;

// Query values can contain semicolons, brackets, parentheses and apostrophes.
// Do not treat these as boundaries: a later token could otherwise escape the
// redaction. Whitespace, raw double quotes and angle brackets delimit URLs in
// diagnostic prose. Strip the query through the end of that token.
static URL_QUERY_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::compile_regex(r#"(?i)(https?://[^\s"<>?#]+)\?[^\s"<>]*"#));

static UPLOAD_ID_PARAM_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::compile_regex(r#"(?i)([?&]upload_id=)[^&\s"<>]+"#));

static SCOTTY_SESSION_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(r"(?i)(https?://photosdata-pa\.googleapis\.com)/\d+/\d+\b")
});

/// Strip URL query strings, redact `upload_id` params, and collapse Scotty session IDs.
#[must_use]
pub fn redact_url_query(text: &str) -> String {
    let step1 = URL_QUERY_RE.replace_all(text, |caps: &Captures<'_>| {
        // Retain trailing prose punctuation, never the query itself.
        let suffix = trailing_punctuation(&caps[0]);
        format!("{}{suffix}", &caps[1])
    });
    let step2 = UPLOAD_ID_PARAM_RE.replace_all(&step1, |caps: &Captures<'_>| {
        format!("{}<redacted>{}", &caps[1], trailing_punctuation(&caps[0]))
    });
    SCOTTY_SESSION_PATH_RE
        .replace_all(&step2, "$1/<session>")
        .into_owned()
}

fn trailing_punctuation(text: &str) -> &str {
    &text[text
        .trim_end_matches([')', ']', '}', ';', ',', '.', '\''])
        .len()..]
}

/// Collapse whitespace, redact URLs/Scotty paths, and cap at 300 chars.
#[must_use]
pub fn compact_error_text(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = redact_url_query(&collapsed);
    if redacted.chars().count() > MAX_ERR_CHARS {
        let mut out: String = redacted.chars().take(MAX_ERR_CHARS - 3).collect();
        out.push_str("...");
        out
    } else {
        redacted
    }
}
