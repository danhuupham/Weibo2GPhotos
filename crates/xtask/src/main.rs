//! Cross-shell developer task runner, quality gate, git hooks, and docs validator for `Weibo2GPhotos`.

#![forbid(unsafe_code)]

mod check_docs;
mod check_docs_guards;
mod check_fixtures;
mod check_versions;
mod hooks;
mod json;
#[cfg(test)]
mod layer_deps;
mod runner;
mod staged;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod workspace_guards;

use std::env;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use crate::hooks::{check_forbidden_staged_files, normalize_working_tree_lf, run_commit_msg_cmd};
use crate::json::{StepRecord, StepStatus, format_docs_json, format_gate_json};
use crate::runner::{
    cargo_bin, command_exists, format_elapsed, run_step_command, workspace_root, write_stderr_line,
    write_stdout_line,
};
use crate::staged::{StagedPlan, classify_staged_files, collect_staged_files};

const HELP_TEXT: &str = "\
Usage: cargo xtask <command> [options]

Commands:
  gate [--fast | --checks-only | --tests-only] [--json]
                          Run the workspace quality gate or one CI job
  pre-commit              Guard staged paths, normalize LF, and run fast staged checks
  commit-msg <file>       Validate Conventional Commits subject in a git commit-msg file
  check-docs [--json]     Validate links, anchors, source paths, crate table, and index
  check-fixtures          Flag private album labels/UIDs/media IDs in tests, docs, and skills
  demo [scenario]         Open Studio offline (empty, normal, large, errors, edge)
  check-versions          Check stable Rust and locked dependencies online
  help                    Show this help message

