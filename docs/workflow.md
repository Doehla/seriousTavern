# Development workflow

The controlled flow for AI-driven development in this repo. Quality gates are
**owned by the flow**, not by any individual agent: checks are invoked
deterministically (slash commands + `scripts/gate.sh`) and their recorded
results are fed to agents. No reliance on GitHub Actions — everything runs
locally, on whatever branch the team happens to be on.

## Stages

```mermaid
flowchart TD
    task["/task — orchestrator creates<br/>working doc docs/tasks/NNNN-slug.md"]
    plan["plan — orchestrator + plan agent<br/>steps + acceptance criteria"]
    implement["implement — coder subagents<br/>strictly within task scope"]
    gate{"/gate — scripts/gate.sh<br/>runs make check,<br/>records verdict"}
    review["/review — read-only reviewer agent<br/>audits diff against task"]
    ship["/ship — commits, promotes lasting<br/>decisions to living docs,<br/>deletes working doc"]
    escalate(["escalate to human"])

    task --> plan --> implement --> gate
    gate -- "GATE FAIL" --> implement
    gate -- "GATE PASS" --> review
    review -- approve --> ship
    review -- "request changes" --> implement
    implement -. "fix loop capped at 2 rounds" .-> escalate
```

| Stage     | Who                         | What happens                                                                                                                               |
| --------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| task      | orchestrator (main session) | Create the working doc `docs/tasks/NNNN-slug.md` (gitignored); status `planned`.                                                           |
| plan      | orchestrator + `plan` agent | Break work into steps with acceptance criteria; status `planning`.                                                                         |
| implement | coder subagents             | Work strictly within the task's scope; status `implementing`.                                                                              |
| gate      | **flow** (`/gate`)          | `scripts/gate.sh` runs `make check` deterministically; result is recorded.                                                                 |
| review    | `reviewer` agent            | Read-only audit of the diff against the task + conventions; verdict recorded.                                                              |
| fix loop  | coder subagents             | Max **2** review-fix rounds per task; beyond that, escalate to the human.                                                                  |
| ship      | orchestrator                | Confirm gate passed + review approved, commit; promote lasting decisions into the living docs, then delete the working doc. Push if asked. |

## Commands (`.opencode/commands/`)

- `/task <description>` — start a task: creates the working doc, fills in
  acceptance criteria.
- `/gate [task-file]` — runs the quality gate. The command mandates
  `scripts/gate.sh` as the agent's first action; the script itself records
  the outcome in `docs/tasks/gate.log`, and the flow reads that recorded
  line — so the verdict is a fact from the log, not an agent's claim.
- `/review [task-file]` — injects the working-tree diff + last gate result
  and runs the read-only `reviewer` agent.
- `/ship [task-file]` — checks gate log + git state, commits, promotes any
  lasting decisions into the living docs (`docs/architecture.md`,
  `docs/workflow.md`), then deletes the working doc.

Commands are also runnable role-by-role manually ("both" modes): a human can
open a session as `reviewer` or run any single command without orchestration.

## The gate

`scripts/gate.sh` runs `make check` (cargo fmt, clippy, cargo test, eslint,
prettier, tsc, vitest) and appends a timestamped result to `docs/tasks/gate.log`
(gitignored). The last line — `GATE PASS|FAIL <timestamp>` — is the
authoritative status the flow reads. The pre-commit hook (lint + typecheck)
remains a fast backstop; the full gate is the flow's job.

## Working task docs

One file per **active** task: `docs/tasks/NNNN-slug.md` (NNNN zero-padded,
next number = highest existing + 1). They are the handoff artifact between
agents and sessions, but they are **ephemeral flow state**: `docs/tasks/` is
gitignored (kept in git via `.gitkeep`), so working docs are never committed.
`/ship` promotes anything lasting into the living docs, then deletes them.

```markdown
# NNNN: <title>

- Status: planned | planning | implementing | reviewing | done
- Branch: <branch the task was worked on>
- Started: <date>

## Scope

<what changes, and explicitly what does not>

## Acceptance criteria

- [ ] <verifiable criterion>

## Gate log

<flow appends: date, GATE PASS/FAIL, summary>

## Review

<reviewer verdicts: date, approve/request-changes, findings>
```

## Rules

1. A task is not `done` without a recorded gate PASS after the last change.
2. Reviewers do not edit files (enforced by permissions); they report.
3. Fix loops are capped at 2 rounds per review; escalate after that.
4. Significant decisions made during a task are promoted to the Decisions
   log in `docs/architecture.md` at ship time. `docs/` otherwise holds only
   living documents — no per-decision or per-task files.
5. Keep the working tree committable at every stage boundary.
