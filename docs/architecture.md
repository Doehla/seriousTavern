# Architecture

Status: scaffold-level notes. Update as the system grows; significant changes
get an ADR in `docs/adr/`.

## Overview

Serious Tavern is a single-service web application:

- **Backend:** Python 3.12+, FastAPI + Pydantic, src layout under
  `src/serious_tavern/`. Created via the `create_app()` factory in
  `main.py` so tests can build isolated instances.
- **Frontend:** TypeScript + Vite in `client/`. Builds to static files in
  `client/dist/`, which the backend mounts at `/` when present
  (single-server deployment; see ADR-0001).
- **API:** JSON endpoints under `/api` (currently `/api/health`). Routers
  live in `src/serious_tavern/api/` and are included by `create_app`.
- **Configuration:** pydantic-settings (`config.py`), env prefix `ST_`,
  optional local `.env`.
- **Database:** undecided (SQLite is the leading candidate). When added,
  prefer a thin persistence layer behind domain code rather than ORM-everywhere
  by default — record the choice as an ADR first.

## Request flow (current)

```text
browser ──> FastAPI
              ├── /api/*      JSON API (routers in serious_tavern.api)
              └── /*          static frontend (client/dist, if built)
```

## Intended growth

- `api/` grows one router module per feature area (e.g., `game.py`,
  `campaigns.py`).
- Domain/simulation logic lives in its own packages (e.g.,
  `serious_tavern.domain/`) and stays framework-agnostic so it can be tested
  and reused by the AI-agent harness without going through HTTP.
- The harness/tooling layer (game master tools, narrative support, stats and
  skills) is the product's center of gravity; keep extension points
  explicit and typed.

## Environments

- Dev: `make dev-server` (backend, :8000, reload) + `make dev-client`
  (vite, :5173, proxies nothing yet — API calls should use relative `/api`
  paths once the vite proxy is configured, or absolute localhost:8000 URLs).
- Prod-ish: `make build` then run the backend; it serves `client/dist`.

## Testing strategy

- Backend: pytest + `fastapi.testclient.TestClient`; endpoint tests build the
  app via `create_app()`.
- Frontend: vitest on pure logic; DOM-level tests deferred until a UI
  framework decision is made.
- CI (`.github/workflows/ci.yml`) runs the same gates locally and in
  pull requests: lint, format-check, typecheck, tests, frontend build.