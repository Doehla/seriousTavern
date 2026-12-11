# TypeScript coding conventions (client/)

Living document: how frontend code is written in this repo. Updated in place
as conventions change. The UI framework choice is still open (see
[architecture.md](architecture.md) → Open questions); these rules hold
either way.

## Toolchain

- Vite + vanilla TypeScript. TS strict mode is on (`tsc --noEmit` runs
  against both `tsconfig.json` and `tsconfig.node.json`); avoid `any` — use
  `unknown` and narrow, or define the shape.
- Prettier (singleQuote) formats; eslint (flat config) lints. Both run under
  `make check`.

## Structure

- Pure logic lives in modules with no DOM dependencies (`lib.ts` today) so
  vitest runs without a DOM environment. DOM wiring belongs in thin entry
  points (`main.ts`).
- Until a UI framework is chosen, keep DOM code minimal and centralized so
  a future framework migration has a small surface area.

## Tests

- Co-located `*.test.ts` next to the code under test (`src/**/*.test.ts`),
  run by vitest (`npm test`).
- Tests must be deterministic — no network, no wall-clock dependence, no
  randomness.

## Gates

`eslint`, `tsc --noEmit`, `prettier --check`, and `vitest` are all part of
`make check`; the flow-owned gate (`scripts/gate.sh`) runs them together.
