#!/usr/bin/env bash
# Select a reproducible cohort across the four audited packages.
set -euo pipefail
package=${1:?expected a package}; shard=${2:?expected a zero-based shard such as 0/4}
output=${3:?expected an output directory outside the checkout}; shift 3
case $package in
  w2g-core) focus='pacing\.rs|normalize_cursor_str|validate_phash_threshold|validate_album_entry|load_settings_with_albums_and_store' ;;
  w2g-db) focus='tx_mutations\.rs|watch_rechecks\.rs|conflicting_album_binding|effective_binding|::(bind_empty_primary|primary_at_threshold|retry_failed_photo|record_commits_internal|checkpoint_uploads|collect_album_pending_chunk_filtered)|validate_upload_checkpoints' ;;
  w2g-media) focus='(phash_index|photo_scorer|quality)\.rs|AspectRatioFilter::matches|decode_threshold' ;;
  w2g-sync) focus='(album_bindings|commit/lifecycle|commit/recovery|dedup/arbitrate|scheduler/queue|screen/candidate)\.rs|stage_single_item_with_retry|needs_upload_recovery|exclude_checkpointed_trash' ;;
  *) printf 'Unknown audit package: %s\n' "$package" >&2; exit 1 ;;
esac
case ${MUTATION_COHORT:-focus} in
  focus) selection=(-F "$focus") ;;
  remaining) selection=(-E "$focus") ;;
  all) selection=() ;;
  *) printf 'Unknown mutation cohort\n' >&2; exit 1 ;;
esac
# Use a private copy (cargo-mutants default), not the developer's source tree.
exec cargo mutants -p "$package" "${selection[@]}" --sharding round-robin --shard "$shard" \
  --test-workspace=false --cap-lints false --jobs 1 --jobserver-tasks 2 \
  --minimum-test-timeout 90 --timeout-multiplier 4 -C --locked -o "$output" "$@"
