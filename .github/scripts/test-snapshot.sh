#!/usr/bin/env bash
# Exercise the two real snapshot gates against a disposable Git graph and synthetic job results.
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
guard=$here/snapshot-guard.sh
repo=$(mktemp -d)
trap 'rm -rf -- "$repo"' EXIT
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null

reject() {
  if "$@" >/dev/null 2>&1; then
    echo 'Snapshot accepted invalid release evidence.' >&2
    exit 1
  fi
}

# Pin the event surface as well as each called native lane: a path-filtered PR
# trigger would perform the expensive builds outside a release candidate again.
for name in windows-desktop-preflight windows-studio-minimized native-wayland-experimental; do
  events=$(sed -n '/^on:$/,/^permissions:/p' "$here/../workflows/$name.yml")
  grep -Fxq '  workflow_call:' <<<"$events"
  reject grep -Eq '^  (pull_request[^:]*|push|schedule):' <<<"$events"
  grep -Fxq "    uses: ./.github/workflows/$name.yml" "$here/../workflows/snapshot.yml"
done

cd -- "$repo"
git init -q -b main --template=''
git config user.name 'Snapshot fixture'
git config user.email fixture@example.invalid
mkdir -p .github/scripts
cp "$here/publish-distributions.py" .github/scripts/
# Validate a real workspace version, lockfile and changelog before admitting tag builds.
cat > Cargo.toml <<'TOML'
[workspace.package]
version = "1.2.3"
TOML
cat > Cargo.lock <<'TOML'
[[package]]
name = "weibo2gphotos"
version = "1.2.3"
[[package]]
name = "w2g-desktop"
version = "1.2.3"
TOML
printf '# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-12-31\n\n- Example.\n' > CHANGELOG.md
git add .
git commit -qm fixture
export GITHUB_SHA GITHUB_REPOSITORY=danhuupham/Weibo2GPhotos BASE_SHA='' EVENT_DELETED=''
GITHUB_SHA=$(git rev-parse HEAD)
git update-ref refs/remotes/origin/main "$GITHUB_SHA"
export GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF=refs/heads/main
bash "$guard" source
reject env GITHUB_REF=refs/heads/feature bash "$guard" source
reject env GITHUB_EVENT_NAME=pull_request bash "$guard" source
reject env GITHUB_REPOSITORY=example/fork bash "$guard" source
reject env BASE_SHA=not-a-sha bash "$guard" source

export GITHUB_EVENT_NAME=push GITHUB_REF=refs/tags/v1.2.3 GITHUB_REF_NAME=v1.2.3 EVENT_DELETED=false
git tag -a -m fixture v1.2.3
bash "$guard" source
reject env EVENT_DELETED=true bash "$guard" source
reject env GITHUB_REF_NAME=v1.2.3-rc.1 bash "$guard" source
git commit --allow-empty -qm unmerged
reject bash "$guard" source  # checked-out commit differs from the event
GITHUB_SHA=$(git rev-parse HEAD)
reject bash "$guard" source  # not an ancestor of main

# Run the actual promotion steps against the same graph, stubbing Python only to
# observe whether a tagged script would start. No GitHub API or token is used.
release_run() {
  awk -v job="$1:" '
    /^  [a-z]+:$/ {active=($1 == job); body=0}
    active && /^        run: \|$/ {body=1; next}
    body && sub(/^          /, "") {print; next}
    {body=0}
  ' "$here/../workflows/release.yml"
}
(
  publisher=$(sed -n '/^  release:$/,$p' "$here/../workflows/release.yml")
  reject grep -Eq '^[[:space:]]+ref:' <<<"$publisher"  # only the event checkout
  provenance=$(release_run provenance)
  publish=$(release_run release)
  export GITHUB_OUTPUT="$repo/outputs" CALLS="$repo/calls"
  mkdir "$repo/mock-bin"
  cat > "$repo/mock-bin/python3" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >> "$CALLS"
STUB
  chmod +x "$repo/mock-bin/python3"
  export PATH="$repo/mock-bin:$PATH"

  git tag v2.0.0 HEAD  # synthetic off-main commit
  reject env GITHUB_REF=refs/tags/v2.0.0 bash -c "$provenance"
  reject bash -c "$provenance"  # checked-out HEAD does not match the tag
  [[ ! -e $CALLS && ! -e $GITHUB_OUTPUT ]]

  git checkout -q --detach "$GITHUB_REF"
  export SOURCE_COMMIT
  SOURCE_COMMIT=$(git rev-parse HEAD)
  reject bash -c "$provenance"  # stale event SHA, even though HEAD is on main
  reject env SOURCE_COMMIT="$GITHUB_SHA" bash -c "$publish"
  [[ ! -e $CALLS && ! -e $GITHUB_OUTPUT ]]

  GITHUB_SHA=$(git rev-parse "$GITHUB_REF")  # annotated event object peels to HEAD
  bash -c "$provenance"
  grep -Fxq "commit=$SOURCE_COMMIT" "$GITHUB_OUTPUT"
  grep -Fxq "snapshot=" "$GITHUB_OUTPUT"
  grep -Fxq -- "-I -B .github/scripts/publish-distributions.py --validate-notes" "$CALLS"
  grep -Fxq -- "-I -B .github/scripts/publish-distributions.py --find-snapshot $SOURCE_COMMIT" "$CALLS"
  bash -c "$publish"
  grep -Fxq -- "-I -B .github/scripts/publish-distributions.py" "$CALLS"
)

lanes=(source ci tests release linux-cli linux-release linux-gpui wayland windows minimized codeql)
RESULTS=$(printf '%s\n' "${lanes[@]}" | jq -Rn '[inputs | {key: ., value: {result:"success"}}] | from_entries')
export RESULTS
bash "$guard" acceptance
for lane in "${lanes[@]}"; do
  reject env RESULTS="$(jq -c --arg k "$lane" 'del(.[$k])' <<< "$RESULTS")" bash "$guard" acceptance
  for result in skipped cancelled failure; do
    reject env RESULTS="$(jq -c --arg k "$lane" --arg state "$result" '.[$k].result = $state' <<< "$RESULTS")" bash "$guard" acceptance
  done
done
reject env RESULTS='{}' bash "$guard" acceptance
reject env RESULTS=invalid bash "$guard" acceptance
echo 'Snapshot source, native triggers and acceptance fixtures passed.'
