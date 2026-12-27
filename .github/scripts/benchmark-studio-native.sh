#!/usr/bin/env bash
# Manual paired benchmark. Build two archived trees serially, then measure both
# under fresh, private X11 / D-Bus sessions. Never invoke the production binary.
set -euo pipefail

base=${1:?usage: benchmark-studio-native.sh BASE_SHA OUTPUT_JSONL}
output=${2:?provide a new results file}
[[ $base =~ ^[0-9a-f]{40}$ ]]
git merge-base --is-ancestor "$base" HEAD
test ! -e "$output"
umask 077
touch -- "$output"
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
git_root=$(git rev-parse --show-toplevel)
driver="$git_root/.github/scripts/benchmark-studio-native.py"
/usr/bin/python3 "$git_root/.github/scripts/test-benchmark-studio-native.py"
anchor=$(date +%s)
icd=(/usr/share/vulkan/icd.d/lvp_icd*.json)
test -r "${icd[0]}"
for side in before after; do
  if [[ $side == before ]]; then ref=$base; else ref=$(git rev-parse HEAD); fi
  src="$root/$side"
  mkdir -m 700 -- "$src"
  git archive "$ref" | tar -x -C "$src"
  /usr/bin/python3 "$driver" prepare "$src"
  target="$root/target-$side"
  (cd "$src" && CARGO_TARGET_DIR="$target" cargo build --locked -p weibo2gphotos --features studio-demo --example studio-demo)
  cp -- "$target/debug/examples/studio-demo" "$root/$side-demo"
  rm -rf -- "$target"
done

failed=0
for side in before after; do
  if [[ $side == before ]]; then ref=$base; else ref=$(git rev-parse HEAD); fi
  for suite in large:en normal:vi edge:en empty:en errors:en; do
    locale=${suite#*:}
    scenario=${suite%:*}
    if [[ $locale == vi ]]; then lang=vi_VN.UTF-8; else lang=C.UTF-8; fi
    home=$(mktemp -d "$root/home-XXXXXXXX")
    mkdir -m 700 -- "$home/tmp" "$home/runtime"
    touch "$home/tmp/offline-benchmark-marker"
    for phase in cold warm; do
      if ! env -i PATH="$PATH" HOME="$home" XDG_CONFIG_HOME="$home" TMPDIR="$home/tmp" \
        XDG_RUNTIME_DIR="$home/runtime" GSETTINGS_BACKEND=memory LANG="$lang" \
        LANGUAGE="$locale" W2G_CREDENTIALS_DIR="$home/no-credentials" BENCH_ANCHOR="$anchor" \
        VK_DRIVER_FILES="${icd[0]}" xvfb-run -a -s '-screen 0 1600x1000x24 -nolisten tcp' \
        dbus-run-session -- timeout --kill-after=5 1800 /usr/bin/python3 "$driver" run \
        "$root/$side-demo" "$ref" "$scenario" "$locale" "$phase" | tee -a "$output"; then
        # Preserve independent scenario/revision observations, but never let
        # partial output turn a failed required pair into a passing benchmark.
        failed=1
        printf 'Native benchmark incomplete: %s %s %s %s\n' "$side" "$scenario" "$locale" "$phase" >&2
      fi
    done
    rm -rf -- "$home"
  done
done
exit "$failed"
