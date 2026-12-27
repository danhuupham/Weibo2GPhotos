//! Self-contained `PreToolUse` safety hook: evaluates `PreToolUse` JSON
//! (`toolCall` or `tool_name`/`tool_input`, `Path`/`path`/`file_path`
//! style aliases) for shell, file-write/edit, and file-read tools and
//! emits `{"decision":"allow"|"deny"|"force_ask", ...}`. The state
//! database (`state.sqlite3`) stays blocked outside CLI maintenance.

mod evaluate;
mod path_rules;
mod protocol;
mod shell_rules;

pub use evaluate::{evaluate_command_line, evaluate_hook_payload};
pub use protocol::{
    Decision, HookPayload, HookToolArgs, HookToolCall, Verdict, evaluate_hook_json_str,
    run_guard_hook_stdio,
};
