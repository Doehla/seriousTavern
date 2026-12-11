# Serious Tavern task runner.
#
# Backend work routes through cargo, frontend work through npm. Run `make help`.

.DEFAULT_GOAL := help

.PHONY: help install hooks lint format format-check typecheck test check dev-server dev-client build clean

help: ## Show available tasks
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-14s %s\n", $$1, $$2}'

install: ## Fetch backend (cargo) and frontend (npm) dependencies
	cargo fetch --manifest-path server/Cargo.toml
	npm --prefix client install

hooks: ## Enable the local git hooks in .githooks/
	git config core.hooksPath .githooks

lint: ## Lint backend (clippy) and frontend (eslint)
	cargo clippy --manifest-path server/Cargo.toml --all-targets -- -D warnings
	npm --prefix client run lint

format: ## Auto-format backend and frontend code
	cargo fmt --manifest-path server/Cargo.toml
	npm --prefix client run format

format-check: ## Verify formatting without writing files
	cargo fmt --manifest-path server/Cargo.toml -- --check
	npm --prefix client run format:check

typecheck: ## Type-check backend (cargo check) and frontend (tsc)
	cargo check --manifest-path server/Cargo.toml --all-targets
	npm --prefix client run typecheck

test: ## Run backend (cargo test) and frontend (vitest) tests
	cargo test --manifest-path server/Cargo.toml
	npm --prefix client test

check: lint format-check typecheck test ## Run every quality gate

dev-server: ## Run the backend on http://127.0.0.1:8000 (ST_SERVER_PORT overrides; restart to pick up changes)
	cargo run --manifest-path server/Cargo.toml

dev-client: ## Run the frontend dev server on http://localhost:5173
	npm --prefix client run dev

build: ## Build the production frontend into client/dist
	npm --prefix client run build

clean: ## Remove build artifacts (frontend dist + cargo target)
	rm -rf client/dist
	cargo clean --manifest-path server/Cargo.toml