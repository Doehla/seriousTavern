# Architecture

Living document: current state of the system plus the decision log. Updated
in place as things change — no per-decision files. For the development
process, see [workflow.md](workflow.md).

## Current state

- **Backend:** Rust (axum + tokio) in `server/` — the repo is a Cargo
  workspace (root `Cargo.toml` + single root `Cargo.lock`) whose members
  are the backend crate and the game-domain MCP crates under `mcp/`
  (`mcp/common` library + one standalone stdio server crate per domain).
  `create_app()` factory in `src/lib.rs`; `/api/health`; serves
  `client/dist` when present. Layered settings: defaults <
  `serious-tavern.env` beside the executable < `ST_` env vars < CLI flags
  (hand-rolled, no config crates).
- **Frontend:** Vite + vanilla TypeScript in `client/` (framework choice
  still open — see Open questions). Built to `client/dist`.
- **Distribution:** one backend process serves the API and the built static
  frontend; the end goal is a single bundled executable with no
  user-facing runtime (embedding the frontend via rust-embed is deferred to
  the distribution task). The backend is a pure game backend: the
  game-domain MCP servers (`mcp/<domain>`) are standalone stdio binaries
  that external MCP clients launch directly (`mcp-<domain> --store <path>`),
  reading the campaign store read-only — the backend hosts no MCP servers
  (2026-12-19 decision, task 0014).
- **In progress:** game-state & context management system (design:
  `docs/game_system.md`, task 0001 shipped). Phase 1 foundations (task
  0002, shipped 2026-12-12) landed as backend library modules in
  `server/src/`: `ids` (namespaced ids + dangling policy), `flow` (pass
  runner), `store` (DoltLite campaign store, refs, content hashes),
  `chronicle` (append-only event log), `visibility` (GM vs player),
  `campaign` (branch-based story creation on the shared store),
  `migrations` + `tombstone` (schema chain + retirement). Task 0003
  (shipped 2026-12-12) replaced copy-based campaign materialization
  with branch-based stories on one shared DoltLite DB: story = branch
  cut off `main`, per-story manifest rows, story-scoped checkpoint
  refs; `assets/` + `journal/` are shared content-hash-keyed roots.
  No HTTP surface yet — library-first; endpoints arrive with Phase 7
  tooling. Task 0004 (2026-12-12) added the `llm` module: `models.toml`
  connection config (profiles + role wiring, atomic save-back), profile
  registry with fallback chains, and the `LlmClient` wrapper over an
  injectable transport (fake for tests/smoke, real HTTP) — library-first,
  no pipeline consumer yet. Task 0005 (2026-12-12) added the `mcp`
  module (fetch/read-only tool seam, structure only) and restructured
  the large flat modules (`flow`, `chronicle`, `ids`, `campaign`,
  `store`) into directory modules per the module-layout convention in
  code_rust.md — no public-API change. Task 0006 (2026-12-12/13,
  shipped) lands Phase 2 §3 — World & Lore: game content pack loader
  (`game/`), rules module with its own DAL (`rules/`), calendar
  structure + store-backed state (`calendar/`), lore/scope/events store
  tables, creation-time materialization (pack → branch → validate →
  apply, `campaign/story_materialize.rs`), domain set 16→19, and the
  §3.7 expressiveness test suite (`server/tests/expressiveness.rs`) —
  T1–T12 shipped, including the calendar + rules MCP query paths
  (T11/T12). Task 0007 (2026-12-13, shipped) lands Phase 3 §4 —
  Entities: character/edge/org/item tables + asset assignment columns
  in the shared store with free-function DALs (`characters/`, `edges/`,
  `orgs/`, `items/`), pack loader extension (content files 5→8:
  baseline characters/orgs/items), creation-time materialization of
  §4 baseline content (items→chars→orgs, Baseline provenance), the
  §4.7 expressiveness suite
  (`server/tests/expressiveness_entities.rs`), and the §8.3 R-class
  entity MCP read paths (`char_query`, `edge_query`, `org_query`,
  `inventory_query` + `tracker_read` resolution) — T1–T10 shipped.
  Task 0008 (2026-12-13, shipped) lands Phase 4 §5 — Narrative state:
  arcs/threads/beliefs/rep tables + free-function DALs in the shared
  store (`arcs/`, `threads/`, `beliefs/`, `reputation/`), derived
  projections never stored (progress-clock fill, deadline status, and
  reputation standing computed from chronicle deltas), append-only
  belief evidence, the edges `belief_ref` seam flip (existence-gated +
  dangling-report coverage), the §8.3 R-class narrative MCP read paths
  (`arc_query`, `thread_query`, `belief_query`, `rep_query` in
  `mcp/narrative/`, visibility-filtered), and the §5.5 expressiveness
  suite (`server/tests/expressiveness_narrative.rs`) — T1–T6 shipped;
  no new deps, zero public-API removals.
  Task 0009 (2026-12-13/14, shipped) lands Phase 5 §6 — Runtime &
  memory: `prompt_config` (§6.2 prompt configs — built-in defaults as
  code constants + user overwrite w/ fallback), `memory` (§6.3–6.5
  store tables: unit embeddings + salience side-table, tier 1–3
  summaries, soul records; §6.5 tier transitions), `recall` (§6.4
  salience-ranked hot-window retrieval), `compaction` (§6.5 tier
  promotion, hash-gated supersede), `assembly` (§6.6 budgeted
  layered prompt composition), and `pipeline` (§6.7 wired turn:
  `flow/journal.rs` NDJSON sidecar journal + `pipeline/wiring.rs`
  journaled-call exec + chronicle upsert commit path) — T1–T8
  shipped, no new deps, no HTTP surface yet.
  Task 0010 (2026-12-14/17, shipped) lands Phase 6 §7/§9 — Simulation
  loop & chapters: the `simulation` module (`server/src/simulation/`:
  `pass_id`/`checkpoint`/`protected` foundations, `tick` day-rollover
  spine w/ 7-phase ordering + per-day checkpoints + idempotent replay,
  `batch` multi-day catch-up (one pass per window, mid-window failure
  recovers from the last good day checkpoint), `bookkeeping` pure
  stages, `lod` config-driven detail budgeting, `schedule`
  flag→propose→validate→apply, `anchoring` + `validation` + `audit`
  observed-event gates, `report` awareness digest) and the `chapters`
  module (`chapters/`: dal/close/suggest — tier-3 distillates w/
  drillable source provenance). Pass lifecycle (running/paused/
  failed/recovering/done) is first-class on the shared §9 flow spine —
  pause/approvals/close are not special cases — and BOTH `flow::recover`
  arms converge a failed pass to its clean twin (store-level
  Fingerprint equality, commit hashes excluded). Library-first: zero
  new HTTP routes, zero new deps, no wall-clock/network in tests;
  integration suite grew 573→760 exclusively via deterministic tests
  (T1–T13, commits 34625ef..ac83794).

## Decisions

Condensed log of significant, hard-to-reverse choices. When a decision is
superseded, rewrite the entry in place — decisions are recorded, not essays.

- **2026-12-11 — Backend is Rust** (supersedes FastAPI/uv/Python). The
  product must ship as a bundled executable with no user runtime, and
  Python packaging carries real friction (per-OS builds, large outputs,
  fiddly freezing). Gates swapped backend-side only: cargo fmt/clippy/test
  replace ruff/mypy/pytest; the `make check` contract is unchanged.
- **2026-12-11 — Flow-owned quality gates, no CI.** GitHub Actions is not
  available on the user's plan, so `scripts/gate.sh` runs `make check` and
  records the verdict in `docs/tasks/gate.log` (gitignored); agents consume
  the recorded result as fact. Work happens on whatever branch is checked
  out.
