# Contributing

Use [private reporting](SECURITY.md) for vulnerabilities. For a bug, include
your Windows version, commit, steps to reproduce, and expected and actual results.
Use sample data and redact personal details.

## Prepare a change

1. Follow the [Windows build instructions](README.md#build) and enable
   the [Git hooks](README.md#run-checks) in a trusted checkout.
2. Start a short-lived branch from the latest `main`. Use a fork if you
   don't have write access. Keep each pull request focused on one change.
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep real accounts and library data out of development and CI.
4. Run `cargo gate --fast` while iterating. For behavior changes, add an offline
   regression test and update the [documentation](docs/README.md#writing-rules) in the same commit.

## Publish a pull request

1. Review `git diff --cached` before each commit. Use a Conventional Commit
   subject such as `fix(sync): retain pending photos after a retry`.
2. Before pushing, check every outgoing commit, its message and any screenshots
   for [private data](SECURITY.md). A later deletion leaves earlier commits public.
3. Run `cargo check-versions` online, then the [full `cargo gate`](docs/design/architecture.md#quality-gate).
   Push the topic branch and open a pull request against `main`.
4. Write the PR title as a Conventional Commit. GitHub uses it as the squash
   commit subject. Describe the effect on users, any risk to existing photos
   or local state, and the checks you ran.

## Review and merge

- Review [contributions from forks](SECURITY.md#protect-your-account-and-library)
  before approving their workflow runs. This applies to every external contributor.
- Check the final diff and wait for the required [CI checks](.github/workflows/ci.yml).
  If the branch is behind, merge the latest `main` into it and rerun the checks.
- Squash merge the reviewed revision into `main`. The maintainer can merge
  their own pull request without a second reviewer.
