# Rust coding conventions

Living document: how Rust code is written in this repo. Updated in place as
conventions change. For the development process, see [workflow.md](workflow.md).

## Toolchain

- Rust edition 2024. `cargo fmt` is the formatter; clippy with
  `-D warnings` is the lint gate. Both run under `make check` — warnings are
  fixed, never silenced; no `#[allow]` without a comment explaining why.
- Minimal dependencies. Current runtime footprint: axum, tokio,
  serde/serde_json, tower-http, doltlite, sha2, toml, reqwest — each with
  its recorded rationale in [architecture.md](architecture.md). Config and CLI parsing
  are deliberately hand-rolled —
  don't add a crate for something a few lines of code does. New dependencies
  need their rationale recorded in [architecture.md](architecture.md);
  the pre-approved candidates below are exempt from debate but still get a
  one-line note when first adopted.

## Workspace & MCP crates

- The repo is a Cargo workspace: root `Cargo.toml` + a single root
  `Cargo.lock` (no per-crate lockfiles). Members: `server/` (the backend,
  package `serious-tavern`) plus `mcp/common` and one `mcp/<domain>/`
  crate per game domain. Cargo commands run from the repo root
  (`--workspace` for the gates, `cargo run -p serious-tavern` for the dev
  server); build output lives in the repo-root `target/`.
- Exact-pin policy: `doltlite` stays exact-pinned (`=0.51.19`) — the pin
  and its v12 format-guard rationale travel to `[workspace.dependencies]`;
  `rmcp` (the MCP protocol crate) is exact-pinned the same way. Both are
  deliberate protocol/format-coupling pins, not preference; rationale is
  recorded in [architecture.md](architecture.md).
- `mcp/common` owns the shared MCP core: query impls, the `fetch_tools()`
  catalogs, `McpError`, and a hardcoded READ_ONLY store open
  (`OpenFlags::READ_ONLY`; no DDL convergence on the RO path). MCP crates
  never open the store read-write and never run DDL — the harness is the
  single writer; mutations route through the §9 pipeline.
- Library-first seams: the MCP host (spawn manager, aggregated tool
  listing, call dispatch) is handed in as an argument, never constructed
  inside a crate — the same rule as the `llm::Transport` seam (see
  Established patterns).
- MCP server crates are standalone `[[bin]]`s speaking stdio, launched by
  the harness as child processes with the campaign store path as
  argument; they die with the harness (hosted extensions of the single
  backend, not a second runtime service).

## Functional style

- Prefer functional best practices: immutable data by default, pure
  functions, expression-oriented code, iterators over manual indexing
  loops. Mutation lives at the edges (I/O, process env); keep core logic
  pure so it is trivially testable.
- Pre-approved crate candidates — adopt when they genuinely help, not by
  default: `imbl` (persistent data structures for shared/history state),
  `itertools` (iterator combinators), `thiserror` (derive-based error
  types), `strum` (enum ↔ string), `tap` (tap points in pipelines),
  `frunk` (higher-kinded types / lenses — heavy; only when the HKT need is
  real).
- Model states as enums with exhaustive `match`; avoid boolean-flag
  parameter piles and stringly-typed variants.

## Modules

- Organize by concept, not by technical layer: one tightly scoped module
  per concept, with a narrow public API (`config`, `cli`, `health`, ...).
- Compose concept modules into **logic pipelines**: small, explicit steps
  that act on what they need. Pipelines import concept modules; concept
  modules do not import each other casually. Multi-step flows follow the
  shared `flow` convention (docs/game_system.md §9): named stages over a
  typed context returning `(context, Vec<Effect>)`, one small runner, one
  shared recovery path — no hidden control flow, no framework.
- `src/lib.rs` — `create_app(settings) -> Router` is the single app factory:
  side-effect free, so tests can build isolated instances. Everything hangs
  off it. `src/main.rs` stays a thin binary shell: parse args, load
  settings, bind, serve. No business logic in `main`.
- API route modules mount under `/api`; API payloads are serde structs
  (`#[derive(Serialize)]` / `Deserialize`) — the shapes live in code, not
  in docs.

## Module layout

- Default is one file per module (`foo.rs`). Convert to a directory module
  (`foo/mod.rs` + `foo/*.rs`) when a file exceeds ~400 lines or holds two
  or more distinct concerns. An inline `#[cfg(test)] mod tests` counts
  toward the limit; extract large test modules into a sibling `tests.rs`
  file within the directory.
- `mod.rs` holds only the module's shared surface: submodule declarations,
  small shared items, and re-exports that preserve the public API. No
  business logic in `mod.rs`.
- Re-exports keep the crate's public surface stable: internal restructuring
  must not change what `use serious_tavern::<module>::<item>` resolves to —
  callers, including `server/tests/`, stay untouched.
