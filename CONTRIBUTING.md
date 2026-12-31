# Contributing

We follow
[GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow).
The checks and merge settings below are specific to Weibo2GPhotos.

Use [private reporting](SECURITY.md) for vulnerabilities. For public issues,
choose the [bug report](https://github.com/danhuupham/Weibo2GPhotos/issues/new?template=bug_report.md) or
[feature request](https://github.com/danhuupham/Weibo2GPhotos/issues/new?template=feature_request.md) template.
Use sample data and redact personal details.

## Prepare a change

1. Build on [Windows](#build-on-windows) or
   [Linux](docs/linux.md#headless-linux-x86_64) and enable Git hooks in a trusted checkout.
2. Start from current upstream `main` on a descriptive topic branch. Fork
   the repository if you do not have write access.
3. Use synthetic data and temporary databases with mock providers. Add a
   regression test for behavior changes.
4. Run targeted checks while editing, review the diff, and update affected
   documentation.

For UI changes, follow the
[GPUI Kit coding skill](.agents/skills/gpui-kit/SKILL.md) and
[design guides](.agents/skills/gpui-kit-design-guides/SKILL.md).
Exercise the affected user journey with a synthetic fixture, including
relevant Cancel and error paths. Use a native build for window, tray and
platform-specific behavior. Attach screenshots for visual changes when
available, and distinguish simulated from native results.

Enable Git hooks once per trusted checkout (check
`git config --get core.hooksPath` first, and keep any existing delegating
wrapper intact):

```powershell
git config core.hooksPath .githooks
```

Use [scoped checks](CONTRIBUTING.md#development-tools) while editing.
Before pushing, run `cargo gate` for code changes or `cargo gate --docs-only`
for documentation alone.

### Build on Windows

Building is optional. On **Windows**, install Git, Rust with the
`x86_64-pc-windows-msvc` toolchain, Visual Studio Build Tools for C++ and the
Windows SDK. In PowerShell:

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
```

You can [try the demo](#offline-studio-demo) now. To build the modern
Windows host with the same WebGPU/CPU choices as the distribution:

```powershell
cargo build --release --locked -p weibo2gphotos --features native-webgpu --bin weibo2gphotos
```

The executable is in `target/release`. Omit `--features native-webgpu` for a
CPU-only developer build. See [distributions](docs/distributions.md) for the
separate legacy Windows build and [Linux](docs/linux.md) for Linux build options.

## Development tools

| When | Command |
| :--- | :--- |
| Format (including test groups loaded with `include!`) | `cargo xtask fmt` (check only: `cargo xtask fmt --check`) |
| Type-check one package | `cargo check --locked -p w2g-db` |
| Focused regression | `cargo test --locked -p w2g-sync --test it blocked_binding_never_stages` |
| Studio regression | `python -B .github/scripts/dev-check.py studio ui_tests::albums` |
| Full Studio test matrix | `python -B .github/scripts/dev-check.py studio --all` |
| Markdown links and fixture privacy | `cargo gate --docs-only` |
| Scripts and workflow YAML | `bash .github/scripts/check-modern-syntax.sh` |
| Core local checks | `cargo gate --fast` |
| Full local checks before pushing | `cargo gate` |

The full gate requires `cargo-machete` and `cargo-deny`. With cargo-binstall,
install them using `cargo binstall -y cargo-machete cargo-deny`. See the
[quality gate](docs/design/architecture.md#quality-gate) and
[CI workflow](.github/workflows/ci.yml) for exact checks and feature sets.

The optional [developer helper](.github/scripts/dev-check.py) runs focused
Cargo commands and checks that matching tests actually ran. Its Studio
commands use the Windows CI features, `gpui-ui-test,studio-demo`, across all six
Studio crates and the cross-workspace UI integration test target. For a
focused rendered behavior test, select an actual `#[gpui::test]`. Run Cargo
directly for other feature combinations.

The [script checks](.github/scripts/check-modern-syntax.sh) use Ruff,
Node syntax checking, ShellCheck, actionlint and PSScriptAnalyzer. On Linux
x86-64, add `bootstrap` to the command to install the pinned linters with
verified downloads. See the script for runtime prerequisites; otherwise
the checks use tools already available on PATH.

Reuse Cargo's cache by keeping the checkout, target directory, toolchain and
feature set stable. Keep test data and paths relative to the active checkout.

### Hosted checks

Two required checks stay stable: **Betterleaks (git history)** and **Fast CI**.
Every PR and push to `main` runs formatting, docs/fixtures, portable core and
tooling Clippy/tests, dependency audit and script checks. On a PR, Fast CI
also requires the [change-selected suites](.github/workflows/ci.yml):

| Change | Additional automatic evidence |
| --- | --- |
| Ordinary documentation-only Markdown | None |
| Tested/embedded docs (README, CLI guide, RPC limits, agent guide) | Headless tests, plus Studio for CLI contract docs |
| Windows-embedded third-party notices and font licenses | All three suites |
| Rust code, dependencies or build inputs | Headless Linux workspace Clippy and tests |
| Studio, CLI and their runtime dependencies | Linux Studio feature Clippy, synthetic GPUI tests and CLI integration with Studio enabled |
| Windows/native or updater code | Windows workspace tests, DirectML fixture, production-feature host build, isolated updater controls and the Windows GPUI suite when Studio is affected |
| Shared manifests, unfamiliar paths or CI workflows | All three suites |

The selector compares the exact PR merge tree to its base, including deleted
and renamed paths. Executable, symlink and other file-type/mode changes
select all suites. Missing evidence fails the required gate. Runs use hosted
runners with read-only repository permissions; no manual dispatch, package
build for distribution, or credentials are needed for PR tests. Ordinary main
pushes do not repeat the selected PR suites. Independent review still applies.

The [release candidate](.github/workflows/snapshot.yml) runs the full workspace
gate, platform suites, X11/Wayland/Windows journeys, four package builds and
[Extended CodeQL](.github/workflows/codeql.yml) for Rust, C/C++ and Actions.
Push a stable tag on main history to run it automatically, or dispatch it on
`main` first for a reusable preflight. See the
[release procedure](docs/distributions.md#publish-a-stable-version-maintainers).

For an optional paired X11 benchmark, dispatch **Distribution snapshot** on
`main` and set `studio_perf_base` to the full SHA of an ancestor; leave it
empty otherwise. This is the current trigger, superseding the old CI dispatch
and PR-description marker in the [Studio design](docs/design/desktop-studio-ui.md#paired-native-performance-measurements).
Ordinary PRs cannot start that build.

The
[PR Artifacts publisher](.github/workflows/pr-artifacts.yml) provides
`ci-report` for matching open pull requests. Check its commit before relying
on the results.

[Extended CodeQL](.github/workflows/codeql.yml) also runs weekly on main;
a failed scan or High/Critical finding fails that scheduled run.
[Coverage](.github/workflows/coverage.yml) runs weekly or by manual dispatch
on `main` and publishes headless Linux test coverage to Codecov. It is not a
PR merge gate.

**Existing repositories migrating to these checks:** leave branch review and
strict/up-to-date requirements enabled. After the migration PR's real Fast CI
and Betterleaks checks pass, require both (GitHub Actions) before retiring the
three replaced Windows PR contexts. Merge normally with Default setup's CodeQL
checks still enforced. Then switch from Default to Advanced CodeQL setup;
GitHub rejects Advanced uploads while Default setup is active. Run a main
snapshot and verify that all three uploaded analyses, the severity gate and
snapshot acceptance succeed. Only then retire the obsolete PR-only
`Analyze (rust)` and `Analyze (actions)` requirements. Keep releases blocked
if scanning or any other required lane fails. Do not waive checks, simulate
an approval or deactivate the ruleset.

### Windows update and restart acceptance

The [native Windows preflight](.github/workflows/windows-desktop-preflight.yml)
runs the six native updater safety cases and the independent, fresh local
Shell activation control using `--hosted-safety-controls`. Real file
restoration tests after a simulated prelaunch refusal also run in the Windows
unit tests. Hosted success does not establish activation of Internet-marked
executables: the runner cannot reliably complete ordinary Windows security
decisions.

For changes to the in-place updater, handoff or applicable packaging, also
run the full acceptance fixture from an isolated checkout on a normal,
non-elevated interactive Windows x64 session on NTFS:

```powershell
cargo build --locked -p w2g-desktop --example windows-update-fixture --example windows-update-local-shell-control
.\target\debug\examples\windows-update-fixture.exe
```

The no-argument invocation requires all nine cases, including actual marked
loader refusal, early exit and successful restart, plus the independent local
Shell control. It creates disposable synthetic EXEs and app homes under TEMP;
never substitute an installed Studio binary or a personal library. Only the
operator may make normal Windows security decisions. Do not alter protections,
remove Internet-zone marks or bypass security prompts. Record the reviewed
source commit, Windows build, exit code and all case results (including the
distinct old/new PID receipt for a successful restart) in the PR before merge.
A refusal or timeout in the successful-restart case fails acceptance.

## Album shard property fuzzing

The [weekly fuzz job](.github/workflows/fuzz.yml) checks that generated
album shard names preserve their parent and year range with synthetic
labels. It needs no account and is not a release gate. From a Linux checkout,
run the two shell steps in that workflow to use the same pinned tools and
60-second budget as CI. Generated inputs stay in the ignored `fuzz/corpus/`
directory; only synthetic seeds belong in `fuzz/seeds/`.

## Offline Studio demo

Run these commands from the checkout on a
[supported Studio platform](README.md#get-started). The default scenario is
`normal`. The first build may need to download Rust dependencies.

```sh
cargo xtask demo
cargo xtask demo edge --size 960x560
cargo xtask demo errors --size 1280x720
cargo xtask demo --check
```

| Scenario | Albums | Photos | What to check |
| :--- | ---: | ---: | :--- |
| `empty` | 0 | 0 | First launch, empty lists and missing credentials |
| `normal` | 20 | 500 | Charts, mixed statuses, multi-account albums, year shards, covers and schedules |
| `large` | 100 | 2,000,000 | Large counts, scrolling, pagination and filters at 1600×900 |
| `errors` | 8 | 400 | Expired sessions, missing previews, failed runs and retries for the same photo ID across accounts |
| `edge` | 12 | 900 | Long and short titles, accents and mixed scripts |

Each run creates a temporary SQLite library and settings folder. Photos and
previews show locally generated stage portraits. Album names are fictional
artists; posts include rehearsals, premieres and press sessions. The demo simulates connection
and watch status. It skips the OS keyring, tray, IPC server and background
schedules. Online actions and changes to credentials or schedules are blocked.
Try a local edit or retry, then close the window to discard changes.

Use `--check` to validate counts and run the dashboard and failure queries
without opening a window. The large scenario builds real rows and indexes,
so allow several GB of free temporary disk space. Tests can pass a fixed UTC
time to the [generator](crates/w2g-db/src/demo.rs) to reproduce dates.
The launcher anchors activity to the current time to populate recent charts.

If you already have a separate CLI home seeded with the normal demo, these
read-only examples find **Aster Vale** and list the artist’s 19 uploaded photos.
Use the [CLI setup](docs/cli-and-automation.md#run-the-examples) and point
`$fixture` at that synthetic home, not your personal library:

```powershell
& $w2g --home "$fixture" album list --filter "Aster" --json
& $w2g --home "$fixture" photo list --album "Aster Vale" --status uploaded --toon
```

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

The [mutation audit](.github/workflows/mutation-audit.yml) is a manual
workflow on `main`. Select the `focus`, `remaining` or `all` candidate cohort.
It runs package tests against a fixed revision with synthetic data and
reports survivors, timeouts and missed candidates. Compare identical
candidates between runs; a mutant that never executed is not a survivor.

For a local preview with cargo-mutants, use a clean disposable checkout:

```sh
bash .github/scripts/mutation-focus.sh w2g-core 0/4 /tmp/w2g-audit --list
```

Omit `--list` to execute. For media and sync, use the workflow’s verified YuNet
model. GNU/Linux x86_64 links ONNX Runtime at build time.

## Publish a pull request

Use [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/)
for commit subjects and PR titles. The PR title becomes the default squash
commit subject on `main`. Write `type: short imperative description` or add
a scope when it clarifies the change, e.g. `fix(sync): retain pending photos`.
Choose `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `ci`, `build`,
`chore` or `style`. Add a body only when the reason needs explaining. For an
incompatible change, use `!` before the colon in the PR title because the
squash commit body defaults to empty. Individual commits can use `!` or a
`BREAKING CHANGE:` footer explaining the impact.

Review the outgoing diff once. Check new attachments and imported data for
[private information](SECURITY.md) before sharing them.

Run the [full gate](docs/design/architecture.md#quality-gate) before pushing.
For docs-only changes, including follow-ups to code that already passed the
full gate, use `cargo gate --docs-only` instead.

Push the topic branch and open a pull request against `main`. Use the
[PR template](.github/pull_request_template.md) to describe the change, related
issues, risk to local or remote data, and actual verification results.

## Review and merge

Address confirmed review findings on the same branch. Review
[external changes](SECURITY.md#protect-your-account-and-library) before
approving fork workflow runs. Merge when the PR is current with `main` and
required checks pass; recheck the merged result. GitHub deletes merged topic
branches automatically.
