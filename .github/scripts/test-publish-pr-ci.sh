#!/usr/bin/env bash
set -euo pipefail

publisher=$(dirname -- "${BASH_SOURCE[0]}")/publish-pr-ci.sh
GITHUB_REPOSITORY=example/project

# Exercise the publisher without credentials or network access.
gh() {
  case "$*" in
    'api repos/example/project/actions/runs/42/attempts/2')
      echo '{"path":".github/workflows/ci.yml","event":"pull_request","status":"completed",
        "head_branch":"feature","head_repository":{"id":5},"head_sha":"abc","pull_requests":'"$prs"',
        "created_at":"2026-01-02T00:00:00Z",
        "run_number":7,"run_attempt":2,"conclusion":"failure","html_url":"https://example.org/run"}' ;;
    'api repos/example/project/pulls/8')
      echo '{"state":"closed","number":8,"created_at":"2026-01-01T00:00:00Z",
        "base":{"ref":"stable"},"head":{"ref":"feature","repo":{"id":5},"sha":"abc"}}' ;;
    'api repos/example/project/pulls/9')
      echo '{"state":"open","number":9,"created_at":"2026-01-01T00:00:00Z",
        "base":{"ref":"main"},"head":{"ref":"feature","repo":{"id":5},"sha":"'"$head"'"}}' ;;
    'api --paginate repos/example/project/actions/runs/42/jobs?per_page=100')
      echo '{"jobs":[{"name":"Rerun","run_attempt":3,"status":"in_progress"}]}' ;;
    'api --paginate repos/example/project/actions/runs/42/attempts/2/jobs?per_page=100')
      echo '{"jobs":[{"name":"Tests](bad) | @user","conclusion":"failure","html_url":"https://example.org/job"}]}'
      echo '{"jobs":[{"name":"Docs","conclusion":"skipped","html_url":"https://example.org/docs"}]}' ;;
    'api --method PUT repos/example/project/pulls/9/artifacts/ci-report '*)
      printf '%s\n' "$@" ;;
    *) echo "Unexpected gh command" >&2; return 1 ;;
  esac
}

head=abc
RUN_PRS='[9]'
prs='[{"number":9,"base":{"ref":"main"}}]'
# shellcheck source=publish-pr-ci.sh
report=$(source "$publisher" 42 2)
[[ $report == *'commit_oid=abc'* && $report == *'body=## CI · failure'* ]]
[[ $report != *'Rerun'* ]]
[[ $report == *'https://example.org/run/attempts/2'* && $report == *'https://example.org/job) | failure |'* ]]
[[ $report == *'https://example.org/docs) | skipped |'* && $report != *'](bad)'* && $report != *'@user'* ]]

assert_skipped() {
  local result
  # shellcheck source=publish-pr-ci.sh
  result=$(source "$publisher" 42 2)
  [[ $result == 'Skipping the report.'* ]]
}

head=def
assert_skipped
head=abc

# PR 8 closed while PR 9 remained open against a different base with the same head.
RUN_PRS='[8]'
assert_skipped
prs='[{"number":8,"base":{"ref":"stable"}}]'
assert_skipped
RUN_PRS='[]'
prs='[]'
assert_skipped
RUN_PRS='[8,9]'
prs='[{"number":8},{"number":9}]'
assert_skipped
echo 'Pull request report fixtures passed'
