# 3. AI development flow: flow-owned gates, task files, scoped agents

- Status: Accepted
- Date: 2026-12-11
- Supersedes: the CI portion of ADR-0002 (GitHub Actions removed)

## Context

AI agents will make most changes in this repo. We want a structured
development flow in which automated quality checks are invoked **by the flow
itself** — deterministically, at fixed points — rather than at an individual
agent's discretion, with results fed back into agents as facts. GitHub
Actions is not available on the user's plan, so enforcement must be local.
Work happens on whatever branch is currently checked out (no branch
switching in the flow).

## Decision

- **Flow-owned gates:** `scripts/gate.sh` runs `make check` and appends a
  timestamped `GATE PASS|FAIL` line to `docs/tasks/gate.log` (gitignored).
  The recorded log line is the authoritative status; agents consume it, they
  do not decide whether to run the gate.
- **Task files as state:** `docs/tasks/NNNN-slug.md` carries status, scope,
  acceptance criteria, gate log, and review verdicts. They are the handoff
  artifact between agents and sessions. See docs/workflow.md for the template
  and stage rules.
- **Scoped agents:** `.opencode/agents/reviewer.md` is a read-only reviewer
  (edit and shell denied by permission). Other roles use the harness's
  built-in subagents.
- **Stage commands:** `.opencode/commands/` provides `/task`, `/gate`,
  `/review`, and `/ship`, encoding each stage so the flow is repeatable.
  Commands are also runnable manually by a human for a single role.
- **Fix loop cap:** at most 2 review-fix rounds per task, then escalate to
  the human.
- **CI removed:** `.github/workflows/ci.yml` is deleted. Local gates
  (`make check`, pre-commit hook) are the enforcement; the flow invokes them.

## Consequences

- Gate results are reproducible facts recorded on disk, not agent claims.
- The flow works offline and on any branch; no second runtime service.
- `docs/tasks/` accumulates a durable record of decisions and verification.
- Adding a gate still means updating the Makefile and AGENTS.md together.