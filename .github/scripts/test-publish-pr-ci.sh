#!/usr/bin/env bash
set -euo pipefail

publisher=$(dirname -- "${BASH_SOURCE[0]}")/publish-pr-ci.sh
GITHUB_REPOSITORY=example/project

# Exercise the publisher without credentials or network access.
gh() {
  case "$*" in
    'api repos/example/project/actions/runs/42')
      echo '{"path":".github/workflows/ci.yml","event":"pull_request","status":"completed",
        "head_branch":"feature","head_repository":{"id":5},"head_sha":"abc","pull_requests":'"$prs"',
        "created_at":"2026-01-02T00:00:00Z",
        "run_number":7,"run_attempt":2,"conclusion":"failure","html_url":"https://example.org/run"}' ;;
    'api repos/example/project/commits/abc/pulls')
      echo '[{"state":"open","number":9,"created_at":"2026-01-01T00:00:00Z",
        "head":{"ref":"feature","repo":{"id":5},"sha":"'"$head"'"}}]' ;;
    'api --paginate repos/example/project/actions/runs/42/jobs?per_page=100')
      echo '{"jobs":[{"name":"Tests](bad) | @user","conclusion":"failure","html_url":"https://example.org/job"}]}'
      echo '{"jobs":[{"name":"Docs","conclusion":"skipped","html_url":"https://example.org/docs"}]}' ;;
    'api --method PUT repos/example/project/pulls/9/artifacts/ci-report '*)
      printf '%s\n' "$@" ;;
    *) echo "Unexpected gh command" >&2; return 1 ;;
  esac
}

head=abc
prs='[]'
report=$(source "$publisher" 42)
[[ $report == *'commit_oid=abc'* && $report == *'body=## CI · failure'* ]]
[[ $report == *'https://example.org/run/attempts/2'* && $report == *'https://example.org/job) | failure |'* ]]
[[ $report == *'https://example.org/docs) | skipped |'* && $report != *'](bad)'* && $report != *'@user'* ]]

prs='[{"number":8}]'
other=$(source "$publisher" 42)
[[ $other == 'No unique open PR'* ]]

prs='[{"number":9}]'
[[ $(source "$publisher" 42) == "$report" ]]
head=def
stale=$(source "$publisher" 42)
[[ $stale == 'No unique open PR'* ]]
echo 'Pull request report fixtures passed'
