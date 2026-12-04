---
name: verify
description: Drive horch (lead/worker orchestration CLI plus herdr plugin hook) for real and prove a behavior with evidence. Use after changing src/main.rs, scripts/install.sh or herdr-plugin.toml, before claiming a horch feature works, or to reproduce a reported bug. Covers guard tests without herdr and live drives with real Codex/Claude workers in herdr.
---

# Verify horch

horch has two surfaces. Agents run the `horch` CLI inside herdr panes (the lead runs `init/add/start/check/reply/clean`, workers run `ask/escalate/done`). herdr runs `bin/horch _hook` on every `pane.agent_status_changed` event. A change is proven only when the CLI and the hook both behave on a live herdr, except for pure state logic, which `test/guards.sh` proves without herdr.

Paths below are relative to the repository root.

## Pick the level

- State logic only (deps, limits, breaker, depth, sub-lead gating, stall, mailbox): `cargo build --release && test/guards.sh`. Fully isolated (temp `HORCH_STATE`, no herdr). Add a case there for new state rules.
- Anything touching herdr, worktrees, prompts, the hook, ssh, or install: a live drive below.

## Isolation

Live drives are not isolated. herdr links one plugin per id per server, and the hook runs with herdr's environment, so it uses the default state dir `~/.local/state/horch`. Use the user's herdr session, start workers with horch only (it creates worktrees with `--no-focus`), touch only runs you created, and never drive a run another lead owns. You are the lead: run horch from your own herdr pane. Two live drives at once are fine as separate runs; two different horch builds at once are not.

Workers are real agents and spend tokens. Keep specs tiny and deterministic.

## Launch

```sh
cargo build --release --locked
HORCH_BUILD_FROM_SOURCE=1 sh scripts/install.sh          # copies the build to bin/horch, links ~/.local/bin/horch
herdr plugin list | grep -q "agent-station.horch.*\[local:$PWD\]" || {
  herdr plugin unlink agent-station.horch 2>/dev/null; herdr plugin link "$PWD"; }
unset HORCH_WORKTREE_CMD                                  # drive the built-in backend unless testing the external one
.claude/skills/verify/doctor.sh                           # must exit 0
```

Ready means doctor exits 0. There is no server to keep alive; every horch command is a fresh process.

For a second machine (cross-machine features), repeat Launch there with the same checkout path, synced with `rsync -a --delete --exclude target --exclude bin --exclude .git ./ <host>:$PWD/`, and confirm `herdr --machine <host> plugin list` shows this checkout.

## Doctor

`.claude/skills/verify/doctor.sh` (read-only). Checks: inside a herdr pane, herdr server reachable, plugin linked to this checkout and enabled, `bin/horch` identical to `target/release/horch`, worktree backend. Run it first whenever anything looks off.

## Drive

1. Fixture repository with a local bare origin (no network, no GitHub auth):
   ```sh
   REPO=$(.claude/skills/verify/fixture-repo.sh)      # ~/.cache/horch-verify/repo, recreated each time
   ```
   The first time an agent kind opens this path it shows a folder-trust dialog and horch escalates "stuck on a startup dialog". Ask the user to accept it (once per agent kind and machine); do not answer it yourself.
2. Start a run and tasks as the lead:
   ```sh
   R=$(bin/horch init "verify: <what>")
   bin/horch add <id> "<tiny deterministic spec>"
   bin/horch start <id> --repo "$REPO" --agent codex     # or --agent claude, --machine <host>
   ```
3. End your turn. horch wakes you by typing `[horch] N new message(s). Run ... check --run R` into your pane. Do not poll; if you must wait inside one turn, use `herdr agent wait <task>-<tag> --timeout 180000`.
4. `bin/horch check --run $R`, `bin/horch reply --run $R <id> "..."`, `bin/horch ls --run $R`, `bin/horch tree --run $R`, `bin/horch read --run $R <id>`.

Feature-by-feature journeys are in `features/`.

## Evidence

```sh
.claude/skills/verify/evidence.sh $R      # prints target/verify/<stamp>-<run>/
```

It holds the run's state files, `tree.txt`, `ls.txt`, every mail body (`mail.txt`) and the last 50 hook runs (`hook-log.json`). `target/` is gitignored and survives Cleanup.

Proof standards:
- Use the real path: real agents, real `herdr worktree create`, the real hook. Do not edit state files to fake a transition in a live drive (guards.sh does that, on purpose, for state logic only).
- Capture the action and the resulting state: the mail body proving the worker acted, `ls`/`tree` after, and side effects such as the worktree's branch and base (`git -C <path> log -1 --format=%H` against `git -C $REPO rev-parse origin/main`), upstream unset (`git -C <path> rev-parse --abbrev-ref @{u}` fails), and after clean, the branch gone from `$REPO`.
- A hook-driven claim (escalation, delivery when idle) needs the hook log entry or the mail with `from=hook`.

## Cleanup

```sh
bin/horch cancel --run $R --all       # if anything is still running
bin/horch clean --run $R              # refuses dirty or unpushed worktrees; add --force only for fixture work
rm -rf ~/.cache/horch-verify/repo ~/.cache/horch-verify/origin.git   # the fixture and its origin
rm -rf ~/.local/state/horch/runs/$R   # after evidence.sh copied it
```

Remove only the run and fixture you created. Do not close panes or workspaces you did not create; `clean` closes the worker workspaces it made. Confirm the evidence directory still exists afterwards.

## Gotchas

- A long-lived shell may predate `~/.cargo/bin` on PATH; run cargo through `zsh -lc` or a fresh login shell.
- `HORCH_WORKTREE_CMD` set in the user's shell profile silently switches to the external backend. Doctor prints a note.
- Codex treats input during a turn as steering, so horch delivers to Codex only when idle. A reply that says "queued until it is idle" is correct behavior, not a failure.
- To abort a drive: `bin/horch cancel --run $R --all`, then `clean --force`.
- Workers learn horch's full path from the preamble when `horch` on PATH is not this build.
