# Worker lifecycle

A lead starts a worker in its own worktree, answers its question, receives its report, and removes its worktree.

## Sub-features

- `start`: worktree branched from `origin/<default>` after a fetch, upstream unset, agent started, preamble delivered (or queued while the agent is busy)
- `ask` → lead woken → `reply` → delivered when the worker is idle → task back to `running`
- `done --outcome succeeded|failed` → task settled, lead woken, mail body prefixed `[succeeded]`/`[failed]`
- `cancel`: Esc to the worker, cancellation notice, queued messages dropped, later `ask`/`done` refused, sub-run cancelled and closed; startable again
- `clean`: removes worktree and branch; refuses uncommitted or unpushed work without `--force`; stops processes still running in the worktree

## How to get to it (user POV)

From a lead pane: `horch init`, `horch add`, `horch start <id> --repo <path>`, then end the turn and wait for the `[horch]` line.

## Driving it with the live harness

```sh
REPO=$(.claude/skills/verify/fixture-repo.sh)
R=$(bin/horch init "verify: worker lifecycle")
bin/horch add q1 "Run the horch ask command from your instructions asking which file to count. End your turn. When the answer arrives, count its lines with wc -l and report with horch done --outcome succeeded. Do not edit files."
bin/horch start q1 --repo "$REPO" --agent codex
```

Then: wait for the `[horch]` line, `bin/horch check --run $R` shows a `question`; `bin/horch reply --run $R q1 "notes.txt"` prints `delivered` or `queued`; wait again; `check` shows `done` with `[succeeded]` and `3`.

Proof:
- `ls` after start: q1 `running` (or `waiting` once asked), branch `horch/q1-<tag>`
- worktree HEAD equals `git -C $REPO rev-parse origin/main`; `git -C <path> rev-parse --abbrev-ref @{u}` fails (no upstream)
- mail: one `question` from worker, one `done` whose body says 3 lines
- after `clean`: `git -C $REPO branch --list 'horch/*'` empty, the worktree path gone, `ls` unchanged except `cleaned` in the task file's attempt

Cancel journey:
```sh
bin/horch add w1 "Run the shell command 'sleep 97' and wait for it to finish, then report with horch done --outcome succeeded. Do not edit files."
bin/horch start w1 --repo "$REPO" --agent codex
herdr agent wait w1-<tag> --until working --timeout 60000; pgrep -fl 'sleep 97'
bin/horch cancel --run $R w1        # "cancelled (was running; agent stopped and told)"
bin/horch clean --run $R; pgrep -fl 'sleep 97'    # nothing left
```
Proof: `ls` shows `cancelled`; the worker screen shows the interruption and the notice; no new mail after cancel; `bin/horch done --run $R --task w1 --outcome succeeded x` is refused; no `sleep 97` after clean.

## Gotchas

- The `[horch]` pointer arrives in your own pane. If you are mid-turn it is queued by Claude Code; read mail with `check` before answering.
- An interrupted Codex worker keeps "background terminals" running; they survive its pane. `clean` stops them (`stopped N leftover process(es)` when it had to).
- A reply to a busy Codex worker is queued and delivered by the hook when it goes idle; prove delivery with the worker's next mail, not with the reply output.
