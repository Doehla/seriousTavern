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

Everyday tasks go through the Makefile (`make help` lists them); its cargo
targets cover the whole workspace (backend + MCP crates):

| Task           | Command           | Notes                                                               |
| -------------- | ----------------- | ------------------------------------------------------------------- |
| Install deps   | `make install`    | `cargo fetch` + `npm install` (once after clone)                    |
| Quality gates  | `make check`      | lint + format-check + typecheck + tests                             |
| Lint           | `make lint`       | clippy (workspace), eslint (frontend)                               |
| Format         | `make format`     | `cargo fmt` (workspace), `prettier --write`                         |
| Type-check     | `make typecheck`  | cargo check (workspace), tsc                                        |
| Tests          | `make test`       | cargo test (workspace), vitest                                      |
| Dev backend    | `make dev-server` | `cargo run -p serious-tavern` on :8000 (ST_SERVER_PORT overrides)   |
| Dev frontend   | `make dev-client` | vite dev server on :5173                                            |
| Build frontend | `make build`      | outputs `client/dist`, served by backend                            |

Direct tool invocations (equivalents):

- Backend (from repo root): `cargo fmt`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo run -p serious-tavern`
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
discover → plan (concepts/deliverables + ticket checklist; living-doc updates
delegated and verified) → per-ticket pipeline (design → coder → validate →
review → QA) → full gate once at integration → comprehensive spec check →
review → ship (commit + push), on whatever branch is currently checked out.
Quality gates are **flow-owned**: `scripts/gate.sh`
runs `make check` and records the verdict in `docs/tasks/gate.log`; agents
consume that recorded result rather than deciding whether to run checks.
Work enters the flow through the `develop` agent (a primary mode that
orchestrates discovery → plan → tickets); the `/gate`, `/review`, and
`/ship` commands drive the later stages, and each can also be run manually
for a single role.

## Repository layout

```text
Cargo.toml            workspace manifest (members: server + shared + mcp/*); single root Cargo.lock
Cargo.lock            single workspace lockfile (replaces server/Cargo.lock)
server/               Rust backend crate (axum; create_app factory in src/lib.rs)
server/tests/         backend integration tests (cargo test)
shared/               shared library crate (serious-tavern-shared): §1.2 id grammar, schema DDL
mcp/common/           shared MCP library crate (query impls, tool catalogs, McpError)
mcp/<domain>/         one standalone stdio MCP server crate per game domain
client/               Vite + TypeScript frontend (built to client/dist)
docs/                 living docs: architecture, workflow, code_rust, code_typescript
docs/tasks/           ephemeral working task docs (gitignored; deleted on ship)
scripts/gate.sh       flow-owned quality gate (runs make check)
.opencode/            project agents and slash commands for the flow
.githooks/            git hooks; enable with `make hooks`
```

Build output moves to the repo-root `target/` (was `server/target/`).

## Code style

Detailed conventions live in the living docs — follow them:

- Rust (backend): `docs/code_rust.md` — cargo fmt + clippy `-D warnings`,
  minimal dependencies, `create_app()` factory in `server/src/lib.rs`,
  hand-rolled config/CLI, deterministic tests.
- TypeScript (frontend): `docs/code_typescript.md` — strict TS, no `any`,
  prettier + eslint, pure logic kept DOM-free so vitest needs no DOM.

## Testing

- Backend: integration tests in `server/tests/`, run with
  `cargo test --workspace`. Endpoint tests drive `create_app()` directly
  via tower's `oneshot` — no separate process needed. The MCP query
  tests live in `mcp/common/tests/` with self-contained seeding (a
  shared support module seeding through the single-source shared schema;
  `mcp/` never depends on the server crate). Each `mcp/<domain>` crate
  carries a stdio e2e test that spawns the real binary via
  `CARGO_BIN_EXE`.
- Frontend: `client/src/**/*.test.ts`, run with `npm test` (vitest).
- Tests must be deterministic — no network, no wall-clock dependence.
  (The repo's gated live-LLM suite was removed with the MCP separation,
  task 0014; the story-driven live-LLM tier is re-planned under task
  0013.)

## Living docs

- `docs/` holds only living documents — current state and decisions, the
  dev flow, coding conventions, and the game-system design and its gap
  audits. They are updated in place — never per-decision or per-task
  files. The `docs/` directory is itself the index; this list
  deliberately does not enumerate individual files.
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
  The MCP servers are standalone processes external clients launch
  (`mcp-<domain> --store <path>`); they share only the read-only
  store-file contract (the harness stays the single writer), so they
  are not a second runtime service either.
- Never commit secrets; local config belongs in `.env` (gitignored).
- Follow `docs/workflow.md`: working task docs live in `docs/tasks/`
  (gitignored), and gate results from `scripts/gate.sh` are authoritative.
  Run `make check` before
  committing; the pre-commit hook (enable via `make hooks`) runs lint +
  format-check + type-check on every commit.
