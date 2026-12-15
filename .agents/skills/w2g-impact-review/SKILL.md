---
name: w2g-impact-review
description: Review a proposed Rust contract change or a Git diff in Weibo2GPhotos for missed callers, offline regression tests, and documentation drift. Use for impact analysis and review. Leave implementation and live operations to separate requests.
---

# Weibo2GPhotos impact review

Keep a review read-only. Respect the requested baseline and scope. For an unspecified local diff, start with `git status --short` and `git diff HEAD` on the relevant tracked paths. Check relevant untracked source files separately. For a proposal, distinguish expected impact from a defect in existing code.

## Trace one changed behavior

- Use `docs/CODEBASE_MAP.md` to find the owner and the matching design section. Follow the changed symbol to a real caller, the boundary visible to users, and the offline test or mock that represents it. Check both success and failure behavior.
- For a large Rust file, try `ast-grep outline -l rust <file>` and open the relevant definitions. Verify visibility and behavior in source. The outline can simplify access levels.
- If available, use Rust Analyzer references. Retry a cold empty result after indexing and cross-check with `rg`. For example, the Studio IPC backend has both a production implementation and a mock. In PowerShell, list matching implementations without printing their bodies.

```powershell
ast-grep run -l rust -p 'impl AppBackend for $TYPE { $$$BODY }' --json=compact crates/weibo2gphotos |
  ConvertFrom-Json | ForEach-Object {
    "{0}:{1} {2}" -f $_.file, ($_.range.start.line + 1), $_.metaVariables.single.TYPE.text
  }
```

- For a dependency claim, check the version in `Cargo.lock` and features in the owning manifest. Use public crate names and versions only for remote docs. Resolve ambiguity with the local dependency source.
- For a CLI change, trace dispatch, locking, text, JSON and TOON output, conflicting flags and error handling through mocked argument tests. For storage, review the owning crate and temporary database tests only. For Studio, check worker dispatch and pending edits. For sync retries, trace what persists across a restart and what prevents a repeated side effect.
- Compare old and new terms across `README.md`, `AGENTS.md`, `docs/` and `.agents/skills/`. Verify semantic claims against the implementation even if documentation checks pass.

## Report evidence

Lead with concrete regressions in the requested change. Give the file and line, triggering condition, observable consequence, and smallest offline test that could disprove each finding. Separate gaps in coverage from demonstrated bugs. Report the checks actually run and unresolved assumptions. If the review finds no defects, say so and identify any remaining risk.

Use scoped offline checks where appropriate. A mutation preview lists candidates only. A passing gate alone cannot establish a behavioral guarantee. Keep live data, sessions, credentials, and the runtime database out of review inputs.
