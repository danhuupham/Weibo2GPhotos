#!/usr/bin/env bash
# Run on a private Xvfb X11 display with the native GPUI build and Mesa's lavapipe ICD.
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

binary=$(realpath -- "${1:?usage: smoke-linux-studio.sh path/to/weibo2gphotos}")
mode=${2:-ipc}
case $mode in
  ipc|window-close|window-size|window-size-roomy) ;;
  dirty-window-close)
    # The AT-SPI service is D-Bus activated and can write a desktop preference.
    # Give just this fixture a new bus, home, and in-memory settings backend.
    bus_home=$(mktemp -d)
    trap 'rm -rf -- "$bus_home"' EXIT
    mkdir -m 700 -- "$bus_home/runtime"
    # Exercise both shipped catalogs with the same native build. A fresh
    # app instance and private bus keep the focus and locale state independent.
    for language in en vi; do
      env -u AT_SPI_BUS_ADDRESS HOME="$bus_home" XDG_CONFIG_HOME="$bus_home" \
        XDG_RUNTIME_DIR="$bus_home/runtime" GSETTINGS_BACKEND=memory \
        dbus-run-session -- bash "${BASH_SOURCE[0]}" "$binary" dirty-window-close-on-private-bus "$language"
    done
    exit
    ;;
  dirty-window-close-on-private-bus)
    test "${GSETTINGS_BACKEND:-}" = memory
    test "${XDG_RUNTIME_DIR:-}" = "$HOME/runtime"
    language=${3:?expected en or vi}
    [[ $language == en || $language == vi ]]
    mode=dirty-window-close
    ;;
  *) echo 'Expected ipc, window-close, dirty-window-close, window-size, or window-size-roomy.' >&2; exit 2 ;;
