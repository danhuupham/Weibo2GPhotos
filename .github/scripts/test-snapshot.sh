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

# Automatic main and tag/manual workflows must not cancel one another.
main_workflow=$here/../workflows/main-snapshot.yml
grep -Fxq '  push:' "$main_workflow"
grep -Fxq '    branches: [main]' "$main_workflow"
grep -Fxq '  group: main-distribution-snapshot' "$main_workflow"
grep -Fxq '  cancel-in-progress: true' "$main_workflow"
grep -Fxq '    uses: ./.github/workflows/snapshot.yml' "$main_workflow"
# Fast checks run once: inside a full snapshot or directly for covered docs.
ci_workflow=$here/../workflows/ci.yml
reject grep -Eq '^  push:' "$ci_workflow"
grep -Fxq '  pull_request:' "$ci_workflow"
grep -Fxq '  workflow_call:' "$ci_workflow"
grep -Fq "github.event_name == 'pull_request' && github.ref || github.run_id" "$ci_workflow"
grep -Fxq '    uses: ./.github/workflows/ci.yml' "$here/../workflows/snapshot.yml"
docs_job=$(sed -n '/^  docs-ci:$/,/^$/p' "$main_workflow")
grep -Fxq "    if: needs.scope.outputs.full == 'false'" <<<"$docs_job"
grep -Fxq '    uses: ./.github/workflows/ci.yml' <<<"$docs_job"
grep -Fxq '    needs: [scope, docs-ci, snapshot]' "$main_workflow"
reject grep -Fq 'main-distribution-snapshot' "$here/../workflows/release.yml"
reject grep -Eq '^  (push|pull_request[^:]*):' "$here/../workflows/snapshot.yml"
grep -Fxq "    if: needs.provenance.outputs.snapshot == ''" "$here/../workflows/release.yml"
# Both reused and freshly accepted candidates deliver pinned carrier identities,
# not a mutable run/name selector, to the privileged publisher.
grep -Fxq '        value: ${{ jobs.acceptance.outputs.evidence }}' "$here/../workflows/snapshot.yml"
grep -Fxq '      evidence: ${{ steps.pin.outputs.evidence }}' "$here/../workflows/snapshot.yml"
grep -Fxq '          SOURCE_EVIDENCE: ${{ needs.provenance.outputs.snapshot || needs.candidate.outputs.evidence }}' "$here/../workflows/release.yml"
for carrier in modern legacy cli studio; do
  grep -Fxq "      ${carrier}_id: \${{ steps.${carrier}.outputs.artifact-id }}" "$here/../workflows/snapshot.yml"
  grep -Fxq "      ${carrier}_digest: \${{ steps.${carrier}.outputs.artifact-digest }}" "$here/../workflows/snapshot.yml"
  grep -Fxq "        id: $carrier" "$here/../workflows/snapshot.yml"
done
reject grep -Fq '          SOURCE_RUN:' "$here/../workflows/release.yml"

cd -- "$repo"
git init -q -b main --template=''
git config user.name 'Snapshot fixture'
git config user.email fixture@example.invalid
mkdir -p .github/scripts
cp "$here/publish-distributions.py" "$here/pr-checks.py" "$guard" .github/scripts/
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
GITHUB_EVENT_NAME=push EVENT_DELETED=false bash "$guard" source
reject env GITHUB_EVENT_NAME=push EVENT_DELETED=true bash "$guard" source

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
# The actual accepted candidate job exports upload outputs as an immutable
# evidence manifest. This runs only in the disposable Git fixture, with no
# checkout, remote connection or publication.
(
  export GITHUB_SHA GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main GITHUB_RUN_ID=123 GITHUB_RUN_ATTEMPT=1
  GITHUB_SHA=$(git rev-parse HEAD)
  export GITHUB_OUTPUT="$repo/acceptance-output"
  acceptance_run=$(awk '/^  acceptance:$/ {active=1; next} /^  [a-z]+:$/ {active=0} active && /^        run: \|$/ {body=1; next} active && body && sub(/^          /, "") {print; next} {body=0}' "$here/../workflows/snapshot.yml")
  digest=$(printf '%064d' 1)
  RESULTS=$(jq -c --arg digest "$digest" '.release.outputs = {modern_id:"1",modern_digest:$digest,legacy_id:"2",legacy_digest:$digest} | .["linux-release"].outputs={studio_id:"3",studio_digest:$digest} | .["linux-cli"].outputs={cli_id:"4",cli_digest:$digest}' <<< "$RESULTS")
  bash -c "$acceptance_run"
  sed -n 's/^evidence=//p' "$GITHUB_OUTPUT" | jq -e --arg commit "$GITHUB_SHA" '.kind=="automatic" and .run==123 and .attempt==1 and .commit==$commit and (.artifacts|length)==4 and .artifacts["weibo2gphotos-windows-x86_64"].id==1'
  : > "$GITHUB_OUTPUT"
  reject env RESULTS="$(jq -c 'del(.release.outputs.modern_id)' <<< "$RESULTS")" bash -c "$acceptance_run"
  test ! -s "$GITHUB_OUTPUT"
)
for full in true false; do
  expected=skipped
  docs=success
  if [[ $full == true ]]; then expected=success; docs=skipped; fi
  RESULTS=$(jq -nc --arg full "$full" --arg result "$expected" --arg docs "$docs" \
    '{scope:{result:"success",outputs:{full:$full}},snapshot:{result:$result},"docs-ci":{result:$docs}}')
  bash "$guard" main-acceptance
  reject env RESULTS="$(jq -c 'del(.["docs-ci"])' <<< "$RESULTS")" bash "$guard" main-acceptance
  for state in success skipped failure cancelled; do
    if [[ $state != "$docs" ]]; then
      reject env RESULTS="$(jq -c --arg result "$state" '.["docs-ci"].result=$result' <<< "$RESULTS")" bash "$guard" main-acceptance
    fi
  done
  for state in failure cancelled; do
    reject env RESULTS="$(jq -c --arg result "$state" '.snapshot.result=$result' <<< "$RESULTS")" bash "$guard" main-acceptance
  done
  for invalid in missing bogus; do
    reject env RESULTS="$(jq -c --arg full "$invalid" '.scope.outputs.full=$full' <<< "$RESULTS")" bash "$guard" main-acceptance
  done
  reject env RESULTS="$(jq -c 'del(.scope)' <<< "$RESULTS")" bash "$guard" main-acceptance
  reject env RESULTS="$(jq -c '.scope.result="failure"' <<< "$RESULTS")" bash "$guard" main-acceptance
  wrong=success
  if [[ $full == true ]]; then wrong=skipped; fi
  reject env RESULTS="$(jq -c --arg result "$wrong" '.snapshot.result=$result' <<< "$RESULTS")" bash "$guard" main-acceptance
