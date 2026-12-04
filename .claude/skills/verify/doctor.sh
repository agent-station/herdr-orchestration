#!/bin/sh
# Read-only: is this checkout's horch the one herdr runs, and is the environment fit for a live drive?
# Prints one line per check; exits 1 if any check fails.
root=$(cd "$(dirname "$0")/../../.." && pwd)
fail=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1"; fail=1; }

[ "${HERDR_ENV:-}" = 1 ] && [ -n "${HERDR_PANE_ID:-}" ] && ok "inside herdr pane $HERDR_PANE_ID" || bad "not inside a herdr pane (HERDR_ENV=1 and HERDR_PANE_ID needed to act as lead)"
herdr status >/dev/null 2>&1 && ok "herdr server reachable" || bad "herdr status failed"
plugin_root=$(herdr plugin list --json 2>/dev/null | sed -n 's/.*"plugin_id":"agent-station.horch","plugin_root":"\([^"]*\)".*/\1/p')
[ -z "$plugin_root" ] && plugin_root=$(herdr plugin list 2>/dev/null | sed -n 's/^- agent-station.horch .*\[local:\(.*\)\]$/\1/p')
[ "$plugin_root" = "$root" ] && ok "plugin agent-station.horch linked to this checkout" || bad "plugin root is '${plugin_root:-none}', not $root (run Launch)"
herdr plugin list 2>/dev/null | grep -q '^- agent-station.horch (horch) enabled' && ok "plugin enabled" || bad "plugin not enabled"
if [ -x "$root/bin/horch" ] && [ -x "$root/target/release/horch" ] && cmp -s "$root/bin/horch" "$root/target/release/horch"; then
  ok "bin/horch is the current release build"
else
  bad "bin/horch missing or differs from target/release/horch (run Launch)"
fi
[ -z "${HORCH_WORKTREE_CMD:-}" ] && ok "built-in worktree backend (HORCH_WORKTREE_CMD unset)" || echo "note  HORCH_WORKTREE_CMD=$HORCH_WORKTREE_CMD; unset it to drive the built-in backend"
exit $fail
