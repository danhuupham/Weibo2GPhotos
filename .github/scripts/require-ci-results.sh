#!/usr/bin/env bash
# Required context: a selected job that was skipped is not a successful job.
set -euo pipefail

test "$CLASSIFIER_RESULT" = success
for decision in "$DOCS_ONLY" "$NATIVE" "$DISTRIBUTIONS"; do
  [[ $decision == true || $decision == false ]]
done
if [[ "$DISTRIBUTIONS" == true ]]; then
  test "$WINDOWS_DIST_RESULT/$LINUX_DIST_RESULT" = success/success
fi
if [[ "$DOCS_ONLY" != true || "$EVENT_NAME" == push ]]; then
  test "$WINDOWS_DIST_RESULT/$LINUX_RESULT" = success/success
  if [[ "$EVENT_NAME" != push ]]; then test "$WINDOWS_RESULT" = success; fi
fi
if [[ "$NATIVE" == true ]]; then test "$STUDIO_RESULT" = success; fi