done

# Execute the actual automatic main scope step. A docs push cannot skip the
# latest matrix if its predecessor is missing, failed or cancelled (or if the
# API is unavailable). Stubbing the read-only evidence lookup avoids any
# GitHub request while exercising the real Git selector and source guard.
(
  main_scope=$(awk '/^  scope:$/ {active=1; next} /^  [a-z]+:$/ {active=0} active && /^        run: \|$/ {body=1; next} active && body && sub(/^          /, "") {print; next} {body=0}' "$main_workflow")
  base=$(git rev-parse refs/remotes/origin/main)
  git checkout -q --detach "$base"
  mkdir -p docs
  printf '# Ordinary docs\n' > docs/prose.md
  git add docs/prose.md
  git commit -qm 'docs only'
  export GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main EVENT_DELETED=false BASE_SHA=$base
  GITHUB_SHA=$(git rev-parse HEAD)
  git update-ref refs/remotes/origin/main "$GITHUB_SHA"
  export REAL_PYTHON GITHUB_OUTPUT="$repo/main-output" CALLS="$repo/main-calls"
  REAL_PYTHON=$(command -v python3)
  mkdir "$repo/main-mock-bin"
  cat > "$repo/main-mock-bin/python3" <<'STUB'
#!/bin/sh
case "$*" in
  *--main-covered*) printf '%s\n' "$*" >> "$CALLS"; printf '%s\n' "$COVERED"; exit "$COVERED_STATUS" ;;
  *) exec "$REAL_PYTHON" "$@" ;;
esac
STUB
  chmod +x "$repo/main-mock-bin/python3"
  export PATH="$repo/main-mock-bin:$PATH"
  for status in true false unavailable; do
    : > "$GITHUB_OUTPUT"
    export COVERED=$status COVERED_STATUS=0
    expected=true
    if [[ $status == true ]]; then expected=false; fi
    if [[ $status == unavailable ]]; then COVERED_STATUS=1; fi
    bash -c "$main_scope"
    grep -Fxq "full=$expected" "$GITHUB_OUTPUT"
  done
  grep -Fxq -- "-I -B .github/scripts/publish-distributions.py --main-covered $base" "$CALLS"
  : > "$CALLS"
  : > "$GITHUB_OUTPUT"
  BASE_SHA=$GITHUB_SHA
  printf '# embedded notice\n' > THIRD_PARTY_NOTICES.md
  git add THIRD_PARTY_NOTICES.md
  git commit -qm 'build input'
  GITHUB_SHA=$(git rev-parse HEAD)
  git update-ref refs/remotes/origin/main "$GITHUB_SHA"
  COVERED=true COVERED_STATUS=0 bash -c "$main_scope"
  grep -Fxq 'full=true' "$GITHUB_OUTPUT"
  [[ ! -s $CALLS ]]
  reject env EVENT_DELETED=true bash -c "$main_scope"
)
echo 'Snapshot source, native triggers, main scope and acceptance fixtures passed.'
