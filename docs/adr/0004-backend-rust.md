# 4. Backend stack: Rust

- Status: Accepted
- Date: 2026-12-11
- Supersedes: the backend choice in ADR-0001 (FastAPI/uv/Python)

## Context

The product must ship as a bundled executable users can run without
installing a runtime. Python packaging (PyInstaller/Nuitka) can produce
binaries, but with real friction: per-OS builds, ~50–100MB outputs, fiddly
FastAPI/uvicorn freezing, and static assets extracted to temp dirs at
runtime. The backend is currently scaffolding (app factory, config, health
endpoint), so switching now is the cheapest it will ever be.

## Decision

- Rewrite the backend in **Rust**: axum + tokio; hand-rolled env config
  (prefix `ST_`); serde for JSON.
- The frontend is unchanged (Vite/TS) and served from `client/dist` when
  present. Embedding the built frontend into the release binary (rust-embed)
  is deferred to the distribution task — that is where the single-file
  executable story lands.
- Quality gates swap on the backend side only: `cargo fmt`,
  `cargo clippy -- -D warnings`, and `cargo test` replace ruff/mypy/pytest.
  The `make check` contract, the flow-owned gate (ADR-0003), and the
  frontend gates are unchanged.

## Consequences

- End state is a small static executable with no user-facing runtime.
- The Python toolchain (uv, pyproject.toml, src/ layout) leaves the repo.
- Accepted parity gaps for now: no `.env` file loading; frontend embedding
  deferred. Both are tracked, not forgotten.
  (Update 2026-12-11, task 0002: the config-file gap is closed — settings
  now load from `serious-tavern.env` beside the executable, overridable by
  `ST_` env vars and CLI flags.)
