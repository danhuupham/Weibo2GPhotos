# Diagnose a Studio UI test

Use the [scoped checks](../../../../CONTRIBUTING.md#development-tools) with the
same feature set and package graph as the failing suite. Studio uses
`gpui = 0.3.0` and GPUI Kit 1.2.0's `gpui-pre` feature; use the existing
`#[gpui::test]`, `VisualTestContext` and `gpui_component` helpers, not the
upstream umbrella crate. These simulated tests do not prove native OS behavior.

## Reproduce the first failure

- Start with the first panic that is not `mutex poisoned`; one panic while
  holding [the component locale guard](../../../../crates/w2g-studio-core/src/locale.rs)
  can poison that lock for subsequent tests in the same binary. Rerun the
  original failing test alone, fix its cause, and then rerun the full suite.
  Do not recover the poisoned lock, add retries, skip tests, or relax assertions.
  For a full independent-process run, opt into the existing Nextest tool with
  `dev-check.py studio --all --nextest`; the default Cargo suite still applies.
- For a scheduler failure, replay its reported seed using the existing helper
  (Bash example, replace `42` and the filter with the failing values):

  ```bash
  SEED=42 ITERATIONS=1 PENDING_TRACES=1 python -B .github/scripts/dev-check.py studio schedule_feedback_preserves_draft_scope_and_action_layout
  ```

  GPUI 0.3.0's `seeds.rs` uses `SEED` as the start and `ITERATIONS` as the
  count; `SEED` overrides the macro's explicit seeds. `PENDING_TRACES=1`
  captures pending-task traces in the test dispatcher. Set `DEBUG_SCHEDULER=1`
  for scheduler debug output. In pinned GPUI, `GPUI_RUN_UNTIL_PARKED_LOG=1`
  logs calls to `allow_parking`, not every task. The Linux backend's headless
  variable is `GPUI_HEADLESS`, not `ZED_HEADLESS`; the simulated tests do not
  need a native desktop launch.
- Use `studio <filter>` before `studio --all` to retain the six-package feature
  graph. Switching to a single-package command can trigger recompilation.

## Check what the user can actually reach

- **Scroll and focus:** assert `target.intersect(&clip) == target` immediately
  before a click; Kit's `scrollbar-overlay` clip excludes the Settings heading
  and sticky footer. Re-reveal after rows change. For focus listeners, activate
  the window and verify activation, then assert focus on the intended input.
  See [schedule feedback](../../../../crates/w2g-studio/tests/ui/settings/schedule_feedback.inc.rs)
  and [discard navigation](../../../../crates/w2g-studio/tests/ui/settings/draft_navigation.inc.rs).
- **Paste and undo:** replace a selection via `app.write_to_clipboard` and
  `ctrl-v` (`cmd-v` on macOS) to perform one actual paste transaction. Typing
  multiple characters after replacing a selection can create multiple undo
  transactions. See [the undo regression](../../../../crates/w2g-studio/tests/ui/root/modal_accessibility.inc.rs).
- **Stable IDs:** deduplicate displayed legacy values before building dynamic
  element/accessibility IDs, without rewriting unrelated persisted settings.
  See [daily schedule slots](../../../../crates/w2g-studio-settings/src/view/schedule.rs).
