# Sub-leads (tree)

A worker whose task grows becomes the lead of a sub-run, and reports up only after its sub-run settles.

## Sub-features

- `init --parent R --task T`: parent task becomes `managing`, child recorded as `host:run`, depth +1
- sub-lead's `done` refused while sub-tasks are open; accepted afterwards, closing the sub-run
- stalled sub-lead (sub-run settled, mail read, idle) escalated to its lead once
- `tree`: recursive view across machines

## How to get to it (user POV)

The worker preamble tells workers how. The lead asks for it in the spec.

## Driving it with the live harness

```sh
bin/horch add m1 "Become a sub-lead with the init --parent command from your instructions. Add and start two codex sub-tasks on --repo $REPO: s1 counts lines of notes.txt, s2 prints the first line. End your turn. When both report, run tree, clean, and report done with both results and the tree output. Do not edit files."
bin/horch start m1 --repo "$REPO" --agent claude
```
Proof: `tree --run $R` shows m1 `completed` with a nested `(closed)` run holding s1, s2 `completed`; m1's mail quotes 3 and "one"; no `horch/s*` branches left in `$REPO`.

## Gotchas

- Use a Claude sub-lead: it is woken mid-turn safely. A Codex sub-lead is woken only when idle.
- Each level spends a turn per wake; allow several minutes.
