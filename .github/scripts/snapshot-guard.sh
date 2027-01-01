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
    push:refs/heads/main) test "$EVENT_DELETED" = false ;;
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

accept_main() {
  jq -e '
    keys == ["docs-ci", "scope", "snapshot"] and .scope.result == "success"
    and ((.scope.outputs.full == "true" and .snapshot.result == "success" and .["docs-ci"].result == "skipped")
         or (.scope.outputs.full == "false" and .snapshot.result == "skipped" and .["docs-ci"].result == "success"))
  ' <<< "$RESULTS" >/dev/null
}

case "${1:-}" in
  source) source_guard ;;
  acceptance) accept ;;
  main-acceptance) accept_main ;;
  *) echo 'Usage: snapshot-guard.sh source|acceptance|main-acceptance' >&2; exit 2 ;;
esac
