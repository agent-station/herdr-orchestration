#!/usr/bin/env bash
# Guard tests for horch. Runs in an isolated HORCH_STATE without herdr or agents.
set -u
HORCH=${HORCH:-"$(cd "$(dirname "$0")/.." && pwd)/target/release/horch"}
export HORCH_STATE=$(mktemp -d) HERDR_PANE_ID=test:p1 HERDR_BIN_PATH=/usr/bin/false
fail=0
ok() { echo "PASS $1"; }
ng() { echo "FAIL $1"; fail=1; }
# Task files are pretty-printed JSON with top-level fields indented by two spaces.
status() { sed -n 's/^  "status": "\(.*\)",$/\1/p' "$1"; }
jset() { sed -i.bak "s/^  \"$2\": .*,\$/  \"$2\": $3,/" "$1" && rm "$1.bak"; }
setst() { jset "$1" status "\"$2\""; }

R=$("$HORCH" init "guard test"); D=$HORCH_STATE/runs/$R

# deps
"$HORCH" add a "x" >/dev/null; "$HORCH" add b --deps a "y" >/dev/null
[ "$(status $D/tasks/b.json)" = pending ] && ok "deps: dependent task waits" || ng "deps pending"
"$HORCH" done --run "$R" --task a --outcome succeeded "x" >/dev/null 2>&1
[ "$(status $D/tasks/b.json)" = ready ] && ok "deps: done promotes dependents" || ng "deps promote"

# active limit
for i in 1 2 3 4 5; do "$HORCH" add w$i "x" >/dev/null; done
for i in 1 2 3 4; do setst $D/tasks/w$i.json running; done
out=$("$HORCH" start w5 --repo /tmp 2>&1) && ng "limit" || { [[ $out == *"limit 4"* ]] && ok "limit: fifth start refused" || ng "limit: $out"; }

# breaker
jset "$D/tasks/b.json" failures 3; setst "$D/tasks/b.json" failed
out=$("$HORCH" start b --repo /tmp 2>&1) && ng "breaker" || { [[ $out == *"failed 3 times"* ]] && ok "breaker: third failure blocks start" || ng "breaker: $out"; }

# depth limit, and the parent is restored
out=$(HORCH_MAX_DEPTH=0 HERDR_PANE_ID=test:p2 "$HORCH" init --parent "$R" --task w1 "sub" 2>&1) && ng "depth" || \
  { [[ $out == *"depth 1 exceeds"* ]] && ok "depth: over the limit refused" || ng "depth: $out"; }
[ "$(status $D/tasks/w1.json)" = running ] && ok "depth: parent task restored" || ng "depth undo"

# sub-lead
C=$(HERDR_PANE_ID=test:p2 "$HORCH" init --parent "$R" --task w1 "sub"); CD=$HORCH_STATE/runs/$C
[ "$(status $D/tasks/w1.json)" = managing ] && ok "sub-lead: parent task managing" || ng "managing"
HERDR_PANE_ID=test:p2 "$HORCH" add s1 "y" >/dev/null; setst $CD/tasks/s1.json running
out=$("$HORCH" done --run "$R" --task w1 --outcome succeeded "x" 2>&1) && ng "gate" || \
  { [[ $out == *"sub-tasks still open: s1"* ]] && ok "sub-lead: done refused while sub-tasks open" || ng "gate: $out"; }