- **2026-12-11 — Quality suite.** `make check` is the single contract:
  cargo fmt + clippy (`-D warnings`) + test, eslint + prettier + tsc strict
    - vitest. Enforced locally and by the pre-commit hook (`.githooks/`,
      plain scripts via `core.hooksPath` — no hook framework).
- **2026-12-11 — Repo layout.** A single backend serves the API and the
  built static frontend from one process (one deployable unit, one set of
  gates); the Vite dev server is for frontend development only.
- **2026-12-11 — Rust style direction: functional, concept modules, Cargo
  slot discipline.** Prefer functional best practices (immutability, pure
  functions, iterators); pre-approved crate candidates (`imbl`,
  `itertools`, `thiserror`, `strum`, `tap`, `frunk`) are adopted as
  needed, each with a one-line note at first adoption. Organize as
  tightly scoped concept modules composed into logic pipelines. Use the
  Cargo layout by role: colocated unit tests, `tests/` integration,
  `examples/` usage demos, `benches/` (criterion) for measured perf
  questions. Full detail in [code_rust.md](code_rust.md).
- **2026-12-11 — UI direction (target state).** Dark-mode-first styling;
  a sidebar menu for configuration; user-settable image backgrounds to set
  the mood. These are targets for upcoming UI work, not yet implemented;
  the frontend framework choice (Open questions below) should be settled
  before implementation begins.
- **2026-12-11 — Styling: hand-rolled CSS + design tokens.** No CSS
  framework. `client/src/theme.css` is the single source of truth for
  colors: palette primitives feed semantic tokens (`--color-primary`,
  `--color-accent`, ...) that components consume via `var()` — never raw
  values, so changing one token updates the whole UI. Themes switch via a
  root `data-theme` attribute (dark first). Detail in
  [code_typescript.md](code_typescript.md).
- **2026-12-11 — Frontend framework: Preact.** Chosen over staying vanilla
  (a growing UI would force hand-rolled state/DOM sync — the sprawl
  pattern visible in SillyTavern itself) and over Svelte (a close second;
  higher risk of stale-syntax mistakes in agent-written code). 5KB gz,
  zero deps, React-compatible component model — the most documented and
  auditable option for agent-written UI. Conventions in
  [code_typescript.md](code_typescript.md).

- **2026-12-11 — Orchestration: pipeline spine & recovery** (game_system.md
  §9). Every multi-step flow (per-turn pipeline, day-rollover tick,
  request→validate→apply writes, save/restore) is expressed as an explicit
  ordered pipeline of named pure stages over a typed pass context — stages
  return `(context, Vec<Effect>)`; one small runner performs effects. One
  hand-rolled `flow` module (~150 LOC, zero new crates; deliberately not a
  workflow engine). Recovery is one shared executed path: ACID commit
  barrier → checkpoint restore + truncation → journal re-injection (LLM
  outputs journaled as observations, with a bad-observation branch) →
  reconcile against protected-list invariants. Adopted after two research
  memos comparing workflow engines, actors, tower middleware, statecharts,
  ACID-only, and salsa-style incremental computation; core insight: the
  chronicle/folder design already _is_ a journal/replay system, the spine
  only formalizes it. Detail in [game_system.md](game_system.md) §9.

- **2026-12-11 — Versioning vocabulary & checkpoint mechanics**
  (game_system.md §1–2, §9.2). Git-flavored vocabulary becomes the
  user-facing surface for state versioning: _staged_/_committed_ are
  defined as the §9.2 stage-then-commit mechanism, _tag_ = a save (named
  immutable ref to a checkpoint), _branch_ = what-if fork, _rewind_ /
  _regenerate_ = §9 recovery operations; forward navigation = idempotent
  replay of the divergent event range. Checkpoint mechanics: **DoltLite** — a version-controlled SQLite fork —
  holds chronicle + derived state + graph + vec1 embeddings in one prolly
  file with native atomic stage-then-commit, tags, and branches (adopted
  2026-12-11 after verification spike: CONDITIONAL PASS); imbl retained
  for O(1) in-memory derived-state roots. Real git as runtime storage
  rejected (git-HEAD-vs-DB dual record, binary chronicle, dep weight);
  Dolt rejected (Go engine, auto-commit granularity); hand-rolled CAS-
  over-SQLite rejected as the native mechanism (would rebuild versioning,
  diffing, and vector storage by hand — retained only as fallback). New
  runtime dependency recorded per the heavy-dependency rule: official
  dolthub crate (Apache-2.0, ~weekly releases), adopted for native
  git-flavored versioning + built-in vec1 vector index. Adoption
  conditions: replay/identity keyed on content hashes (DoltLite commit
  hashes are nondeterministic); crate patched for the vec1 build flag
  until upstream enables it; beta storage format v12 + single-writer
  model accepted; ATTACH/stock-SQLite interop read-mostly (one write txn
  = one file); ~1.6× durable-write cost — immaterial at turn volumes.

- **2026-12-11 — Tick checkpoint granularity: per-day** (game_system.md
  §7.4). Day-rollover simulation commits one DoltLite checkpoint per
  simulated in-game day (never per-phase, never per-step): per-day is the
  smallest unit users reason about, keeps save/branch handles meaningful,
  and bounds replay cost. Handle exposure: chapter close exposes a tag
  (§7.3); per-day boundaries expose branch/rewind handles; multi-day
  batched passes issue day-scoped pass ids so checkpoint refs stay unique
  under the §1.2 ID grammar and replay-reproducible.

- **2026-12-11 — Tool surface contract: read/query vs propose-write**
  (game_system.md §8.2). The AI-GM tool catalog splits into pure READ/QUERY
  tools (no side effects; results filtered by chronicle visibility rules)
  and PROPOSE-WRITE tools whose every mutation flows through the §9.1
  request→validate→apply stage pipeline — deterministic code owns
  validation; LLM-facing tools only propose. Every write tool declares its
  validated apply path; the catalog covers all design subsystems plus
  simulation & chapter controls (§8.4). Open follow-up tracked in
  game_system.md §10: player-vs-GM tool permission tiers.

- **2026-12-12 — T3 store-layer implementation rulings** (task 0002;
  refines the DoltLite adoption above). `doltlite` pinned exactly
  (`=0.51.19`) — the beta format (v12) is guarded by an exact-version
  reader that refuses too-new files with named reasons. Schema version
  lives as a key-value row IN the manifest table (no separate table).
  The save_refs registry drops the design's `created` column (no
  wall-clock source without new deps; identity is content hashes, §4).
  `rewind()` = resolve + `dolt_reset('--hard', commit)` content
  truncation — checkout deferred to fork ops (tag checkout detaches
  HEAD; branch checkout moves future checkpoints). The checkpoint
  barrier's COMMIT is caller-driven (`Store::checkpoint`), not the
  flow executor's.
- **2026-12-12 — T6 campaign materialization rulings** (task 0002;
  docs/tasks/t6-design.md; layout rulings superseded by the task 0003
  entry below). New dep `sha2` (0.10) for content hashes:
  assets are content-addressed (file name = sha256 hex of bytes, OQ-3)
  and the baseline's `content_hash` manifest row is the sha256 of the
  file bytes; hand-rolled hex (no hex dep). No entities table yet —
  entity-record tagging deferred with the entities table (OQ-4).
  Manifest is the bootstrap key-value table written via
  `Store::query`'s SQL escape hatch (dotted keys, OQ-2). Deviation from
  OQ-6 wording: `CreationContext` holds `Arc<Store>`, not `Store` —
  the non-Clone store must be shared; `Store` is Send but
  not Sync (single-writer doltlite), hence the scoped
  `clippy::arc_with_non_send_sync` allow in `campaign.rs`. The creation
  driver runs stages manually (not `flow::run`) because the executor is
  only constructible after the branch stage; per-stage
  `DoltStoreExecutor` + best-effort branch cleanup on failure (OQ-5).
