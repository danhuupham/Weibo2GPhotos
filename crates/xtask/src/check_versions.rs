//! Online CI check. Keep the local quality gate usable with an offline Cargo cache.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::runner::{cargo_bin, tail_output};

pub(crate) fn run(root: &Path) -> Result<(), String> {
    if crate::cargo_net_offline() {
        return Err("version checks require network access. Unset CARGO_NET_OFFLINE.".into());
    }
    let active = std::env::var("RUSTUP_TOOLCHAIN")
        .map_err(|err| format!("run cargo check-versions through rustup: {err}"))?;
    let rustup = Command::new("rustup")
        .args(["check", "--no-self-update"])
        .current_dir(root)
        .output()
        .map_err(|err| format!("cannot run rustup check: {err}"))?;
    // Exit 100 can refer to an unrelated beta or nightly installation.
    if !matches!(rustup.status.code(), Some(0 | 100))
        || !current_stable(&active, &String::from_utf8_lossy(&rustup.stdout))
    {
        return Err(format!(
            "cannot confirm the latest stable toolchain (active: {active}). Run rustup update stable.\n{}",
            tail_output(&rustup.stdout, &rustup.stderr)
        ));
    }

    // --locked rejects any resolver change. --dry-run would return success for a stale lockfile.
    let update = Command::new(cargo_bin())
        .args(["update", "--locked", "-v", "--color", "never"])
        .current_dir(root)
        .output()
        .map_err(|err| format!("cannot run cargo update: {err}"))?;
    let report = String::from_utf8_lossy(&update.stderr);
    if !update.status.success() {
        return Err(format!(
            "cargo update --locked failed. Resolve any errors and run cargo update to refresh Cargo.lock.\n{report}"
        ));
    }
    let tree = Command::new(cargo_bin())
        .args([
            "tree",
            "--locked",
            "--workspace",
            "--all-features",
            "--depth",
            "1",
            "--prefix",
            "depth",
            "--no-dedupe",
            "--color",
            "never",
        ])
        .current_dir(root)
        .output()
        .map_err(|err| format!("cannot run cargo tree: {err}"))?;
    if !tree.status.success() {
        return Err(format!(
            "cargo tree failed: {}",
            String::from_utf8_lossy(&tree.stderr)
        ));
    }
    check_dependencies(&report, &String::from_utf8_lossy(&tree.stdout))
}

fn current_stable(active: &str, report: &str) -> bool {
    active.starts_with("stable-")
        && report.lines().any(|line| {
            line.strip_prefix(active)
                .is_some_and(|status| status.starts_with(" - up to date: "))
        })
}

fn check_dependencies(report: &str, tree: &str) -> Result<(), String> {
    // Depth 1 selects immediate dependencies. Local workspace paths follow the version.
    let direct: BTreeSet<_> = tree
        .lines()
        .filter_map(|line| line.strip_prefix('1'))
        .filter_map(|edge| edge.split_once(" v"))
        .filter(|(_, version)| !version.contains(char::is_whitespace))
        .collect();
    if direct.is_empty()
        || !report.contains("Updating crates.io index")
        || !report.contains("Locking 0 packages")
    {
        return Err(
            "cannot verify versions from the online Cargo update and dependency reports".into(),
        );
    }
    let mut issues = Vec::new();
    for &(name, version) in &direct {
        let release = version.split('+').next().unwrap_or(version);
        if release.contains('-') && !(name == "ort" && release.starts_with("2.0.0-rc.")) {
            issues.push(format!(
                "{name} v{version} is a prerelease. Use a stable release."
            ));
        }
    }
    // Cargo also reports newer versions of transitive crates constrained by their parents.
    for entry in report
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Unchanged "))
    {
        let Some((package, _)) = entry.split_once(" (") else {
            return Err(format!("unrecognized Cargo update entry: {entry}"));
        };
        if let Some(edge) = package.split_once(" v")
            && direct.contains(&edge)
        {
            issues.push(entry.to_owned());
        }
    }
    if issues.is_empty() {
        return Ok(());
    }
    Err(format!(
        "update the workspace requirements in Cargo.toml and run cargo update:\n{}",
        issues.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::{check_dependencies, current_stable};

    const CURRENT: &str =
        "Updating crates.io index\n Locking 0 packages to highest compatible versions\n";

    #[test]
    fn requires_active_stable_and_ignores_unrelated_channels() {
        let report = "nightly-host - update available\nstable-host - up to date: 1.90.0";
        assert!(current_stable("stable-host", report));
        assert!(!current_stable("nightly-host", report));
        assert!(!current_stable("1.90.0-host", report));
        assert!(!current_stable(
            "stable-host",
            "stable-host - update available"
        ));
        assert!(!current_stable("stable-host", ""));
    }

    #[test]
    fn checks_direct_versions_even_when_the_lockfile_is_current() {
        let tree = "0app v0.1.0 (local)\n1example v2.0.0\n1other v0.3.0\n1local v0.1.0 (local)";
        let constrained = format!("{CURRENT}   Unchanged example v1.0.0 (available: v1.1.0)\n");
        assert!(check_dependencies(&constrained, tree).is_ok());
        let stale = format!(
            "{constrained}  Unchanged example v2.0.0 (available: v3.0.0)\n  Unchanged other v0.3.0 (available: v0.4.0)"
        );
        let err = check_dependencies(&stale, tree).unwrap_err();
        assert!(err.contains("example v2.0.0 (available: v3.0.0)"));
        assert!(err.contains("other v0.3.0 (available: v0.4.0)"));
        assert!(!err.contains("example v1.0.0"));
    }

    #[test]
    fn limits_prereleases_and_requires_the_stable_successor() {
        let tree = "1ort v2.0.0-rc.15\n1toml v1.2.3+spec-1.1.0";
        assert!(check_dependencies(CURRENT, tree).is_ok());
        let stable = format!("{CURRENT}Unchanged ort v2.0.0-rc.15 (available: v2.0.0)");
        assert!(check_dependencies(&stable, tree).is_err());
        assert!(check_dependencies(CURRENT, "1other v2.0.0-rc.15").is_err());
        assert!(check_dependencies(CURRENT, "1ort v3.0.0-beta.1").is_err());
    }

    #[test]
    fn rejects_unverified_reports() {
        let tree = "1example v1.0.0";
        assert!(check_dependencies("Locking 0 packages", tree).is_err());
        assert!(check_dependencies("Updating crates.io index\nLocking 1 package", tree).is_err());
        assert!(check_dependencies(CURRENT, "").is_err());
    }
}
