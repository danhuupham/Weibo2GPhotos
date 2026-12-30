//! Embed the static Windows `.ico` and executable version metadata.

use std::error::Error;
use std::path::PathBuf;

const HOST_MANIFEST: &str = "assets/windows-host.manifest";
const ICON_REL_PATH: &str = "assets/w2g_logo.ico";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={ICON_REL_PATH}");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR")
            .ok_or("CARGO_MANIFEST_DIR environment variable is not set")?,
    );
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Only the console-subsystem host needs this: keep normal CLI wait/exit
        // semantics while avoiding console allocation for Explorer on 24H2+.
        // Merge with the linker's normal manifest rather than replacing it.
        let input = manifest_dir.join(HOST_MANIFEST);
        println!("cargo:rerun-if-changed={HOST_MANIFEST}");
        println!("cargo:rustc-link-arg-bin=weibo2gphotos=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=weibo2gphotos=/MANIFESTINPUT:{}",
            input.display()
        );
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
