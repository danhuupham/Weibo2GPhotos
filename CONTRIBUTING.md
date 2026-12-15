# Contributing

We follow [GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow).
The checks and merge settings below are specific to Weibo2GPhotos.

Use [private reporting](SECURITY.md) for vulnerabilities. For a bug, include
your Windows version, commit, steps to reproduce, and expected and actual results.
Use sample data and redact personal details.

## Prepare a change

1. Follow the [Windows build instructions](README.md#build). If you don't have
   write access, [create a fork](https://docs.github.com/en/get-started/exploring-projects-on-github/contributing-to-a-project)
   and use its clone URL. Enable [Git hooks](README.md#run-checks) in a trusted checkout.
2. Create a branch from the latest upstream `main`. Give it a short, descriptive
   name and use a separate branch for each unrelated change.
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep real accounts and library data out of development and CI.
4. Run `cargo gate --fast` while iterating. For behavior changes, add an offline
   regression test and update the [documentation](docs/README.md#writing-rules) in the same commit.

## Publish a pull request

1. Review `git diff --cached` before each commit. Follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/),
   for example `fix(sync): retain pending photos after a retry`.
2. Before pushing, check every outgoing commit, its message and any screenshots
   for [private data](SECURITY.md). A later deletion leaves earlier commits public.
3. Run `cargo check-versions` online, then the [full `cargo gate`](docs/design/architecture.md#quality-gate).
   Push your branch and open a pull request against `main`. Use a draft for early feedback.
4. Write the PR title as a Conventional Commit. It becomes the default squash
   commit subject. Explain the change, any risk to photos or local state and
   the checks you ran. Link the related issue if there is one.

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
