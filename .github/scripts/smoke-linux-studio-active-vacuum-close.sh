#!/usr/bin/env bash
# Private X11 fixture only; the executable creates its own disposable library.
set -euo pipefail

binary=$(realpath -- "${1:?usage: smoke-linux-studio-active-vacuum-close.sh path/to/studio-active-vacuum-close}")
icd=${VK_DRIVER_FILES:?point VK_DRIVER_FILES at the lavapipe manifest}
test -r "$icd"
test -x "$binary"
driver=$(realpath -- "$(dirname -- "${BASH_SOURCE[0]}")/smoke-linux-studio-active-vacuum-close.py")
home=$(mktemp -d)
trap 'rm -rf -- "$home"' EXIT
mkdir -m 700 -- "$home/runtime" "$home/tmp" "$home/no-credentials"
env=(env -i PATH="$PATH" LC_ALL=C HOME="$home" XDG_CONFIG_HOME="$home"
  XDG_RUNTIME_DIR="$home/runtime" TMPDIR="$home/tmp" GSETTINGS_BACKEND=memory
  VK_DRIVER_FILES="$icd" W2G_CREDENTIALS_DIR="$home/no-credentials")
if [[ -n ${LD_LIBRARY_PATH:-} ]]; then env+=("LD_LIBRARY_PATH=$LD_LIBRARY_PATH"); fi
"${env[@]}" xvfb-run -a -s '-screen 0 1600x900x24 -nolisten tcp' \
  timeout --kill-after=5 120 /usr/bin/python3 "$driver" "$binary"
