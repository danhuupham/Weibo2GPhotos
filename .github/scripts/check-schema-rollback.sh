#!/usr/bin/env bash
# Offline release check for the schema v20 -> v21 transition. Both arguments
# are trusted headless CLI binaries built from the corresponding revisions.
set -euo pipefail
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

old=$(realpath -- "${1:?usage: check-schema-rollback.sh v20-binary v21-binary}")
current=$(realpath -- "${2:?expected a schema v21 binary}")
test -x "$old"
test -x "$current"
test "$old" != "$current"

fixture=$(mktemp -d)
phase=setup
cleanup() {
  local code=$?
  if (( code != 0 )); then
    printf 'Schema rollback fixture failed during %s (exit %d).\n' "$phase" "$code" >&2
  fi
  rm -rf -- "$fixture"
}
trap cleanup EXIT
live="$fixture/live"
backup="$fixture/pre-upgrade"
restored="$fixture/restored"
mkdir -m 700 -- "$live" "$live/runtime" "$live/no-credentials"
printf '[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n' >"$live/config.toml"

cli() {
  local binary=$1 home=$2
  shift 2
  timeout 15 env -i PATH="$PATH" LC_ALL=C HOME="$home" XDG_CONFIG_HOME="$home" \
    XDG_RUNTIME_DIR="$home/runtime" W2G_CREDENTIALS_DIR="$home/no-credentials" \
    "$binary" --home "$home" "$@" 2>"$fixture/cli.err"
}

snapshot() {
  local binary=$1 home=$2 schema=$3 target=$4
  cli "$binary" "$home" check-db --json >"$fixture/check.json"
  cli "$binary" "$home" album list --json >"$fixture/albums.json"
  cli "$binary" "$home" stats --json >"$fixture/stats.json"
  python3 -I -B "$script_dir/check-schema-rollback.py" snapshot "$fixture" "$home/state.sqlite3" "$schema" "$target"
}

phase='seeding real v20 database using the old CLI'
cli "$old" "$live" album set --name 'Synthetic rollback Alpha' --uids 10001,10002 --json >"$fixture/seed-alpha.json"
cli "$old" "$live" album set --name 'Synthetic rollback Beta' --uids 10003 --json >"$fixture/seed-beta.json"
python3 -I -B "$script_dir/check-schema-rollback.py" seed "$fixture/seed-alpha.json" "$fixture/seed-beta.json"
snapshot "$old" "$live" 20 "$fixture/before.json"

phase='backing up the stopped fixture'
# Every CLI command has exited. Copy the directory, including any SQLite
# sidecars, while neither build is running. Do not overwrite the migrated home.
cp -a -- "$live" "$backup"

phase='verifying a separate copy of the backup before upgrade'
cp -a -- "$backup" "$fixture/verified-backup"
snapshot "$old" "$fixture/verified-backup" 20 "$fixture/backup.json"
cmp -s -- "$fixture/before.json" "$fixture/backup.json"
cmp -s -- "$live/config.toml" "$fixture/verified-backup/config.toml"

phase='upgrading only the live fixture to v21'
cli "$current" "$live" rebuild-indexes --json >/dev/null
snapshot "$current" "$live" 21 "$fixture/upgraded.json"
cmp -s -- "$fixture/before.json" "$fixture/upgraded.json"
cmp -s -- "$backup/config.toml" "$live/config.toml"

phase='checking old-build refusal on both read and write paths'
for command in check-db rebuild-indexes; do
  if cli "$old" "$live" "$command" --json >"$fixture/refused.json"; then
    echo 'Old build unexpectedly accepted the upgraded database.' >&2
    exit 1
  else
    test "$?" -eq 1
  fi
  python3 -I -B "$script_dir/check-schema-rollback.py" refusal <"$fixture/refused.json"
done
# A refused downgrade must leave the v21 fixture readable and unchanged.
snapshot "$current" "$live" 21 "$fixture/after-refusal.json"
cmp -s -- "$fixture/upgraded.json" "$fixture/after-refusal.json"
cmp -s -- "$backup/config.toml" "$live/config.toml"

phase='restoring the v20 backup into a separate fixture home'
cp -a -- "$backup" "$restored"
cli "$old" "$restored" rebuild-indexes --json >/dev/null
snapshot "$old" "$restored" 20 "$fixture/restored.json"
cmp -s -- "$fixture/before.json" "$fixture/restored.json"
cmp -s -- "$backup/config.toml" "$restored/config.toml"
echo 'Schema rollback fixture passed: v20 backup, v21 upgrade, old-build refusal, and verified v20 restore (2 albums, 3 UIDs).'
