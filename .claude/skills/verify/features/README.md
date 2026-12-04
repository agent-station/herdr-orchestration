# horch feature map

One file per user-facing feature. Each says how a user reaches it, how to drive it, and what proves it works.

| Feature | File | Needs |
|---|---|---|
| Task graph and guards | [task-graph.md](task-graph.md) | nothing (guards.sh) |
| Worker lifecycle: start, ask/reply, done, clean | [worker-lifecycle.md](worker-lifecycle.md) | herdr, one agent |
| Hook escalations: no report, stuck on a dialog | [hook-escalations.md](hook-escalations.md) | herdr, one agent |
| Sub-leads (tree) | [sub-leads.md](sub-leads.md) | herdr, a Claude sub-lead, two workers |
| Workers on another machine | [cross-machine.md](cross-machine.md) | two herdr machines, ssh both ways |
| Install as a herdr plugin | [install.md](install.md) | sh, curl; cargo for the source path |
