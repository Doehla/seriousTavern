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

- Hand-rolled CSS with design tokens — no CSS framework.
- `src/theme.css` is the single source of truth for colors, in two
  layers: palette primitives (raw values) feed semantic tokens
  (`--color-primary`, `--color-accent`, `--color-surface`, ...).
  Components reference semantic tokens via `var(--color-*)` — never
  hardcoded colors, never raw palette values. Change a value in
  theme.css and the whole UI updates.
- theme.css holds tokens only — no element selectors. Base element
  styles live in `src/style.css` and consume the tokens.
- Dark mode is the default theme (`:root`). Future themes override
  semantic tokens in a `[data-theme="name"]` block — never component
  changes.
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
