//! Layer-boundary checks over `cargo metadata` output (tests only).
//!
//! Encodes the layer rules from `docs/design/architecture.md`: direct
//! (non-dev, non-build) dependencies flow strictly downward
//! (Windows-native leaf, Layer 0 shared crates -> Layer 1 adapters ->
//! Layer 2 `w2g-sync` -> Layer 3 `w2g-desktop` -> Layer 4a `w2g-studio-core` ->
//! Layer 4b independent Studio feature crates -> Layer 4c `w2g-studio` ->
//! Layer 5 `weibo2gphotos`), `rusqlite` is confined to `w2g-db`, GPUI crates
//! are confined to the Studio layers (`w2g-studio*`), and the dev crates
//! (`xtask`, `w2g-guard-hook`) are checked separately.

use serde_json::Value;

/// Architecture layer of an application crate, or `None` if not one.
fn layer_of(name: &str) -> Option<i8> {
    match name {
        "w2g-native-time" | "w2g-native-webgpu" => Some(-1),
        "w2g-core" | "w2g-motion-photo" => Some(0),
        "w2g-db" | "w2g-media" | "w2g-weibo" | "w2g-gphotos" | "w2g-platform" => Some(1),
        "w2g-sync" => Some(2),
        "w2g-desktop" => Some(3),
        "w2g-studio-core" => Some(4),
        "w2g-studio-albums"
        | "w2g-studio-photos"
        | "w2g-studio-settings"
        | "w2g-studio-monitor" => Some(5),
        "w2g-studio" => Some(6),
        "weibo2gphotos" => Some(7),
        _ => None,
    }
}

fn is_dev_crate(name: &str) -> bool {
    matches!(name, "xtask" | "w2g-guard-hook")
}

fn is_internal(name: &str) -> bool {
    layer_of(name).is_some() || is_dev_crate(name)
}

