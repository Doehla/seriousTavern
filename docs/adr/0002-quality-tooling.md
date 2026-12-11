# 2. Quality tooling suite

- Status: Accepted (CI portion superseded by ADR-0003)
- Date: 2026-12-11

## Context

The project prioritizes robust tooling before product work, and AI agents
will make most changes. Agents need fast, unambiguous feedback loops and
conventions that are cheap to verify.

## Decision

Adopt a full quality suite, enforced identically locally (`make check`), in
git hooks (`.githooks/`, enabled via `make hooks`), and in CI
(`.github/workflows/ci.yml`):

- **Python:** ruff (lint + format, line length 100), mypy strict, pytest.
- **TypeScript:** eslint 9 (flat config) + typescript-eslint, prettier,
  tsc strict (`--noEmit`), vitest.
- **Tasks:** a single Makefile is the entry point (`make help`).
- **Docs:** AGENTS.md for agent instructions; `docs/` for architecture,
  domain glossary, and ADRs.
- Git hooks are plain scripts in `.githooks/` (via `core.hooksPath`), not a
  hook-framework dependency — fewer moving parts.

## Consequences

- Every gate is reproducible from a clean clone with `make install`.
- CI mirrors local commands exactly, minimizing "works on my machine" gaps.
- Adding a new gate means updating the Makefile, CI, and AGENTS.md together.