Cargo aliases (configured in .cargo/config.toml):
  cargo gate | cargo check-versions | cargo check-docs | cargo nt";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        write_stdout_line(HELP_TEXT);
        return ExitCode::SUCCESS;
    };

    if matches!(cmd, "-h" | "--help" | "help") {
        write_stdout_line(HELP_TEXT);
        return ExitCode::SUCCESS;
    }
    if cmd == "commit-msg" {
        return run_commit_msg_cmd(&args[1..]);
    }

    let root = match workspace_root() {
        Ok(dir) => dir,
        Err(err) => {
            write_stderr_line(&format!("xtask: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match cmd {
        "demo" => {
            let status = std::process::Command::new(cargo_bin())
                .current_dir(&root)
                .args([
                    "run",
                    "--locked",
                    "-p",
                    "weibo2gphotos",
                    "--features",
                    "studio-demo",
                    "--example",
                    "studio-demo",
                    "--",
                ])
                .args(&args[1..])
                .status();
            match status {
                Ok(code) if code.success() => ExitCode::SUCCESS,
                Ok(_) => ExitCode::FAILURE,
                Err(error) => {
                    write_stderr_line(&format!("demo: {error}"));
                    ExitCode::FAILURE
                }
            }
        }
        "gate" => run_gate(&root, &args[1..]),
        "pre-commit" => run_pre_commit(&root),
        "check-docs" => run_check_docs_cmd(&root, &args[1..]),
        "check-fixtures" => run_check_fixtures_cmd(&root, &args[1..]),
        "check-versions" => {
            if let Some(arg) = args.get(1) {
                if matches!(arg.as_str(), "-h" | "--help") {
                    write_stdout_line("Usage: cargo check-versions");
                    return ExitCode::SUCCESS;
                }
                write_stderr_line(&format!("check-versions: unknown flag `{arg}`"));
                return ExitCode::FAILURE;
            }
            if let Err(err) = check_versions::run(&root) {
                write_stderr_line(&format!("check-versions: {err}"));
                return ExitCode::FAILURE;
            }
            write_stdout_line("check-versions: stable Rust and dependencies are current");
            ExitCode::SUCCESS
        }
        other => {
            write_stderr_line(&format!("xtask: unknown command `{other}`\n\n{HELP_TEXT}"));
            ExitCode::FAILURE
        }
    }
}

struct GateStep {
    name: &'static str,
    kind: GateStepKind,
}

enum GateStepKind {
    Cargo {
        args: Vec<&'static str>,
        extra_env: Vec<(&'static str, &'static str)>,
    },
    Program {
        program: &'static str,
        args: Vec<&'static str>,
        missing_hint: &'static str,
    },
    CheckDocs,
    CheckFixtures,
}

impl GateStep {
    fn cargo(name: &'static str, args: Vec<&'static str>) -> Self {
        Self {
            name,
            kind: GateStepKind::Cargo {
                args,
                extra_env: Vec::new(),
            },
        }
    }

    fn cargo_with_env(
        name: &'static str,
        args: Vec<&'static str>,
        extra_env: Vec<(&'static str, &'static str)>,
    ) -> Self {
        Self {
            name,
            kind: GateStepKind::Cargo { args, extra_env },
        }
    }

    fn fmt() -> Self {
        Self::cargo("fmt", vec!["fmt", "--all", "--", "--check"])
    }

    fn clippy() -> Self {
        Self::cargo(
            "clippy",
            vec![
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        )
    }

    fn clippy_core_no_default() -> Self {
        Self::cargo(
            "clippy-core-no-default",
            vec![
                "clippy",
                "-p",
                "w2g-core",
                "--no-default-features",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        )
    }

    fn doc() -> Self {
        Self::cargo_with_env(
            "doc",
            vec!["doc", "--workspace", "--no-deps"],
            vec![("RUSTDOCFLAGS", "-D warnings")],
        )
    }

    fn machete() -> Self {
        Self {
            name: "machete",
            kind: GateStepKind::Program {
                program: "cargo-machete",
                args: Vec::new(),
                missing_hint: "cargo-machete is not installed; run: cargo binstall -y cargo-machete",
            },
        }
    }

    fn deny(offline: bool) -> Self {
        let mut args = vec!["check", "--hide-inclusion-graph"];
        if offline {
            args.insert(0, "--offline");
        }
        Self {
            name: "deny",
            kind: GateStepKind::Program {
                program: "cargo-deny",
                args,
                missing_hint: "cargo-deny is not installed; run: cargo binstall -y cargo-deny",
            },
        }
    }

    fn rust_test(use_nextest: bool) -> Self {
        if use_nextest {
            Self::cargo("rust-test", vec!["nextest", "run", "--workspace"])
        } else {
            Self::cargo("rust-test", vec!["test", "--workspace"])
        }
    }

    fn rust_doctest() -> Self {
        Self::cargo_with_env(
            "rust-doctest",
            vec!["test", "--workspace", "--doc"],
            vec![("RUSTDOCFLAGS", "-D warnings")],
        )
    }

    const fn check_docs() -> Self {
        Self {
            name: "check-docs",
            kind: GateStepKind::CheckDocs,
        }
    }

    const fn check_fixtures() -> Self {
        Self {
            name: "check-fixtures",
            kind: GateStepKind::CheckFixtures,
        }
    }
}

fn cargo_net_offline() -> bool {
    env::var("CARGO_NET_OFFLINE").is_ok_and(|v| v.eq_ignore_ascii_case("true") || v.trim() == "1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateMode {
    Full,
    Fast,
    ChecksOnly,
    TestsOnly,
}

fn build_gate_steps(mode: GateMode) -> Vec<GateStep> {
    build_gate_steps_with(mode, command_exists("cargo-nextest"), cargo_net_offline())
}

fn build_gate_steps_with(mode: GateMode, has_nextest: bool, offline: bool) -> Vec<GateStep> {
    let mut steps = Vec::new();
    if mode != GateMode::TestsOnly {
        steps.extend([GateStep::fmt(), GateStep::clippy()]);
        if mode != GateMode::Fast {
            steps.extend([
                GateStep::clippy_core_no_default(),
                GateStep::doc(),
                GateStep::machete(),
            ]);
        }
    }

    if mode != GateMode::ChecksOnly {
        steps.push(GateStep::rust_test(has_nextest));
        if has_nextest && mode != GateMode::Fast {
            steps.push(GateStep::rust_doctest());
        }
    }

    if mode != GateMode::TestsOnly {
        steps.extend([GateStep::check_docs(), GateStep::check_fixtures()]);
        if mode != GateMode::Fast {
            steps.push(GateStep::deny(offline));
        }
    }
    steps
}

fn execute_gate_step(root: &Path, step: &GateStep, capture: bool) -> StepRecord {
    match &step.kind {
        GateStepKind::Cargo { args, extra_env } => {
            let cargo = cargo_bin();
            let outcome = run_step_command(root, &cargo, args, extra_env, capture);
            StepRecord {
                name: step.name.to_owned(),
                status: if outcome.ok {
                    StepStatus::Passed
                } else {
                    StepStatus::Failed
                },
                elapsed_ms: outcome.elapsed_ms,
                detail: outcome.detail,
            }
        }
        GateStepKind::Program {
            program,
            args,
            missing_hint,
        } => {
            if !command_exists(program) {
                return StepRecord {
                    name: step.name.to_owned(),
                    status: StepStatus::Failed,
                    elapsed_ms: 0,
                    detail: Some((*missing_hint).to_owned()),
                };
            }
            let outcome = run_step_command(root, Path::new(program), args, &[], capture);
            StepRecord {
                name: step.name.to_owned(),
                status: if outcome.ok {
                    StepStatus::Passed
                } else {
                    StepStatus::Failed
                },
                elapsed_ms: outcome.elapsed_ms,
                detail: outcome.detail,
            }
        }
        GateStepKind::CheckDocs => run_check_docs_step(root, capture),
        GateStepKind::CheckFixtures => run_check_fixtures_step(root, capture),
    }
}

fn run_check_docs_step(root: &Path, quiet: bool) -> StepRecord {
    let started = Instant::now();
    match check_docs::run(root) {
        Ok(report) => {
            let elapsed_ms = started.elapsed().as_millis();
            if report.issues.is_empty() {
                if !quiet {
                    write_stdout_line(&format!("check-docs: {} files clean", report.files_checked));
                }
                StepRecord {
                    name: "check-docs".to_owned(),
                    status: StepStatus::Passed,
                    elapsed_ms,
                    detail: None,
                }
            } else {
                let mut lines = Vec::with_capacity(report.issues.len());
                for issue in &report.issues {
                    let msg = format!("{}:{}: {}", issue.file, issue.line, issue.message);
                    if !quiet {
                        write_stderr_line(&msg);
                    }
                    lines.push(msg);
                }
                StepRecord {
                    name: "check-docs".to_owned(),
                    status: StepStatus::Failed,
                    elapsed_ms,
                    detail: Some(lines.join("\n")),
                }
            }
        }
        Err(err) => StepRecord {
            name: "check-docs".to_owned(),
            status: StepStatus::Failed,
            elapsed_ms: started.elapsed().as_millis(),
            detail: Some(err),
        },
    }
}

fn run_check_fixtures_step(root: &Path, quiet: bool) -> StepRecord {
    let started = Instant::now();
    match check_fixtures::run(root) {
        Ok(report) => {
            let elapsed_ms = started.elapsed().as_millis();
            if report.issues.is_empty() {
                if !quiet {
                    write_stdout_line(&format!(
                        "check-fixtures: {} files clean",
                        report.files_checked
                    ));
                }
                StepRecord {
                    name: "check-fixtures".to_owned(),
                    status: StepStatus::Passed,
                    elapsed_ms,
                    detail: None,
                }
            } else {
                let mut lines = Vec::with_capacity(report.issues.len());
                for issue in &report.issues {
                    let msg = format!("{}:{}: {}", issue.file, issue.line, issue.message);
                    if !quiet {
                        write_stderr_line(&msg);
                    }
                    lines.push(msg);
                }
                StepRecord {
                    name: "check-fixtures".to_owned(),
                    status: StepStatus::Failed,
                    elapsed_ms,
                    detail: Some(lines.join("\n")),
                }
            }
        }
        Err(err) => StepRecord {
            name: "check-fixtures".to_owned(),
            status: StepStatus::Failed,
            elapsed_ms: started.elapsed().as_millis(),
            detail: Some(err),
        },
    }
}

fn run_check_fixtures_cmd(root: &Path, args: &[String]) -> ExitCode {
    if let Some(arg) = args.first() {
        return match arg.as_str() {
            "-h" | "--help" => {
                write_stdout_line("Usage: cargo xtask check-fixtures");
                ExitCode::SUCCESS
            }
            other => {
                write_stderr_line(&format!("xtask check-fixtures: unknown flag `{other}`"));
                ExitCode::FAILURE
            }
        };
    }

    let started = Instant::now();
    match check_fixtures::run(root) {
        Ok(report) => {
            if report.issues.is_empty() {
                write_stdout_line(&format!(
                    "check-fixtures: OK ({} files checked in {})",
                    report.files_checked,
                    format_elapsed(started.elapsed().as_millis())
                ));
                ExitCode::SUCCESS
            } else {
                for issue in &report.issues {
                    write_stderr_line(&format!("{}:{}: {}", issue.file, issue.line, issue.message));
                }
                write_stderr_line(&format!(
                    "check-fixtures: FAILED ({} issue(s) across {} files checked in {})",
                    report.issues.len(),
                    report.files_checked,
                    format_elapsed(started.elapsed().as_millis())
                ));
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            write_stderr_line(&format!("check-fixtures: {err}"));
            ExitCode::FAILURE
        }
    }
}

fn run_gate(root: &Path, args: &[String]) -> ExitCode {
    let mut mode = GateMode::Full;
    let mut json_mode = false;
    for arg in args {
        let selected = match arg.as_str() {
            "--fast" => GateMode::Fast,
            "--checks-only" => GateMode::ChecksOnly,
            "--tests-only" => GateMode::TestsOnly,
            "--json" => {
                json_mode = true;
                continue;
            }
            "-h" | "--help" => {
                write_stdout_line(
                    "Usage: cargo gate [--fast | --checks-only | --tests-only] [--json]",
                );
                return ExitCode::SUCCESS;
            }
            other => {
                write_stderr_line(&format!("xtask gate: unknown flag `{other}`"));
                return ExitCode::FAILURE;
            }
        };
        if mode != GateMode::Full && mode != selected {
            write_stderr_line(
                "xtask gate: choose only one of --fast, --checks-only or --tests-only",
            );
            return ExitCode::FAILURE;
        }
        mode = selected;
    }

    let started = Instant::now();
    let steps = build_gate_steps(mode);
    let mut records = Vec::with_capacity(steps.len());
    let mut failed = false;

    for step in &steps {
        if failed {
            records.push(StepRecord {
                name: step.name.to_owned(),
                status: StepStatus::Skipped,
                elapsed_ms: 0,
                detail: None,
            });
            continue;
        }
        if !json_mode {
            write_stdout_line(&format!("==> gate: {}", step.name));
        }
        let rec = execute_gate_step(root, step, json_mode);
        if rec.status == StepStatus::Failed {
            failed = true;
            if !json_mode {
                let detail = rec.detail.as_deref().unwrap_or("step failed");
                write_stderr_line(&format!(
                    "FAIL {} ({}): {detail}",
                    rec.name,
                    format_elapsed(rec.elapsed_ms)
                ));
            }
        } else if !json_mode {
            write_stdout_line(&format!(
                "PASS {} ({})",
                rec.name,
                format_elapsed(rec.elapsed_ms)
            ));
        }
        records.push(rec);
    }

    let total_ms = started.elapsed().as_millis();
    if json_mode {
        write_stdout_line(&format_gate_json(
            !failed,
            mode == GateMode::Fast,
            total_ms,
            &records,
        ));
    } else if failed {
        write_stderr_line(&format!("gate FAILED in {}", format_elapsed(total_ms)));
    } else {
        write_stdout_line(&format!("gate PASSED in {}", format_elapsed(total_ms)));
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn build_pre_commit_steps(plan: &StagedPlan) -> Vec<GateStep> {
    let mut steps = Vec::new();
    if plan.run_rust_suite() {
        steps.push(GateStep::fmt());
        steps.push(GateStep::clippy());
    }
    if plan.has_docs || plan.run_rust_suite() {
        steps.push(GateStep::check_docs());
        steps.push(GateStep::check_fixtures());
    }
    steps
}

fn run_pre_commit(root: &Path) -> ExitCode {
    write_stdout_line("pre-commit: forbidden staged files");
    if let Err(err) = check_forbidden_staged_files(root) {
        write_stderr_line(&format!("pre-commit: {err}"));
        return ExitCode::FAILURE;
    }

    write_stdout_line("pre-commit: eol normalize");
    if let Err(err) = normalize_working_tree_lf(root) {
        write_stderr_line(&format!("pre-commit: {err}"));
        return ExitCode::FAILURE;
    }

    let staged_files = match collect_staged_files(root, "ACMRD") {
        Ok(files) => files,
        Err(err) => {
            write_stderr_line(&format!("pre-commit: {err}"));
            return ExitCode::FAILURE;
        }
    };

    let plan = classify_staged_files(&staged_files);
    let steps = build_pre_commit_steps(&plan);
    if steps.is_empty() {
        write_stdout_line(&format!(
            "pre-commit: {} staged file(s); no Rust or doc checks required.",
            plan.total_files
        ));
        write_stdout_line("pre-commit: all checks passed.");
        return ExitCode::SUCCESS;
    }

    let started = Instant::now();
    for step in &steps {
        write_stdout_line(&format!("==> pre-commit: {}", step.name));
        let rec = execute_gate_step(root, step, false);
        if rec.status == StepStatus::Failed {
            let detail = rec.detail.as_deref().unwrap_or("step failed");
            write_stderr_line(&format!(
                "pre-commit: {} FAILED ({}): {detail}",
                rec.name,
                format_elapsed(rec.elapsed_ms)
            ));
            return ExitCode::FAILURE;
        }
        write_stdout_line(&format!(
            "pre-commit: {} OK ({})",
            rec.name,
            format_elapsed(rec.elapsed_ms)
        ));
    }
    write_stdout_line(&format!(
        "pre-commit: {} step(s) passed in {}",
        steps.len(),
        format_elapsed(started.elapsed().as_millis())
    ));
    ExitCode::SUCCESS
}

fn run_check_docs_cmd(root: &Path, args: &[String]) -> ExitCode {
    let mut json_mode = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                write_stdout_line("Usage: cargo check-docs [--json]");
                return ExitCode::SUCCESS;
            }
            other => {
                write_stderr_line(&format!("xtask check-docs: unknown flag `{other}`"));
                return ExitCode::FAILURE;
            }
        }
    }

    let started = Instant::now();
    match check_docs::run(root) {
        Ok(report) => {
            let elapsed_ms = started.elapsed().as_millis();
            if json_mode {
                let rows: Vec<(String, usize, String)> = report
                    .issues
                    .iter()
                    .map(|i| (i.file.clone(), i.line, i.message.clone()))
                    .collect();
                write_stdout_line(&format_docs_json(report.files_checked, elapsed_ms, &rows));
            } else if report.issues.is_empty() {
                write_stdout_line(&format!(
                    "check-docs: OK ({} files checked in {})",
                    report.files_checked,
                    format_elapsed(elapsed_ms)
                ));
            } else {
                for issue in &report.issues {
                    write_stderr_line(&format!("{}:{}: {}", issue.file, issue.line, issue.message));
                }
                write_stderr_line(&format!(
                    "check-docs: FAILED ({} issue(s) across {} files in {})",
                    report.issues.len(),
                    report.files_checked,
                    format_elapsed(elapsed_ms)
                ));
            }
            if report.issues.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            write_stderr_line(&format!("check-docs: {err}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GateMode, GateStepKind, build_gate_steps, build_gate_steps_with, build_pre_commit_steps,
    };
    use crate::staged::classify_staged_files;

    #[test]
    fn gate_steps_exclude_removed_bun_ui_steps() {
        for mode in [GateMode::Full, GateMode::Fast] {
            let names: Vec<&str> = build_gate_steps(mode).iter().map(|s| s.name).collect();
            assert!(!names.contains(&"ui-typecheck"), "{names:?}");
            assert!(!names.contains(&"ui-test"), "{names:?}");
            assert!(names.contains(&"fmt"), "{names:?}");
            assert!(names.contains(&"clippy"), "{names:?}");
            assert!(names.contains(&"check-docs"), "{names:?}");
            assert!(names.contains(&"check-fixtures"), "{names:?}");
        }
    }

    #[test]
    fn pre_commit_runs_check_docs_when_rust_changes_without_markdown() {
        let rust_plan = classify_staged_files(&["crates/w2g-core/src/lib.rs".to_owned()]);
        let rust_steps: Vec<&str> = build_pre_commit_steps(&rust_plan)
            .iter()
            .map(|s| s.name)
            .collect();
        assert!(
            rust_steps.contains(&"check-docs"),
            "expected check-docs in {rust_steps:?}"
        );
        assert!(
            rust_steps.contains(&"check-fixtures"),
            "expected check-fixtures in {rust_steps:?}"
        );
        assert!(!rust_steps.contains(&"ui-typecheck"));
        assert!(!rust_steps.contains(&"ui-test"));
    }

    #[test]
    fn pre_commit_runs_fast_checks_without_heavy_gate_steps() {
        let rust_plan = classify_staged_files(&["crates/w2g-core/src/lib.rs".to_owned()]);
        let steps: Vec<&str> = build_pre_commit_steps(&rust_plan)
            .iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(steps, vec!["fmt", "clippy", "check-docs", "check-fixtures"]);

        let docs_plan = classify_staged_files(&["docs/README.md".to_owned()]);
        let docs_steps: Vec<&str> = build_pre_commit_steps(&docs_plan)
            .iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(docs_steps, vec!["check-docs", "check-fixtures"]);
    }

    #[test]
    fn ci_jobs_cover_the_full_gate_exactly_once() {
        for has_nextest in [false, true] {
            let names = |mode| {
                build_gate_steps_with(mode, has_nextest, false)
                    .into_iter()
                    .map(|step| step.name)
                    .collect::<Vec<_>>()
            };
            let mut full = names(GateMode::Full);
            let mut jobs = names(GateMode::TestsOnly);
            assert_eq!(
                jobs,
                if has_nextest {
                    vec!["rust-test", "rust-doctest"]
                } else {
                    vec!["rust-test"]
                }
            );
            jobs.extend(names(GateMode::ChecksOnly));
            full.sort_unstable();
            jobs.sort_unstable();
            assert_eq!(jobs, full);
        }
    }

    #[test]
    fn gate_steps_exact_composition() {
        let names = |steps: &[super::GateStep]| steps.iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(
            names(&build_gate_steps_with(GateMode::Full, true, false)),
            vec![
                "fmt",
                "clippy",
                "clippy-core-no-default",
                "doc",
                "machete",
                "rust-test",
                "rust-doctest",
                "check-docs",
                "check-fixtures",
                "deny"
            ]
        );
        assert_eq!(
            names(&build_gate_steps_with(GateMode::Full, false, false)),
            vec![
                "fmt",
                "clippy",
                "clippy-core-no-default",
                "doc",
                "machete",
                "rust-test",
                "check-docs",
                "check-fixtures",
                "deny"
            ]
        );
        assert_eq!(
            names(&build_gate_steps_with(GateMode::Fast, true, false)),
            vec!["fmt", "clippy", "rust-test", "check-docs", "check-fixtures"]
        );
        assert_eq!(
            names(&build_gate_steps_with(GateMode::Fast, false, false)),
            vec!["fmt", "clippy", "rust-test", "check-docs", "check-fixtures"]
        );

        let with_nextest = build_gate_steps_with(GateMode::Full, true, false);
        let step = with_nextest.iter().find(|s| s.name == "rust-test").unwrap();
        assert!(
            matches!(&step.kind, GateStepKind::Cargo { args, .. } if args.first().is_some_and(|a| *a == "nextest"))
        );
        let without = build_gate_steps_with(GateMode::Full, false, false);
        let step = without.iter().find(|s| s.name == "rust-test").unwrap();
        assert!(
            matches!(&step.kind, GateStepKind::Cargo { args, .. } if args.first().is_some_and(|a| *a == "test"))
        );
        let deny = with_nextest.iter().find(|s| s.name == "deny").unwrap();
        assert!(
            matches!(&deny.kind, GateStepKind::Program { args, .. } if args == &["check", "--hide-inclusion-graph"])
        );
        let offline_steps = build_gate_steps_with(GateMode::Full, true, true);
        let deny = offline_steps.iter().find(|s| s.name == "deny").unwrap();
        assert!(
            matches!(&deny.kind, GateStepKind::Program { args, .. } if args == &["--offline", "check", "--hide-inclusion-graph"])
        );
    }
}
