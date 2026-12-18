# Development workflow

The controlled flow for AI-driven development in this repo. Quality gates are
**owned by the flow**, not by any individual agent: checks are invoked
deterministically (slash commands + `scripts/gate.sh`) and their recorded
results are fed to agents. No reliance on GitHub Actions — everything runs
locally, on whatever branch the team happens to be on.

## Stages

```mermaid
flowchart TD
    discover["discover — orchestrator + human<br/>clarify intent, ask questions,<br/>research best practices"]
    plan["plan — orchestrator<br/>concepts + deliverables, tickets<br/>as checklist in working doc,<br/>living-doc updates delegated<br/>(subagent, orchestrator verifies)"]
    ticket["implement — per-ticket pipeline<br/>design → coder → validate →<br/>review → QA<br/>targeted checks only"]
    gate{"/gate — scripts/gate.sh<br/>runs make check once<br/>at integration"}
    verify["final comprehensive check<br/>against all acceptance criteria;<br/>living docs match what shipped"]
    review["/review — read-only reviewer agent<br/>audits diff against task + conventions"]
    ship["/ship — commits, promotes residual<br/>decisions to living docs,<br/>deletes working doc, pushes"]
    escalate(["escalate to human"])

    discover --> plan --> ticket --> gate
    gate -- "GATE FAIL" --> ticket
    gate -- "GATE PASS" --> verify
    verify -- "spec unmet" --> ticket
    verify --> review
    review -- approve --> ship
    review -- "request changes" --> ticket
    ticket -. "fix loop capped at 2 rounds" .-> escalate
```

| Stage     | Who                  | What happens                                                                                                                                  |
| --------- | -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| discover  | orchestrator + human | Clarify the ask: questions, best-practice research, concept alignment until the requirement is clear. No code yet.                            |
| plan      | orchestrator         | Break into concepts/deliverables; create the working doc with a ticket checklist; delegate living-doc updates to a subagent, then verify.     |
| implement | per-ticket pipeline  | For each ticket: design → coder → validate (targeted tests/lint for touched areas) → review → QA. Orchestrator tracks the checklist.          |
| integrate | **flow** (`/gate`)   | Once, after all tickets complete: `scripts/gate.sh` runs `make check` deterministically; result is recorded.                                  |
| verify    | orchestrator         | Final comprehensive check: every acceptance criterion met, and living docs match what actually shipped.                                       |
| review    | `reviewer` agent     | Read-only audit of the diff against the task + conventions; verdict recorded.                                                                 |
| fix loop  | coder subagents      | Max **2** fix rounds per ticket/review; beyond that, escalate to the human.                                                                   |
| ship      | orchestrator         | Confirm gate passed + spec met + review approved, commit; promote residual decisions into the living docs, then delete the working doc. Push. |

## Commands (`.opencode/commands/`)

The flow is entered through the **develop agent**
(`.opencode/agents/develop.md`, a primary agent alongside build/plan):
select it and describe the goal — it runs discovery, then creates the working
doc with concepts/deliverables, the ticket checklist, and acceptance
criteria, and reports back before implementation starts. The stage commands
remain as explicit triggers:

- `/gate [task-file]` — runs the quality gate at integration time. The command
  mandates `scripts/gate.sh` as the agent's first action; the script itself
  records the outcome in `docs/tasks/gate.log`, and the flow reads that
  recorded line — so the verdict is a fact from the log, not an agent's claim.
- `/review [task-file]` — injects the working-tree diff + last gate result
  and runs the read-only `reviewer` agent.
- `/ship [task-file]` — checks gate log + git state, commits, promotes any
  residual decisions into the living docs (`docs/architecture.md`,
  `docs/workflow.md`), then deletes the working doc and pushes.

Commands are also runnable role-by-role manually ("both" modes): a human can
open a session as `reviewer` or run any single command without orchestration.

## The gate

`scripts/gate.sh` runs `make check` (cargo fmt, clippy, cargo test, eslint,
prettier, tsc, vitest) and appends a timestamped result to `docs/tasks/gate.log`
(gitignored). The last line — `GATE PASS|FAIL <timestamp>` — is the
authoritative status the flow reads. The full gate runs **once at
integration** (after all tickets complete), keeping the per-ticket loop fast;
per-ticket validation uses targeted tests/lint for the touched areas. The
pre-commit hook (lint + format-check + typecheck) remains a fast backstop; the full gate is
the flow's job.

## Working task docs

One file per **active** task: `docs/tasks/NNNN-slug.md` (NNNN zero-padded,
next number = highest existing + 1). They are the handoff artifact between
agents and sessions, but they are **ephemeral flow state**: `docs/tasks/` is
gitignored (kept in git via `.gitkeep`), so working docs are never committed.
`/ship` promotes anything lasting into the living docs, then deletes them.

Tickets live **inside** the working doc as a checklist — each item is a small
actionable ticket with its own scope and acceptance criteria. No separate
files per ticket.

```markdown
# NNNN: <title>

- Status: planned | planning | implementing | integrating | reviewing | done
- Branch: <branch the task was worked on>
- Started: <date>

## Scope

<what changes, and explicitly what does not>

## Concepts & deliverables

<concept → deliverable mapping produced at plan time>

## Tickets

- [ ] T1: <title> — scope: <...> | acceptance: <verifiable criterion>
- [ ] T2: <title> — scope: <...> | acceptance: <verifiable criterion>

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
3. Fix loops are capped at 2 rounds per ticket/review; escalate after that.
4. Living-doc updates happen at **plan time** (target state), delegated to a
   subagent and verified by the orchestrator; the final comprehensive check
   verifies docs match what shipped, and `/ship` corrects residuals.
   `docs/` otherwise holds only living documents — no per-decision or
   per-task files.
5. Keep the working tree committable at every stage boundary.
6. Push to the remote after shipping (default, not opt-in).
