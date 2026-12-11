# Workflow

AI-driven development flow for this repo. Quality gates are **owned by the
flow**: `scripts/gate.sh` runs `make check` deterministically and records the
verdict in `docs/tasks/gate.log`; agents consume the recorded result. No CI
services — everything runs locally, on whatever branch is checked out. Full
details: [`docs/workflow.md`](docs/workflow.md).

## Flow

```mermaid
flowchart TD
    task["/task — orchestrator creates<br/>docs/tasks/NNNN-slug.md"]
    plan["plan — orchestrator + plan agent<br/>steps + acceptance criteria"]
    implement["implement — coder subagents<br/>strictly within task scope"]
    gate{"/gate — scripts/gate.sh<br/>runs make check,<br/>records verdict"}
    review["/review — read-only reviewer agent<br/>audits diff against task"]
    ship["/ship — orchestrator commits,<br/>task status done"]
    escalate(["escalate to human"])

    task --> plan --> implement --> gate
    gate -- "GATE FAIL" --> implement
    gate -- "GATE PASS" --> review
    review -- approve --> ship
    review -- "request changes" --> implement
    implement -. "fix loop capped at 2 rounds" .-> escalate
```

## Ground rules

- **Task files** (`docs/tasks/NNNN-slug.md`) are the flow state and the
  handoff artifact between agents and sessions.
- The last `GATE PASS|FAIL` line in `docs/tasks/gate.log` is authoritative —
  a fact from the log, never an agent's claim.
- A task is not `done` without a gate PASS recorded after the last change.
- Reviewers report, they don't edit; fix loops are capped at 2 rounds.
- Each command (`/task`, `/gate`, `/review`, `/ship`) is also runnable
  manually, role-by-role.
