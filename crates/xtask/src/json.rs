//! JSON output for `xtask` machine-readable gate/docs reports.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct StepRecord {
    pub(crate) name: String,
    pub(crate) status: StepStatus,
    pub(crate) elapsed_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
}

#[derive(Serialize)]
struct GatePayload<'a> {
    ok: bool,
    fast: bool,
    total_ms: u128,
    steps: &'a [StepRecord],
}

#[derive(Serialize)]
struct DocsIssue<'a> {
    file: &'a str,
    line: usize,
    message: &'a str,
}

#[derive(Serialize)]
struct DocsPayload<'a> {
    ok: bool,
    files_checked: usize,
    elapsed_ms: u128,
    issues: Vec<DocsIssue<'a>>,
}

pub(crate) fn format_gate_json(
    ok: bool,
    fast: bool,
    total_ms: u128,
    steps: &[StepRecord],
) -> String {
    serde_json::to_string(&GatePayload {
        ok,
        fast,
        total_ms,
        steps,
    })
    .unwrap_or_default()
}

pub(crate) fn format_docs_json(
    files_checked: usize,
    elapsed_ms: u128,
    issues: &[(String, usize, String)],
) -> String {
    let payload = DocsPayload {
        ok: issues.is_empty(),
        files_checked,
        elapsed_ms,
        issues: issues
            .iter()
            .map(|(file, line, message)| DocsIssue {
                file,
                line: *line,
                message,
            })
            .collect(),
    };
    serde_json::to_string(&payload).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{StepRecord, StepStatus, format_docs_json, format_gate_json};

    #[test]
    fn formats_gate_summary_json() {
        let steps = vec![
            StepRecord {
                name: "fmt".to_owned(),
                status: StepStatus::Passed,
                elapsed_ms: 420,
                detail: None,
            },
            StepRecord {
                name: "clippy".to_owned(),
                status: StepStatus::Failed,
                elapsed_ms: 910,
                detail: Some("warning: \"unused\"".to_owned()),
            },
        ];
        let json = format_gate_json(false, true, 1330, &steps);
        assert!(json.contains("\"ok\":false"));
        assert!(json.contains("\"fast\":true"));
        assert!(json.contains("\"detail\":\"warning: \\\"unused\\\"\""));
        // Steps without a detail omit the field entirely.
        assert_eq!(json.matches("\"detail\"").count(), 1);
    }

    #[test]
    fn formats_docs_json() {
        let issues = vec![("README.md".to_owned(), 12, "missing target".to_owned())];
        let json = format_docs_json(5, 18, &issues);
        assert!(json.contains("\"ok\":false"));
        assert!(json.contains("\"files_checked\":5"));
        assert!(json.contains("\"line\":12"));
    }
}
