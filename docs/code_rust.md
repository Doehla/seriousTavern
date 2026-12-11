# Rust coding conventions (server/)

Living document: how Rust code is written in this repo. Updated in place as
conventions change. For the development process, see [workflow.md](workflow.md).

## Toolchain

- Rust edition 2024. `cargo fmt` is the formatter; clippy with
  `-D warnings` is the lint gate. Both run under `make check` — warnings are
  fixed, never silenced; no `#[allow]` without a comment explaining why.
- Minimal dependencies. Current footprint: axum, tokio, serde/serde_json,
  tower/tower-http. Config and CLI parsing are deliberately hand-rolled —
  don't add a crate for something a few lines of code does. New dependencies
  need their rationale recorded in [architecture.md](architecture.md).

## Structure

- `src/lib.rs` — `create_app(settings) -> Router` is the single app factory:
  side-effect free, so tests can build isolated instances. Everything hangs
  off it.
- `src/main.rs` — a thin binary shell: parse args, load settings, bind,
  serve. No business logic in `main`.
- One module per concern (`config.rs`, `cli.rs`, `health.rs`, ...); API
  route modules mount under `/api`.
- API payloads are serde structs (`#[derive(Serialize)]` / `Deserialize`);
  the shapes live in code, not in docs.

## Established patterns (follow these)

- Settings resolve in layers: defaults < `serious-tavern.env` beside the
  executable < `ST_` env vars < CLI flags (`Settings::resolve`/`load`).
  Parsing is a pure function taking an env closure — that is what makes it
  testable without touching process env.
- Edition 2024 gotcha: `std::env::set_var` is unsafe. Never mutate process
  env in tests; inject the closure instead (see `config.rs` tests).
- Invalid CLI input prints the error plus help to stderr and exits `2`.

## Tests

- Integration tests live in `server/tests/`, one file per area, and drive
  `create_app()` directly via tower's `oneshot` — no separate process, no
  network, no wall-clock dependence (tests must be deterministic).
- Pure logic gets unit tests beside the code; anything observable through
  the API gets an integration test.