- **2026-12-12 — T7 migrations & retirement rulings** (task 0002;
  docs/tasks/t7-design.md, gitignored on ship). `migrations` module:
  append-only single-step chain (`to == from + 1`, no id/name reuse),
  applied by an explicit `run(store, chain)` — never auto-on-open
  (OQ-1). Production registry is empty: mechanism only until a real
  schema change ships (OQ-2). `SUPPORTED_SCHEMA_VERSION` = chain max,
  else 1; `Store::open` refuses stores above it with the named
  `SchemaTooNew` reason (OQ-3), check pre-write so a refusal never
  leaves a partial load. Step semantics: DDL first, manifest UPDATE
  after — a failed UPDATE leaves the version stale, but `IF NOT EXISTS`
  DDL makes re-runs converge; no cross-statement transaction (OQ-6).
  Separate `tombstone` module (OQ-4): `add` is an idempotent
  `INSERT OR REPLACE` (re-tombstoning replaces the reason, OQ-5);
  reports classify retired ids distinctly from missing ones (tombstone
  wins over live). Format tolerance: serde's default unknown-field skip
  is the contract — do NOT add `deny_unknown_fields` (pinned by
  tests/migrations.rs matrix 5). Deviation: local `TombstoneError`
  (design left the error type open) since `IdError` has no store
  variant.
- **2026-12-12 — Branch-based stories replace copy-based
  materialization** (task 0003; amends game_system.md §1.3–1.4, user
  decision). One shared version-controlled DoltLite "campaign
  database": the baseline is committed once to `main`; each story is a
  git-style branch off `main` (starting a story = branch + checkout,
  no data copying). Story progress commits directly to the story
  branch via the existing checkpoint barrier — no merge-back (a story
  branch is "main" for that story); one active story, switching =
  checkout (single-writer discipline). Story identity = the branch
  name; per-story metadata (identity, provenance = branch-point commit
  hash, selections) lives as manifest rows on the story branch itself
  (DoltLite versions table contents per branch); stories enumerated
  via `dolt_branches()`, no registry table. `assets/` + `journal/`
  become shared content-hash-keyed roots (dedupe; no per-story
  copies). Terminology: the unit of play is the story (formerly
  "campaign"). T4 (create_story rework): creation pass order is
  branch → validate → apply; duplicate story ids are rejected by a
  pre-check inside the branch stage (enumeration via branch list).
  Checkpoint tags are global across branches (spike-verified), so
  creation checkpoints scope refs with a composite pass id
  `<story_id>-create`, while executor effects keep the plain `create`
  pass id. Failure cleanup hard-resets the story branch to its branch
  point, checks out `main`, then deletes the branch (doltlite refuses
  to delete the checked-out branch). `finish_pass` commits twice: the
  checkpoint commit, then the `ref_index` row embedding its hash.
  Regeneration (user decision 2026-12-12): commit after each turn
  finishes; regenerate = roll back one step (`dolt_reset --hard`) +
  re-invoke — turn-pipeline territory (§9.2), deferred to T5+.
- **2026-12-12 — LLM connection config & client layer** (task 0004;
  game_system.md §6.7 amended, user decisions). New app-level
  `models.toml` (TOML, `toml` 0.8 crate — serde-native and small;
  hand-rolling a TOML writer for atomic save-back is not worth it):
  `[profiles.<name>]` records (base_url, model, wire format,
  `api_key_env`, generation params, source class, optional fallback)
    - `[roles]` role→profile wiring for the §6.7 roles. Discovery
      extends the existing layering: `--models-config` CLI >
      `ST_MODELS_CONFIG` env > `models.toml` beside the executable;
      `Settings` stays flat, LLM config loads separately at startup.
      Secrets policy: keys are env _references_ only, never inline (§6.7);
      unset/empty ⇒ no auth header, never an error (local servers need no
      key). Wire formats v1: OpenAI-compatible chat completions, text
      completions, embeddings. Transport seam: `Transport` trait with fake
      (tests/smoke) + real (`reqwest` 0.12, `default-features = false`,
      features `json` + `rustls-tls` — rustls keeps the single-bundled-
      executable goal free of OpenSSL system deps; recorded per the
      heavy-dependency rule) impls; async WITHOUT `async-trait` (no repo
      precedent — trait methods return a manual `BoxFuture`, impls
      `Box::pin(async move {…})`). The `LlmClient` wrapper is injected into
      pipeline/stage code as an argument (never constructed inside), so
      fakes and real calls travel the same entry (user guidance). Fallback
      chains live on profiles and are walked by the wrapper (first success
      wins; all-fail → named `AllCandidatesFailed`). Save-back is a library
      API (`save_atomic`: canonical rewrite via temp + fsync + rename;
      comments not preserved) + smoke example; HTTP/UI save arrives with
      the frontend phase.
- **2026-12-12 — MCP modules are fetch/read-only** (structure reworked
  by task 0011, 2026-12-17; `mcp/` fully separated from `server/` by
  task 0014, 2026-12-19 — see the workspace/MCP entries below). The MCP
  surface covers only the §8.2 READ/QUERY tool class of
  game_system.md (lore, calendar, ... what the model pulls while moving
  through the pipeline). The W (propose-write) `request → validate →
  apply` path is NOT MCP — it applies changes at the end of the loop via
  the §9 pipeline (user clarification). The seam lives in the `mcp/common`
  library crate (query impls + `fetch_tools()` catalogs + `McpError`/
  `FetchTool`); the server crate holds no MCP code at all (0011 retired
  the dead in-process `QueryHandler`/`Registry` abstractions; 0014
  removed the host seam). The
  15 implemented §8.3 R-tools are the MCP-exposed set, served by 8
  standalone stdio MCP server crates (calendar 4, rules 2 incl.
  `tracker_read`, characters/edges/orgs/items 1 each, narrative 4, lore
  1); the rules catalog keeps `tracker_read` while its query reads
  character stat state via the characters query impl (0007-T10); lore is
  name-only (named not-implemented error until the §1.6 visibility
  wiring) — the 15-name invariant. The 8 unimplemented §8.3 R-tools
  (`memory_recall`, `memory_tier_query`, `memory_drill_down`,
  `profile_query`, `prompt_inspect`, `save_list_checkpoints`,
  `scope_query`, `scope_travel_check`) are reclassified as
  HARNESS-INTERNAL context/recall tools, not MCPs (game_system.md
  §8.2/§8.3). W-class names stay excluded to the §9 pipeline consumer,
  documented only as "NOT here:" comments.

