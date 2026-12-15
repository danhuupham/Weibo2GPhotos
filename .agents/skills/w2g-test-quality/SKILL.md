---
name: w2g-test-quality
description: Reproduce and verify Desktop Studio UI bugs in Weibo2GPhotos, including misaligned controls, clipping and layout shifts during egui interactions. Also use for offline regression tests, coverage gaps, mutation analysis, pHash properties, CLI JSON snapshots and TOON reports.
---

# Offline regression testing

Identify what would be visible to the user if the change were wrong. Select the smallest test that exercises the production path and fails for that behavior. Use synthetic fixtures, temporary databases, and mock transports. Keep live state, account data and credentials out of all reports.

## Choose the check

- For the pHash index, compare results with exhaustive Hamming-distance search. Generate nearby hashes by flipping a few bits. Independent uniform hashes rarely exercise the cutoff. Check same-owner and cross-owner limits, shared hashes, uniqueness and ordering. See `index_matches_exhaustive_search`.
- For structured CLI reports, use the existing mock CLI helpers. Decode `--toon` with `toon_format::decode_strict` and compare with `--json` for the same offline input. Check numeric-looking IDs stay strings. Keep explicit status and error assertions. Snapshot a stable, synthetic payload inline with Insta when reviewing its full shape matters. See `assert_reset_preview_contract`. Inspect each diff before accepting any update. Never auto-accept snapshots during review.
- For retries or RPC changes, assert the exact transport sequence, the committed state after failure, and the behavior on retry. Use existing wire fixtures and temporary stores.

## Test Studio layout and interactions

1. Reproduce the reported behavior in `egui_kittest` before applying the fix. In `with_context_setup`, call `fonts::install_windows_fonts` and `theme::configure_studio_style` as [Studio does at launch](../../../crates/weibo2gphotos/src/desktop/shell/window.rs). The default egui button padding can hide overflow.
2. Render the affected workspace or card with its actual spacing and scroll constraints. Use synthetic content that exercises the reported width, wrapping or display scale.
3. Click controls by accessible label and run the harness after each action. Check the application state and visible result. For independent controls, include mixed states. Compare widget rectangles before and after each click for unexpected movement, clipping or overlap.

See [`credential_rows_stay_aligned_when_toggled_independently`](../../../crates/weibo2gphotos/src/desktop/ui/settings.rs) for layout checks and [`dismiss_button_clears_a_persistent_error`](../../../crates/weibo2gphotos/src/desktop/ui/command_bar.rs) for a simple interaction.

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
