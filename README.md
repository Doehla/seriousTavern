# Serious Tavern

A text/turn-based RPG engine harness with simulation elements — inspired by
SillyTavern, built around a better harness for AI agents and tooling that
supports narrative play (stats, skills, and other tangible elements).

> **Status:** early scaffold. The product itself is intentionally thin right
> now; the development tooling and harness foundations are the priority.

## Stack

- **Backend:** Python (3.12+), FastAPI, Pydantic — src layout, managed with [uv](https://docs.astral.sh/uv/)
- **Frontend:** TypeScript + Vite (vanilla TS for now), built to static files and served by the backend
- **Database:** undecided — SQLite is the leading candidate (see `docs/adr/`)

## Quickstart

Prerequisites: [uv](https://docs.astral.sh/uv/) and Node 22+.

```sh
make install     # uv sync + npm install
make hooks       # enable git hooks (optional but recommended)
make dev-server  # backend with reload on http://localhost:8000
make dev-client  # frontend dev server on http://localhost:5173
```

## Everyday tasks

| Task                  | Command          |
| --------------------- | ---------------- |
| All quality gates     | `make check`     |
| Lint                  | `make lint`      |
| Format                | `make format`    |
| Type-check            | `make typecheck` |
| Tests                 | `make test`      |
| Build frontend        | `make build`     |

Run `make help` for the full list.

## Repository layout

```text
serious-tavern/
├── src/serious_tavern/   # FastAPI backend (src layout)
├── tests/                # pytest suite
├── client/               # Vite + TypeScript frontend
├── docs/                 # architecture, domain glossary, ADRs
├── .githooks/            # local git hooks (enable with `make hooks`)
├── .github/workflows/    # CI (lint, format, typecheck, tests, build)
├── Makefile              # task runner (`make help`)
└── pyproject.toml        # Python project + tool configuration (uv)
```

## Where to look next

- [`AGENTS.md`](AGENTS.md) — instructions for AI coding agents working here
- [`docs/architecture.md`](docs/architecture.md) — system design notes
- [`docs/domain.md`](docs/domain.md) — game/domain glossary
- [`docs/adr/`](docs/adr/) — architecture decision records