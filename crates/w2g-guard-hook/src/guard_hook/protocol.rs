use std::io::{self, Read};

use serde::{Deserialize, Serialize};

use super::evaluate_hook_payload;

/// Hook policy decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Deny,
    ForceAsk,
}

/// Evaluated verdict emitted on stdout by the `PreToolUse` hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub decision: Decision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Verdict {
    #[must_use]
    pub const fn allow() -> Self {
        Self {
            decision: Decision::Allow,
            reason: None,
        }
    }
    #[must_use]
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            decision: Decision::Deny,
            reason: Some(reason.into()),
        }
    }
    #[must_use]
    pub fn force_ask(reason: impl Into<String>) -> Self {
        Self {
            decision: Decision::ForceAsk,
            reason: Some(reason.into()),
        }
    }
}

/// Typed `PreToolUse` payload deserialized from stdin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HookPayload {
    pub cwd: Option<std::path::PathBuf>,
    #[serde(rename = "toolCall")]
    pub tool_call: Option<HookToolCall>,
    #[serde(rename = "tool_name")]
    pub tool_name: Option<String>,
    #[serde(rename = "tool_input")]
    pub tool_input: Option<HookToolArgs>,
}

/// Inner `toolCall` descriptor of a [`HookPayload`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HookToolCall {
    pub name: Option<String>,
    pub args: Option<HookToolArgs>,
}

/// Tool arguments subset inspected by [`evaluate_hook_payload`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct HookToolArgs {
    #[serde(alias = "workdir")]
    pub cwd: Option<std::path::PathBuf>,
    #[serde(
        rename = "Path",
        alias = "path",
        alias = "file_path",
        alias = "filePath",
        alias = "TargetFile",
        alias = "AbsolutePath"
    )]
    pub path: Option<String>,
    // `code` carries JavaScript for execute-style tools; the shell
    // scanner applied to it below is best-effort for JS text.
    #[serde(
        rename = "CommandLine",
        alias = "commandLine",
        alias = "command",
        alias = "cmd",
        alias = "patchText",
        alias = "code"
    )]
    pub command_line: Option<String>,
    #[serde(rename = "pattern", alias = "Pattern", alias = "query")]
    pub pattern: Option<String>,
}

/// Evaluate raw JSON string from stdin, defaulting to `allow` on empty JSON.
#[must_use]
pub fn evaluate_hook_json_str(raw: &str) -> Verdict {
    if raw.trim().is_empty() {
        return Verdict::allow();
    }
    match serde_json::from_str::<HookPayload>(raw) {
        Ok(payload) => evaluate_hook_payload(&payload),
        Err(_) => Verdict::force_ask("Malformed hook payload JSON; confirm before proceeding."),
    }
}

/// Read hook payload JSON from stdin and write the decision JSON to stdout.
#[must_use]
pub fn run_guard_hook_stdio() -> i32 {
    let mut raw = String::new();
    let _ = io::stdin().read_to_string(&mut raw);
    let verdict = evaluate_hook_json_str(&raw);
    if let Ok(json) = serde_json::to_string(&verdict) {
        println!("{json}");
    }
    0
}
