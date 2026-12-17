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

1. Follow the [Windows](README.md#build) or [headless Linux](README.md#headless-linux-x86_64) build instructions. If you don't have
   write access, [create a fork](https://docs.github.com/en/get-started/exploring-projects-on-github/contributing-to-a-project)
   and use its clone URL. Enable [Git hooks](README.md#run-checks) in a trusted checkout.
2. Create a branch following the [branch naming guidance](#branch-names).
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep real accounts and library data out of development and CI.
4. Run `cargo gate --fast` while iterating. For behavior changes, add an offline
   regression test and update the [documentation](docs/README.md#writing-rules) in the same commit.

On x86_64 Linux, follow the [headless build instructions](README.md#headless-linux-x86_64)
and run `cargo test --locked --workspace`. Windows remains the validation target
for Studio, its tray, and the Windows launcher.

## Development tools

Follow the [technology and version policy](docs/design/architecture.md#technology-and-version-policy) when choosing a library or upgrading Rust and dependencies.

[Enable Git hooks](README.md#run-checks) in a trusted checkout. The [pre-commit](.githooks/pre-commit)
and [commit-msg](.githooks/commit-msg) hooks run on each commit. [`crates/xtask`](crates/xtask/src/main.rs) handles both via
`cargo xtask pre-commit` and `cargo xtask commit-msg`.

| When | Command | Coverage |
| :--- | :--- | :--- |
| Editing Markdown | `cargo check-docs` | Links, anchors, paths, crate table and page index |
| Iterating locally | `cargo gate --fast` | Formatting, Clippy, tests, docs and fixture checks |
| Upgrading Rust or Cargo dependencies locally | `cargo check-versions` | [Online version check](docs/design/architecture.md#local-version-check) for stable Rust, direct dependencies and the committed lockfile |
| Before pushing | `cargo gate` | Full [quality gate](docs/design/architecture.md#quality-gate), including Rustdoc and dependency checks |

[`.cargo/config.toml`](.cargo/config.toml) sets `RUSTDOCFLAGS = "-D warnings"` automatically.
The full `cargo gate` requires `cargo-machete` and `cargo-deny` for its dependency and supply-chain checks. With `cargo-binstall` installed, run the following command.

```powershell
cargo binstall -y cargo-machete cargo-deny
```

[CI](.github/workflows/ci.yml) uses a fast path for pull requests that only add
or edit [allowlisted Markdown](.github/scripts/classify-ci.sh): it checks docs,
fixture data and Git history without building the binaries. `README.md` still
gets full CI if its CLI command-list line changes or cannot be found. Other
changes and manual runs use the full [quality gate](docs/design/architecture.md#quality-gate).
After a [squash merge](#review-and-merge), CI on `main` always builds release
binaries and scans Git history. It smoke-tests the Linux archive after
extraction and uploads the archive and checksum to the workflow run.

<details>
<summary>Optional development tools</summary>

```powershell
rustup component add llvm-tools-preview
cargo binstall -y cargo-nextest cargo-mutants cargo-llvm-cov cargo-insta
scoop install llvm
```

`cargo-nextest` speeds up test runs (`cargo gate` falls back to `cargo test` when it is absent), and
`cargo-mutants` supports scoped mutation testing (`cargo mutants -p <crate>`) after major refactors.
For faster linking, set `linker = "lld-link"` under `[target.x86_64-pc-windows-msvc]`
in `~/.cargo/config.toml`. See [workspace Rust MCP servers](docs/README.md#workspace-rust-mcp-servers)
for Antigravity, Codex and OpenCode setup. Use the [test quality skill](.agents/skills/w2g-test-quality/SKILL.md)
for coverage reports, property tests, Studio interactions and JSON snapshots.

</details>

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
