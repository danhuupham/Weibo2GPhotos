#!/usr/bin/env bash
# Run on a private Xvfb X11 display with the native GPUI build and Mesa's lavapipe ICD.
set -euo pipefail

binary=$(realpath -- "${1:?usage: smoke-linux-studio.sh path/to/weibo2gphotos}")
display=${DISPLAY:?run under an isolated Xvfb display}
icd=${VK_DRIVER_FILES:?point VK_DRIVER_FILES at the lavapipe manifest}
test -r "$icd"
home=$(mktemp -d)
pid=
phase=setup
cleanup() {
  local result=$?
  if (( result != 0 )); then
    # Never print application diagnostics or lock contents that might contain the IPC token.
    printf 'Native Studio smoke failed during %s (exit %d).\n' "$phase" "$result" >&2
  fi
  if [[ -n $pid ]] && [[ $(jobs -pr) == "$pid" ]]; then
    kill -KILL "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  rm -rf -- "$home"
}
trap cleanup EXIT
mkdir -m 700 -- "$home/runtime" "$home/no-credentials" "$home/insecure"

# No inherited credentials, browser profiles, or model paths. The optional
# loader path lets us test against a relocatable Vulkan/X11 installation.
app=(env -i PATH="$PATH" LC_ALL=C HOME="$home" XDG_CONFIG_HOME="$home"
  XDG_RUNTIME_DIR="$home/runtime" DISPLAY="$display" XAUTHORITY="${XAUTHORITY:-}"
  VK_DRIVER_FILES="$icd" W2G_CREDENTIALS_DIR="$home/no-credentials")
if [[ -n ${LD_LIBRARY_PATH:-} ]]; then app+=("LD_LIBRARY_PATH=$LD_LIBRARY_PATH"); fi
app+=("$binary")

phase='rejecting an insecure unused IPC lock'
printf 'synthetic unused lock\n' >"$home/insecure/.weibo2gphotos.app.lock"
chmod 0644 "$home/insecure/.weibo2gphotos.app.lock"
if timeout 10 "${app[@]}" --home "$home/insecure" app >"$home/rejected.log" 2>&1; then
  echo 'Studio unexpectedly accepted an insecure app lock.' >&2
  exit 1
else
  test "$?" -eq 1
fi
# A timeout, graphics error, or missing binary is not the expected rejection.
grep -q 'unused app lock' "$home/rejected.log"
test "$(cat "$home/insecure/.weibo2gphotos.app.lock")" = 'synthetic unused lock'

phase='seeding a local album'
printf '[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n' >"$home/config.toml"
app+=(--home "$home")
timeout 10 "${app[@]}" album set --name 'Synthetic Studio smoke' --uids 123456 --json >/dev/null

phase='waiting for the mapped window and authenticated IPC status'
"${app[@]}" app >"$home/app.log" 2>&1 &
pid=$!
deadline=$((SECONDS + 45))
while :; do
  if ! kill -0 "$pid" 2>/dev/null; then
    echo 'Studio exited before producing a visible window and IPC status.' >&2
    exit 1
  fi
  if timeout 5 xdotool search --all --onlyvisible --pid "$pid" --name '^Weibo2GPhotos Studio$' >/dev/null 2>&1 &&
    timeout 5 "${app[@]}" status --json >"$home/status.json" 2>"$home/status.err" &&
    python3 -c 'import json, sys; app = json.load(sys.stdin).get("desktop_app"); sys.exit(not (isinstance(app, dict) and app.get("album_count") == 1))' <"$home/status.json"
  then
    break
  fi
  if (( SECONDS >= deadline )); then
    echo 'Timed out waiting for the Studio window from this process and the synthetic album in IPC status.' >&2
    exit 1
  fi
  sleep 0.25
done
test "$(stat -c '%a' "$home/.weibo2gphotos.app.lock")" = 600

phase='quitting through IPC'
timeout 20 "${app[@]}" quit --json >"$home/quit.json" 2>"$home/quit.err"
python3 -c 'import json, sys; reply = json.load(sys.stdin); sys.exit(not (reply.get("ok") is True and reply.get("exited") is True))' <"$home/quit.json"
deadline=$((SECONDS + 5))
while kill -0 "$pid" 2>/dev/null; do
  if (( SECONDS >= deadline )); then
    echo 'Studio did not exit after IPC quit.' >&2
    exit 1
  fi
  sleep 0.1
done
wait "$pid"
pid=
test ! -s "$home/.weibo2gphotos.app.lock"
echo 'Native Studio smoke passed: visible X11 window from the launched PID, synthetic album in authenticated IPC, and graceful quit.'
