# Serious Tavern task runner.
#
# Backend work routes through uv, frontend work through npm. Run `make help`.

.DEFAULT_GOAL := help

.PHONY: help install hooks lint format format-check typecheck test check dev-server dev-client build clean

help: ## Show available tasks
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-14s %s\n", $$1, $$2}'

install: ## Install backend (uv sync) and frontend (npm install) dependencies
	uv sync
	npm --prefix client install

hooks: ## Enable the local git hooks in .githooks/
	git config core.hooksPath .githooks

lint: ## Lint backend (ruff) and frontend (eslint)
	uv run ruff check .
	npm --prefix client run lint

format: ## Auto-format backend and frontend code
	uv run ruff format .
	npm --prefix client run format

format-check: ## Verify formatting without writing files
	uv run ruff format --check .
	npm --prefix client run format:check

typecheck: ## Type-check backend (mypy strict) and frontend (tsc)
	uv run mypy
	npm --prefix client run typecheck

test: ## Run backend (pytest) and frontend (vitest) tests
	uv run pytest
	npm --prefix client test

check: lint format-check typecheck test ## Run every quality gate

dev-server: ## Run the backend with reload on http://localhost:8000
	uv run uvicorn serious_tavern.main:app --reload

dev-client: ## Run the frontend dev server on http://localhost:5173
	npm --prefix client run dev

build: ## Build the production frontend into client/dist
	npm --prefix client run build

clean: ## Remove build and cache artifacts
	rm -rf client/dist .pytest_cache .mypy_cache .ruff_cache
	find . -name __pycache__ -type d -prune -exec rm -rf {} +