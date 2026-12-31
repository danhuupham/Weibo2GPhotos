#!/usr/bin/env bash
# Cargo can restore a successful ort-sys build script without its external
# static archive. Re-run just that package if the recorded link path is stale.
set -euo pipefail
: "${ORT_CACHE_DIR:?set ORT_CACHE_DIR to the directory cached with Cargo}"
target=${CARGO_TARGET_DIR:-target}
shopt -s nullglob
stale=false

remove_incomplete() {
    local directory=$1 relative=${1#"$ORT_CACHE_DIR"/dfbin/}
    # ort-sys finalizes downloads atomically to dfbin/<target>/<SHA256>.
    # Never remove an arbitrary path recorded in cached build output, even
    # through a symlink. Only the dedicated cache's exact artifact children.
    if [[ ! "$relative" =~ ^[A-Za-z0-9_-]+/[0-9a-f]{64}$ ]] ||
        [[ "$(realpath -m -- "$directory")" != "$ORT_CACHE_DIR/dfbin/$relative" ]]; then
        echo "::error::Unexpected ONNX Runtime cache artifact path; refusing to remove it."
        exit 1
    fi
    if [[ -e "$directory" ]]; then
        rm -rf -- "$directory"
    fi
    stale=true
}

# Cargo 1.101 changed from build/<crate>-<hash>/output to
# build/<crate>/<hash>/run/stdout. Both layouts can exist after cache restore.
for output in "$target"/*/build/ort-sys-*/output "$target"/*/build/ort-sys/*/run/stdout; do
    webgpu=false
    if grep -qxE 'cargo:rustc-link-lib=(dylib=)?webgpu_dawn' "$output"; then
        webgpu=true
    fi
    while IFS= read -r line; do
        case "$line" in
            cargo:rustc-link-search=native=*/dfbin/*)
                directory=${line#cargo:rustc-link-search=native=}
                if [[ "$directory" != "$ORT_CACHE_DIR"/dfbin/* ]]; then
                    # Cached absolute path from a previous runner.
                    stale=true
                elif [[ ! -s "$directory/libonnxruntime.a" ]] ||
                    { $webgpu && [[ ! -s "$directory/libwebgpu_dawn.so" ]]; }; then
                    # ort-sys will skip downloading if its final directory
                    # exists at all, so package-clean alone is insufficient.
                    remove_incomplete "$directory"
                fi
                ;;
        esac
    done < "$output"
done

# A partial archive may have been restored without a matching build script.
# The extra .so is specific to the locked ort-sys 2.0.0-rc.15 Linux x86_64
# WebGPU distribution (build/download/dist.tsv), not to the CPU distribution.
webgpu_entry=x86_64-unknown-linux-gnu/28903773a7a8fcde725f3f599d406692e947a0c1356e3d39d6dae41d6452f959
for directory in "$ORT_CACHE_DIR"/dfbin/*/*; do
    relative=${directory#"$ORT_CACHE_DIR"/dfbin/}
    if [[ "$relative" =~ ^[A-Za-z0-9_-]+/[0-9a-f]{64}$ ]] &&
        { [[ ! -s "$directory/libonnxruntime.a" ]] ||
          [[ "$relative" == "$webgpu_entry" && ! -s "$directory/libwebgpu_dawn.so" ]]; }; then
        remove_incomplete "$directory"
    fi
done

if $stale; then
    echo "Cached ONNX Runtime link path is stale; rebuilding ort-sys."
    cargo clean --locked -p ort-sys --target-dir "$target"
fi
