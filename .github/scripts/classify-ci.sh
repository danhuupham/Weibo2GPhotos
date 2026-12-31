#!/usr/bin/env bash
# Skip script checks only for verified Markdown and Rust changes.
set -euo pipefail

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
      README.md)
        # The clap parity test checks this link, not the README's prose.
        if ! git grep -q -F '](docs/cli-and-automation.md)' "$head" -- README.md; then
          [[ $scope != docs ]] || scope=cli
        fi ;;
      docs/cli-and-automation.md|docs/reference/gphotos-rpc.md|docs/agent-integration.md|\
      crates/weibo2gphotos/src/cli/agent_skills.rs|crates/weibo2gphotos/src/cli/agent_albums*.rs|\
      crates/weibo2gphotos/src/cli/weibo.rs|crates/weibo2gphotos/src/cli/mcp.rs|\
      crates/weibo2gphotos/src/cli/mcp/*.rs|crates/weibo2gphotos/tests/it/cli_weibo.rs|\
      crates/weibo2gphotos/tests/it/maintenance_cli.rs|crates/weibo2gphotos/tests/it/sync_plan_cli.rs)
        # CLI-only source, embedded operating guide or Rust-tested documentation.
        [[ $scope != docs ]] || scope=cli ;;
      crates/*/build.rs|crates/weibo2gphotos/src/bin/*|crates/w2g-native-webgpu/*|\
      crates/w2g-platform/src/lib.rs|crates/w2g-platform/src/system_directml.rs|crates/w2g-media/src/yunet.rs|\
      crates/w2g-media/src/yunet/*|crates/w2g-media/tests/it/main.rs|\
      crates/weibo2gphotos/tests/windows_system_directml.rs)
        return 1 ;;
      crates/w2g-platform/src/win32.rs|crates/w2g-platform/src/session.rs|\
      crates/weibo2gphotos/src/main.rs|crates/weibo2gphotos/src/lib.rs)
        return 1 ;;
      crates/*.rs) scope=rust ;;
      *) [[ $path =~ ^docs/([A-Za-z0-9_-][A-Za-z0-9_.-]*/)*[A-Za-z0-9_-][A-Za-z0-9_.-]*\.md$ ]] || return 1 ;;
    esac
  done <"$changes"
  echo "$scope"
)

export LC_ALL=C
classify "${1:-}" "${2:-}" "${3:-}" || echo full
