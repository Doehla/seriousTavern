# TypeScript coding conventions (client/)

Living document: how frontend code is written in this repo. Updated in place
as conventions change. The UI is built with **Preact** (decision recorded in
[architecture.md](architecture.md) → Decisions).

## Toolchain

- Vite + Preact + TypeScript. TS strict mode is on (`tsc --noEmit` runs
  against both `tsconfig.json` and `tsconfig.node.json`); avoid `any` — use
  `unknown` and narrow, or define the shape.
- Prettier (singleQuote) formats; eslint (flat config) lints. Both run under
  `make check`.

## Structure

- Components are thin views: JSX in component modules, state and logic in
  plain modules. State flows through props and hooks — no global mutable
  state, no hand-rolled event wiring where declarative code will do.
- Pure logic lives in modules with no DOM/JSX dependencies (`lib.ts`
  today) so vitest runs without a DOM environment. DOM wiring belongs in
  thin entry points (`main.ts`) and components.

## Styling

- Hand-rolled CSS with design tokens — no CSS framework. Colors, spacing,
  radii, and typography are exposed as CSS custom properties (tokens);
  components consume tokens, never raw values.
- Themes switch via an attribute on the root element (`data-theme`); dark
  mode is the default theme. New themes add token overrides, never
  component changes.
- User-settable background images (mood) are a theme concern: applied via
  the same token/attribute mechanism, never hardcoded per component.

## Tests

- Co-located `*.test.ts` next to the code under test (`src/**/*.test.ts`),
  run by vitest (`npm test`).
- Tests must be deterministic — no network, no wall-clock dependence, no
  randomness.

## Gates

`eslint`, `tsc --noEmit`, `prettier --check`, and `vitest` are all part of
`make check`; the flow-owned gate (`scripts/gate.sh`) runs them together.
