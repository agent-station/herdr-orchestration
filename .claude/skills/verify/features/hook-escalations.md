# Hook escalations

The hook watches worker status and tells the lead when a worker stops without reporting or sits on a dialog.

## Sub-features

- turn ended (`idle`/`done`) after working, with no `done`/`ask`: escalation `from=hook` with the last 20 non-empty screen lines
- worker `blocked` on an approval/question dialog: one escalation, repeated only after it works again
- queued outbox delivered when the worker goes idle
- a lead stuck on a dialog is not prompted; the wake is retried when it goes idle

## How to get to it (user POV)

Nothing to type: it happens to a lead whose worker misbehaves. The lead sees a `[horch]` line and an `escalation` in `check`.

## Driving it with the live harness

No-report:
```sh
bin/horch add n1 "Run hostname and print it. Then end your turn without running any horch command. Do not edit files."
bin/horch start n1 --repo "$REPO" --agent codex
```
Proof: `check` shows `escalation task=n1 from=hook` containing the hostname output; `hook-log.json` from evidence.sh has `_hook` runs with `status: succeeded`. Then `reply n1 "Report with horch done"` and see a `done`.

Blocked: give a Claude worker a spec that needs a tool approval (for example writing a file outside the worktree) without bypass permissions. Proof: one `escalation` saying "stuck on an approval or question dialog". Answer or dismiss it in the worker pane yourself, never by script.

## Gotchas

- The no-report escalation needs the worker to have been seen `working` first; a worker that never starts a turn produces none.
- `[horch]` wakes are skipped while the lead is `blocked`; that delay is intended.
