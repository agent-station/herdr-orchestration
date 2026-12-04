# Task graph and guards

The lead's run: tasks with dependencies, and the limits that keep a team manageable.

## Sub-features

- `add --deps`: a task stays `pending` until every dependency is `completed`, then becomes `ready`
- `done` promotes dependents and names them in the mail ("now ready: ...")
- active limit: `start` refuses beyond `HORCH_MAX_ACTIVE` running/waiting/managing tasks
- breaker: `start` refuses a task that failed 3 times unless `--force`
- depth limit: `init --parent` refuses past `HORCH_MAX_DEPTH` and restores the parent task
- task id format `[a-z][a-z0-9_-]{0,27}`

## How to get to it (user POV)

The lead types `horch init`, `horch add <id> [--deps a,b]`, `horch start <id>`. Workers type `horch done`.

## Driving it with guards.sh

`cargo build --release && test/guards.sh` (or `HORCH=<binary> test/guards.sh`). Each line prints PASS or FAIL; exit 0 means all passed. Proof is the full PASS list. A new rule gets a new case there, asserting on CLI output or the task file's `status`, not on internals.

## Gotchas

- guards.sh edits task files with `sed` to set up states; it relies on pretty-printed JSON with top-level fields indented two spaces.
- `start` past the limits fails before touching herdr, so these cases need no herdr. Anything after the limit checks does.
