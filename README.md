# Serious Tavern

A text/turn-based RPG engine harness with simulation elements — inspired by
SillyTavern, built around a better harness for AI agents and tooling that
supports narrative play (stats, skills, and other tangible elements).

## Quickstart

Prerequisites: [Rust](https://www.rust-lang.org/) (stable toolchain) and Node 22+.

```sh
make install     # cargo fetch + npm install
make hooks       # enable git hooks (optional but recommended)
make dev-server  # backend on http://localhost:8000
make dev-client  # frontend dev server on http://localhost:5173
```

Settings resolve in this order: built-in defaults < `serious-tavern.env`
beside the executable < `ST_` environment variables < CLI flags
(`--host`, `--port`, `--app-name`, `--debug`; see `--help`).