- One concern per file. Split by struct: each significant struct and its
  impl blocks live in their own file together with supporting code
  (constructors, validation, row conversions); free functions live with the
  struct or concern they serve.
- File names: lowercase snake_case, named after the primary item they
  contain. No catch-all `utils.rs` / `helpers.rs` / `misc.rs`.

## Established patterns (follow these)

- Settings resolve in layers: defaults < `serious-tavern.env` beside the
  executable < `ST_` env vars < CLI flags (`Settings::resolve`/`load`).
  Parsing is a pure function taking an env closure — that is what makes it
  testable without touching process env.
- Edition 2024 gotcha: `std::env::set_var` is unsafe. Never mutate process
  env in tests; inject the closure instead (see `config.rs` tests).
- Async seams without `async-trait`: a trait method that must return a
  future hands back a manual `BoxFuture<'_, Result<T, E>>`; impls wrap
  their body in `Box::pin(async move { … })`. Concrete wrapper methods
  are plain `async fn`. Precedent: the `llm::Transport` seam (fake +
  reqwest impls); injectable env closures apply the same testability
  rule as above.
- Invalid CLI input prints the error plus help to stderr and exits `2`.

## Tests, examples, benchmarks

Use the standard Cargo layout, each slot for its purpose:

- **Unit tests** — colocated beside the code (`#[cfg(test)] mod tests`);
  cover pure logic and module internals.
- **Integration tests** — `server/tests/`, one file per area, driving
  `create_app()` directly via tower's `oneshot` — no separate process, no
  network, no wall-clock dependence (tests must be deterministic). Anything
  observable through the API gets an integration test. The MCP query tests
  stay in `server/tests/` repointed at the `mcp/common` crate
  (dev-dependency); fixtures keep seeding through the server crate's DALs.
- **MCP stdio e2e tests** — each `mcp/<domain>` crate spawns its real
  binary (`CARGO_BIN_EXE_<name>`), runs `initialize`, lists tools, and
  completes at least one round-trip query; deterministic like the rest.
- **Gated live-LLM integration tests** — the MCP × LLM suite in
  `server/tests/` may touch the network only when explicitly enabled via
  `ST_LLM_TEST_BASE_URL` (optional `ST_LLM_TEST_MODEL`): it probes the
  endpoint at runtime and warns + skips when unavailable (the warnings
  are visible under `-- --nocapture`; libtest captures the stderr of
  passing tests otherwise), so the default deterministic, zero-network
  contract above is unchanged. Assertions are structural (tool selection,
  args, store-truth results, termination), never prose. Verification
  recipe: serve a function-calling instruct model (≥7B class) at an
  OpenAI-compatible `/v1` endpoint (llama.cpp `llama-server`, vLLM),
  then `ST_LLM_TEST_BASE_URL=<endpoint>/v1 cargo test -p serious-tavern
  --test mcp_llm_tool_loop -- --nocapture --test-threads=1` — the
  serialization spares endpoint contention, and a cold model load can
  outlast the per-request timeout, so warm the endpoint with one tiny
  chat request first. Worst-case runtime is bounded (turn budget ×
  `LIVE_CHAT_TIMEOUT_SECS` per test). Record the endpoint + model used
  with any verification run.
- **Story-driven playthrough tests** — the story tier in `server/tests/`
  runs scripted player turns through the full wired turn (recall → assembly
  → GM narration with MCP tools → summary/scene-tracker pipeline → chronicle
  → turn-end compaction) against a committed minimal content pack under
  `server/tests/fixtures/` loaded by the existing game-pack loader with zero
  loader changes. Every story ships in two modes: a scripted pin (canned
  model turns, zero network, part of the default gate) and a live mirror
  (gated on `ST_LLM_TEST_BASE_URL` under the same probe contract as above).
  Hard assertions run on artifacts — tool-consultation traces, store/
  chronicle invariants, named loop terminations — never on prose; narration
  gets at most soft token checks. Story prompts present the situation
  WITHOUT naming the tool being exercised: tool selection driven by narrative
  pressure is the behavior under test (the single-call execution contract is
  already pinned by the gated live-LLM suite). A scenario registry declares
  implemented and placeholder story categories; placeholders must surface
  visibly, never silently.
- **Examples** — `server/examples/`, runnable via `cargo run -p
  serious-tavern --example <name>`: demonstrate how to use the modules
  from the outside. Keep them compiling (`cargo check -p serious-tavern
  --examples`) whenever they exist.
- **Benchmarks** — `server/benches/` (criterion) for performance questions
  on hot paths; add one only when there is a measured perf concern to
  answer, not pre-emptively.
