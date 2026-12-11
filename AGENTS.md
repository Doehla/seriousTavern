# AGENTS.md

Guidance for AI coding agents (and humans) working in this repository.

## Project

Serious Tavern is a text/turn-based RPG engine harness with simulation
elements, inspired by SillyTavern. The product is a web app: a Python/FastAPI
backend serving a TypeScript frontend and (eventually) a local database.

The project is in the **harness/tooling phase**: robust development
infrastructure comes before product features. Prefer small, verifiable
changes that keep every quality gate green.

## Commands

Everyday tasks go through the Makefile (`make help` lists them):

| Task             | Command          | Notes                                        |
| ---------------- | ---------------- | -------------------------------------------- |
| Install deps     | `make install`   | `uv sync` + `npm install` (once after clone) |
| Quality gates    | `make check`     | lint + format-check + typecheck + tests      |
| Lint             | `make lint`      | ruff (backend), eslint (frontend)            |
| Format           | `make format`    | `ruff format`, `prettier --write`            |
| Type-check       | `make typecheck` | mypy strict, tsc                             |
| Tests            | `make test`      | pytest, vitest                               |
| Dev backend      | `make dev-server`| uvicorn with reload on :8000                 |
| Dev frontend     | `make dev-client`| vite dev server on :5173                     |
| Build frontend   | `make build`     | outputs `client/dist`, served by backend     |

Direct tool invocations (equivalents):

- Backend: `uv run ruff check .`, `uv run ruff format .`, `uv run mypy`,
  `uv run pytest`, `uv run uvicorn serious_tavern.main:app --reload`
- Frontend (from `client/`): `npm run lint`, `npm run format`,
  `npm run typecheck`, `npm test`, `npm run dev`, `npm run build`

## Quality gates (definition of done)

Before declaring any change complete:

1. `make check` passes (or the per-side commands for the area you touched).
2. New behavior has tests: pytest under `tests/` (backend), co-located
   `*.test.ts` under `client/src/` (frontend).
3. Significant architectural choices get an ADR in `docs/adr/`.

## Development flow

Changes go through the structured flow in `docs/workflow.md` (ADR-0003):
task file → plan → implement → gate → review → ship, on whatever branch is
currently checked out. Quality gates are **flow-owned**: `scripts/gate.sh`
runs `make check` and records the verdict in `docs/tasks/gate.log`; agents
consume that recorded result rather than deciding whether to run checks.
Slash commands `/task`, `/gate`, `/review`, and `/ship` drive the stages,
and each can also be run manually for a single role.

## Repository layout

```text
src/serious_tavern/   FastAPI backend (src layout; app factory in main.py)
tests/                pytest suite (mirrors backend modules)
client/               Vite + TypeScript frontend (built to client/dist)
docs/                 architecture.md, domain.md, workflow.md, adr/
docs/tasks/           task files (flow state); gate.log is gitignored
scripts/gate.sh       flow-owned quality gate (runs make check)
.opencode/            project agents and slash commands for the flow
.githooks/            git hooks; enable with `make hooks`
```

## Code style

### Python (backend)

- ruff: line length 100; lint rules `E,W,F,I,UP,B,SIM,C4,PTH,RUF`.
- mypy **strict** over `src/` and `tests/`; avoid `# type: ignore` unless
  justified in a comment.
- Pydantic v2 models for all API input/output; settings via pydantic-settings
  in `config.py` (env prefix `ST_`, optional `.env`).
- API routers live in `src/serious_tavern/api/` and mount under `/api`.
- The app is created by the `create_app()` factory in `main.py`; keep it
  side-effect free so tests can build isolated instances.

### TypeScript (frontend)

- `client/` is Vite + vanilla TypeScript. No UI framework yet (open decision —
  see `docs/adr/README.md`).
- TS strict mode; avoid `any`. Prettier (singleQuote) formats, eslint (flat
  config) lints.
- Keep pure logic in modules separate from DOM code so vitest can run without
  a DOM environment.

## Testing

- Backend: `tests/test_*.py`, run with `uv run pytest`. Use
  `fastapi.testclient.TestClient(create_app())` for endpoint tests.
- Frontend: `client/src/**/*.test.ts`, run with `npm test` (vitest).
- Tests must be deterministic — no network, no wall-clock dependence.

## Decision records (ADRs)

- Read `docs/adr/` before making significant technical choices.
- To record a decision: add `docs/adr/NNNN-title.md` following an existing
  ADR's shape, index it in `docs/adr/README.md`, status `Accepted`.
- `docs/adr/README.md` also tracks **open decisions** (e.g., database choice).

## Ground rules for agents

- Keep changes scoped; don't refactor unrelated code in the same change.
- Don't add heavy dependencies without an ADR explaining why.
- The backend stays the single server: the frontend is served as static
  files (see ADR-0001); don't introduce a second runtime service casually.
- Never commit secrets; local config belongs in `.env` (gitignored).
- Follow `docs/workflow.md`: task files live in `docs/tasks/`, and gate
  results from `scripts/gate.sh` are authoritative. Run `make check` before
  committing; the pre-commit hook (enable via `make hooks`) runs lint +
  type-check on every commit.