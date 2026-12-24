#!/usr/bin/env bash
# Always use our own X server, bus and temporary demo home.
set -euo pipefail

binary=$(realpath -- "${1:?usage: smoke-linux-studio-keyboard-journey.sh path/to/studio-demo}")
icd=${VK_DRIVER_FILES:?point VK_DRIVER_FILES at the lavapipe manifest}
test -r "$icd"
test -x "$binary"
driver=$(realpath -- "$(dirname -- "${BASH_SOURCE[0]}")/smoke-linux-studio-keyboard-journey.py")
home=$(mktemp -d)
trap 'rm -rf -- "$home"' EXIT
mkdir -m 700 -- "$home/runtime" "$home/tmp"
env=(env -i PATH="$PATH" LC_ALL=C HOME="$home" XDG_CONFIG_HOME="$home"
  XDG_RUNTIME_DIR="$home/runtime" TMPDIR="$home/tmp" GSETTINGS_BACKEND=memory
  VK_DRIVER_FILES="$icd")
if [[ -n ${LD_LIBRARY_PATH:-} ]]; then env+=("LD_LIBRARY_PATH=$LD_LIBRARY_PATH"); fi
"${env[@]}" xvfb-run -a -s '-screen 0 1600x1000x24 -nolisten tcp' \
  dbus-run-session -- timeout --kill-after=5 180 /usr/bin/python3 "$driver" "$binary"
