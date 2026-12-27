# Contributing

We follow
[GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow).
The checks and merge settings below are specific to Weibo2GPhotos.

Use [private reporting](SECURITY.md) for vulnerabilities. For public issues,
choose the [bug report](.github/ISSUE_TEMPLATE/bug_report.md) or
[feature request](.github/ISSUE_TEMPLATE/feature_request.md) template.
Use sample data and redact personal details.

## Branch names

Start each change from the latest upstream `main`. Keep unrelated changes on
separate branches. Choose a short, descriptive name such as
`fix/weibo-timezone`; a prefix is optional.

## Prepare a change

1. Follow the [Windows](README.md#build) or
   [headless Linux](docs/linux.md#headless-linux-x86_64) build instructions.
   If you don't have write access,
   [create a fork](https://docs.github.com/en/get-started/exploring-projects-on-github/contributing-to-a-project).
   Enable [Git hooks](README.md#run-checks) only in a trusted checkout.
2. Create a branch following the [branch naming guidance](#branch-names).
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep real accounts and library data out of development
   and CI.
4. Choose a [developer check](#development-tools) for the package or test
   you changed. For Rust changes, run `cargo fmt --all --check` before
   committing. For behavior changes, add an offline regression test and update
   the [documentation](docs/README.md#writing-rules) in the same commit.

On x86_64 Linux, run `cargo test --locked --workspace`. Validate the Windows
Studio, tray and launcher on Windows.

For a Studio behavior or visual change, start with one user task and its
expected result. Walk the whole task in the native app with synthetic data,
including relevant Cancel and error paths. In the PR, name the platform, the
steps you tried, and what you observed. For visual changes, attach
before-and-after screenshots from the running app using the same fixture and
window size. Follow the
[GPUI Kit design guides](.agents/skills/gpui-kit-design-guides/SKILL.md) and
[GPUI Kit coding skill](.agents/skills/gpui-kit/SKILL.md). Label simulated
checks separately. If native verification is unavailable, record which paths
still need it.

Report any blocked verification and who will follow up.

## Development tools

Follow the
[technology and version policy](docs/design/architecture.md#technology-and-version-policy)
when choosing a library or upgrading Rust and dependencies.

| When | Command | Coverage |
| :--- | :--- | :--- |
| Editing Markdown | `cargo check-docs` | Links, anchors, paths, crate table and page index |
| Iterating on one package | `python -B .github/scripts/dev-check.py check w2g-db` | Type-check that package and its dependencies, no final app/test binary link or test execution |
| Focused regression | `python -B .github/scripts/dev-check.py test <package> <filter> --lib` | One explicitly selected test target and filter; fails if no test passes |
| Studio regression | `python -B .github/scripts/dev-check.py studio <filter>` | Scoped Studio workspace tests with the same features as Windows CI |
| Full Studio matrix | `python -B .github/scripts/dev-check.py studio --all` | All library and UI integration tests enabled by the Windows Studio CI feature set |
| Editing non-Rust scripts or workflow YAML | `bash .github/scripts/check-modern-syntax.sh` | Python, JavaScript, shell, PowerShell and Actions workflow syntax |
| Broader local check | `cargo gate --fast` | Workspace formatting, Clippy, tests, docs and fixtures |
| Diagnosing Rust or Cargo versions (optional) | `cargo check-versions` | [Online diagnostic](docs/design/architecture.md#local-version-check) for the stable toolchain, direct dependencies and the lockfile |
| Before pushing | `cargo gate` | Full [quality gate](docs/design/architecture.md#quality-gate), including Rustdoc and dependency checks |

Run the same Markdown and fixture privacy checks as a docs-only pull request
with one command.

```sh
cargo gate --docs-only
```

The optional [Python 3 developer helper](.github/scripts/dev-check.py) uses the
standard library, streams the selected Cargo command, and reports its elapsed
time and actual passing-test count. Run `python3` if Python uses that name on your
system. For example:

```sh
python -B .github/scripts/dev-check.py check w2g-studio-albums --studio --tests
python -B .github/scripts/dev-check.py test w2g-sync blocked_binding_never_stages --test it
python -B .github/scripts/dev-check.py studio ui_tests::albums
```

Select exactly one library, named binary, or named integration-test target;
`python -B .github/scripts/dev-check.py test --help` lists the switches. Narrow
the filter to the affected module or regression while editing. `check` does not
execute tests; run the actual regression before considering a behavior change
verified. Windows CI runs `studio --all` with `gpui-ui-test,studio-demo`
after the workspace tests. It runs all six Studio crate library suites
(`w2g-studio-core`, `w2g-studio-albums`, `w2g-studio-photos`,
`w2g-studio-settings`, `w2g-studio-monitor`, and `w2g-studio`) plus the
cross-workspace `w2g-studio --test ui` integration suite, and requires
zero filtered-out tests across every target. Both Studio modes
require at least one passing Studio test. Choose an actual `#[gpui::test]`
for rendered behavior. For other feature combinations or targets, invoke
Cargo directly. To verify the helper without compiling Rust, run
`python -B .github/scripts/test-dev-check.py`; these stand-ins are not evidence
that Rust or GPUI behavior passed.

For developer scripts, prefer modern stable syntax within their supported
runtimes. The [script syntax check](.github/scripts/check-modern-syntax.sh)
runs in the required CI classifier. CI skips this syntax check for
verified edits limited to Rust sources, Cargo files, Rust tooling settings
and allowlisted Markdown. It uses Ruff's pyupgrade checks
(Python 3.12, the Ubuntu X11 system Python), Oxlint for selected modern
JavaScript rules (including the deprecated global `new Buffer()` constructor,
not all Node API deprecations) with Node 22 syntax checking, ShellCheck with
the actual Bash or POSIX shell dialect, actionlint for workflow YAML,
deprecated workflow commands and inline shell scripts, and PSScriptAnalyzer
for explicit cmdlet names, deprecated WMI cmdlets and syntax compatibility.
PowerShell shims target 7.2 or newer; the literal WPF UI Automation probes
deliberately target Windows PowerShell 5.1 and are statically extracted and
parsed without executing them.
Owned Python stand-ins treat syntax and deprecation warnings as errors. These
checks do not require preview features, format files automatically, or change
the native app's runtimes or dependencies. YAML, JSON, TOML and SQLite schema
data remain validated by their existing consumers and fixture checks.

On Linux x86-64, `bash .github/scripts/check-modern-syntax.sh bootstrap`
downloads only the pinned, SHA-256 verified linter releases into a disposable
directory. Python 3.12+, Node 22, PowerShell 7.4.6+, Bash, Git, curl, sha256sum,
tar, xz and unzip must already be present. On other platforms, install the
linter versions pinned in the
[bootstrap script](.github/scripts/check-modern-syntax.sh), including
PSScriptAnalyzer, then run the command without `bootstrap` from Git Bash (set
`PYTHON=python` if required). Without bootstrap, the check does not download
tools; a missing tool fails the check. Both modes require Node 22.
Keep substantive Python and PowerShell code in tracked script files rather
than inline shell or workflow bodies, so the same checks validate it.

To reuse Cargo's build cache, keep the checkout, target, feature set and
toolchain stable between edits. Use separate target directories for concurrent
builds to avoid waiting on the same lock. Resolve test fixtures relative to
the package working directory so cached tests read the active checkout.

The full gate requires `cargo-machete` and `cargo-deny`. If you use
`cargo-binstall`: `cargo binstall -y cargo-machete cargo-deny`. See the
[test quality guide](.agents/skills/w2g-test-quality/SKILL.md) for optional
`cargo-nextest`, coverage and scoped mutation tests.

[CI](.github/workflows/ci.yml) uses a fast path for additions and edits to
[allowlisted Markdown](.github/scripts/classify-ci.sh). The README command-list
line still triggers full CI if changed or missing. See the
[quality gate](docs/design/architecture.md#quality-gate) for the hosted checks
and packaged Linux CLI.

[OpenSSF Scorecard](.github/workflows/scorecard.yml) publishes a supply-chain
report on pushes to `main` and once a week.
[Rust coverage](.github/workflows/coverage.yml)
runs the headless Linux tests weekly or on demand from `main` and sends only
the LCOV line-coverage report to Codecov. The repository must be enabled in
the [Codecov GitHub App](https://github.com/apps/codecov); the upload uses a
short-lived GitHub identity token, not a stored secret. Neither workflow
runs on pull requests or adds a merge gate.

After CI finishes, open **Artifacts** on the pull request and select
`ci-report`. The [publisher](.github/workflows/pr-artifacts.yml) links each job
from the completed attempt and records the PR head commit. It skips reports when
GitHub cannot identify exactly one matching open PR, which can happen for forks.
Check the commit before relying on the results. If the tab is missing, enable
[Pull Request Artifacts](https://docs.github.com/en/pull-requests/reference/pull-request-artifacts)
under **Feature preview** in your GitHub profile menu.

## Album shard property fuzzing

The [weekly fuzz job](.github/workflows/fuzz.yml) checks that generated
album shard names preserve their parent and year range with synthetic
labels. It needs no account and is not a release gate. From a Linux checkout,
run the two shell steps in that workflow to use the same pinned tools and
60-second budget as CI. Generated inputs stay in the ignored `fuzz/corpus/`
directory; only synthetic seeds belong in `fuzz/seeds/`.

## Offline Studio demo

Run these commands from the checkout on a
[supported Studio build](README.md#development). The first build may need to
download Rust dependencies.

```sh
cargo xtask demo normal
cargo xtask demo edge --size 960x560
cargo xtask demo errors --size 1440x900
cargo xtask demo normal --check
```

| Scenario | Albums | Photos | What to check |
| :--- | ---: | ---: | :--- |
| `empty` | 0 | 0 | First launch, empty lists and missing credentials |
| `normal` | 20 | 500 | Charts, mixed statuses, multi-account albums, year shards, covers and schedules |
| `large` | 100 | 2,000,000 | Large counts, scrolling, pagination and filters at 1600×900 |
| `errors` | 8 | 400 | Expired sessions, missing previews, failed runs and retries for the same photo ID across accounts |
| `edge` | 12 | 900 | Long and short titles, accents and mixed scripts |

Each run creates a temporary SQLite library and settings folder. Photos and
previews use locally generated illustrations. The demo simulates connection
and watch status. It skips the OS keyring, tray, IPC server and background
schedules. Online actions and changes to credentials or schedules are blocked.
Try a local edit or retry, then close the window to discard changes.

Use `--check` to validate counts and run the dashboard and failure queries
without opening a window. The large scenario builds real rows and indexes,
so allow several GB of free temporary disk space. Tests can pass a fixed UTC
time to the [generator](crates/w2g-db/src/demo.rs) to reproduce dates.
The launcher anchors activity to the current time to populate recent charts.

### Measure large-library reads

Run `cargo run --locked -p weibo2gphotos --example studio-query-bench -- --large`
for backend timings on a new, disposable two-million-photo demo. Omit `--large`
for a quick 500-photo run. To reuse the same distribution when comparing
revisions, pass the printed timestamp to `--anchor` in both runs. Recent chart
buckets still use the current clock; compare the revisions close together.

Fixture creation is reported separately. The first access uses a fresh
application cache, not necessarily a cold OS file cache. A subsequent identical
access measures the application cache; neither number includes frame rendering,
thumbnail decoding, or time to paint a native window. Compare the same build
profile, viewport for separate native tests, hardware, and fixture size.

## Opt-in mutation audit

The [mutation audit](.github/workflows/mutation-audit.yml) runs each mutated
package's complete tests. The default cohort focuses on retry, queue, binding,
screening, deduplication and database state. Choose `all` on manual dispatch
to exercise every candidate in the four packages, or `remaining` to exclude
the focus regex. Compare full mutant names: a struct-field deletion can match
both regex selections, so do not add their totals without deduplicating.

On the same-repository `test/mutation-coverage` PR, the repository owner can
start an audit by adding `<!-- mutation-audit:FULL_HEAD_SHA -->` to the
description. Add `<!-- mutation-audit-all -->` or
`<!-- mutation-audit-remaining -->` in the same edit to choose a broad
cohort. Add `<!-- mutation-audit-use-base -->` to run the head's harness on
the merge base instead. Remove the markers before requesting another run.
Normal PR updates start no audit runners.

If a merge conflict prevents GitHub from delivering the PR event, the owner
can finish the paired comparison on the frozen source before integrating
`main`. On the existing `test/mutation-coverage` branch, fast-forward the
reviewed and gated candidate with the following **exact whole commit message**
(no body): `test: close confirmed gaps and run the full mutation audit`.
Only this explicit push requests the full catalog at that push's immutable
commit; an ordinary push, fork, branch creation/deletion or force-push cannot
request it. This does not merge the PR or satisfy the current-`main` checks.

Wait for an audit to finish before requesting the next; GitHub may replace
an older pending request. One active campaign uses up to eight standard Linux
runners to process 16 focused
or 44 broad package/shard jobs. Each shard checks an unmutated baseline; its
seven-day artifact records both revisions, the candidate list and actual
outcomes. A completed audit can contain missed or timed-out mutants. Compare
identical candidates before and after; never count an unexecuted candidate as
a survivor.

From a clean, disposable checkout without credentials or a real library,
preview one shard locally with cargo-mutants 27.1.0:
`bash .github/scripts/mutation-focus.sh w2g-core 0/4 /tmp/w2g-audit --list`.
Omit `--list` to execute in a disposable source copy. For media and sync, use
the same hash-verified YuNet and Linux ONNX Runtime setup as in the workflow.

## Publish a pull request

1. Review `git diff --cached` before each commit. Follow
   [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/), for
   example `fix(sync): retain pending photos after a retry`.
2. Before pushing, check every outgoing commit, its message and any screenshots
   for [private data](SECURITY.md). A later deletion leaves earlier commits
   public.
3. Run the [full `cargo gate`](docs/design/architecture.md#quality-gate). Push
   your branch and open a pull request against `main`. Use a draft for early
   feedback.
4. Write the PR title as a Conventional Commit. It becomes the default squash
   commit subject. Use the [PR template](.github/pull_request_template.md) to
   explain the change, any risk to photos, albums or local state and the checks
   you ran. Link the related issue if there is one.

## Review and merge

- **Contributors** should
  [review their diff](https://docs.github.com/en/pull-requests/concepts/helping-others-review-your-changes)
  and push follow-up commits to the same branch to address feedback.
- **Maintainers** should review
  [changes from forks](SECURITY.md#protect-your-account-and-library) before
  [approving workflow runs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks)
  for any external contributor.
- **Repository settings** require the branch to be current with `main` and the
  [CI checks](.github/workflows/ci.yml) to pass. The maintainer can
  [squash merge](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/configuring-commit-squashing-for-pull-requests)
  without a second reviewer. GitHub automatically deletes merged topic branches
  in this repository. If you used a fork, delete your branch after the merge.
