use std::fs;
use std::process::Command;

#[test]
fn cached_binary_checks_the_invoking_checkout() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("crates/xtask");
    fs::create_dir_all(&nested).unwrap();
    fs::write(root.path().join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(nested.join("Cargo.toml"), "[package]\n").unwrap();

    let check = |name| {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .env_remove("CARGO_MANIFEST_DIR")
            .current_dir(&nested)
            .arg(name)
            .output()
            .unwrap()
    };
    for name in ["check-docs", "check-fixtures"] {
        assert!(
            !check(name).status.success(),
            "{name} accepted an empty scan"
        );
    }
    fs::write(root.path().join("README.md"), "# Example\n").unwrap();
    for name in ["check-docs", "check-fixtures"] {
        let result = check(name);
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 files checked"));
    }
}
