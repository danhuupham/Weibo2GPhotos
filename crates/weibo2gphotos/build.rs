//! Embed the static Windows `.ico` and executable version metadata.

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const ICON_REL_PATH: &str = "assets/w2g_logo.ico";

/// The portable Windows executable must carry the same applicable notices as
/// its complete archive. Scanning only these source directories also tracks
/// additions when a font or palette is updated.
fn embed_windows_notices(root: &Path) -> Result<(), Box<dyn Error>> {
    let mut files = vec![
        PathBuf::from("LICENSE"),
        PathBuf::from("THIRD_PARTY_NOTICES.md"),
    ];
    if std::env::var_os("CARGO_FEATURE_NATIVE_WEBGPU").is_some() {
        files.push(PathBuf::from("crates/w2g-native-webgpu/include/LICENSE"));
    }
    for (dir, suffix) in [
        ("licenses", ".txt"),
        ("licenses/themes", ".txt"),
        ("licenses/runtime/onnxruntime", ".txt"),
        ("licenses/runtime/rmcp", ".txt"),
        ("licenses/runtime/directml", ".txt"),
        ("licenses/runtime/dxc", ".txt"),
        ("crates/w2g-studio-core/assets/fonts", "OFL.txt"),
    ] {
        let path = root.join(dir);
        println!("cargo:rerun-if-changed={}", path.display());
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_type()?.is_file() && entry.file_name().to_string_lossy().ends_with(suffix)
            {
                files.push(Path::new(dir).join(entry.file_name()));
            }
        }
    }
    files.sort();
    let out = std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?;
    let mut bundle = fs::File::create(Path::new(&out).join("windows-notices.txt"))?;
    for rel in files {
        let path = root.join(&rel);
        println!("cargo:rerun-if-changed={}", path.display());
        let label = rel.to_string_lossy().replace('\\', "/");
        writeln!(bundle, "===== {label} =====")?;
        bundle.write_all(&fs::read(path)?)?;
        writeln!(bundle)?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={ICON_REL_PATH}");
    if std::env::var_os("CARGO_FEATURE_NATIVE_WEBGPU").is_some() {
        match std::env::var("CARGO_CFG_TARGET_OS")?.as_str() {
            "windows" => {
                for target in [
                    "cargo:rustc-link-arg-bin=weibo2gphotos=",
                    "cargo:rustc-link-arg-tests=",
                ] {
                    println!("{target}/DELAYLOAD:webgpu_dawn.dll");
                    println!("{target}delayimp.lib");
                    println!("{target}/INCLUDE:w2g_webgpu_delay_guard");
                }
            }
            "linux" => {
                println!("cargo:rustc-link-arg-bin=weibo2gphotos=-Wl,-rpath,$ORIGIN/lib:$ORIGIN")
            }
            _ => {}
        }
    }
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .ok_or("CARGO_MANIFEST_DIR environment variable is not set")?,
    );
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    if std::env::var_os("CARGO_FEATURE_SYSTEM_DIRECTML").is_some() {
        // Root the native adapter, not the SDK's eager DirectML import. This
        // unique data symbol points to our implementation of DMLCreateDevice1.
        println!("cargo:rustc-link-arg-bin=weibo2gphotos=/INCLUDE:w2g_system_directml_entry");
        println!("cargo:rustc-link-arg-tests=/INCLUDE:w2g_system_directml_entry");
    }

    // GPUI already links its DPI-aware RT_MANIFEST #1. Do not ask link.exe
    // to embed a second resource with the same ID. Windows distribution staging
    // adds the detached-console policy to a copy of the linked host instead.
    embed_windows_notices(&manifest_dir.join("../.."))?;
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
