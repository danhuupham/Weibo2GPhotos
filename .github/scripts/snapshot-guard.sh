#!/usr/bin/env bash
# A snapshot is eligible only if its source and every named release lane are proven.
set -euo pipefail

source_guard() {
  test "$GITHUB_REPOSITORY" = danhuupham/Weibo2GPhotos
  commit=$(git rev-parse HEAD)
  test "$(git rev-parse "$GITHUB_SHA^{commit}")" = "$commit"
  git merge-base --is-ancestor "$commit" refs/remotes/origin/main
  case "$GITHUB_EVENT_NAME:$GITHUB_REF" in
    workflow_dispatch:refs/heads/main) ;;
    push:refs/tags/v*)
      test "$EVENT_DELETED" = false
      test "$(git rev-parse "$GITHUB_REF^{commit}")" = "$commit"
      python3 -I -B .github/scripts/publish-distributions.py --validate-notes
      ;;
    *) echo 'Only a main snapshot or a stable main release tag is accepted.' >&2; exit 1 ;;
  esac
  if [[ -n $BASE_SHA ]]; then
    [[ $BASE_SHA =~ ^[a-f0-9]{40}$ ]]
    git merge-base --is-ancestor "$BASE_SHA" "$commit"
  fi
}

accept() {
  jq -e '
    keys == (["source","ci","tests","release","linux-cli","linux-release","linux-gpui",
              "wayland","windows","minimized","codeql"] | sort)
    and all(.[]; .result == "success")
  ' <<< "$RESULTS" >/dev/null
}

case "${1:-}" in
  source) source_guard ;;
  acceptance) accept ;;
  *) echo 'Usage: snapshot-guard.sh source|acceptance' >&2; exit 2 ;;
esac
