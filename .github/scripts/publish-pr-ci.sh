#!/usr/bin/env bash
set -euo pipefail

repo="repos/$GITHUB_REPOSITORY"
run_path="$repo/actions/runs/${1:?Expected a CI run ID}/attempts/${2:?Expected a run attempt}"
run=$(gh api "$run_path" | jq -ce '
  select(.path == ".github/workflows/ci.yml" and .event == "pull_request" and .status == "completed")
  | {head_sha, head_branch, repo_id: .head_repository.id, prs: [.pull_requests[]?.number],
     base: .pull_requests[0].base.ref, created_at, html_url, run_number, run_attempt, conclusion}')
sha=$(jq -r '.head_sha' <<< "$run")

# GitHub can change the PRs associated with a run after the event was sent.
pr=$(jq -r --argjson event_prs "$RUN_PRS" '
  select(.prs == $event_prs and (.prs | length) == 1) | .prs[0] // empty' <<< "$run")
if [[ -z $pr ]]; then
  echo 'Skipping the report. The event and attempt do not identify a single PR.'
  exit 0
fi

# Job names can come from a fork. Keep Markdown and links under the publisher's control.
body=$(gh api --paginate "$run_path/jobs?per_page=100" | jq -ers --argjson run "$run" '
  def job_name: gsub("[^a-zA-Z0-9 (),._/-]"; " ");
  "## CI · \($run.conclusion)\n",
  "[Run #\($run.run_number), attempt \($run.run_attempt)](\($run.html_url)/attempts/\($run.run_attempt)) for `\($run.head_sha[0:12])`\n",
  "| Job | Result |", "| --- | --- |",
  (.[].jobs[] | "| [\(.name | job_name)](\(.html_url)) | \(.conclusion // .status) |")')

matches=$(gh api "$repo/pulls/$pr" | jq -r --argjson run "$run" '
  .number == $run.prs[0] and .state == "open" and .created_at <= $run.created_at and
  .base.ref == $run.base and $run.repo_id != null and .head.repo.id == $run.repo_id and
  .head.ref == $run.head_branch and .head.sha == $run.head_sha')
if [[ $matches != true ]]; then
  echo 'Skipping the report. The PR closed or no longer matches this run.'
  exit 0
fi

gh api --method PUT "$repo/pulls/$pr/artifacts/ci-report" --silent \
  -H 'X-GitHub-Api-Version: 2026-03-10' -f "commit_oid=$sha" -f "body=$body"
