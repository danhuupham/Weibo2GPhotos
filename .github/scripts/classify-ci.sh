#!/usr/bin/env bash
# Skip script checks only for verified Markdown and Rust changes.
set -euo pipefail

same_readme_commands() {
  # Keep the README/Clap parity test active if its input changes or is missing.
  local marker='runs all subcommands directly (' before after
  before=$(git grep -a -h -F --no-color -e "$marker" "$1" -- README.md) || return 1
  after=$(git grep -a -h -F --no-color -e "$marker" "$2" -- README.md) || return 1
  [[ $before == "$after" ]]
}

classify() (
  local event=$1 base=$2 head=$3 changes meta path old_mode new_mode status scope=docs
  [[ $base =~ ^[0-9a-f]{40}$ && $head =~ ^[0-9a-f]{40}$ ]] || return 1
  git cat-file -e "$base^{commit}" 2>/dev/null || return 1
  git cat-file -e "$head^{commit}" 2>/dev/null || return 1

  case "$event" in
    pull_request)
      # Compare the PR head with its unique merge base, not with unrelated base-branch changes.
      base=$(git merge-base --all "$base" "$head") || return 1
      [[ $base =~ ^[0-9a-f]{40}$ ]] || return 1
      ;;
    push) git merge-base --is-ancestor "$base" "$head" || return 1 ;;
    *) return 1 ;;
  esac

  changes=$(mktemp) || return 1
  trap 'rm -f -- "$changes"' EXIT
  # Disabling rename detection exposes the deleted path, which always takes the full path.
  git diff --raw -z --no-renames --no-ext-diff --ignore-submodules=none \
    "$base" "$head" -- >"$changes" || return 1
  [[ -s $changes ]] || return 1
  while IFS= read -r -d '' meta; do
    IFS= read -r -d '' path || return 1
    read -r old_mode new_mode _old_sha _new_sha status <<< "$meta"
    case "$old_mode $new_mode $status" in
      ':000000 100644 A'|':100644 100644 M') ;;
      *) return 1 ;;
    esac
    case "$path" in
      ACCESSIBILITY.md|AGENTS.md|CODE_OF_CONDUCT.md|CONTRIBUTING.md|SECURITY.md) ;;
      .agents/skills/*)
        # Only project-authored, docs-gate-validated guides; not vendor skills or scripts.
        [[ $path =~ ^\.agents/skills/((auth-and-verify|dev|library-ops|sync-ops)/SKILL\.md|dev/references/[A-Za-z0-9_-][A-Za-z0-9_.-]*\.md)$ ]] || return 1
        ;;
      README.md) same_readme_commands "$base" "$head" || return 1 ;;
      crates/*.rs|crates/*/Cargo.toml|Cargo.toml|Cargo.lock|rust-toolchain.toml|rustfmt.toml|clippy.toml) scope=rust ;;
      *) [[ $path =~ ^docs/([A-Za-z0-9_-][A-Za-z0-9_.-]*/)*[A-Za-z0-9_-][A-Za-z0-9_.-]*\.md$ ]] || return 1 ;;
    esac
  done <"$changes"
  echo "$scope"
)

export LC_ALL=C
classify "${1:-}" "${2:-}" "${3:-}" || echo full
