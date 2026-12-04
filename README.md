# herdr-orchestration

Let one coding agent run a team of them. Lead/worker orchestration for coding agents on [herdr](https://herdr.dev), driven by the `horch` command.

You talk to one agent, the lead. It splits the work into tasks and starts a worker agent for each, every worker in its own git worktree. Workers send questions and reports back as mail. The lead is woken when mail arrives, answers, and moves on. A worker whose task turns out big can lead a team of its own, so the team grows into a tree and shrinks back as work settles.

horch is one binary installed as a herdr plugin. If you run herdr, you need nothing else. All state is plain files.

> Status: experimental (0.1). Tested with Claude Code and Codex on macOS, across two machines. Commands and state files may change.

## Quick start

```sh
herdr plugin install agent-station/herdr-orchestration
```

Then, in a herdr pane, tell your agent what you want and that it should use horch:

> Use horch to run this as a team (see `horch help`). Split it into tasks: the API change, the form, and the e2e test that depends on both. Start Codex workers in ~/src/app and keep me posted.

The lead runs `horch init`, `horch add` and `horch start`, then ends its turn. When a worker writes, horch types one line into the lead's pane:

```
[horch] 1 new message(s). Run `horch check --run r1204-161200-k3m` (ignore if already read).
```

The lead reads the mail, answers or starts the next task, and reports to you.

## How it works

```
lead (your pane)                         run R0
 ├── api    codex    worktree horch/api-k3m        completed
 ├── form   codex    worktree horch/form-k3m       waiting (asked a question)
 └── e2e    claude   managing ──▶ run R1, led by the e2e worker
             ├── fixtures   codex
             └── flows      codex   (on another machine)
```

- **Tasks** have dependencies. A task becomes ready when every task it depends on has completed.
- **Workers** start in a fresh worktree branched from `origin/<default branch>` after a fetch. The first message a worker gets is a preamble with the exact commands for talking to its lead.
- **Mail, not screen scraping.** Workers run `horch ask`, `horch escalate` or `horch done`. The message lands in the lead's mailbox and the lead gets the one-line wake-up above. There is no background poller.
- **Wake-ups respect the agent.** Claude Code reads input typed during a turn after its current step, so a Claude lead is woken right away. Codex takes input during a turn as a change of direction, so horch waits until a Codex agent is idle. Before sending a wake-up, preamble, reply, reminder, or cancellation notice, horch reads the visible Claude Code or Codex input box. A draft, dialog, or unrecognized input box holds delivery.
- **The hook watches every worker.** On herdr's `pane.agent_status_changed` event, horch delivers queued replies to workers that went idle, and tells the lead when a worker's turn ends without a report or stops at a dialog.
- **Held delivery.** If an eligible pane has no empty input box, horch rechecks for up to two seconds. After that, the next idle or done status event retries delivery. Clearing a draft after the retry window may produce no event. Submitting a turn lets delivery resume when the turn settles, and `horch check` can read lead mail at any time. Herdr exposes the screen read and prompt submission as separate operations, so keystrokes that arrive between them can still race delivery.
- **Trees.** A worker runs `horch init --parent <run> --task <task>` to lead a sub-run; its task shows as `managing`. It can report `done` only after its sub-run settles, and reporting closes the sub-run. By default each lead runs at most 4 workers at once and trees are at most 3 levels deep.
- **Several machines.** `horch start --machine <host>` runs a worker on another herdr machine. Its commands and status changes reach the lead over ssh.

The worker preamble, pointer wake-ups, settling a task on its report, and the three-failure breaker come from [Orca](https://github.com/stablyai/orca)'s orchestration.

## Before you start

- **Workers run with your agent settings.** If your agent asks for approval before running commands, every worker will, and each dialog reaches the lead as an escalation. Decide how much autonomy workers get in your Claude Code or Codex config before starting a team.
- **New repositories ask for trust.** By default, horch escalates the startup dialog for a human to review. Use `horch start ... --repo PATH --trust-repo` to approve trust for that repository, or set `HORCH_TRUST_REPO=1` to opt in for every start in that environment. Trust is saved by the agent for the **whole repository**, including future changes, and its settings can run code automatically. Use this option only for a repository whose contents and settings you trust. Horch confirms only the recognized Claude Code or Codex startup dialog when it names the exact worktree created by the built-in backend and the displayed repository root resolves to `--repo` on the worker machine. All other dialogs still escalate.
- **git must work without prompts** on every machine that creates worktrees. horch fetches before branching and stops with an error if it cannot.
- **Setup is yours.** horch creates the worktree and starts the agent; it does not install dependencies. Use a herdr `worktree.created` plugin, or `HORCH_WORKTREE_CMD` (below).

## Install

```sh
herdr plugin install agent-station/herdr-orchestration
```

herdr runs `scripts/install.sh`. It downloads the release binary for your platform (macOS or Linux, arm64 or x86_64), checks its sha256, puts it in the plugin as `bin/horch`, and links `~/.local/bin/horch` unless that name is taken. With no matching release it builds with `cargo` if you have it.

Install on every machine that runs a lead or workers. Workers are told the full path of horch on their machine, so they do not need it on PATH.

Requirements: herdr 0.9.5 or later. For workers on other machines: ssh without prompts in both directions, and each machine's herdr machine label, ssh alias and short hostname must agree (or set `HORCH_HOST`).

From a checkout:

```sh
git clone https://github.com/agent-station/herdr-orchestration && cd herdr-orchestration
sh scripts/install.sh            # HORCH_BUILD_FROM_SOURCE=1 builds with cargo instead of downloading
herdr plugin link "$PWD"
```

## Commands

Lead, from its herdr pane:

```sh
horch init "Add login"                         # start a run led by this pane
horch add api --spec-file api.md               # a task; ids match [a-z][a-z0-9_-]{0,27}
horch add web --deps api "Wire the form to the new API; tests pass"
horch start api --repo ~/src/app --agent codex # also --agent claude, --machine M, --branch B, --base REF, --trust-repo
horch check                                    # read new mail
horch reply web "Use option A"                 # answer a worker; delivered when it is idle
horch ls                                       # this run
horch tree                                     # this run and every sub-run, across machines
horch read web                                 # a worker's recent screen
horch cancel web                               # stop a worker (--all: the whole run)
horch clean                                    # remove worktrees of finished tasks
```

Workers, as their preamble tells them:

```sh
horch ask      --run R --task T "Which config file is canonical?"
horch escalate --run R --task T "CI secret missing"
horch done     --run R --task T --outcome succeeded "Did X. Found Y. Left Z. PR #12."
```

Start a run with `horch init --nudge-worker "<objective>"` to try a one-time reminder per worker attempt. When a running worker ends a turn without reporting, horch checks that its pane is idle and prompts it to send `done` or `ask`. An occupied input box defers the reminder. A subsequent reportless turn or a failed prompt escalates to the lead. Workers waiting after `ask`, approval dialogs, and sub-lead stalls follow their usual paths. The reminder is opt-in while we measure how often it recovers reports and how often an idle notification arrives before a turn is actually over.

Task status: `pending → ready → running ⇄ waiting → completed | failed | cancelled`, and `managing` while a worker leads a sub-run. A task that failed 3 times needs `start --force`.

`cancel` drops queued replies and cancels any sub-run the worker leads. It interrupts a working agent only when its input box is empty. The cancellation notice waits for a clear input box. A cancelled task is not a failure and can be started again. Its worktree stays for inspection.

`clean` removes worktrees and branches of finished tasks. It refuses when that would lose uncommitted work or commits that are on no remote and no other branch (`--force` to discard), and it stops processes still running in the removed worktree, such as background commands an interrupted agent left behind.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `HORCH_MAX_ACTIVE` | 4 | running, waiting or managing tasks per run |
| `HORCH_MAX_DEPTH` | 3 | how deep sub-runs may nest |
| `HORCH_WORKTREE_CMD` | built-in | external command that creates and removes worktrees |
| `HORCH_TRUST_REPO` | off | set to `1` to opt in to startup repository trust with the built-in backend |
| `HORCH_REMOTE_ENV` | | exports for commands run over ssh, e.g. `GH_CONFIG_DIR=~/.config/gh-work` |
| `HORCH_HOST` | short hostname | this machine's name as other machines reach it |
| `HORCH_STATE` | `~/.local/state/horch` | state directory |

`HORCH_WORKTREE_CMD` replaces the built-in worktree handling, for repositories that need setup:

```
$HORCH_WORKTREE_CMD [--machine M] new <repo> <branch> --agent <kind> --name <agent> [--base REF]
    creates the worktree, starts the agent in it, prints "pane: <id>", "workspace: <id>", "path: <path>"
$HORCH_WORKTREE_CMD [--machine M] rm <agent> [--force]
```

## State

```
~/.local/state/horch/runs/<run>/
  run.json            objective, lead pane, parent, depth
  tasks/<id>.json     status, deps, failures, attempts
  tasks/<id>.spec.md  what the worker was asked
  mail/new  mail/cur  the lead's mailbox
  outbox/<id>/        replies waiting for a worker to go idle
```

State lives on the lead's machine. A worker machine keeps only a note of which machine leads each run.

## Limits

- One lead per run; a run cannot be handed to another pane yet.
- Dependencies work within a run, not across runs.
- Workers talk only to their lead, not to each other.
- Starting a task again reuses its branch name, so `clean` the old worktree first.
- A sub-lead can merge its workers' branches directly only when they share its machine and repository; otherwise they push.
- Automatic pane delivery supports Claude Code and Codex. Other agents may start with `--agent`, and their messages stay queued because horch cannot verify their input boxes.

## Develop

```sh
cargo build --release && test/guards.sh
```

The guard tests run the binary without herdr or agents: dependencies, limits, the breaker, depth, sub-lead gating, stall detection, cancellation, the mailbox, and held delivery. `cargo test` checks the composer parser. End-to-end checks with real agents are described for coding agents in `.claude/skills/verify/`.

## License

MIT
