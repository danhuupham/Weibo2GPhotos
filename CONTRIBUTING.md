# Contributing

We follow [GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow).
The checks and merge settings below are specific to Weibo2GPhotos.

Use [private reporting](SECURITY.md) for vulnerabilities. For public issues,
choose the [bug report](.github/ISSUE_TEMPLATE/bug_report.md) or
[feature request](.github/ISSUE_TEMPLATE/feature_request.md) template.
Use sample data and redact personal details.

## Branch names

Follow [GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow#create-a-branch)
and [Microsoft's Git branching guidance](https://learn.microsoft.com/en-us/azure/devops/repos/git/git-branching-guidance#keep-your-branch-strategy-simple):
start from the latest upstream `main`, give each change a short, descriptive
branch name, and use separate branches for unrelated work.

Use [simple names that work well in shells](https://docs.github.com/en/get-started/using-git/dealing-with-special-characters-in-branch-and-tag-names),
such as `fix-weibo-timezone` or `fix/weibo-timezone`. Prefixes such as `fix/`
and `docs/` are optional. Check names against
[Git's reference syntax](https://git-scm.com/docs/git-check-ref-format).

Keep each pull request focused on one logical change, as described in
[Google's code review guidance](https://google.github.io/eng-practices/review/developer/small-cls.html).
Follow the [review and merge process](#review-and-merge) for CI and branch cleanup.

## Prepare a change

1. Follow the [Windows](README.md#build) or [headless Linux](README.md#headless-linux-x86_64)
   build instructions. If you don't have write access,
   [create a fork](https://docs.github.com/en/get-started/exploring-projects-on-github/contributing-to-a-project).
   Enable [Git hooks](README.md#run-checks) only in a trusted checkout.
2. Create a branch following the [branch naming guidance](#branch-names).
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep real accounts and library data out of development and CI.
4. Run `cargo gate --fast` while iterating. For Rust changes, run
   `cargo fmt --all --check` and a focused test for the affected code first. For behavior
   changes, add an offline regression test and update the
   [documentation](docs/README.md#writing-rules) in the same commit.

On x86_64 Linux, follow the [headless build instructions](README.md#headless-linux-x86_64)
and run `cargo test --locked --workspace`. Windows remains the validation target
for Studio, its tray, and the Windows launcher.

For a Studio behavior or visual change, start with one user task and its
expected result. Walk the whole task in the native app with synthetic data,
including relevant Cancel and error paths. In the PR, name the platform, the steps
you tried, and what you observed. For visual changes, attach before-and-after
screenshots from the running app using the same fixture and window size. Follow
the [Studio design guide](DESIGN.md). Label simulated checks separately. If
native verification is unavailable, record which paths still need it.

If a check blocks one task, record the blocker and who will follow it up. Move
to independent work while the check runs rather than rerunning an unchanged
build.

## Development tools

Follow the [technology and version policy](docs/design/architecture.md#technology-and-version-policy) when choosing a library or upgrading Rust and dependencies.

| When | Command | Coverage |
| :--- | :--- | :--- |
| Editing Markdown | `cargo check-docs` | Links, anchors, paths, crate table and page index |
| Iterating locally | `cargo gate --fast` | Formatting, Clippy, tests, docs and fixture checks |
| Diagnosing Rust or Cargo versions (optional) | `cargo check-versions` | [Online diagnostic](docs/design/architecture.md#local-version-check) for the stable toolchain, direct dependencies and the lockfile |
| Before pushing | `cargo gate` | Full [quality gate](docs/design/architecture.md#quality-gate), including Rustdoc and dependency checks |

The full gate requires `cargo-machete` and `cargo-deny`. If you use
`cargo-binstall`: `cargo binstall -y cargo-machete cargo-deny`. See the
[test quality guide](.agents/skills/w2g-test-quality/SKILL.md) for optional
`cargo-nextest`, coverage and scoped mutation tests.

[CI](.github/workflows/ci.yml) uses a fast path for additions and edits to
[allowlisted Markdown](.github/scripts/classify-ci.sh). The README command-list
line still triggers full CI if changed or missing. See the
[quality gate](docs/design/architecture.md#quality-gate) for the hosted checks
and packaged Linux CLI.

## Publish a pull request

1. Review `git diff --cached` before each commit. Follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/),
   for example `fix(sync): retain pending photos after a retry`.
2. Before pushing, check every outgoing commit, its message and any screenshots
   for [private data](SECURITY.md). A later deletion leaves earlier commits public.
3. Run the [full `cargo gate`](docs/design/architecture.md#quality-gate).
   Push your branch and open a pull request against `main`. Use a draft for early feedback.
4. Write the PR title as a Conventional Commit. It becomes the default squash
   commit subject. Use the [PR template](.github/pull_request_template.md) to
   explain the change, any risk to photos, albums or local state and the checks
   you ran. Link the related issue if there is one.

## Review and merge

- **Contributors** should [review their diff](https://docs.github.com/en/pull-requests/concepts/helping-others-review-your-changes)
  and push follow-up commits to the same branch to address feedback.
- **Maintainers** should review [changes from forks](SECURITY.md#protect-your-account-and-library)
  before [approving workflow runs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks)
  for any external contributor.
- **Repository settings** require the branch to be current with `main` and the
  [CI checks](.github/workflows/ci.yml) to pass. The maintainer can
  [squash merge](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/configuring-commit-squashing-for-pull-requests)
  without a second reviewer. GitHub automatically deletes merged topic branches
  in this repository. If you used a fork, delete your branch after the merge.
