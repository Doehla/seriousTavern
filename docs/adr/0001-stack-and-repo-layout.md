# 1. Stack and repo layout

- Status: Accepted (backend choice superseded by [0004](0004-backend-rust.md);
  frontend and single-server layout decisions still stand)
- Date: 2026-12-11

## Context

Serious Tavern needs a web frontend, a server backend, and eventually a local
database. The team wants a robust harness/tooling foundation before product
work, and wants AI agents to be productive in the repo from day one.

## Decision

- **Backend:** Python with FastAPI + Pydantic, managed by uv, src layout
  (`src/serious_tavern/`), single app factory (`create_app`).
- **Frontend:** TypeScript + Vite in `client/`, vanilla TS for now (framework
  choice deferred — see open decisions in `docs/adr/README.md`).
- **Layout:** a single backend serves the API and the built static frontend
  from one process (no separate frontend server in production).
- **Python version floor:** 3.12.

## Consequences

- One deployable unit and one set of quality gates; simple CI.
- Frontend development uses the vite dev server; production serves the built
  files mounted by FastAPI.
- Pydantic models become the contract between API, domain logic, and (later)
  persistence.
- Deferring the DB choice keeps the scaffold honest; it must be resolved
  before persistence work begins.