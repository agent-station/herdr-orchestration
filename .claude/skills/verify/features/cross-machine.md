# Workers on another machine

`start --machine <host>` runs a worker on another herdr machine; its commands and status events reach the lead over ssh.

## Sub-features

- registration on the worker machine (`~/.local/state/horch/remote/{runs,panes}`) naming the lead host and its horch path
- worker `ask`/`done` forwarded over ssh to the lead
- worker status events forwarded by the worker machine's hook (`_status`)
- preamble names the worker machine's horch path (from `herdr plugin list --json` `plugin_root`)
- `tree` crosses machines; `clean` removes remote worktrees

## How to get to it (user POV)

`horch start <id> --repo <absolute or ~ path on that machine> --machine <herdr machine label>`.

## Driving it with the live harness

Requires: Launch done on both machines, herdr machine label = ssh alias = short hostname (or `HORCH_HOST`), ssh without prompts in both directions. Create the fixture on the worker machine: `ssh <host> sh $PWD/.claude/skills/verify/fixture-repo.sh /tmp/horch-verify` and use the printed path.

```sh
bin/horch add r1 "Run hostname. Then end your turn without running any horch command. Do not edit files."
bin/horch start r1 --repo <remote fixture path> --agent codex --machine <host>
```
Proof: escalation `from=hook` containing the remote hostname (status forwarded across); after `reply r1 "Report with horch done"`, a `done` mail (command forwarded across); `clean` output `removed ...`; `ssh <host> git -C <fixture> branch --list 'horch/*'` empty.

## Gotchas

- Remote commands run through `ssh -o BatchMode=yes`; locked keychains or missing keys fail loudly. Set `HORCH_REMOTE_ENV` for credentials the remote needs.
- Clean the remote fixture with `ssh <host> rm -rf /tmp/horch-verify`.
