#!/usr/bin/env bash
# Package a GitHub Actions build without local state, credentials, or bundled third-party binaries.
set -euo pipefail

binary=${1:?Usage: package-linux-cli.sh PATH_TO_BINARY OUTPUT_DIRECTORY}
out_dir=${2:?Usage: package-linux-cli.sh PATH_TO_BINARY OUTPUT_DIRECTORY}
package=weibo2gphotos-linux-x86_64
staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT

mkdir -p -- "$out_dir" "$staging/$package"
install -m 0755 -- "$binary" "$staging/$package/weibo2gphotos"
install -m 0644 -- LICENSE THIRD_PARTY_NOTICES.md README.md config.example.toml "$staging/$package/"

mkdir -- "$staging/$package/support"
install -m 0644 -- .github/requirements/{install-linux-ort.py,onnxruntime-linux-x86_64.txt} "$staging/$package/support/"

tar -C "$staging" -czf "$out_dir/$package.tar.gz" "$package"
(
  cd "$out_dir"
  sha256sum "$package.tar.gz" > "$package.tar.gz.sha256"
  sha256sum --check "$package.tar.gz.sha256"
)

# Smoke-test the extracted archive, including execution without Studio or ONNX Runtime.
mkdir -- "$staging/smoke"
tar -C "$staging/smoke" -xzf "$out_dir/$package.tar.gz"
cli="$staging/smoke/$package/weibo2gphotos"
"$cli" --version
"$cli" --help >/dev/null
"$cli" watch --help >/dev/null
env -u W2G_CREDENTIALS_DIR -u CREDENTIALS_DIRECTORY -u ORT_DYLIB_PATH \
  "$cli" --home "$staging/smoke" auth status --json >/dev/null
