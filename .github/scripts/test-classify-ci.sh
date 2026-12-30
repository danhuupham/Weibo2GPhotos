#!/usr/bin/env bash
set -euo pipefail

classifier=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/classify-ci.sh
repo=$(mktemp -d)
trap 'rm -rf -- "$repo"' EXIT
cd -- "$repo"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
git init -q -b main --template=''
git config user.name 'CI fixture'
git config user.email 'fixture@example.invalid'
git config core.fileMode true
mkdir -p docs/design .github/workflows
echo original >docs/design/example.md
echo 'Tool runs all subcommands directly (`sync`).' >README.md
echo original >example.rs
echo original >.github/workflows/example.yml
git add .
git commit -qm base
base=$(git rev-parse HEAD)

assert_classification() {
  local expected=$1 event=$2 from=$3 to=$4 label=$5 actual
  actual=$(bash "$classifier" "$event" "$from" "$to")
  if [[ $actual != "$expected" ]]; then
    printf '%s: expected %s, got %s\n' "$label" "$expected" "$actual" >&2
    return 1
  fi
}

commit_fixture() {
  git add -A
  git commit -qm "$1"
  git rev-parse HEAD
}

echo edited >docs/design/example.md
echo community >ACCESSIBILITY.md
echo community >CODE_OF_CONDUCT.md
docs=$(commit_fixture docs)
assert_classification docs pull_request "$base" "$docs" 'docs-only PR'
assert_classification docs push "$base" "$docs" 'docs-only push'
assert_classification full workflow_dispatch "$base" "$docs" 'manual run'
assert_classification full push "$docs" "$docs" 'empty diff'
assert_classification full pull_request '' "$docs" 'missing base'
assert_classification full push 0000000000000000000000000000000000000000 "$docs" 'new branch'

mkdir -p crates/example/src
echo edited >crates/example/src/lib.rs
mixed=$(commit_fixture mixed)
assert_classification rust pull_request "$base" "$mixed" 'Markdown and Rust PR'
assert_classification rust push "$docs" "$mixed" 'Rust push'
echo changed >.github/workflows/example.yml
tooling=$(commit_fixture tooling)
assert_classification full pull_request "$base" "$tooling" 'Rust and workflow PR'
assert_classification full push "$mixed" "$docs" 'non-fast-forward push'

git checkout -q --detach "$base"
echo base-branch-edit >example.rs
new_base=$(commit_fixture base-branch-edit)
assert_classification docs pull_request "$new_base" "$docs" 'PR diverged from its base'

git checkout -q --detach "$base"
echo changed >.github/workflows/example.yml
workflow=$(commit_fixture workflow)
assert_classification full pull_request "$base" "$workflow" 'workflow edit'

for path in .ruff.toml .github/scripts/check-modern-syntax.sh \
  crates/w2g-native-webgpu/src/bridge.cpp crates/w2g-native-webgpu/include/webgpu.h; do
  git checkout -q --detach "$base"
  mkdir -p "$(dirname -- "$path")"
  echo syntax-policy >"$path"
  policy=$(commit_fixture syntax-policy)
  assert_classification full pull_request "$base" "$policy" "syntax policy edit: $path"
done

git checkout -q --detach "$base"
echo 'More narrative documentation.' >>README.md
readme=$(commit_fixture readme)
assert_classification docs pull_request "$base" "$readme" 'README prose edit'

echo 'Tool runs all subcommands directly (`sync`, `watch`).' >README.md
commands=$(commit_fixture commands)
assert_classification full pull_request "$base" "$commands" 'README command list edit'

echo 'No command list' >README.md
missing_commands=$(commit_fixture missing-commands)
assert_classification full pull_request "$base" "$missing_commands" 'README command list missing'

git checkout -q --detach "$base"
git mv docs/design/example.md docs/design/renamed.md
renamed=$(commit_fixture rename)
assert_classification full pull_request "$base" "$renamed" 'docs rename'

git checkout -q --detach "$base"
git rm -q docs/design/example.md
deleted=$(commit_fixture delete)
assert_classification full push "$base" "$deleted" 'docs deletion'

git checkout -q --detach "$base"
link=$(printf '%s' ../README.md | git hash-object -w --stdin)
git update-index --add --cacheinfo "120000,$link,docs/link.md"
git commit -qm symlink
symlink=$(git rev-parse HEAD)
assert_classification full pull_request "$base" "$symlink" 'Markdown symlink'

git checkout -q --detach "$base"
echo unknown >docs/example.txt
unknown=$(commit_fixture unknown)
assert_classification full pull_request "$base" "$unknown" 'unknown path under docs'


# Project-authored, regular Markdown uses the existing docs+fixture gate.
git checkout -q --detach "$base"
mkdir -p .agents/skills/{dev/references,auth-and-verify,library-ops,sync-ops}
echo guide >AGENTS.md
for skill in dev auth-and-verify library-ops sync-ops; do
  echo guide >".agents/skills/$skill/SKILL.md"
done
echo recipe >.agents/skills/dev/references/change-recipes.md
guides=$(commit_fixture guides)
assert_classification docs pull_request "$base" "$guides" 'owned guide Markdown'
assert_classification docs push "$base" "$guides" 'owned guide Markdown push'

mkdir -p crates/example/src
echo changed >crates/example/src/lib.rs
mixed_guides=$(commit_fixture mixed-guides)
assert_classification rust pull_request "$base" "$mixed_guides" 'guide with Rust still runs Rust CI'
echo changed >.github/workflows/example.yml
guide_tooling=$(commit_fixture guide-tooling)
assert_classification full pull_request "$base" "$guide_tooling" 'guide with changed workflow'

for path in .agents/skills/gpui-kit/SKILL.md .agents/skills/dev/references/example.sh \
  .agents/skills/unknown/SKILL.md; do
  git checkout -q --detach "$guides"
  mkdir -p "$(dirname -- "$path")"
  echo changed >"$path"
  change=$(commit_fixture unknown-guide)
  assert_classification full pull_request "$guides" "$change" "excluded guide path: $path"
done

git checkout -q --detach "$guides"
git mv AGENTS.md .agents/skills/dev/references/other.md
moved_guide=$(commit_fixture moved-guide)
assert_classification full pull_request "$guides" "$moved_guide" 'owned guide rename'
git checkout -q --detach "$guides"
git rm -q AGENTS.md
removed_guide=$(commit_fixture removed-guide)
assert_classification full pull_request "$guides" "$removed_guide" 'owned guide deletion'
git checkout -q --detach "$guides"
git update-index --add --cacheinfo "120000,$link,.agents/skills/dev/references/link.md"
git commit -qm guide-link
assert_classification full pull_request "$guides" "$(git rev-parse HEAD)" 'owned guide symlink'

echo 'CI classifier fixtures passed'