/// Return sorted `outer -> inner` violation strings for direct dependencies.
fn layer_violations(metadata: &Value) -> Vec<String> {
    let mut violations = Vec::new();
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for package in packages {
        let Some(src) = package.get("name").and_then(Value::as_str) else {
            continue;
        };
        if layer_of(src).is_none() && !is_dev_crate(src) {
            violations.push(format!(
                "{src} (unclassified workspace crate: assign a layer or dev-crate classification)"
            ));
        }
        let deps = package
            .get("dependencies")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for dep in deps {
            let Some(dep_name) = dep.get("name").and_then(Value::as_str) else {
                continue;
            };
            let production = dep.get("kind").is_none_or(Value::is_null);
            let windows = dep.get("target").and_then(Value::as_str) == Some("cfg(windows)");
            // The safe native leaf has exactly one permitted dependency kind;
            // only the core may consume it, and only for Windows.
            if src == "w2g-native-time" {
                if !production || !windows || dep_name != "windows-sys" {
                    violations.push(format!(
                        "{src} -> {dep_name} (native time leaf permits only Windows windows-sys)"
                    ));
                }
                continue;
            }
            if dep_name == "w2g-native-time" && (!production || !windows || src != "w2g-core") {
                violations.push(format!("{src} -> {dep_name} (native time leaf permits only the Windows core dependency)"));
                continue;
            }
            if dep_name == "w2g-native-webgpu" && (!production || src != "w2g-media") {
                violations.push(format!(
                    "{src} -> {dep_name} (only the media adapter may bind native inference devices)"
                ));
                continue;
            }
            // Other direct production dependencies are layer-checked;
            // dev/build dependencies are treated separately.
            if !production {
                continue;
            }
            if dep_name == "rusqlite" && src != "w2g-db" {
                violations.push(format!(
                    "{src} -> rusqlite (rusqlite is confined to w2g-db)"
                ));
                continue;
            }
            if matches!(
                dep_name,
                "gpui" | "gpui-base" | "gpui-component" | "gpui_platform" | "gpui-kit-assets"
            ) && !matches!(layer_of(src), Some(4..=6))
            {
                violations.push(format!(
                    "{src} -> {dep_name} (GPUI crates are confined to the Studio layers w2g-studio*)"
                ));
                continue;
            }
            if !is_internal(dep_name) {
                continue;
            }
            if src == "xtask" {
                violations.push(format!(
                    "{src} -> {dep_name} (xtask has no internal dependencies)"
                ));
            } else if src == "w2g-guard-hook" {
                if dep_name != "w2g-core" {
                    violations.push(format!(
                        "{src} -> {dep_name} (w2g-guard-hook depends only on w2g-core)"
                    ));
                }
            } else if is_dev_crate(dep_name) {
                violations.push(format!(
                    "{src} -> {dep_name} (dev crate is not a layer dependency)"
                ));
            } else if let (Some(src_layer), Some(dep_layer)) = (layer_of(src), layer_of(dep_name))
                && dep_layer >= src_layer
            {
                violations.push(format!(
                    "{src} -> {dep_name} (layer {src_layer} -> layer {dep_layer} is not strictly downward)"
                ));
            }
        }
    }
    violations.sort_unstable();
    violations.dedup();
    violations
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use serde_json::{Value, json};

    use super::layer_violations;
    use crate::runner::{cargo_bin, workspace_root};

    fn pkg(name: &str, deps: &[(&str, Option<&str>)]) -> Value {
        let dependencies: Vec<Value> = deps
            .iter()
            .map(|(dep, kind)| json!({ "name": dep, "kind": kind }))
            .collect();
        json!({ "name": name, "dependencies": dependencies })
    }

    fn metadata(packages: &[Value]) -> Value {
        json!({ "packages": packages })
    }

    #[test]
    fn legal_downward_edges_pass() {
        let meta = metadata(&[
            pkg("w2g-core", &[("serde", None), ("rusqlite", Some("dev"))]),
            pkg("w2g-db", &[("w2g-core", None), ("rusqlite", None)]),
            pkg(
                "w2g-media",
                &[("w2g-core", None), ("w2g-native-webgpu", None)],
            ),
            pkg("w2g-platform", &[("w2g-core", None)]),
            pkg(
                "w2g-sync",
                &[("w2g-core", None), ("w2g-db", None), ("w2g-media", None)],
            ),
            pkg(
                "w2g-desktop",
                &[("w2g-sync", None), ("w2g-db", None), ("w2g-platform", None)],
            ),
            pkg(
                "w2g-studio-core",
                &[("w2g-desktop", None), ("w2g-core", None), ("gpui", None)],
            ),
            pkg(
                "w2g-studio-albums",
                &[
                    ("w2g-studio-core", None),
                    ("w2g-desktop", None),
                    ("gpui", None),
                ],
            ),
            pkg(
                "w2g-studio",
                &[
                    ("w2g-studio-core", None),
                    ("w2g-studio-albums", None),
                    ("w2g-desktop", None),
                    ("gpui_platform", None),
                ],
            ),
            pkg(
                "weibo2gphotos",
                &[
                    ("w2g-studio", None),
                    ("w2g-desktop", None),
                    ("w2g-sync", None),
                ],
            ),
            pkg("w2g-guard-hook", &[("w2g-core", None)]),
            pkg("xtask", &[("serde_json", None)]),
        ]);
        assert_eq!(layer_violations(&meta), Vec::<String>::new());
    }

    #[test]
    fn only_media_may_own_native_gpu_handles() {
        let illegal = metadata(&[pkg("w2g-studio", &[("w2g-native-webgpu", None)])]);
        assert_eq!(layer_violations(&illegal).len(), 1);
    }

    #[test]
    fn native_time_leaf_is_only_a_windows_core_dependency() {
        let legal = metadata(&[
            json!({"name":"w2g-core","dependencies":[{"name":"w2g-native-time","kind":null,"target":"cfg(windows)"}]}),
            json!({"name":"w2g-native-time","dependencies":[{"name":"windows-sys","kind":null,"target":"cfg(windows)"}]}),
        ]);
        assert_eq!(layer_violations(&legal), Vec::<String>::new());

        let illegal = metadata(&[
            pkg("w2g-core", &[("w2g-native-time", None)]),
            json!({"name":"w2g-db","dependencies":[{"name":"w2g-native-time","kind":null,"target":"cfg(windows)"}]}),
            pkg("w2g-sync", &[("w2g-native-time", Some("dev"))]),
            pkg(
                "w2g-native-time",
                &[
                    ("w2g-db", None),
                    ("windows-sys", None),
                    ("serde", Some("dev")),
                ],
            ),
        ]);
        let violations = layer_violations(&illegal);
        assert_eq!(violations.len(), 6, "{violations:?}");
        for edge in [
            "w2g-core -> w2g-native-time",
            "w2g-db -> w2g-native-time",
            "w2g-sync -> w2g-native-time",
            "w2g-native-time -> w2g-db",
            "w2g-native-time -> windows-sys",
            "w2g-native-time -> serde",
        ] {
            assert!(
                violations.iter().any(|violation| violation.contains(edge)),
                "{violations:?}"
            );
        }
    }

    #[test]
    fn peer_adapter_dependency_is_reported() {
        let meta = metadata(&[pkg("w2g-db", &[("w2g-media", None)])]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(
            violations[0].contains("w2g-db -> w2g-media"),
            "{violations:?}"
        );
    }

    #[test]
    fn upward_dependencies_are_reported() {
        let meta = metadata(&[
            pkg("w2g-core", &[("w2g-db", None)]),
            pkg("w2g-sync", &[("weibo2gphotos", None)]),
        ]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(
            violations.iter().any(|v| v.contains("w2g-core -> w2g-db")),
            "{violations:?}"
        );
        assert!(
            violations
                .iter()
                .any(|v| v.contains("w2g-sync -> weibo2gphotos")),
            "{violations:?}"
        );
    }

    #[test]
    fn rusqlite_outside_db_crate_is_reported() {
        let meta = metadata(&[
            pkg("w2g-media", &[("rusqlite", None)]),
            pkg("w2g-db", &[("rusqlite", None)]),
        ]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(
            violations[0].contains("w2g-media -> rusqlite"),
            "{violations:?}"
        );
    }

    #[test]
    fn peer_studio_feature_crate_dependency_is_reported() {
        let meta = metadata(&[
            pkg("w2g-studio-albums", &[("w2g-studio-photos", None)]),
            pkg("w2g-studio-settings", &[("w2g-studio-monitor", None)]),
            pkg("w2g-studio-core", &[("w2g-studio-albums", None)]),
            pkg("w2g-studio-photos", &[("w2g-studio", None)]),
        ]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 4, "{violations:?}");
        for edge in [
            "w2g-studio-albums -> w2g-studio-photos",
            "w2g-studio-settings -> w2g-studio-monitor",
            "w2g-studio-core -> w2g-studio-albums",
            "w2g-studio-photos -> w2g-studio",
        ] {
            assert!(
                violations.iter().any(|v| v.contains(edge)),
                "missing {edge} in {violations:?}"
            );
        }
    }

    #[test]
    fn gpui_crates_outside_studio_layers_are_reported() {
        let meta = metadata(&[
            pkg("w2g-core", &[("gpui", None)]),
            pkg("w2g-db", &[("gpui-base", None)]),
            pkg("w2g-platform", &[("gpui_platform", None)]),
            pkg("w2g-sync", &[("gpui-kit-assets", None)]),
            pkg("w2g-desktop", &[("gpui-component", None)]),
            pkg("weibo2gphotos", &[("gpui", None)]),
            pkg("xtask", &[("gpui", None)]),
            pkg("w2g-guard-hook", &[("gpui-component", None)]),
            pkg(
                "w2g-studio",
                &[
                    ("gpui", None),
                    ("gpui-base", None),
                    ("gpui-component", None),
                    ("gpui_platform", None),
                    ("gpui-kit-assets", None),
                ],
            ),
        ]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 8, "{violations:?}");
        for edge in [
            "w2g-core -> gpui",
            "w2g-db -> gpui-base",
            "w2g-platform -> gpui_platform",
            "w2g-sync -> gpui-kit-assets",
            "w2g-desktop -> gpui-component",
            "weibo2gphotos -> gpui",
            "xtask -> gpui",
            "w2g-guard-hook -> gpui-component",
        ] {
            assert!(
                violations.iter().any(|v| v.contains(edge)),
                "missing {edge} in {violations:?}"
            );
        }
    }

    #[test]
    fn dev_crates_are_checked_separately() {
        let meta = metadata(&[
            pkg("xtask", &[("w2g-core", None)]),
            pkg("w2g-guard-hook", &[("w2g-db", None)]),
            pkg("w2g-sync", &[("xtask", None)]),
        ]);
        let violations = layer_violations(&meta);
        assert_eq!(violations.len(), 3, "{violations:?}");
        assert!(
            violations.iter().any(|v| v.contains("xtask -> w2g-core")),
            "{violations:?}"
        );
        assert!(
            violations
                .iter()
                .any(|v| v.contains("w2g-guard-hook -> w2g-db")),
            "{violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains("w2g-sync -> xtask")),
            "{violations:?}"
        );
    }

    #[test]
    fn unclassified_workspace_crate_is_reported() {
        let meta = metadata(&[
            pkg("w2g-core", &[("w2g-new-adapter", None)]),
            pkg("w2g-new-adapter", &[("w2g-core", None)]),
        ]);
        let violations = layer_violations(&meta);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("w2g-new-adapter") && v.contains("unclassified")),
            "{violations:?}"
        );
    }

    #[test]
    fn real_workspace_has_no_layer_violations() {
        let root = workspace_root().unwrap();
        let output = Command::new(cargo_bin())
            .current_dir(&root)
            .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let meta: Value = serde_json::from_slice(&output.stdout).unwrap();
        let names: Vec<&str> = meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.get("name").and_then(Value::as_str))
            .collect();
        for expected in [
            "w2g-native-time",
            "w2g-native-webgpu",
            "w2g-core",
            "w2g-db",
            "w2g-platform",
            "w2g-sync",
            "w2g-desktop",
            "w2g-studio-core",
            "w2g-studio-albums",
            "w2g-studio-photos",
            "w2g-studio-settings",
            "w2g-studio-monitor",
            "w2g-studio",
            "weibo2gphotos",
            "xtask",
        ] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }
        let violations = layer_violations(&meta);
        assert!(violations.is_empty(), "layer violations: {violations:?}");
    }
}
