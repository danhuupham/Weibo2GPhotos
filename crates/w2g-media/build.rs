//! Locate ort-sys' verified archive; never download a second copy.
fn main() {
    println!("cargo:rerun-if-env-changed=ORT_CACHE_DIR");
    if std::env::var_os("CARGO_FEATURE_NATIVE_WEBGPU").is_none()
        || std::env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc")
    {
        return;
    }
    // The dependent ort-sys build completes before our include_bytes! is expanded.
    let dir = std::env::var_os("ORT_CACHE_DIR").map_or_else(
        || {
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("set ORT_CACHE_DIR"))
                .join("ort.pyke.io")
        },
        std::path::PathBuf::from,
    );
    assert!(dir.is_absolute(), "ORT_CACHE_DIR must be absolute");
    let dir = dir.join("dfbin/x86_64-pc-windows-msvc/e52287a4339c2a443c7d8880a91b41fa92114ec37ba5ad99f1f1054a4fb89b66");
    println!("cargo:rustc-env=W2G_WEBGPU_RUNTIME_DIR={}", dir.display());
}
