# 0002: Config file beside the executable + CLI overrides

- Status: done
- Branch: first-harness-attempt
- Started: 2026-12-11

## Scope

Config precedence (lowest → highest): built-in defaults < config file beside
the executable < environment variables < command-line flags.

- Config file: `serious-tavern.env` in the directory of the running
  executable (`std::env::current_exe`). dotenv-style `KEY=VALUE` lines
  carrying the same `ST_`-prefixed keys as environment variables; `#`
  comments and blank lines ignored; unknown keys ignored.
- CLI flags: `--app-name <v>`, `--debug`, `--host <v>`, `--port <v>`,
  `-h/--help`.
- Log which config file path was considered (found/not found) at startup.

Also in this change: root `WORKFLOW.md` (mermaid diagram of the AI dev
flow) and README.md fluff removal.

Out: config file in cwd; TOML/JSON formats; env var loading from `.env` in
cwd; subcommand structure.

## Acceptance criteria

- [x] Config file beside the executable is loaded; env overrides it; CLI
      flags override both (unit-tested merge logic)
- [x] `--help` works; invalid flag/port fails loudly
- [x] cargo tests green (incl. existing health/config tests)
- [x] WORKFLOW.md exists at repo root with a mermaid diagram of the flow
- [x] README.md trimmed (no fluff)
- [x] scripts/gate.sh records GATE PASS

## Gate log

- 2026-12-11: GATE PASS (see docs/tasks/gate.log)

## Review
