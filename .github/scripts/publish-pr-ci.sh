#!/usr/bin/env bash
set -euo pipefail

repo="repos/$GITHUB_REPOSITORY"
run_path="$repo/actions/runs/${1:?Expected a CI run ID}"
run=$(gh api "$run_path" | jq -ce '
  select(.path == ".github/workflows/ci.yml" and .event == "pull_request" and .status == "completed")
  | {head_sha, head_branch, repo_id: .head_repository.id, prs: [.pull_requests[].number],
     created_at, html_url, run_number, run_attempt, conclusion}')
sha=$(jq -r '.head_sha' <<< "$run")

# Fork runs can have an empty pull_requests array. Match the live head before writing.
pr=$(gh api "$repo/commits/$sha/pulls" | jq -r --argjson run "$run" '
  map(select(.state == "open" and .created_at <= $run.created_at and
             (.number as $n | $run.prs == [] or ($run.prs | index($n))) and
             .head.sha == $run.head_sha and
             .head.ref == $run.head_branch and .head.repo.id == $run.repo_id))
  | if length == 1 then .[0].number else empty end')
if [[ -z $pr ]]; then
  echo "No unique open PR still points to this run. Skipping the report."
  exit 0
fi

# Job names can come from a fork. Keep Markdown and links under the publisher's control.
body=$(gh api --paginate "$run_path/jobs?per_page=100" | jq -ers --argjson run "$run" '
  def job_name: gsub("[^a-zA-Z0-9 (),._/-]"; " ");
  "## CI · \($run.conclusion)\n",
  "[Run #\($run.run_number), attempt \($run.run_attempt)](\($run.html_url)/attempts/\($run.run_attempt)) for `\($run.head_sha[0:12])`\n",
  "| Job | Result |", "| --- | --- |",
  (.[].jobs[] | "| [\(.name | job_name)](\(.html_url)) | \(.conclusion // .status) |")')

gh api --method PUT "$repo/pulls/$pr/artifacts/ci-report" --silent \
  -H 'X-GitHub-Api-Version: 2026-03-10' -f "commit_oid=$sha" -f "body=$body"
