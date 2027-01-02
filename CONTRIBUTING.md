# Contributing

Follow [GitHub flow](https://docs.github.com/en/get-started/using-github/github-flow).
Report vulnerabilities [privately](SECURITY.md); for public issues use the
[issue templates](.github/ISSUE_TEMPLATE). Redact personal information.

## Prepare a change

1. Start from current `main` on a descriptive topic branch (fork if needed).
2. Read [AGENTS.md](AGENTS.md), find the [owning module](docs/CODEBASE_MAP.md#task-map)
   and use the relevant [skills](docs/README.md#shared-agent-skills).
3. Use synthetic data, mocks and temporary databases only. Never access real
   credentials, personal photos or a production library during development.
4. Add regression tests, run useful scoped checks, review the diff and update
   affected docs. Hosted CI supplies the full routine validation.

UI changes follow the [GPUI Kit coding](.agents/skills/gpui-kit/SKILL.md) and
[design](.agents/skills/gpui-kit-design-guides/SKILL.md) skills. Exercise the
actual control, focus, Cancel and error paths. Native window/tray changes need
native evidence; distinguish simulated, rendered and live results.

Optional Git hooks in a trusted checkout: inspect `git config --get core.hooksPath`
and keep any existing delegating wrapper, then run `git config core.hooksPath .githooks`.

### Build on Windows

Install Git, Rust `x86_64-pc-windows-msvc`, Visual Studio C++ Build Tools and
the Windows SDK. Clone the repository and build the modern host:

```powershell
git clone https://github.com/danhuupham/Weibo2GPhotos.git
cd Weibo2GPhotos
cargo build --release --locked -p weibo2gphotos --features native-webgpu --bin weibo2gphotos
```

Output: `target/release/weibo2gphotos.exe`. Omit `native-webgpu` for a CPU-only
developer build. See [Linux builds](docs/linux.md#headless-linux-x86_64),
[distributions](docs/distributions.md) or the [offline demo](#offline-studio-demo).
Building locally is optional.

## Development tools

| Need | Command |
| :--- | :--- |
| Development prerequisites (read-only) | `python -B .github/scripts/dev-check.py doctor --studio` |
| Format Rust (including `include!` groups) | `cargo xtask fmt` (`--check` to verify) |
| Type-check a package | `cargo check --locked -p w2g-db` |
| Lint Studio feature targets (same profile as CI) | `python -B .github/scripts/dev-check.py lint --studio` |
| Focused regression | `python -B .github/scripts/dev-check.py test w2g-sync blocked_binding_never_stages --test it` |
| Studio regression | `python -B .github/scripts/dev-check.py studio ui_tests::albums` |
| Full synthetic Studio suite | `python -B .github/scripts/dev-check.py studio --all` |
| Documentation and fixture privacy | `cargo gate --docs-only` |
| Script and workflow checks | `bash .github/scripts/check-modern-syntax.sh` |
| Optional portable/full local gate | `cargo gate --fast` / `cargo gate` |

The scoped test helper fails if no tests pass. Add `--studio` to a single-package
`test`, `check` or `lint` for `gpui-ui-test,studio-demo`; `lint --studio`
checks all seven Studio/CLI packages without changing your build environment.
Use an actual `#[gpui::test]` for rendered behavior.
With `cargo-nextest` installed, add `--nextest` to `studio --all` or a Studio
filter for per-test process isolation. The helper validates the listed scope
against the successful run count, disables retries and rejects zero tests.
Cargo remains the default locally and in CI.
Doctor checks the pinned installed Rust binaries and matching rustfmt/Clippy
compiler revisions (without invoking rustup shims or resolving directory
overrides), Linux native dependencies or Windows MSVC
tools, and the checkout's pinned synthetic YuNet model. It inspects Linux ORT
build records only when `ORT_CACHE_DIR` is explicitly set. It never installs,
repairs, reads application data or verifies physical GPU availability.
Full local gates need `cargo-machete` and `cargo-deny`; script checks support `bootstrap` on Linux x86-64. Reuse the same checkout, toolchain and
feature set to retain Cargo caches. See [quality gate](docs/design/architecture.md#quality-gate)
for exact commands and optional [fuzz/mutation audits](docs/design/architecture.md#deeper-diagnostics).

### Hosted checks

**Betterleaks (git history)** and **Fast CI** are required. No branch protection
bypass or forced green result. All routine gates run automatically:

| Stage | Evidence |
| :--- | :--- |
| [Pull request](.github/workflows/ci.yml) | Portable formatting/docs/fixture/dependency/script checks, then selected Linux workspace and Studio/CLI tests. Native-sensitive changes also check Windows targets and focused platform/desktop/GPU/updater tests. Packaging and launcher changes smoke-test the two actual Windows packages. |
| [Main validation](.github/workflows/main-snapshot.yml) | Complete snapshot for code or build-input changes. Fast checks run once: inside the snapshot, or alone for ordinary docs whose predecessor passed validation. A newer main push cancels obsolete work, not tagged releases. |
| [Stable tag](.github/workflows/release.yml) | Reuse a complete accepted snapshot for the exact commit with live artifacts, or automatically run the full matrix before publishing. |

[Full snapshot](.github/workflows/snapshot.yml) includes full workspace and
Studio tests, native X11/Wayland/Windows checks, three-language Extended
CodeQL and all four packages. CodeQL, coverage and shard fuzzing also run
weekly. [Release procedure](docs/distributions.md#publish-a-stable-version-maintainers).

Selections use the actual Git merge tree, both rename sides and deletions.
Unknown/mode changes fail wide. Tested/embedded Markdown (README, CLI/RPC/
agent guides, Windows notices) is not ordinary prose. Missing or failed
selected jobs fail Fast CI. A green PR does not prove a native or full release
journey. Native main failures must be investigated, not ignored.

### Windows update and restart acceptance

Hosted checks do not prove actual activation of Internet-marked executables.
For changes affecting updater/handoff/packaging, require the isolated
[attended Windows acceptance fixture](docs/distributions.md#windows-update-and-restart-acceptance-developers);
only the operator may make normal security decisions. Never bypass prompts or
use personal data. Report unavailable native acceptance honestly.

## Offline Studio demo

`cargo xtask demo` opens a disposable synthetic library; `cargo xtask demo --check`
validates its queries without a window. See [scenarios and backend benchmarks](docs/design/desktop-studio-ui.md#offline-studio-demo)
and [native performance measurements](docs/design/desktop-studio-ui.md#paired-native-performance-measurements).

## Publish a pull request

Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/)
for commits and PR titles, e.g. `fix(sync): retain pending photos`.
The title becomes the default squash subject. Use `!` before the colon for
breaking changes (a commit may also have a `BREAKING CHANGE:` footer).

Review the outgoing diff and imported data for [private information](SECURITY.md).
Open a PR to `main` using the [template](.github/pull_request_template.md):
change, related issues, data risks and actual verification results. A
[ci-report](.github/workflows/pr-artifacts.yml) must match the reviewed commit.

## Review and merge

Request independent review, fix confirmed findings on the same branch and
re-review. Review [external changes](SECURITY.md#protect-your-account-and-library)
before approving fork workflows. Merge only when the exact reviewed PR is
up-to-date and all required checks pass. Never force-push or bypass protection.
Check the automatic main validation; fix regressions promptly. GitHub deletes
merged topic branches automatically.