- **2026-12-12 — Game content packs + materialize-at-creation; §3 data
  in the shared campaign store** (task 0006). A game directory (manifest
  + content files — rules, calendar structure, lore, events, scope,
  plus characters/orgs/items added by 0007)
  is the per-game content source, read ONCE at story creation by a thin
  loader (`game/`) — the database is the runtime system of record, so
  creation materializes the selected pack into the story's store (pack →
  branch → validate → apply) and stories stay self-contained saves (no
  runtime reads of the game directory). The pack format REQUIRES all
  eight known content files listed in the manifest inventory (a game
  with no events ships an empty `events.json`; 0007 added
  characters/orgs/items the same way); unlisted known files are
  named authoring errors, extra on-disk files are ignored (T8). §3
  tables (lore, scope kinds/instances, rule modules/entries, cal.*
  declarations, events) join the chronicle's DoltLite store rather than a
  parallel store: one versioned/branchable store, one dangling-ID
  policy, no drift between parallel stores, cross-domain SQL joins
  (events × chronicle × scope), one save/restore file; cost = table
  growth + the single-writer discipline (user decision 2026-12-12).
  Dangling-ID policy: the loader's load-time report stays non-fatal
  (T8), but creation treats dangling reports as FATAL in the pack stage
  — before any store write (T9). Domain set 16→19: `cal`, `pred`,
  `resclass` registered (T1). `CampaignError` gains `Game`/`Rules`/
  `CalendarState` variants — store/module errors surfacing during
  materialization extend the error taxonomy (T9 QA carry). Game slugs
  use the word-segment grammar (underscores legal), deliberately
  differing from §1.2 kebab-case id slugs; the loader validates the slug
  before any path join (T8 carry resolved T9). Duplicate scope-kind
  NAMES are named errors, not silent dedupes (T8 carry resolved T9).
  Materialization lives in `campaign/story_materialize.rs`, split from
  `story.rs`: creation flow and content materialization are separate
  concerns (module-layout guideline).

