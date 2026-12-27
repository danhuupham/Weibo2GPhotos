---
name: w2g-test-quality
description: Reproduce and verify Desktop Studio UI bugs in Weibo2GPhotos, including misaligned controls, clipping and layout shifts during GPUI interactions. Also use for offline regression tests, coverage gaps, mutation analysis, pHash properties, CLI JSON snapshots and TOON reports.
---

# Offline regression testing

Identify what would be visible to the user if the change were wrong. Select the
smallest test that exercises the production path and fails for that behavior.
Use synthetic fixtures, temporary databases, and mock transports. Keep live
state, account data and credentials out of all reports.

## Choose the check

- For the pHash index, compare results with exhaustive Hamming-distance search.
  Generate nearby hashes by flipping a few bits. Independent uniform hashes
  rarely exercise the cutoff. Check same-owner and cross-owner limits, shared
  hashes, uniqueness and ordering.
- For structured CLI reports, use the existing mock CLI helpers. Decode `--toon`
  with `toon_format::decode_strict` and compare with `--json` for the same
  offline input. Check numeric-looking IDs stay strings. Keep explicit status
  and error assertions. Snapshot a stable, synthetic payload inline with Insta
  when reviewing its full shape matters. Inspect each diff before accepting any
  update. Never auto-accept snapshots during review.
- For retries or RPC changes, assert the exact transport sequence, the committed
  state after failure, and the behavior on retry. For sync checkpoints, use
  the [seeded recovery campaign](../../../docs/design/sync-recovery-tests.md).
  Replay the failing seed before modifying the implementation.
- For asynchronous work, control the order of events in the test. Verify that
  the latest user action takes effect even when background results arrive out of
  order.
- For query performance, use the production SQL and parameter bindings with
  representative synthetic data. Check result correctness and measure work done,
  such as rows scanned, so the test stays reliable across machines.

## Test Studio layout and interactions

1. Reproduce the behavior in a GPUI test window on a supported Studio build.
   Start with the affected module or test, for example
   `python -B .github/scripts/dev-check.py studio ui_tests::albums`.
   The helper uses the same `gpui-ui-test,studio-demo` features as hosted CI
   and rejects a filter with no passing Studio workspace test. Select an actual
   `#[gpui::test]` for rendered behavior. See
   [scoped development checks](../../../CONTRIBUTING.md#development-tools).
   For cover interactions, use the
   [Cover Sheet suite](../../../crates/w2g-studio-albums/src/ui_tests/cover.rs)
   with the filter `ui_tests::cover::`. For localized job receipts, the
   [catalog test](../../../crates/w2g-studio-core/src/locale.rs) scans all
   [desktop job modules](../../../crates/w2g-desktop/src/jobs).
2. Drive the actual control with synthetic data. Check the exact typed request
   or blocked action, then also assert the visible result if it matters.
3. For layout reports, exercise the reported viewport, wrapping or display
   scale. Do not use the
   [native Linux launch smoke](../../../.github/scripts/smoke-linux-studio.sh)
   as proof that a workflow or layout works.

## Measure the gap

Set `$crate` to the affected package name. Keep detailed coverage local and
report the relevant lines and totals.

```powershell
$report = "target/$crate-coverage.json"
cargo llvm-cov -p $crate --json --summary-only --output-path $report
if ($LASTEXITCODE -ne 0) { throw 'Coverage failed' }
(Get-Content -Raw -LiteralPath $report | ConvertFrom-Json).data.totals.lines
```

For a tracked change, preview mutations before running a costly audit.
Substitute the intended crate and comparison base. New untracked files need
separate tests.

```powershell
$diff = New-TemporaryFile
try {
    git diff --output="$($diff.FullName)" HEAD -- '*.rs'
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read diff' }
    cargo mutants -p $crate -D $diff.FullName --list --json
} finally {
    Remove-Item -LiteralPath $diff.FullName
}
```

For an actual mutation audit, rerun the same selection inside the block without
the list and JSON options. Distinguish a surviving mutation from an equivalent
change and from code that never compiled. Report any checks skipped. Follow the
project's normal verification workflow.
