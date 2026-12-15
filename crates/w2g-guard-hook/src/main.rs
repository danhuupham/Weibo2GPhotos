//! `PreToolUse` guard hook binary entry point.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(w2g_guard_hook::guard_hook::run_guard_hook_stdio() as u8)
}
