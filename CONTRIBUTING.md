# Contributing

Use [private reporting](SECURITY.md) for vulnerabilities. For a bug, include
your Windows version, commit, steps to reproduce, and expected and actual results.
Use sample data and redact personal details.

## Test a change

1. Follow the [Windows build instructions](README.md#build) and enable
   the [Git hooks](README.md#run-checks).
2. Create a branch from `main`. Keep the change focused and include an
   offline regression test for a behavior change.
3. Use synthetic names, account IDs and media. Run tests with mocks and
   temporary databases. Keep your real library and credentials outside the checkout.
4. Run `cargo gate --fast` while iterating. Before pushing, run
   `cargo check-versions` and `cargo gate`. See the [quality gate](docs/design/architecture.md#quality-gate)
   for the required tools.
5. Use a Conventional Commit subject such as `fix(sync): retain pending photos after a retry`.
   In the pull request, describe the user-visible effect and the checks you ran.
   Update the relevant [documentation](docs/README.md#writing-rules) with the change.
