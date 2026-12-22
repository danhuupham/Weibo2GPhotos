//! Embed the static Windows `.ico` and executable version metadata.

use std::error::Error;
use std::path::PathBuf;

const ICON_REL_PATH: &str = "assets/w2g_logo.ico";
const LOCALES_REL_DIR: &str = "locales";

fn watch_locales(manifest_dir: &std::path::Path) {
    println!("cargo:rerun-if-changed={LOCALES_REL_DIR}");
    let mut dirs = vec![manifest_dir.join(LOCALES_REL_DIR)];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(rel) = path.strip_prefix(manifest_dir) {
                println!("cargo:rerun-if-changed={}", rel.display());
            }
            if path.is_dir() {
                dirs.push(path);
            }
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={ICON_REL_PATH}");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .ok_or("CARGO_MANIFEST_DIR environment variable is not set")?,
    );
    // `rust_i18n::i18n!` reads locale catalogs at compile time without notifying Cargo.
    watch_locales(&manifest_dir);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    let ico_path = manifest_dir.join(ICON_REL_PATH);
    if !ico_path.is_file() {
        return Err(format!("missing static Windows icon at {}", ico_path.display()).into());
    }

    let ico_str = ico_path
        .to_str()
        .ok_or("Windows icon path is not valid UTF-8")?;
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_str)
        .set("ProductName", "Weibo2GPhotos")
        .set("FileDescription", "Weibo2GPhotos Desktop Studio & CLI");
    res.compile()?;

    Ok(())
}
