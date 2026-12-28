#!/usr/bin/env bash
# Sourced by smoke-linux-studio.sh after it starts and verifies an owned Studio
# window. Reuse its private home, app environment and process/IPC checks.

wait_for_window_state() {
  local deadline=$((SECONDS + 10))
  until "$@"; do
    kill -0 "$pid" && (( SECONDS < deadline )) || exit 1
    sleep 0.1
  done
}

normal_client_size() {
  local geometry state
  geometry=$(timeout 2 xdotool getwindowgeometry --shell "$window") || return 1
  state=$(timeout 2 xprop -id "$xid" _NET_WM_STATE) || return 1
  grep -Fxq "WIDTH=$1" <<<"$geometry" &&
    grep -Fxq "HEIGHT=$2" <<<"$geometry" &&
    [[ $state != *_NET_WM_STATE_MAXIMIZED_* &&
      $state != *_NET_WM_STATE_FULLSCREEN* &&
      $state != *_NET_WM_STATE_HIDDEN* ]]
}

has_wm_state() {
  local state flag
  state=$(timeout 2 xprop -id "$xid" _NET_WM_STATE) || return 1
  for flag in "$@"; do
    [[ $state == *"_NET_WM_STATE_$flag"* ]] || return 1
  done
}

enlarged_client_size() {
  timeout 2 xdotool getwindowgeometry --shell "$window" |
    awk -F= '$1 == "WIDTH" { w=$2 } $1 == "HEIGHT" { h=$2 }
      END { exit !(w ~ /^[0-9]+$/ && h ~ /^[0-9]+$/ &&
                   w >= 1280 && h >= 720 && (w > 1280 || h > 720)) }'
}

hidden_studio_window() {
  has_wm_state HIDDEN MAXIMIZED_VERT MAXIMIZED_HORZ || return 1
  local result=0
  timeout 2 xdotool search --all --onlyvisible --pid "$pid" --name '^Weibo2GPhotos Studio$' >/dev/null 2>&1 || result=$?
  [[ $result == 1 ]]
}

verify_window_presets() {
  local state
  if [[ $mode == window-size-roomy ]]; then
    phase='checking the actual Large native client on the 1920x1080 fixture'
    wait_for_window_state normal_client_size 1600 900
    quit_over_ipc
    finish_studio
    cmp -s -- "$home/preferences.before" "$home/studio-preferences.json"
    cmp -s -- "$home/window-size.before" "$home/studio-window-size.json"
    timeout 10 "${app[@]}" album list --json >"$home/albums.after"
    cmp -s -- "$home/albums.before" "$home/albums.after"
    echo 'Native Studio presets passed: preferred Large opened at 1600x900 on the roomy display.'
    return
  fi
  phase='checking the Large preference falls back to Standard rather than obsolete 1200x700 geometry'
  wait_for_window_state normal_client_size 1280 720
  phase='closing the Studio window at its effective preset'
  timeout 5 wmctrl -i -c "$xid"
  finish_studio
  cmp -s -- "$home/preferences.before" "$home/studio-preferences.json"
  cmp -s -- "$home/window-size.before" "$home/studio-window-size.json"

  # Compare the same X11 client geometry on reopen, not logical JSON pixels
  # against server-side border sizes. Every launch must prove ownership and IPC.
  for state in maximized fullscreen hidden; do
    start_studio
    managed_studio_window
    phase="restoring the normal client size before testing $state"
    wait_for_window_state normal_client_size 1280 720
    sleep 0.5
    normal_client_size 1280 720
    phase="changing Studio to $state"
    if [[ $state == fullscreen ]]; then
      timeout 5 wmctrl -i -r "$xid" -b add,fullscreen
      wait_for_window_state has_wm_state FULLSCREEN
    else
      timeout 5 wmctrl -i -r "$xid" -b add,maximized_vert,maximized_horz
      wait_for_window_state has_wm_state MAXIMIZED_VERT MAXIMIZED_HORZ
    fi
    wait_for_window_state enlarged_client_size
    sleep 0.5
    enlarged_client_size
    if [[ $state == fullscreen ]]; then
      has_wm_state FULLSCREEN
    else
      has_wm_state MAXIMIZED_VERT MAXIMIZED_HORZ
    fi
    if [[ $state == hidden ]]; then
      # Minimize an enlarged window, whose geometry must not replace the
      # preferred preset. Quit through authenticated IPC while hidden.
      timeout 5 xdotool windowminimize "$window"
      wait_for_window_state hidden_studio_window
      enlarged_client_size
      phase='quitting the minimized Studio window'
      quit_over_ipc
    else
      phase="closing Studio while $state"
      timeout 5 wmctrl -i -c "$xid"
    fi
    finish_studio
    phase="checking that $state did not replace the Large preference"
    cmp -s -- "$home/preferences.before" "$home/studio-preferences.json"
    cmp -s -- "$home/window-size.before" "$home/studio-window-size.json"
  done
  timeout 10 "${app[@]}" album list --json >"$home/albums.after"
  cmp -s -- "$home/albums.before" "$home/albums.after"
  echo 'Native Studio presets passed: effective Standard on restart, obsolete geometry ignored and preferred Large preserved through maximized, fullscreen and minimized exits.'
}
