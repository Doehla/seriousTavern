# AGENTS.md

Guidance for AI coding agents (and humans) working in this repository.

## Project

Serious Tavern is a text/turn-based RPG engine harness with simulation
elements, inspired by SillyTavern. The product is a web app: a Rust (axum)
backend serving a TypeScript frontend and (eventually) a local database.

The project is in the **harness/tooling phase**: robust development
infrastructure comes before product features. Prefer small, verifiable
changes that keep every quality gate green.

## Commands

Everyday tasks go through the Makefile (`make help` lists them):

| Task           | Command           | Notes                                            |
| -------------- | ----------------- | ------------------------------------------------ |
| Install deps   | `make install`    | `cargo fetch` + `npm install` (once after clone) |
| Quality gates  | `make check`      | lint + format-check + typecheck + tests          |
| Lint           | `make lint`       | clippy (backend), eslint (frontend)              |
| Format         | `make format`     | `cargo fmt`, `prettier --write`                  |
| Type-check     | `make typecheck`  | cargo check, tsc                                 |
| Tests          | `make test`       | cargo test, vitest                               |
| Dev backend    | `make dev-server` | cargo run on :8000 (ST_SERVER_PORT overrides)    |
| Dev frontend   | `make dev-client` | vite dev server on :5173                         |
| Build frontend | `make build`      | outputs `client/dist`, served by backend         |

Direct tool invocations (equivalents):

- Backend (from repo root): `cargo fmt --manifest-path server/Cargo.toml`,
  `cargo clippy --manifest-path server/Cargo.toml --all-targets -- -D warnings`,
  `cargo test --manifest-path server/Cargo.toml`,
  `cargo run --manifest-path server/Cargo.toml`
- Frontend (from `client/`): `npm run lint`, `npm run format`,
  `npm run typecheck`, `npm test`, `npm run dev`, `npm run build`

## Quality gates (definition of done)

Before declaring any change complete:

1. `make check` passes (or the per-side commands for the area you touched).
2. New behavior has tests: cargo tests in `server/` (backend), co-located
   `*.test.ts` under `client/src/` (frontend).
3. Significant architectural choices are recorded in the Decisions log in
   `docs/architecture.md`.

## Development flow

Changes go through the structured flow in `docs/workflow.md`:
task file → plan → implement → gate → review → ship, on whatever branch is
currently checked out. Quality gates are **flow-owned**: `scripts/gate.sh`
runs `make check` and records the verdict in `docs/tasks/gate.log`; agents
consume that recorded result rather than deciding whether to run checks.
Slash commands `/task`, `/gate`, `/review`, and `/ship` drive the stages,
and each can also be run manually for a single role.

## Repository layout

```text
server/               Rust backend crate (axum; create_app factory in src/lib.rs)
server/tests/         integration tests (cargo test)
client/               Vite + TypeScript frontend (built to client/dist)
docs/                 living docs: architecture.md (state + decisions), workflow.md
docs/tasks/           ephemeral working task docs (gitignored; deleted on ship)
scripts/gate.sh       flow-owned quality gate (runs make check)
.opencode/            project agents and slash commands for the flow
.githooks/            git hooks; enable with `make hooks`
```

## Code style

### Rust (backend)

- Formatting via `cargo fmt`; clippy with `-D warnings` is the lint gate
  (`make lint`).
- Rust's type system is the type-checker; `cargo check --all-targets` must
  pass with no warnings.
- serde for API payload (de)serialization; settings layer in
  `server/src/config.rs`: defaults < `serious-tavern.env` beside the
  executable < `ST_`-prefixed env vars < CLI flags (hand-rolled, no crates).
- API route modules live in `server/src/` and mount under `/api`.
- The app is created by the `create_app()` factory in `server/src/lib.rs`;
  keep it side-effect free so tests can build isolated instances.

### TypeScript (frontend)

- `client/` is Vite + vanilla TypeScript. No UI framework yet (open decision —
  see `docs/architecture.md`).
- TS strict mode; avoid `any`. Prettier (singleQuote) formats, eslint (flat
  config) lints.
- Keep pure logic in modules separate from DOM code so vitest can run without
  a DOM environment.

## Testing

- Backend: integration tests in `server/tests/`, run with
  `cargo test --manifest-path server/Cargo.toml`. Endpoint tests drive
  `create_app()` directly via tower's `oneshot` — no separate process needed.
- Frontend: `client/src/**/*.test.ts`, run with `npm test` (vitest).
- Tests must be deterministic — no network, no wall-clock dependence.

## Living docs

- `docs/` holds only living documents: `architecture.md` (current state,
  Decisions log, Open questions) and `workflow.md` (the dev flow). They are
  updated in place — never per-decision or per-task files.
- Read `docs/architecture.md` before making significant technical choices;
  record decisions in its Decisions log (rewrite superseded entries in
  place). Undecided topics are tracked under Open questions.
- Working task docs in `docs/tasks/` are gitignored flow state; `/ship`
  promotes anything lasting into the living docs, then deletes them.

## Ground rules for agents

- Keep changes scoped; don't refactor unrelated code in the same change.
- Don't add heavy dependencies without recording why in
  `docs/architecture.md`.
- The backend stays the single server: the frontend is served as static
  files (see docs/architecture.md); don't introduce a second runtime service casually.
- Never commit secrets; local config belongs in `.env` (gitignored).
- Follow `docs/workflow.md`: working task docs live in `docs/tasks/`
  (gitignored), and gate results from `scripts/gate.sh` are authoritative.
  Run `make check` before
  committing; the pre-commit hook (enable via `make hooks`) runs lint +
  type-check on every commit.
