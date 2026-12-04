#!/bin/sh
# Copies a run's state, tree, mailbox and recent hook log into target/verify/<stamp>-<run>/. Prints that path.
# Usage: evidence.sh <run>
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
run=$1
state=${HORCH_STATE:-$HOME/.local/state/horch}
out="$root/target/verify/$(date +%Y%m%d-%H%M%S)-$run"
mkdir -p "$out"
cp -R "$state/runs/$run" "$out/state"
"$root/bin/horch" tree --run "$run" > "$out/tree.txt" 2>&1 || true
"$root/bin/horch" ls --run "$run" > "$out/ls.txt" 2>&1 || true
for f in "$out"/state/mail/cur/*.json "$out"/state/mail/new/*.json; do [ -e "$f" ] && { cat "$f"; echo; }; done > "$out/mail.txt"
herdr plugin log list --plugin agent-station.horch --limit 50 > "$out/hook-log.json" 2>&1 || true
echo "$out"