esac
display=${DISPLAY:?run under an isolated Xvfb display}
icd=${VK_DRIVER_FILES:?point VK_DRIVER_FILES at the lavapipe manifest}
test -r "$icd"
home=$(mktemp -d)
pid=
wm_pid=
phase=setup
cleanup() {
  local result=$?
  if (( result != 0 )); then
    # Never print application diagnostics or lock contents that might contain the IPC token.
    printf 'Native Studio smoke failed during %s (exit %d).\n' "$phase" "$result" >&2
  fi
  local child
  for child in "$pid" "$wm_pid"; do
    if [[ -n $child ]] && jobs -pr | grep -Fx -- "$child" >/dev/null; then
      kill -KILL "$child" 2>/dev/null || true
      wait "$child" 2>/dev/null || true
    fi
  done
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
if [[ $mode == dirty-window-close ]]; then
  phase='enabling AT-SPI on the private fixture bus'
  bus=${DBUS_SESSION_BUS_ADDRESS:?run this mode in a private dbus-run-session}
  status=(gdbus call --address "$bus" --dest org.a11y.Bus --object-path /org/a11y/bus)
  timeout 10 "${status[@]}" --method org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled '<true>' >/dev/null
  enabled=$(timeout 10 "${status[@]}" --method org.freedesktop.DBus.Properties.Get org.a11y.Status IsEnabled)
  test "$enabled" = '(<true>,)'
  app+=("DBUS_SESSION_BUS_ADDRESS=$bus")
  observe=("${app[@]}" /usr/bin/python3 "$(dirname -- "${BASH_SOURCE[0]}")/smoke-linux-studio-dirty-close.py")
fi
if [[ $mode != ipc ]]; then
  phase='starting a window manager on the private X display'
  "${app[@]}" openbox --sm-disable >"$home/wm.log" 2>&1 &
  wm_pid=$!
  deadline=$((SECONDS + 10))
  until timeout 2 wmctrl -m 2>/dev/null | grep -Fx 'Name: Openbox' >/dev/null; do
    kill -0 "$wm_pid" && (( SECONDS < deadline )) || exit 1
    sleep 0.1
  done
fi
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
if [[ $mode == dirty-window-close ]]; then
  # Exercise legacy Small preferences on a constrained display. Standard is
  # restored from the old spelling, and the shell chooses its internal fallback.
  printf 'live_watch_interval_minutes = 60\n' >>"$home/config.toml"
  printf '{"version":7,"color_scheme":"dark","light_theme":"default","dark_theme":"default","language":"%s","font":"sans","size":18,"reduce_motion":true,"window_size":"compact"}\n' \
    "$language" >"$home/studio-preferences.json"
  cp -- "$home/studio-preferences.json" "$home/preferences.before"
elif [[ $mode == window-size || $mode == window-size-roomy ]]; then
  # The same synthetic Large preference must fit on a roomy display, and
  # downgrade on the 1600x900 display with window decorations.
  printf '%s\n' '{"version":7,"color_scheme":"dark","light_theme":"default","dark_theme":"default","language":"en","font":"sans","size":16,"reduce_motion":true,"window_size":"large"}' >"$home/studio-preferences.json"
  cp -- "$home/studio-preferences.json" "$home/preferences.before"
  printf '%s\n' '{"width":1200,"height":700}' >"$home/studio-window-size.json"
  cp -- "$home/studio-window-size.json" "$home/window-size.before"
fi
app+=(--home "$home")
timeout 10 "${app[@]}" album set --name 'Synthetic Studio smoke' --uids 123456 --json >/dev/null
if [[ $mode == dirty-window-close || $mode == window-size || $mode == window-size-roomy ]]; then
  timeout 10 "${app[@]}" album list --json >"$home/albums.before"
fi

cp -- "$home/config.toml" "$home/config.before"
# Diagnostic-only probes after startup has already failed. Keep all raw
# command output private: a status report or application log may include
# credentials or local metadata. A later successful probe must not pass the test.
report_probe() {
  local label=$1 probe_rc=0
  shift
  "$@" >/dev/null 2>&1 || probe_rc=$?
  printf '  %s: %d\n' "$label" "$probe_rc" >&2
}

report_startup_failure() {
  printf 'Startup timeout probes (exit 0 means success):\n' >&2
  report_probe 'Studio process' kill -0 "$pid"
  report_probe 'X11 display' timeout 2 xdotool getdisplaygeometry
  if [[ $mode != ipc ]]; then
    report_probe 'window manager query' timeout 2 wmctrl -m
    local managed=0
    timeout 2 wmctrl -lp 2>/dev/null |
      awk -v pid="$pid" '$3 == pid { found = 1 } END { exit !found }' || managed=$?
    printf '  managed window with Studio PID: %d\n' "$managed" >&2
  fi
  report_probe 'any visible window with Studio PID' timeout 2 xdotool search --onlyvisible --pid "$pid"
  report_probe 'visible window with Studio PID and exact title' \
    timeout 2 xdotool search --all --onlyvisible --pid "$pid" --name '^Weibo2GPhotos Studio$'

  # Check IPC independently even if the window query failed. The CLI can
  # successfully return an offline report with no authenticated desktop state.
  if timeout 5 "${app[@]}" status --json >"$home/status.json" 2>"$home/status.err"; then
    python3 -I -B "$script_dir/check-linux-studio-report.py" diagnose <"$home/status.json"
  else
    printf '  IPC status command exit: %d\n' "$?" >&2
  fi
}

start_studio() {
  phase='waiting for the mapped window and authenticated IPC status'
  "${app[@]}" app >"$home/app.log" 2>&1 &
  pid=$!
  local deadline=$((SECONDS + 45))
  while :; do
    if ! kill -0 "$pid" 2>/dev/null; then
      echo 'Studio exited before producing a visible window and IPC status.' >&2
      exit 1
    fi
    if timeout 5 xdotool search --all --onlyvisible --pid "$pid" --name '^Weibo2GPhotos Studio$' >/dev/null 2>&1 &&
      timeout 5 "${app[@]}" status --json >"$home/status.json" 2>"$home/status.err" &&
      python3 -I -B "$script_dir/check-linux-studio-report.py" ready <"$home/status.json"
    then
      break
    fi
    if (( SECONDS >= deadline )); then
      echo 'Timed out waiting for the Studio window from this process and the synthetic album in IPC status.' >&2
      report_startup_failure
      exit 1
    fi
    sleep 0.25
  done
  test "$(stat -c '%a' "$home/.weibo2gphotos.app.lock")" = 600
}

managed_studio_window() {
  phase='confirming the managed Studio window is owned by this process'
  # wmctrl lists managed client windows as hex XIDs, with PID in column 3.
  # Refuse multiple matches or a window owned by another process.
  window=$(timeout 5 xdotool search --all --onlyvisible --pid "$pid" --name '^Weibo2GPhotos Studio$')
  [[ $window =~ ^[0-9]+$ ]]
  printf -v xid '0x%08x' "$window"
  local deadline=$((SECONDS + 10))
  until timeout 2 wmctrl -lp | awk -v id="$xid" -v pid="$pid" \
    '$1 == id && $3 == pid { found = 1 } END { exit !found }'; do
    kill -0 "$pid" && (( SECONDS < deadline )) || exit 1
    sleep 0.1
  done
}

quit_over_ipc() {
  phase='quitting through IPC'
  timeout 20 "${app[@]}" quit --json >"$home/quit.json" 2>"$home/quit.err"
  python3 -I -B "$script_dir/check-linux-studio-report.py" quit <"$home/quit.json"
}

finish_studio() {
  local deadline=$((SECONDS + 5))
  while kill -0 "$pid" 2>/dev/null; do
    if (( SECONDS >= deadline )); then
      echo "Studio did not exit after $mode shutdown." >&2
      exit 1
    fi
    sleep 0.1
  done
  wait "$pid"
  pid=
  test ! -s "$home/.weibo2gphotos.app.lock"
  cmp -s -- "$home/config.before" "$home/config.toml"
}

start_studio
if [[ $mode != ipc ]]; then
  managed_studio_window
  if [[ $mode == window-size || $mode == window-size-roomy ]]; then
    # shellcheck source=smoke-linux-studio-window-size.sh
    source "$(dirname -- "${BASH_SOURCE[0]}")/smoke-linux-studio-window-size.sh"
    verify_window_presets
    exit 0
  fi
  if [[ $mode == dirty-window-close ]]; then
    phase="checking the $language fixture opened at its automatic small-screen fallback"
    deadline=$((SECONDS + 10))
    until geometry=$(timeout 2 xdotool getwindowgeometry --shell "$window") &&
      grep -Fxq 'WIDTH=960' <<<"$geometry" && grep -Fxq 'HEIGHT=560' <<<"$geometry"; do
      kill -0 "$pid" && (( SECONDS < deadline )) || exit 1
      sleep 0.1
    done
    phase="exercising keyboard removal cancellation, Keep editing and Discard with the $language catalog"
    timeout 90 "${observe[@]}" "$pid" "$xid" "$home" "$language"
  else
    phase='requesting Close on the clean Studio window through Openbox'
    # Request a normal close; destroying the X window would bypass Studio.
    timeout 5 wmctrl -i -c "$xid"
  fi
else
  quit_over_ipc
fi
finish_studio
if [[ $mode == dirty-window-close ]]; then
  phase='checking the disposable album list after removal cancellation and Discard'
  timeout 10 "${app[@]}" album list --json >"$home/albums.after"
  cmp -s -- "$home/albums.before" "$home/albums.after"
  cmp -s -- "$home/preferences.before" "$home/studio-preferences.json"
  mode+=" ($language, 960x560, 18px, keyboard profile removal cancellation)"
fi
echo "Native Studio smoke passed: mapped Studio, authenticated album status, $mode shutdown, and unchanged fixture config."
