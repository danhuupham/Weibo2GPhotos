#!/usr/bin/env bash
# Cargo can restore a successful ort-sys build script without its external
# static archive. Re-run just that package if the recorded link path is stale.
set -euo pipefail
check_only=false
if [[ $# == 1 && $1 == --check ]]; then
    check_only=true
elif [[ $# != 0 ]]; then
    echo 'Usage: ensure-linux-ort-cache.sh [--check]' >&2
    exit 2
fi
: "${ORT_CACHE_DIR:?set ORT_CACHE_DIR to the directory cached with Cargo}"
target=${CARGO_TARGET_DIR:-target}
shopt -s nullglob
stale=false

if $check_only; then
    # Check only configured roots and known Cargo ORT output paths. Do not
    # read a link or allow a path from a build log to escape the cache.
    target_root=$(realpath -m -- "$target")
    if [[ "$(realpath -m -- "$ORT_CACHE_DIR/dfbin")" != "$ORT_CACHE_DIR/dfbin" ]]; then
        echo 'ORT cache must be an absolute, canonical directory without linked artifact roots.' >&2
        exit 1
    fi
fi

refuse_artifact_path() {
    if $check_only; then
        echo 'Unexpected ORT cache artifact path; not inspected.' >&2
    else
        echo '::error::Unexpected ONNX Runtime cache artifact path; refusing to remove it.' >&2
    fi
    exit 1
}

directory_or_absent() {
    if [[ -L "$1" || ( -e "$1" && ! -d "$1" ) ]]; then
        refuse_artifact_path
    fi
}

# Missing roots are a normal cold cache. An existing file (or link) in a
# directory position instead blocks future downloads; never call it healthy.
directory_or_absent "$ORT_CACHE_DIR"
directory_or_absent "$ORT_CACHE_DIR/dfbin"
for directory in "$ORT_CACHE_DIR"/dfbin/*; do
    directory_or_absent "$directory"
done

artifact_incomplete() {
    local directory=$1 webgpu=$2 library
    directory_or_absent "$directory"
    # A nonempty directory can satisfy -s. Reject wrong-type objects and
    # links before checking sizes, even if another required file is missing;
    # recovery must not delete an unexpected object under the archive name.
    for library in "$directory/libonnxruntime.a" "$directory/libwebgpu_dawn.so"; do
        if [[ -L "$library" || ( -e "$library" && ! -f "$library" ) ]]; then
            refuse_artifact_path
        fi
    done
    [[ ! -f "$directory/libonnxruntime.a" || ! -s "$directory/libonnxruntime.a" ]] ||
        { $webgpu && [[ ! -f "$directory/libwebgpu_dawn.so" || ! -s "$directory/libwebgpu_dawn.so" ]]; }
}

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
    if $check_only; then
        echo 'Incomplete ORT cache artifact; no files changed.'
    elif [[ -e "$directory" ]]; then
        rm -rf -- "$directory"
    fi
    stale=true
}

# Cargo 1.100 changed from build/<crate>-<hash>/output to
# build/<crate>/<hash>/run/stdout. Both layouts can exist after cache restore.
for output in "$target"/*/build/ort-sys-*/output "$target"/*/build/ort-sys/*/run/stdout; do
    if $check_only; then
        relative=${output#"$target"/}
        if [[ ! -f "$output" || -L "$output" ||
              "$(realpath -m -- "$output")" != "$target_root/$relative" ||
              $(stat -c %s -- "$output") -gt 1048576 ]]; then
            echo 'Unexpected or oversized ORT build record; not inspected.' >&2
            exit 1
        fi
    fi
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
                elif $check_only && {
                    relative=${directory#"$ORT_CACHE_DIR"/dfbin/}
                    [[ ! "$relative" =~ ^[A-Za-z0-9_-]+/[0-9a-f]{64}$ ||
                       "$(realpath -m -- "$directory")" != "$directory" ||
                       -L "$directory/libonnxruntime.a" || -L "$directory/libwebgpu_dawn.so" ]]
                }; then
                    echo 'Unexpected ORT cache artifact path; not inspected.' >&2
                    exit 1
                elif artifact_incomplete "$directory" "$webgpu"; then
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
    if $check_only && [[ -L "$directory" ||
                         -L "$directory/libonnxruntime.a" || -L "$directory/libwebgpu_dawn.so" ]]; then
        echo 'Linked ORT cache artifact; not inspected.' >&2
        exit 1
    fi
    webgpu=false
    if [[ "$relative" == "$webgpu_entry" ]]; then
        webgpu=true
    fi
    if [[ "$relative" =~ ^[A-Za-z0-9_-]+/[0-9a-f]{64}$ ]] &&
        artifact_incomplete "$directory" "$webgpu"; then
        remove_incomplete "$directory"
    fi
done

if $check_only; then
    if $stale; then
        echo 'Stale ORT cache records detected; no files changed.'
        exit 1
    fi
    echo 'No stale ORT cache records found (cold cache allowed).'
elif $stale; then
    echo "Cached ONNX Runtime link path is stale; rebuilding ort-sys."
    cargo clean --locked -p ort-sys --target-dir "$target"
fi
