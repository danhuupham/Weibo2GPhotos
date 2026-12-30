use std::env;

fn main() {
    println!("cargo:rerun-if-changed=include");
    println!("cargo:rerun-if-changed=src/bridge.cpp");
    println!("cargo:rerun-if-changed=src/slot.hpp");
    if env::var_os("CARGO_FEATURE_DAWN").is_none() {
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++20")
        .include("include")
        .file("src/bridge.cpp")
        .define("DAWN_NATIVE_SHARED_LIBRARY", None);
    if build.get_compiler().is_like_msvc() {
        // The pinned Dawn Windows DLL exports STL types using the release iterator ABI.
        build.define("_ITERATOR_DEBUG_LEVEL", "0").flag("/EHsc");
    } else {
        // Dawn generated wrappers reinterpret C/C++ wrapper pointers.
        build.flag_if_supported("-fno-strict-aliasing");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=src/windows_loader.cpp");
        build.file("src/windows_loader.cpp");
        println!("cargo:rustc-link-lib=user32");
    }
    build.compile("w2g_dawn_bridge");
    // ort-sys provides the same pinned library and link search path in an accelerator build.
    println!("cargo:rustc-link-lib=dylib=webgpu_dawn");
}
