# Architecture

Status: scaffold-level notes. Update as the system grows; significant changes
get an ADR in `docs/adr/`.

## Overview

Serious Tavern is a single-service web application:

- **Backend:** Rust (axum + tokio), crate under `server/`. Created via the
  `create_app()` factory in `src/lib.rs` so tests can build isolated
  instances.
- **Frontend:** TypeScript + Vite in `client/`. Builds to static files in
  `client/dist/`, which the backend mounts at `/` when present
  (single-server deployment; see ADR-0001).
- **API:** JSON endpoints under `/api` (currently `/api/health`). Route
  modules live in `server/src/` (e.g. `health.rs`) and are wired into
  `create_app`.
- **Configuration:** hand-rolled settings in `server/src/config.rs`,
  resolving lowest → highest: defaults < `serious-tavern.env` beside the
  executable < `ST_`-prefixed env vars (`ST_APP_NAME`, `ST_DEBUG`,
  `ST_SERVER_HOST`, `ST_SERVER_PORT`) < CLI flags (`--host`, `--port`,
  `--app-name`, `--debug`).
- **Database:** undecided (SQLite is the leading candidate). When added,
  prefer a thin persistence layer behind domain code rather than ORM-everywhere
  by default — record the choice as an ADR first.

## Request flow (current)

```text
browser ──> axum backend (server/)
              ├── /api/*      JSON API (route modules in server/src)
              └── /*          static frontend (client/dist, if built)
```

## Intended growth

- The backend grows one route module per feature area (e.g., `game.rs`,
  `campaigns.rs`).
- Domain/simulation logic lives in its own modules (e.g.,
  `server/src/domain/`) and stays decoupled from axum so it can be tested
  and reused by the AI-agent harness without going through HTTP.
- The harness/tooling layer (game master tools, narrative support, stats and
  skills) is the product's center of gravity; keep extension points
  explicit and typed.

## Environments

- Dev: `make dev-server` (backend, :8000 — restart to pick up changes;
  `ST_SERVER_PORT` overrides the port) + `make dev-client`
  (vite, :5173, proxies nothing yet — API calls should use relative `/api`
  paths once the vite proxy is configured, or absolute localhost:8000 URLs).
- Prod-ish: `make build` then run the backend; it serves `client/dist`.

## Testing strategy

- Backend: `cargo test`; integration tests in `server/tests/` drive the app
  via `create_app()` with tower's `oneshot` — no separate process needed.
- Frontend: vitest on pure logic; DOM-level tests deferred until a UI
  framework decision is made.
- No hosted CI: `make check` and the flow-owned `scripts/gate.sh` run the
  same gates locally (lint, format-check, typecheck, tests, frontend build).
