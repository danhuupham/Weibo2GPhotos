---
name: w2g-test-quality
description: Assess offline test gaps or add regression tests for Weibo2GPhotos. Use for targeted coverage, mutation analysis, pHash properties, egui interactions or CLI JSON snapshots.
---

# Offline regression testing

Identify what would be visible to the user if the change were wrong. Select the smallest test that exercises the production path and fails for that behavior. Use synthetic fixtures, temporary databases, and mock transports. Keep live state, account data and credentials out of all reports.

## Choose the check

- For the pHash index, compare results with exhaustive Hamming-distance search. Generate nearby hashes by flipping a few bits. Independent uniform hashes rarely exercise the cutoff. Check same-owner and cross-owner limits, shared hashes, uniqueness and ordering. See `index_matches_exhaustive_search`.
- For Studio interactions, use `egui_kittest` with the Studio font setup and accessible labels. Run the harness after the action. Check the resulting application state and the visible control. See `dismiss_button_clears_a_persistent_error`. Retain explicit layout checks for clipping and overlap.
- For CLI JSON contracts, use the existing mock CLI helpers. Keep explicit status and error assertions. Snapshot a stable, synthetic payload inline with Insta when reviewing its full shape matters. See `assert_reset_preview_contract`. Inspect each diff before accepting any update. Never auto-accept snapshots during review.
- For retries or RPC changes, assert the exact transport sequence, the committed state after failure, and the behavior on retry. Use existing wire fixtures and temporary stores.

## Measure the gap

Start with the affected crate. In PowerShell, keep detailed coverage local and report the relevant lines and totals.

```powershell
cargo llvm-cov -p w2g-core --json --summary-only --output-path target/w2g-core-coverage.json
if ($LASTEXITCODE -ne 0) { throw 'Coverage failed' }
(Get-Content -Raw target/w2g-core-coverage.json | ConvertFrom-Json).data.totals.lines
```

For a tracked change, preview mutations before running a costly audit. Substitute the intended crate and comparison base. New untracked files need separate tests.

```powershell
$diff = New-TemporaryFile
try {
    git diff --output="$($diff.FullName)" HEAD -- '*.rs'
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read diff' }
    cargo mutants -p w2g-media -D $diff.FullName --list --json
} finally {
    Remove-Item -LiteralPath $diff.FullName
}
```

For an actual mutation audit, rerun the same selection inside the block without the list and JSON options. Distinguish a surviving mutation from an equivalent change and from code that never compiled. Report any checks skipped. Follow the project's normal verification workflow.