# stalled sub-lead is reported once
setst $CD/tasks/s1.json completed
before=$(ls $D/mail/new | wc -l)
"$HORCH" _status "" test:p2 idle
after=$(ls $D/mail/new | wc -l)
[ $((after - before)) = 1 ] && grep -q "idle without reporting" $D/mail/new/*escalation* && ok "stall: lead told" || ng "stall ($before -> $after)"
"$HORCH" _status "" test:p2 idle
[ $(ls $D/mail/new | wc -l) -eq $after ] && ok "stall: only once" || ng "stall repeated"

# A queued reply is surfaced before reporting done, including for sub-leads.
jset "$D/tasks/w1.json" attempts '[{"n":1,"agent":"w1-test","kind":"codex","machine":"","pane":"test:worker","repo":"unused","branch":"test","started":"-"}]'
out=$("$HORCH" reply --run "$R" w1 "first reply" && "$HORCH" reply --run "$R" w1 "second reply")
[[ $out == *"queued until it is idle"* ]] && ok "outbox: reply queues for unavailable worker" || ng "outbox: $out"
before=$(ls "$D/mail/new" | wc -l)
if "$HORCH" done --run "$R" --task w1 --outcome failed "premature report" >"$D/worker-output" 2>"$D/worker-error"; then
  ng "outbox: done accepted despite queued replies"
elif [[ $(cat "$D/worker-output") == *"first reply"*"second reply"* ]] &&
     grep -q 'run done again' "$D/worker-error" &&
     [ "$(status "$D/tasks/w1.json")" = managing ] &&
     grep -q '"closed": false' "$CD/run.json" &&
     [ "$(ls "$D/mail/new" | wc -l)" -eq "$before" ] &&
     [ -z "$(ls "$D/outbox/w1")" ] &&
     grep -q 'first reply' "$D/delivered/w1/"*.md &&
     grep -q 'second reply' "$D/delivered/w1/"*.md; then
  ok "outbox: done surfaces and archives replies without changing task state"
else
  ng "outbox: queued replies were not handled"
fi

# shrink
"$HORCH" done --run "$R" --task w1 --outcome succeeded "x" >/dev/null 2>&1 && ok "sub-lead: done once sub-run settles" || ng "gate open"
grep -q '"closed": true' $CD/run.json && ok "shrink: sub-run closed" || ng "closed"

out=$("$HORCH" reply --run "$R" w1 "late reply" 2>&1) && ng "outbox: reply accepted after done" || \
  { [[ $out == *"is completed"* ]] && [ -z "$(ls "$D/outbox/w1")" ] && ok "outbox: late reply refused" || ng "outbox: $out"; }

# mailbox
n=$(ls $D/mail/new | wc -l); "$HORCH" check --run "$R" >/dev/null
[ $(ls $D/mail/new | wc -l) -eq 0 ] && [ $(ls $D/mail/cur | wc -l) -ge $n ] && ok "check: moves mail to cur" || ng "check"

# Reporting reminder: stub Herdr input and status, while using real horch state.
mkdir "$HORCH_STATE/bin"
export NUDGE_LOG="$HORCH_STATE/prompts" NUDGE_STATUS=idle
cat > "$HORCH_STATE/bin/herdr" <<'SH'
#!/bin/sh
case "$1 $2 $3" in
  "agent get nudge-x") printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$NUDGE_STATUS" ;;
  "agent prompt nudge-x") [ "${NUDGE_FAIL:-0}" = 0 ] || exit 1; printf '%s\n' "$4" >> "$NUDGE_LOG" ;;
  *) exit 1 ;;
esac
SH
chmod +x "$HORCH_STATE/bin/herdr"
old_herdr=${HERDR_BIN_PATH-}
export HERDR_BIN_PATH="$HORCH_STATE/bin/herdr"
RN=$(HERDR_PANE_ID=test:lead "$HORCH" init --nudge-worker "nudge guard")
DN=$HORCH_STATE/runs/$RN
cat > "$DN/tasks/nudge.json" <<'JSON'
{
  "id": "nudge",
  "status": "running",
  "deps": [],
  "failures": 0,
  "attempts": [{"n": 1, "agent": "nudge-x", "kind": "codex", "machine": "",
                "pane": "test:worker", "branch": "horch/nudge-x", "started": "-"}],
  "seen_working": false,
  "blocked_notified": false
}
JSON
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker working
NUDGE_STATUS=working "$HORCH" _status "" test:worker idle
[ ! -e "$NUDGE_LOG" ] && [ -z "$(ls "$DN/mail/new")" ] && ok "nudge: startup and stale idle ignored" || ng "nudge: unsafe input"
"$HORCH" ask --run "$RN" --task nudge "need input" >/dev/null
"$HORCH" _status "" test:worker idle
[ ! -e "$NUDGE_LOG" ] && ok "nudge: waiting worker left alone" || ng "nudge: interrupted waiting worker"
setst "$DN/tasks/nudge.json" running
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker done
if [ -f "$NUDGE_LOG" ] && [ "$(wc -l < "$NUDGE_LOG")" -eq 1 ] &&
   grep -q "done --run $RN --task nudge" "$NUDGE_LOG" &&
   [ -z "$(find "$DN/mail/new" -name '*escalation*' -print)" ]; then
  ok "nudge: first reportless turn prompts once without escalating"
else
  ng "nudge: first turn"
fi
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker done
if [ -f "$NUDGE_LOG" ] && [ "$(wc -l < "$NUDGE_LOG")" -eq 1 ] &&
   [ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 1 ]; then
  ok "nudge: second reportless turn escalates once"
else
  ng "nudge: second turn"
fi
jset "$DN/tasks/nudge.json" nudged false
"$HORCH" _status "" test:worker working
NUDGE_FAIL=1 "$HORCH" _status "" test:worker idle
[ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 2 ] &&
  ok "nudge: failed prompt escalates" || ng "nudge: failed prompt lost"
jset "$DN/run.json" nudge_worker false
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
[ "$(wc -l < "$NUDGE_LOG")" -eq 1 ] && [ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 3 ] &&
  ok "nudge: default still escalates immediately" || ng "nudge: opt-in ignored"
if [ -n "$old_herdr" ]; then
  export HERDR_BIN_PATH="$old_herdr"
else
  unset HERDR_BIN_PATH
fi

# cancel
R2=$(HERDR_PANE_ID=test:p3 "$HORCH" init "cancel test"); D2=$HORCH_STATE/runs/$R2
"$HORCH" add --run "$R2" c1 "x" >/dev/null; "$HORCH" add --run "$R2" c2 --deps c1 "y" >/dev/null
out=$("$HORCH" cancel --run "$R2" c1 2>&1)
[ "$(status $D2/tasks/c1.json)" = cancelled ] && [[ $out == *"c1: cancelled (was ready; no agent)"* ]] && ok "cancel: ready task cancelled" || ng "cancel ready: $out"
[ "$(status $D2/tasks/c2.json)" = pending ] && ok "cancel: dependents keep waiting" || ng "cancel deps"
[[ $("$HORCH" cancel --run "$R2" c1 2>&1) == *"already cancelled"* ]] && ok "cancel: settled task left alone" || ng "cancel twice"
out=$("$HORCH" start --run "$R2" c1 --repo /nonexistent 2>&1)
[[ $out != *"only ready tasks start"* ]] && [ "$(status $D2/tasks/c1.json)" = ready ] && ok "cancel: task can start again" || ng "restart: $out"
"$HORCH" add --run "$R2" c3 "z" >/dev/null; setst $D2/tasks/c3.json running
mkdir -p "$D2/outbox/c3"
printf 'cancelled reply\n' > "$D2/outbox/c3/1.md"
"$HORCH" cancel --run "$R2" c3 >/dev/null
[ ! -e "$D2/outbox/c3" ] && [ ! -e "$D2/delivered/c3" ] && ok "cancel: queued replies dropped" || ng "cancel outbox"
out=$("$HORCH" done --run "$R2" --task c3 --outcome succeeded "x" 2>&1) && ng "cancel worker" || \
  { [[ $out == *"cancelled by your lead"* ]] && ok "cancel: worker report refused" || ng "cancel worker: $out"; }
"$HORCH" add --run "$R2" c4 "m" >/dev/null; setst $D2/tasks/c4.json running
C2=$(HERDR_PANE_ID=test:p4 "$HORCH" init --parent "$R2" --task c4 "sub"); CD2=$HORCH_STATE/runs/$C2
HERDR_PANE_ID=test:p4 "$HORCH" add k1 "y" >/dev/null; setst $CD2/tasks/k1.json running
HERDR_PANE_ID=test:p4 "$HORCH" add k2 --deps k1 "y" >/dev/null
"$HORCH" cancel --run "$R2" c4 >/dev/null
[ "$(status $CD2/tasks/k1.json)" = cancelled ] && [ "$(status $CD2/tasks/k2.json)" = cancelled ] && grep -q '"closed": true' $CD2/run.json && \
  ok "cancel: sub-run cancelled and closed" || ng "cancel cascade"

# A worker blocked at startup can show its screen without recent history.
cat > "$HORCH_STATE/herdr-read" <<'SH'
#!/bin/sh
case "$*" in
  'agent read w1-test --source recent-unwrapped --lines 12') printf 'recent history\n' ;;
  'agent read w1-test --source recent-unwrapped --lines 13') printf '\n  \n' ;;
  'agent read w1-test --source recent-unwrapped --lines 60') echo agent_not_idle >&2; exit 1 ;;
  'pane read test:worker --source visible') printf 'Do you trust this folder?\n' ;;
  *) echo "unexpected herdr call: $*" >&2; exit 2 ;;
esac
SH
chmod +x "$HORCH_STATE/herdr-read"
out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 12) &&
  [[ $out == "recent history" ]] && ok "read: recent history by default" || ng "read history: $out"
out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 2>&1) &&
  [[ $out == *"visible screen only"*"Do you trust this folder?"* && $out != *"agent_not_idle"* ]] &&
  ok "read: visible screen when recent history fails" || ng "read fallback: $out"

out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 13) &&
  [[ $out == *"visible screen only"*"Do you trust this folder?"* ]] &&
  ok "read: visible screen when recent history is blank" || ng "read blank history: $out"

# clean stops processes left in a removed worktree (external backend stub, so no herdr needed)
W=$(mktemp -d); mkdir -p "$W/wt/sub" "$W/other"
W=$(cd "$W" && pwd -P)
# Started outside this shell's job table, like an agent's background command.
spawn() { (cd "$1" && exec sh -c "$2") >/dev/null 2>&1 & echo $!; }
p_in=$(spawn "$W/wt/sub" 'exec sleep 300')
p_stubborn=$(spawn "$W/wt" 'trap "" TERM; exec sleep 301')
p_out=$(spawn "$W/other" 'exec sleep 302')
sleep 1
"$HORCH" add --run "$R2" s1 "x" >/dev/null
cat > "$D2/tasks/s1.json" <<JSON
{
  "id": "s1",
  "status": "completed",
  "deps": [],
  "failures": 0,
  "attempts": [{"n": 1, "agent": "s1-x", "kind": "codex", "machine": "", "pane": "t:p9", "path": "$W/wt",
                "repo": "/nonexistent", "branch": "horch/s1-x", "started": "-"}],
  "seen_working": false
}
JSON
printf '#!/bin/sh\necho "removed $2"\n' > "$W/wtcmd"; chmod +x "$W/wtcmd"
out=$(HORCH_WORKTREE_CMD="$W/wtcmd" "$HORCH" clean --run "$R2" 2>&1)
alive() { kill -0 "$1" 2>/dev/null; }
if [[ $out == *"stopped 2 leftover"* ]] && ! alive $p_in && ! alive $p_stubborn && alive $p_out; then
  ok "clean: stops processes left in the worktree, and only those"
else
  ng "clean sweep: $out in=$(alive $p_in && echo alive) stubborn=$(alive $p_stubborn && echo alive) out=$(alive $p_out || echo dead)"
fi
kill $p_out $p_in $p_stubborn 2>/dev/null; rm -rf "$W"

# Remote preamble, with SSH, the login shell's PATH, and herdr stubbed.
W=$(mktemp -d)
export PREAMBLE_FIXTURE="$W"
mkdir -p "$W/plugin root/bin" "$W/match" "$W/shadow"
printf '#!/bin/sh\nexit 0\n' > "$W/plugin root/bin/horch"
cp "$W/plugin root/bin/horch" "$W/shadow/horch"
ln -s "$W/plugin root/bin/horch" "$W/match/horch"
cat > "$W/ssh" <<'SH'
#!/bin/sh
case $6 in
  *'bash -s --'*) cat >/dev/null ;;
  *) SHELL="$PREAMBLE_FIXTURE/login" /bin/sh -c "$6" ;;
esac
SH
cat > "$W/login" <<'SH'
#!/bin/sh
[ "$1" = -lc ] || exit 1
PATH="$PREAMBLE_PATH" exec /bin/sh -c "$2"
SH
cat > "$W/herdr" <<'SH'
#!/bin/sh
if [ "$3 $4" = 'plugin list' ]; then
  printf '{"result":{"plugins":[{"plugin_id":"agent-station.horch","plugin_root":"%s/plugin root"}]}}\n' "$PREAMBLE_FIXTURE"
fi
SH
printf '#!/bin/sh\necho "pane: test:remote"\n' > "$W/wtcmd"
chmod +x "$W/ssh" "$W/login" "$W/herdr" "$W/wtcmd" "$W/plugin root/bin/horch" "$W/shadow/horch"
R3=$(HERDR_PANE_ID=test:p5 "$HORCH" init "remote preamble test")
remote_preamble() {
  "$HORCH" add --run "$R3" "$1" "x" >/dev/null &&
    PATH="$W:$PATH" PREAMBLE_PATH="$2" HERDR_BIN_PATH="$W/herdr" HORCH_WORKTREE_CMD="$W/wtcmd" \
    "$HORCH" start --run "$R3" "$1" --repo /fixture --machine fixture >/dev/null &&
    grep -Fq "$3 ask --run $R3 --task $1" "$HORCH_STATE/runs/$R3/outbox/$1/0-preamble.md"
}
remote_preamble match "$W/match" '  horch' && ok "remote preamble: PATH symlink matches" || ng "remote preamble match"
remote_preamble shadow "$W/shadow:$W/match" "  '$W/plugin root/bin/horch'" && ok "remote preamble: first PATH entry shadows plugin" || ng "remote preamble shadow"
remote_preamble missing "$W/missing" "  '$W/plugin root/bin/horch'" && ok "remote preamble: missing on PATH falls back" || ng "remote preamble missing"
rm -rf "$W"

rm -rf "$HORCH_STATE"
exit $fail
