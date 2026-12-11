# 0001: Switch backend from Python/FastAPI to Rust

- Status: done
- Branch: first-harness-attempt
- Started: 2026-12-11

## Scope

Rewrite the backend scaffold in Rust (axum + tokio) so the product can ship
as a bundled executable with no user-installed runtime. Replace the Python
toolchain (uv/ruff/mypy/pytest) in the Makefile, hooks, and docs with cargo
equivalents.

In: server crate (config, /api/health, static frontend serving from
client/dist when present), health endpoint test, Makefile/hook/doc updates,
ADR-0004, removal of src/, tests/, pyproject.toml, uv.lock.

Out (explicitly): frontend changes; embedding client/dist into the binary
(follow-up distribution task — will use rust-embed); .env file loading
(parity gap, revisit if needed); release/packaging pipeline.

## Acceptance criteria

- [x] Rust backend serves GET /api/health returning {status: "ok", version}
- [x] Static frontend served from client/dist when the directory exists
- [x] `make check` green with cargo fmt/clippy/test replacing ruff/mypy/pytest
- [x] Health endpoint covered by a cargo test
- [x] Python removed from repo; no Python references in Makefile/hooks/docs
- [x] ADR-0004 recorded and indexed; ADR-0001 annotated as backend-superseded
- [x] scripts/gate.sh records GATE PASS

## Notes

- Bind address is configurable via `ST_SERVER_HOST` / `ST_SERVER_PORT`
  (default 127.0.0.1:8000). Port 8000 on the dev machine is held by an
  external process, so a fixed bind made local runs brittle; the override
  also helps testing.
- Smoke test verified on an alternate port: /api/health returns
  {"status":"ok","version":"0.1.0"}, client/dist index.html served at /,
  404 for unknown paths.

## Gate log

GATE PASS 2026-12-11 10:50:47 -0800 (exit 0) — scripts/gate.sh runs
`make check`: cargo fmt/clippy/check/test + eslint/prettier/tsc/vitest.

## Review