- **2026-12-13 — Phase 3 §4 entities in the shared store; baseline
  layering; `tracker_read` resolution** (task 0007). §4 data joins the
  one DoltLite store (0006 rationale): `characters` (§4.1 field groups
  incl. visibility-tagged secrets; stat state keyed by `rule.tracker.*`
  IDs), `rel.edge` (typed/dated edges w/ strength + evolution series,
  believed-by + `belief.*` seam only, retire → tombstone, recursive-CTE
  traversal — derived views are queries, never stored copies), `orgs`
  (ordered-membership JSON, never positional; cohesion inputs stored +
  free-text `cohesion_level` campaign state — the computation stays
  simulation-side §7), `item_catalog` (immutable baseline,
  ImmutableBaseline-guarded) + `item_owned` (qty/location mutable;
  catalog_ref/owner immutable — transfer is a chronicle event; location
  IS `scope_ref` §3.3; no visibility on items). Assets (§4.5–4.6): no
  index table — content-addressing IS the index; avatar/portrait refs
  are 64-char lowercase-hex sha256, voice refs a JSON array; three
  columns appended LAST on `characters` via the first ALTER migration
  (PRAGMA-guarded; backfills '[]' for `voice_refs`, avatar/portrait
  NULL); a revisit trigger is recorded for
  Phase 5+ writers. `rel` domain registered 19→20 (§1.2
  extensibility). Baseline layering: new pack content files
  (characters/orgs/items.json; CONTENT_FILES 5→8 append-last; typed
  recs; cross-file refs reported, never fatal) materialize at creation
  in MANDATORY order items→chars→orgs (store existence gates) with
  `Provenance::Baseline` on every row; NO new manifest rows — §1.8
  `story.branch_point`/`game_hash` already record provenance
  (supersedes the ticket's "manifest provenance rows" wording). Org
  wire rulings: visibility defaults "player" (Gm < Player so
  GM-visible; wire has no org visibility field), no body column
  (pack `OrgRec.body` dropped, §4.3-consistent). `tracker_read`
  resolution (user ruling 2026-12-12): character lookup keyed by
  tracker IDs — catalog name stays under Rules & checks, implementation
  hosted in `mcp/characters::query_tracker_read`, delegated from the
  rules dispatch arm; semantics: parse → char exists → tracker_id
  must be a LIVE `rule.tracker.*` catalog entry → stats value; missing
  key is a fail-loud named error. `char_query`'s audience seam filters
  LIVE (the pre-existing DAL `filter_secrets` already filters
  `body.secrets` per audience — code-faithful over spec-literal;
  narrows 0008's wiring scope). Residual report-only: `BadAssetRef`
  field naming skew ("avatar" vs column `avatar_ref`, T6-era).

- **2026-12-13 — Phase 4 §5 narrative state in the shared store;
  derived projections; belief seam flip; R-class narrative MCP**
  (task 0008). §5 data joins the one DoltLite store (0006 rationale):
  `arcs` (§5.1 — status closed enum proposed/active/resolved/abandoned;
  stakes + participants ordered char.*/org.*/scope.* refs, never
  prose-only; linked events = chronicle (pass_id, step_seq) refs and/or
  planned event.* beats, never a second list; grammar-only `chapter.*`
  seam, no chapter table), `threads` (§5.2 — progress clock: `size`
  authored constant, `filled` DERIVED = sum of `thread.progress`
  increments, corrections = compensating negatives, never log rewrites;
  deadline status derived vs current in-game date; objective
  machine-checkable; status closed enum open/complete/failed/abandoned),
  `beliefs` (§5.3 — subject ALWAYS anchored: chronicle/edge/char/org/
  item refs liveness-gated, rep/pred grammar-only; stance frozen at
  creation (Held/Disbelieved/Uncertain); evidence append-only via the
  INSERT-ONLY `belief_evidence` side table, sole writer
  `append_belief_evidence`), `rep` (§5.4 — one LIVE record per
  holder+faction pair, write-time enforced; retired pair re-records
  under a FRESH slug, retired ids never reused; standing NEVER stored —
  derived from `rep.standing` chronicle delta events with strict
  {rep, delta, evidence:{pass_id,step_seq}, provenance} payloads).
  Derived projections are never stored (edges/dal precedent): clock
  fill, deadline status, standing are queries over the chronicle log,
  materialized values disposable. Status/stance are closed Rust enums
  w/ exhaustive match; arc/thread kinds stay grammar-only per the id
  registry's explicit design — registration is future work. Chronicle
  rtype grammar relaxed to bare word segment | exactly one dot
  (`^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)?$`, private `valid_rtype` in
  chronicle/record.rs) to admit `thread.progress`/`rep.standing`; the
  record `scope` field grammar was then ADDITIVELY relaxed (task
  0010-T7 A12, 2026-12-15) from bare word segment to word segment |
  `EntityId::parse` (§1.2 dotted entity id) so §1.5/§3.3 `scope.*`
  scope-instance ids validate — additive-only (BATCH_SCOPE-style
  constants stay valid), single grammar authority, honest pins.
  Edges `belief_ref` seam FLIPPED (0008-D5): create-only existence
  gate (`EdgeError::UnknownBeliefRef`) + dangling exclusion removed,
  so belief refs join the dangling report; the mutable `believed_by`
  JSON stays as a documented non-authoritative pointer; believed-by
  views resolve ONLY over belief records (§5 owns records, §4 stores
  the pointer). Narrative MCP (`mcp/narrative/`, 0008-T6): 4
  READ/QUERY tools (`arc_query`, `thread_query`, `belief_query`,
  `rep_query`) over the existing pub DAL fns — zero new
  DAL/migration — visibility-filtered (gm/player audience), strict
  3-segment `domain.kind.slug` ids, closed `McpError` vocab
  (UnknownTool/InvalidArgs/Query); the 4 W siblings
  (`arc_status_update`, `thread_progress`, `belief_disclose`,
  `rep_adjust`) are documented exclusions only — no consumer until
  the §9 request→validate→apply pipeline (0008-D1, 0007-D3 precedent,
  MCP-is-fetch/read-only). No §5 pack content (CONTENT_FILES stays 8,
  ruling D7), cohesion computation stays simulation-side (§7), no new
  deps, zero public-API removals.

- **2026-12-13 — Prompt configs are not versioned** (task 0009; user
  decision supersedes the game_system.md §6.2 "versioned" wording).
  Built-in defaults live as code constants (`prompt_config/defaults.rs`,
  single version); a user overwrite is a current-state record whose
  edits overwrite, falling back to the default when no override
  exists — each edit is NOT retained (no history/version rows).
- **2026-12-14 — Journal sidecars are per-pass NDJSON files, not
  content-hash-keyed** (task 0009-T1; deviates from game_system.md
  §1.3 L151–154 wording, resolves OQ L2238–45). The §6.7 replay
  journal lives in `flow/journal.rs`: one append-only NDJSON sidecar
  per pass — `journal/<pass_id>.jsonl` under `SharedRoots.journal` —
  with `pass_id` caller-contracted to the §1.2 word-segment grammar
  (filename safety). Spec content-hash keying rejected: per-pass
  timestamps break hash stability, and pruning needs stable names.
  Replay is a pure `replay_decision` over the sidecar — last-valid-
  wins lookup (corrupt lines skipped, trailing partials tolerated,
  journal.rs:188-204); discard = append-and-supersede, so a valid
  record supersedes earlier corruption. Runner surface is additive
  (`run_journal`/`resume_journal`/`recover_journal`; the existing
  `run`/`resume`/`recover` stay untouched).
- **2026-12-14 — Salience is a memory-DAL side table, not a column on
  records** (task 0009-T3/T5; amends the game_system.md §6.4 L1241
  "salience column on the record" wording). Shipped shape: a
  `unit_salience` side table in the memory DAL — records span
  incompatible shapes and salience is mutable derived state, so it
  cannot be a column on each record. Scores are stored + recomputable
  (pure recompute fn, additive 0.0 neutral seams); retrieval is
  hot-window only (§6.4).
- **2026-12-14 — Compaction 2→3 re-fire is intended; the dedup
  contract is the summary_id PK** (task 0009-T6 carry F1, disposition
  A5). The 2→3 distill trigger counts ALL tier-2 rows with no
  already-distilled filter (`compaction/check.rs:99-110`), so it can
  re-fire every pass once the threshold is met — asymmetric w/ the
  1→2 `uncaptured_tier1` guard; caller cadence owns trigger frequency
  (A5, non-blocking). Dedup contract: re-promotion supersedes in
  place via the `summary_id` PK (documented `assembly/mod.rs:21-27`),
  so assembly never sees duplicate ids.
- **2026-12-14 — Assembly budget derivation: per-layer = Σ block
  budgets** (task 0009-T7 ruling A2). Layer budgets derive from the
  prompt-config block budgets (`assembly/budget.rs`); NO §6.2
  prompt-config schema change was made. Overflow drops lowest-
  salience WHOLE items L3→L2→L1, never mid-item; verbatim content is
  never droppable; named `BudgetUnfittable` when nothing fits.
- **2026-12-14 — The assembly stage emits no Effect** (task 0009-T7
  ruling A4; game_system.md gs:1326 "as effects" is spec language
  only). §6.6 ships `Stage { name: "assemble" }` over `Pass` and the
  prompt rides the pass context: the assembly stage is zero-effects
  (`assemble_for_turn` writes nothing, store-invariance pinned) and
  `flow::Effect` stays a closed enum.
- **2026-12-14 — §6.6 audience: assembly carries Visibility
  pass-through** (task 0009-T7 ruling A6, review-approved). §6.6
  audience: assembly carries Visibility pass-through (untagged
  inputs); filtering activates when records gain tags (predicate
  Visibility::visible_to_audience).
- **2026-12-14 — Chronicle PK collision on pass re-run: upsert on the
  pipeline commit path only** (task 0009-T8; resolves the chronicle
  OQ-1 — the derived `{pass_id}#{step_seq}` id, `chronicle/mod.rs:7`).
  `PipelineCommitExecutor` (`pipeline/wiring.rs`) commits chronicle
  rows with `INSERT OR REPLACE` keyed `{pass_id}#{step_seq}`, so a
  same-store pass re-run replaces instead of colliding (replay stays
  idempotent); precedents `prompt_config/dal.rs:118` +
  `calendar/state.rs:170`. The GENERAL chronicle DAL keeps its
  current plain-insert behavior — OQ-5 (chronicle PK collision flag)
  stays open for non-pipeline writers. Related: the promoted tier-1
  summary reuses id `{pass_id}#0` in the SUMMARIES table — distinct
  from the chronicle id space, hash-gated idempotent supersede, no
  PK collision.
- **2026-12-14 — LLM HTTP timeout policy deferred to live endpoint
  wiring.** `HttpTransport` runs with reqwest defaults (no request
  timeout). Phase 5 (task 0009) shipped the turn pipeline as library
  modules with no live `LlmClient`/`HttpTransport` instantiation in
  `src` (main.rs wires neither), so the hang risk is latent, not live.
  Enforcement — timeout value, retry vs fallback-chain-only, error
  mapping — lands with the ticket that wires real endpoints (Phase 7
  HTTP surface); the deterministic-testing rule (no network / no
  wall-clock) excludes behavioral timeout tests until then. Recorded
  from the 0009 pre-ship audit (finding 1, ship blocker); resolves
  the former Open question of the same name.


- **2026-12-17 — Phase 6 simulation spine: shared §9 recovery, one id
  grammar, provenance on every sim write** (task 0010). Tick, batch
  catch-up, and chapter-close all run on the §9 flow spine (named pure
  stages over a typed pass context; the shared runner executes effects)
  — pass lifecycle states (running/paused-for-approval/failed/
  recovering/done) are first-class, so pause/approvals/close are not
  special cases. Per-day checkpoints + day-scoped pass ids make replay
  idempotent and mid-window failure recover from the last good day
  checkpoint; both `flow::recover` arms converge a failed pass to its
  clean twin (store-level Fingerprint equality, commit hashes
  excluded — salted hashes, see Open questions). Every sim write
  carries provenance (Simulated/Observed/Authored); the single id
  authority `{pass_id}#{step_seq}` (0009-T8 upsert precedent) is
  extended only with namespaced suffixes (e.g. `#anchoring` T12
  conflict rows, `#7` routed-apply disposition) — zero new id domains.
- **2026-12-17 — Schedule adjustments: AI-GM notifies, players do not
  hard-gate** (task 0010-T9 A1 adjudication; records OQ-T9-4, a
  deliberate deviation from §7.2/AC5 "protected targets need player
  confirmation"). The AI-GM adjudicates and applies MOST schedule
  adjustments autonomously; the player-facing set = player-agreed
  (protected) events PLUS PC-attended events, and those are NOTIFY-ed
  (post-tick report / notification channel), not gated. The
  `ConfirmationRequired` hard refusal is removed as a default blocker;
  confirmation may remain an OPTIONAL API affordance. T9 is
  library-first: detect→propose→validate→apply/reject→notify-mark
  machinery, adjudication driven by the caller (Phase 7 transport).
- **2026-12-17 — Schedule dependent sets follow the FULL transitive
  chain** (task 0010-T9 A3; resolves OQ-T9-2). The dependent set of a
  proposed date change = the full transitive dependency chain (not
  1-level), each node's change recomputed against its predecessor's
  proposed date, applied as ONE atomic bundle (§3.6 prereqs are acyclic
  by design). Disposition carrier: the `event_dispositions` table
  (§8.2 carrier; UPSERT per bundle + one disposition chronicle row,
  mid-unit failure ⇒ rollback) is the current source of truth for
  adjudication dispositions, tied to the subject and OFF the edge graph
  (resolves OQ-T9-5); T13 relationship-dispositions ride `edges`.
- **2026-12-17 — Post-tick report: one Gm row + reader-side visibility
  filter; routed apply: one txn, whole-unit named refusal** (task
  0010-T13). The pass report is a SINGLE Gm-visible `sim.report` row
  whose payload carries a visibility-tagged, chronicle-traced awareness
  digest (trace refs `{pass_id}#{step_seq}` cite EXISTING rows);
  audiences filter reader-side (`digest_items_for_audience`), not by
  per-audience rows. Routed schedule application is a ONE-txn unit:
  a dead/stale target refuses the WHOLE unit with a named error (never
  per-item silent skip), `t8_consistency` skips liveness revalidate,
  protected subjects DEFER (surface as approval data on
  `TickReport.routed_deferred` — never a silent write), and the unit
  records ONE `sim.routed_apply` disposition row w/ explicit provenance
  carrying the applied/deferred split.

- **2026-12-17 — Cargo workspace: root manifest, single lockfile,
  workspace-wide gates** (task 0011). The repo becomes a Cargo workspace:
  root `Cargo.toml` `[workspace]` (members: `server` + `mcp/common` +
  `mcp/<domain>` ×8 — members land incrementally across 0011: the
  workspace with `server` first, then `mcp/common`, then the domain
  crates) and a single root `Cargo.lock` (replaces
  `server/Cargo.lock`); the `doltlite = "=0.51.19"` exact pin and its
  v12 format-guard rationale travel to `[workspace.dependencies]`. The
  Makefile lint/format/typecheck/test targets move to workspace-wide
  coverage (`cargo run -p serious-tavern` for the dev server); build
  output moves to the repo-root `target/`.
- **2026-12-17 — MCP servers are standalone mix-and-match stdio
  server crates over exact-pinned rmcp** (task 0011; hosting framing
  superseded by task 0014, 2026-12-19 — see the 0014 entry below). Each
  game-domain MCP is an independent `[[bin]]` crate over rmcp (the root
  workspace pins `=3.16.0`, which includes the child-process-shutdown
  fix #1653) speaking stdio — mix-and-match, independently releasable;
  the shared query core lives in `mcp/common`. External MCP clients
  launch the servers directly (`mcp-<domain> --store <path>`); the
  harness hosts none of them (task 0014). An aggregate test pins the
  served-name union == the 15-name invariant.
- **2026-12-17 — MCP-side store access is READ_ONLY, hardcoded in
  mcp/common** (task 0011; doltlite multi-process spike verdict VIABLE,
  2026-12-14). `mcp/common` owns a hardcoded READ_ONLY store open
  (`OpenFlags::READ_ONLY` via `open_with_flags`; no DDL convergence on
  the RO path): the MCP side never writes, the harness stays the single
  writer (mutations route through the §9 pipeline). Spike verdict:
  separate OS processes share one store file (harness RW + MCP RO); RO
  readers never contend with the single writer (writer-writer is the
  only lockout, transient, only while a txn is open); the sidecar
  `.db.doltlite-lock` file stays beside the db; no `-wal`/`-shm`/
  `-journal` files ever appear (the chunk store buffers staged writes in
  memory, persists at dolt_commit). MCP queries stay short/autocommit
  (an open read txn pins its snapshot); an RW open is forbidden — between
  checkpoints it could write rows the harness's next `dolt_add('-A')` +
  `dolt_commit` would sweep into its own commit.
- **2026-12-17 — Single-server rule reconciliation: stdio MCP servers
  are not a second runtime service** (task 0011; reworded by task
  0014, 2026-12-19). The AGENTS.md ground rule ("don't introduce a
  second runtime service casually") is reconciled explicitly: after
  0014 the reconciliation is trivial — the MCP servers are not hosted by
  the backend at all; they are standalone processes external MCP clients
  launch, sharing only the store-file contract (RO reads; the harness
  stays the single writer). The backend remains the single server,
  the frontend stays static files, and the end goal remains a single
  bundled executable.
- **2026-12-17/18 — MCP harness-hosting + in-harness tool-loop design
  (tasks 0011-T5/T6, 0012; superseded by task 0014, 2026-12-19 — see
  the 0014 entry below)**. Recorded so the log stays honest about what
  was built and removed: 0011-T5 shipped an opt-in `mcp-servers.toml`
  registry (layered locate: `--mcp-config` > `ST_MCP_CONFIG` > exe dir;
  missing file = disabled, invalid = fatal exit 2) plus a
  `--store`/`ST_STORE_PATH` setting carrying the campaign store path to
  the children; 0011-T6 built the library-first spawn manager (bounded
  initialize handshake, aggregated tool listing, call-dispatch
  passthrough; #1653 Drop-chain graceful shutdown with kernel stdin-EOF
  as backstop) and expanded the rmcp workspace pin with `client` +
  `transport-child-process` features for the harness's client role;
  0012 added the MCP × LLM tool-loop suite in `server/tests/`
  (scripted + opt-in live tiers, `ST_LLM_TEST_BASE_URL` probe-and-skip
  contract, structural assertions only — 21/21 green on the user
  endpoint 2026-12-18). 0014 removed the seam, the host settings, and
  the suite: the backend hosts no MCP servers and runs no in-harness
  agent loop; external MCP clients launch `mcp-<domain> --store <path>`
  directly, and the live-LLM tier is re-planned under task 0013.
- **2026-12-19 — Sample-pack validation harness is permanent;
  game-system gap audit is a living doc** (task 0009 sample-pack
  exercise — distinct from the 2026-12-13/14 turn-pipeline task that
  also carried the number 0009). `server/tests/sample_pack_mta.rs`
  ships as a skip-capable dev harness pinning the gitignored sample
  pack `sample_settings/mage_the_awakening/` (Mage: The Awakening 1e
  adaptation; user decision "Keep it" 2026-12-18 amends the original
  throwaway-harness plan): it skips cleanly when the pack directory is
  absent, so fresh clones and CI stay green; the pack itself never
  commits. The exercise's findings live in the living doc
  `docs/game_system_gaps.md` (G-1…G-19 + seed mapping + open
  questions); its three DOC-FIX recommendations were applied to
  `docs/game_system.md` at ship (G-13 §1.2 two-grammar table, G-18
  §3.2 refs-are-order-edges contract, G-19 §3.6 pred/resclass
  baseline-only clarification).
- **2026-12-19 — Full MCP separation: the harness is a pure game
  backend; `mcp/` is self-contained** (task 0014; supersedes the
  0011-T5/T6 hosting design — mcp-servers.toml registry, spawn
  manager, `--store`/`ST_STORE_PATH` plumbing — and the 0012 in-harness
  tool-loop wiring; both folded into the superseded record above).
  `mcp/` never references the server crate: the eight MCP query suites
  move from `server/tests/` into `mcp/common/tests/` with
  self-contained seeding — a shared test-support module (hand-rolled
  TempStore, a DDL MIRROR of the server schema, raw-SQL fixture helpers)
  replaces seeding through the server's DALs; the per-domain stdio e2e
  tests (spawn real binaries via CARGO_BIN_EXE) stay as they are.
  `server/` sheds everything MCP: the host seam (`server/src/mcp/`),
  its wiring incl. the `--mcp-config`/`ST_MCP_CONFIG` and
  `--store`/`ST_STORE_PATH` settings, the host tests, the LLM
  tool-loop scaffolding, and the `mcp-common` dev-dependency + `rmcp`
  dep (the root workspace pin stays — the mcp/<domain> crates still use
  rmcp's server-side APIs; the client features the deleted host needed
  are dropped). Rationale: hosting tied the MCP surface to the harness
  lifecycle and leaked MCP verification into `server/tests/` (DAL-seeded
  fixtures, dev-dep on mcp-common); full separation makes `mcp/`
  independently usable and keeps MCP verification with the MCP code.
  Consequences: MCP servers are consumed by external MCP clients that
  launch `mcp-<domain> --store <path>` directly (stdio); the campaign
  store file is shared through a read-only view (the harness stays the
  single writer); there is no harness-hosted MCP registry, no
  mcp-servers.toml, no child-process hosting. Drift obligation: schema
  changes must update the DDL mirror in `mcp/common/tests/` (since
  superseded by task 0015: single-source `shared/src/schema/` + fidelity
  pins). The repo's
  only gated live-LLM suite (the MCP × LLM suite, `ST_LLM_TEST_BASE_URL`)
  is removed with the seam; task 0013 (planning) re-builds a
  story-driven live-LLM tier, re-planned after the separation. The
  single-server rule is untouched: MCP servers are standalone processes
  external clients launch, sharing only the read-only store-file
  contract — not a second runtime service.
- **2026-12-20 — Story-tier GM loop is test-side; hand-rolled MCP
  JSON-RPC client** (task 0013). The story-driven integration tier's GM
  loop lives test-side and speaks the OpenAI chat-completions-with-tools
  protocol directly over the existing `Transport` seam
  (`server/src/llm/transport.rs`); `run_wired_turn` is the §9 join
  point, unchanged. Rationale: task 0014 made the harness a pure game
  backend with the production GM an external client by design, so the
  test GM is a test-side client, not product code; MCP tools are reached
  by spawning the real standalone `mcp-<domain> --store` binaries (the
  e2e reference shape) over a hand-rolled JSON-RPC stdio client — the
  minimal-deps rule (rmcp client features were removed by 0014 and stay
  removed). Zero product-code and zero dependency changes for the tier.
- **2026-12-21 — Shared workspace crate single-sources ids, schema, and
  shared domain modules** (task 0015). A new root `shared/` crate
  (`serious-tavern-shared`) is the single source for the §1.2 entity-id
  grammar, the full store schema DDL, and the shared
  calendar/events/visibility domain modules. Dependency direction is
  `server → shared ← mcp/common`; the 0011 invariant is preserved (`mcp/`
  never depends on the server crate, and `shared` depends on neither).
  Rationale: eliminate the two-sources-of-truth drift between `server/`
  and `mcp/` — the id grammar, schema DDL, and these domain types were
  each hand-copied on both sides (including a 214-line hand-mirrored DDL
  in `mcp/common/tests/`), so every change had to be made twice and could
  diverge silently. Consequences: (1) the id grammar is defined once as
  `<domain>.<kind>.<slug>` — exactly 3 dot-separated segments, not UUIDs;
  `domain`/`kind` are lowercase words and `slug` is kebab-case, with the
  exact segment grammars pinned by the shared crate's `ENTITY_ID_PATTERN`
  / `WORD_SEGMENT_PATTERN` / `SLUG_SEGMENT_PATTERN` constants. Ids are
  discovered by name fragment rather than bulk id injection, so lookups
  scale per-lookup no matter how many ids exist. (2) The schema DDL lives
  once in `shared/src/schema/` (`FULL_DDL` + `APPLICATION_ORDER`); drift
  is guarded by 3 permanent fidelity-pin layers instead of a hand mirror —
  layer 1: shared-module structural pins assert the declared DDL text
  byte-exactly; layer 2 (writer-side, `server/tests/schema_fidelity.rs`):
  a server-created store's schema must equal the shared DDL; layer 3
  (reader-side, `mcp/common/tests/schema_fidelity.rs`): the `FULL_DDL` the
  MCP readers seed through must equal the shared statement set. Recorded
  exception (ruling D-5): the 8 per-domain stdio e2e mirrors and the
  `server/tests/characters.rs` fixture keep inline DDL for now — 0015 left
  them inline to bound scope; a follow-up may single-source them. (3)
  `shared` dev-dependency rationale: `regex` is test-only and pins the
  §1.2 JSON-Schema pattern constants against the runtime validator so the
  declared patterns cannot drift from the parser; `serde_json` is test-only
  (the §1.2 id serde round-trip pins) and moved from `[dependencies]` to
  `[dev-dependencies]`, resolving the pre-existing `unused dependency
  serde_json` warning — lib code never touches JSON, and `server` +
  `mcp/common` each declare their own `serde_json`.

## Open questions

- Narrative true-name search is a stopgap: task 0015-T2's search matches id
  slugs, not narrative true names; the real fix needs a name-column DDL +
  server writer work. Follow-up candidate (task 0015-T2).
- Five domain-local Option-based Provenance enums (items/rules/orgs/
  characters types.rs, both server and mcp sides) are storage-free but a
  separate duplication family from the chronicle Provenance; the 0015-T0b
  design recommends recording them here rather than migrating — decide when
  a Provenance model lands (task 0015-T0b OQ-1).
- `server/tests/story_driver/mod.rs` is ~1600 lines (sole file in a
  directory module) — pre-existing debt (~1350 before task 0015-T4)
  amplified by design-mandated placement; it violates the code_rust.md
  file-size convention (T0 F-1 enforced a split at 453 lines). Follow-up
  candidate: split into siblings (scene_block.rs / seeds.rs / mcp_child.rs)
  (task 0015-T4 MINOR-1).
- DoltLite commit hashes are **salted, not content-deterministic**: two
  independent stores bootstrapped from identical inputs produce different
  commit hashes (engine-level `/dev/urandom` in doltlite's VFS; verified
  empirically during 0003-T3 QA). Consequence: never use commit hashes for
  cross-store equality or dedupe — only for identity _within_ one store.
- LLM HTTP timeout/retry policy: **resolved 2026-12-14 — deferred**
  (see Decisions log): enforcement lands with the live endpoint
  wiring ticket (Phase 7 HTTP surface), not before.
- Lore tier promotion gate: the lore store permits evolving→static
  promotion via an ordinary update (one-way door, then frozen); §3.1 ties
  the static tier to baseline origin + GM-directed proposals. When the
  §1.1 proposal machinery / provenance lands, promotion must be gated
  (proposal path or provenance column) (task 0006-T9 follow-up MINOR-1).
- 0007-T2 review deferrals: `list_characters` fetches each row's
  baseline archetype references individually (N+1) — batch when it
  matters; health/condition cell error-naming refinement deferred
  pending a consumer that needs the finer taxonomy.
- Edge depth-order test fixture: id ordering coincides with depth
  ordering, so the pin catches reversal but cannot distinguish
  depth-order from id-order (0007-T10 OBS-1; strengthening optional).
- Backend dependency-comment attribution (server/Cargo.toml today; the
  shared-dep comments travel to the root workspace manifest under 0011):
  the sha2 comment cites "(§1.3, T6 OQ-3)" but that T6 is task 0002's
  (0007-T6 reuses sha2 for grammar-only hash gates) — qualify to avoid
  misattribution (0007 final review INFO-1, consciously deferred as out
  of scope).
- History strict-reading gap: only the `thread.progress` and
  `rep.standing` rtypes have landed as §5 chronicle consumers; the
  §7.3/§9 "request → validate → apply" consumption of §5 history is
  not landed (0008-T5 R1 / T6 brief R1 carry-forward).
- §5 projection perf: per-row `thread_clock`/`standing_of` calls each
  scan the type-filtered chronicle log (N+1 shape) — the thin filter
  is brief-prescribed for 0008; the index/materialization decision is
  deferred until scale demands it (0008-T6 INFO-1).
- §5 W-class MCP tools + simulation consumption: `arc_status_update`,
  `thread_progress`, `belief_disclose`, `rep_adjust`, and §7/§9
  simulation consumption of §5 records (deadline-overrun detection,
  revelation pacing, NPC standing decisions), are deferred to the §9
  pipeline phase (0008-D1).
- §5 baseline narrative content: 0008-D7 ruled no §5 pack content
  (CONTENT_FILES stays 8; §5 records are runtime state); revisit if
  the spec later demands baseline arcs/threads materialized at
  creation (0008-D7).
- Chronicle rtype registration: rtype stays grammar-only (bare word
  segment | exactly one dot); a §1.5 "extensible by registration"
  type registry for rtypes is future work (0008-D4).
  (New questions land here.)
- Chronicle PK collision for non-pipeline writers (OQ-5): the general
  chronicle DAL still plain-INSERTs, so a same-store re-run of a pass
  outside the pipeline executor hard-fails on the `{pass_id}#
  {step_seq}` PK — flag/handle only if a non-pipeline writer ever
  needs re-run semantics (the pipeline commit path upserts, see
  Decisions; 0009-T8).
- Compaction captured-id check shares the `{pass_id}#{step_seq}` id
  space (0009-T6 carry F2, latent): `uncaptured_tier1` treats any id
  appearing in tier≥2 `source_ids` as captured
  (`compaction/check.rs:74-84`), and tier-2 rows also cite chronicle
  ids — a chronicle/summary id collision would wrongly mark a
  tier-1 row captured, starving 1→2 promotion. Disposition:
  document caller pass-id disjointness; fix candidate = match captured
  ids against the tier-1 own-id domain-namespaced.
- `queued_tracker` slot wiring deferred: `AssemblyInputs.queued_tracker`
  exists and assembly consumes it when present, but the wired turn
  fills slots via inputs, not the tracker handoff — injecting
  `QueuedTracker` into per-turn prompts is a future ticket (no Phase 5
  D-item defines it; 0009-T8 carry).
- First tagged-audience input source deferred: the assembly `audience`
  field is inert in the wired turn (V1 disposition, `pipeline/wiring.rs`)
  — audience-scoped rendering lands when a tagged input source does
  (no Phase 5 D-item defines it).
- Post-pass/pre-barrier failure leaves the staged txn open without
  `store.abort()` (0010-T3 M1, joint T2/T3 follow-up): a failure after
  the two-stage pass opens a staged txn but before the commit barrier
  mirrors the T2 precedent (tick driver) — faithfully replicated, both
  owe an abort-on-failure path.
- Event status column is event-only: the §9 mutators never write it
  (0010-T6 OQ-2; the 0008-D1/D2 freeze stands — the §9 mutator owes
  the column when a consumer needs it).
- Deadline derivation is triplicated (DAL + tick helper + batch helper
  — parity verified; dedup candidate, 0010-T6 MINOR-1) and pre-reads
  duplicate (list_threads ×2 per driver, LOD vs open-only; batch
  re-runs thread_clock/deadline_status — MINOR-2).
- Bookkeeping residuals (0010-T6 review): unused input carriers
  `window_increments`/`event_ids` (documented+pinned; a corrupt
  thread.progress row in-window would fail the driver for unconsumed
  data — revisit with a real consumer); `sweep_ran` flag unconditional
  (guard no-op indistinguishable); fulfillment evidence = condition
  tokens, not a cross-ref to the completion item (record-only).
- Edge-drift residuals (0010-T7): DRIFT_NOTE mirrored as SQL literal
  (acknowledged in code, seam-covered); PRE-EXISTING
  valid_segment/identity word-segment duplication (future cleanup
  ticket); drift strength floor not enforced (T7a review N3 — decide
  floor-vs-none when drift becomes player-visible).
- Stage-6 T6 recomputation wording differs from the T8 brief (coder-
  pinned, verified byte-identical behavior; 0010-T8 NIT-2 — wording
  alignment only).
- Schedule pred/scope state predicates are NOT evaluated: `pred.*`
  prereqs and scope conditions route through as GM-visible flags
  (0010-T9 OQ-T9-1). A baseline-registered state store would let T9+
  evaluate them; resource-substitution proposals are flag-only for the
  same determinism reason (OQ-T9-3 — deterministic code cannot choose
  substitutes; baseline-registered substitution rules would enable
  proposals).
- Pause durability open (0010-T9 reviewer residual): abort-on-pause vs
  commit-on-pause is an unresolved follow-up ticket; the PC-attended
  Active-arc proxy is coarse (T12 refinement candidate); the §3b
  wiring txn-aware upsert fix is out of scope there.
- Chapter two-phase ref orphan window (0010-T11 N-3): a failure
  between the two ref-writing phases can orphan the first ref until
  the next pass.
- Simulation test/purity residuals (0010-T13 reviewer observations):
  `approval_reason`'s routed branch (player_adjacent ⇒ pause) has no
  direct pin anywhere in the suite (T9b-era gap; future-ticket
  candidate if routed player_adjacent pauses become product-relevant);
  pre-existing `#[allow(clippy::too_many_arguments)]` cluster
  (simulation/batch.rs, schedule.rs ×2, tick.rs — tick.rs carries the
  required explanatory comment) predates Phase 6; zero new `#[allow]`s
  were introduced.
- RO MCP readers can only ever see `main` (task 0013-T2 finding):
  checkout state is not persisted in the store file, so production story
  visibility needs HEAD persistence, a `--branch` flag on the MCP
  servers, or a publish step in product code; the test-side publish (the
  T2 resolution) is sufficient for the story tier's consultation-level
  assertions — the product question stays OPEN.
- Live-LLM story calibration (endpoint + model frozen per 0013-T4 D8 —
  llama-swap @ localhost:9931/v1 serving Qwen4-35B-A3B-abliterated-
  Mix-31G, thinking model): latest calibration is run #2 (task 0015
  T5, 2026-12-21, after the structured-ID contract landed). Run #1's
  failure mode — over-called tools against run-total budgets, 3 of 6
  mirrors (S1/S4/S5) ending ToolBudgetExhausted on tracker_read calls
  burned by guessed invalid three-segment IDs — is PARTIALLY
  eliminated: both S1 mirrors now end SceneComplete (the smoke run
  logged only two non-fatal tool/ID errors), but S4/S5 still end
  ToolBudgetExhausted, S6 hit an endpoint-side 500 on a truncated
  tool-call JSON, and S2 ends named but misses its lore-consult pin.
  Cross-run instability is demonstrated on record (the exhaustion set
  moved; failure shapes vary), meeting the 0013-T6 D2 bar for the
  softening path (trace-level pins) — but a single re-run does not
  authorize blanket softening, and the persistent S4/S5 exhaustion
  argues for scenario-level treatment. OPEN: the pin/budget decision
  (candidates: tracker-ID format guidance in the GM prompt, budgets
  calibrated to observed call rates, D2 trace-level pins). The
  structured-contract direction (game_system.md §6.6/§8.2) landed in
  task 0015. Evidence limit: the run-log surface is termination lines
  only, so per-mirror tool-call rates are not observable.
- Endpoint robustness for malformed tool calls (task 0013-T6b S6
  mirror): the frozen endpoint rejects truncated tool-call JSON with
  HTTP 500 ("Failed to parse tool call arguments as JSON:
  parse_error.101 ... unexpected end of input") before the harness's
  malformed-args synthesis path can see it — the story driver asserts
  non-2xx as a hard failure by design. Open: should the endpoint pass
  malformed tool_calls through as a 200 for harness degradation, or
  should the driver treat 5xx as transport degradation?