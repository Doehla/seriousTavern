# Serious Tavern — Game State & Context Management System

**Status: design complete** (2026-12-11; sections T1–T7 all landed and
user-signed-off). This living document is the authoritative design record
for the game-state & context-management system; implementation phasing
lives in §10.

Companion state: the Decisions log in `docs/architecture.md` (adoption
records for the foundational choices this design rests on).

## 0. Product model & ground rules

- **Who plays:** a single human player with an AI/LLM game master (GM).
  One "game" containing a small number of "campaigns", spanning years of
  storytelling in one defined universe.
- **Division of authority:** the AI proposes every change via tools;
  deterministic code validates and applies (`request → validate → apply`).
  Code owns state; the AI never writes state directly.
- **Scale target:** millions of chat points, near-infinite arcs, years-long
  play. Memory, recall, and context assembly are first-class design
  problems, not afterthoughts.
- **LLM access:** SillyTavern-style configurable model connections/profiles
  per tooling need (presently separate models for narration, embeddings,
  summarization; self-hosted or web). Tooling is wired to role profiles.
- **Persistence:** multi-store by design — multiple LOGICAL stores
  (relational state, chronicle, graph, vector) in ONE physical versioned
  DoltLite file (§1.7); vec1 replaces a separate vector store. Store
  selection matrix & rationale: §6.3. Schema versioning + migrations from
  day one (§1.8).

## 1–2. Foundations (T1 — complete)

The foundation every subsystem builds on: identity, canonical state,
history, visibility, versioning, and migrations. Later sections inherit
these rules and extend them only by adding domains/kinds (§1.2) or
passes (§9) — never with parallel mechanisms.

### 1.1 Design principles

- **AI proposes; code disposes.** Every state change originates as an AI
  tool proposal; deterministic code validates and applies it
  (`request → validate → apply`, §0/§8). Code owns state; the AI never
  writes state directly.
- **One canonical record.** A story's branch state in the shared
  campaign database is the single canonical mutable record for that
  game (§1.3); the chronicle is the single immutable log (§1.5). No
  dual records, no second source of truth — materialization exists
  precisely to kill the "baseline's Amelia vs the story's Amelia"
  conflict.
- **Event sourcing.** History is an append-only chronicle; current state
  is a derived projection, rebuildable from it (§1.5). Projections are
  disposable; the log is authoritative.
- **Deterministic identity.** Event ids are deterministic
  (`(pass_id, step_seq)`, §9.1); replay/recovery identity keys on
  content hashes (`dolt_hashof_table`, stable across processes), never
  DoltLite commit hashes (nondeterministic — §9.2).
- **Stable references.** Everything is referenced by stable namespaced
  ID (§1.2) — never array indices or positions.
- **Versioned by default.** State changes are staged then committed
  atomically at checkpoint barriers (§9.2); the user-facing vocabulary is
  git-flavored (tag = save, branch = what-if fork, rewind/regenerate =
  recovery ops — §1.7).
- **Visibility is cross-cutting.** Every entity and event carries
  GM-only vs player-facing visibility (§1.6); nothing is secret by
  omission.
- **Minimal footprint.** One backend process; one shared versioned
  campaign database (§1.3, §6); the `doltlite` crate is the sole new runtime
  dependency (rationale in the Decisions log, docs/architecture.md);
  `imbl` is the pre-approved persistent structure for in-memory roots
  (§1.5).

Expressiveness check: every subsystem in §3–§5 is expressible on these
primitives — calendar/rules/lore as baseline content materialized at
creation (§1.3) with stable IDs (§1.2) and module handles (§3);
characters/orgs/inventory as entity records referencing catalog items
and typed edges by ID (§4); arcs/threads/clocks as state derived from
the chronicle (§1.5, §5); knowledge/reputation/protected lists as
derived state under the visibility layer (§1.6, §5, §7.1).

### 1.2 Stable namespaced IDs

Grammar **adopted** (user-confirmed 2026-12-11) and finalized here:

- **Form:** `<domain>.<kind>.<slug>` — three dot-separated segments
  (`char.npc.jane-doe`, `lore.item.silver-key`, `item.catalog.ration`,
  `event.scheduled.harvest-fair`, `org.guild.thieves-market` …):
    - `domain` — registered subsystem namespace: `char`, `org`, `item`,
      `lore`, `loc`, `scope`, `rule`, `event`, `arc`, `thread`, `belief`,
      `rep`, `chapter`, `prompt`, `profile`, `save`. Domains are
      extensible by registration; existing domains are never repurposed.
    - `kind` — entity class within the domain (`npc`/`pc` under `char`;
      `catalog`/`owned` under `item`; `scheduled` under `event`; …).
    - `slug` — kebab-case identifier, unique within `(domain, kind)`.
- **Validation:** each segment matches `^[a-z][a-z0-9_]*$`, except
  `slug`, which matches kebab-case `^[a-z][a-z0-9]*(-[a-z0-9]+)*$`;
  the triple `(domain, kind, slug)` is unique per campaign store.
  Validation runs at authoring/creation time and again at apply time.
- **Two grammars — per position** (sample-pack exercise 2026-12-19,
  game_system_gaps.md G-13; the crate-wide guard is
  `server/src/ids/identity.rs`): underscore is legal in word segments
  but illegal in kebab-case slugs, and the manifest's game slug is a
  word segment despite the "slug" name used elsewhere:

  | Position                                 | Grammar                                    | Example              |
  | ---------------------------------------- | ------------------------------------------ | -------------------- |
  | entity id `domain` + `kind` segments     | word segment `^[a-z][a-z0-9_]*$`           | `rule`, `tracker`    |
  | entity id `slug` segment                 | kebab-case `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` | `focused-item`       |
  | `kind` / `parent_kind` in content files  | word segment                               | `npc`, `metro`       |
  | manifest game slug (pack directory name) | word segment                               | `mage_the_awakening` |

- **Lifecycle:** assigned at authoring time (baseline content) or
  creation time (campaign content); **immutable once shipped** in a
  baseline and stable across campaign materialization — Game A and
  Game B materialize identical IDs. Campaign-created entities use the
  same grammar; code assigns the ID at creation (derived from the
  creating pass, §9.1). Renames are chronicle events, not ID changes.
- **Chronicle records are the exception by design:** event records are
  addressed by the deterministic system id `(pass_id, step_seq)`
  (§1.5/§9.1), not by the ID grammar — they are log entries, not
  referenced entities. Authored/planned events (calendar events,
  protected-list entries) are entities and use `event.*` IDs.
- **No positional references anywhere:** entity lists are never
  referenced by index/offset; order is either inherent (chronicle
  sequence, `step_seq`) or stored as an explicit ordered reference list
  of IDs.
- **Dangling-ID policy (two-pass resolve):** at apply time, a write
  whose references do not resolve is rejected by validation with the
  missing ID named; at load/rebuild time, pass 1 loads all entities and
  pass 2 resolves references, collecting unresolved ones into a
  GM-visible dangling-reference report — never silently dropped, never
  fatal to the loader. Retired content is tombstoned (§1.8); retired
  IDs are never reused, and references to tombstones are reported as
  "retired" (distinct from "missing").

### 1.3 Materialized story lifecycle

- Terminology (2026-12-12 amendment): the unit of play is a **story**
  (formerly "campaign"); the shared version-controlled store is the
  **campaign database**. References to "campaign" elsewhere in this
  document read in light of this.
- The shipped baseline (campaign template) is immutable and read-only.
  All games live in **one shared, version-controlled campaign
  database** (a single DoltLite file): the baseline is committed
  **once to the `main` branch** and never altered afterwards. This
  replaces copy-based materialization — starting a game copies no
  data; the git-style mechanics (§1.7) do the work.
- **Story = branch.** A story is a git-style branch cut from `main`
  of the shared database (which holds chronicle + derived state +
  graph tables + vec1 embeddings, §6): starting a story = branch off
  the baseline branch and check it out. From then on the story's
  branch state is the single canonical, mutable record for that game.
  This eliminates dual records
  ("baseline's Amelia" vs "the story's Amelia") that could feed
  conflicting inputs to the AI: exactly one canonical record per
  entity, and the baseline itself is never duplicated.
    - **No merge-back:** a story branch is "main" for that story —
      progress commits directly to it; nothing syncs back to the
      baseline branch.
    - **One active story:** the database has one HEAD; playing a story
      means its branch is checked out (single-writer discipline).
- **Shared presentation roots:** `assets/` — avatar/portrait images,
  voice samples: presentation assets stored content-hash-keyed at a
  shared root; assignment is state (a store record referencing the
  hash), pixels are assets (§4). `journal/` — append-only
  pass-journal sidecars (§9.2), stored content-hash-keyed at the same
  shared root. Content addressing dedupes identical files across
  stories; nothing is copied per story.
- **Story identity lives on the branch:** the branch name is the
  story's identity (slug grammar, §1.2); per-story metadata —
  identity, baseline provenance (the branch-point commit hash),
  selections (rule set, prompt configuration, calendar module,
  scene-tracker schema) — is recorded as manifest rows **on the story
  branch itself** (DoltLite versions table contents per branch, so
  each story carries its own manifest view and `main` stays clean).
  Stories are enumerated via the branch list (the `dolt_branches()`
  enumeration arrives with the store branch API); no registry
  table. The manifest table lives inside the database (versioned with
  it — no second record). Bootstrap-authored rows (`schema_version`,
  baseline provenance) live on `main` and reach stories via the commit
  tree; ref-index rows created during play are scoped to whichever
  branch was checked out when they were written — each story's saves
  and checkpoints live on that story's branch, and `main` is never
  touched by stories.
- **Game A / Game B:** branch from the same baseline branch (`main`)
  and diverge independently; a newer app version ships a newer
  baseline that only _new_ stories branch from — existing stories are
  never retroactively changed.
- **Provenance:** each story records the baseline version it was
  created from (branch-point commit hash + baseline content hash, in
  its manifest rows) — for migrations and "what's new" comparisons.
- The **creation flow** is a pass on the §9 pipeline spine (§9.4):
  branch → validate → apply, atomic with the chronicle's opening
  event (§1.4).

### 1.4 Story creation inputs & start message

- **Story creation inputs:** creating a story assembles it from
  baseline + player choices: baseline selection (provenance recorded),
  scope/setting declarations (calendar module, scope hierarchy), player
  character (persona) setup, avatar assets, rule-set selection,
  prompt-configuration selection, scene-tracker schema selection
  (default embedded, §6.1), and the story start message (below).
  The flow is a §9 pass (§1.3): branch off the baseline branch →
  validate → apply; every input is validated against the ID grammar
  and the baseline's manifest before the story's manifest rows are
  written and the branch committed.
- **Story start message:** the opening message that kicks off the
  world — sets the initial scene, tone, and narrative voice. Authored
  by the player/GM or AI-generated from story state and
  player-reviewed before use. Delivered once at story start
  (SillyTavern first-message lesson: the opening defines style/length
  more than anything else). Opening variants may exist as
  alternatives/branch points — what-if branches from the opening
  checkpoint (§1.7). Seeds the initial scene-tracker state (§6.1) and
  the chronicle's opening event (§1.5) — the first record of the
  story's history.

### 1.5 Event chronicle & event sourcing

- **Append-only chronicle.** The chronicle is the immutable event log —
  the audit trail and recall source for the whole game (§0). Current state
  is a derived projection, rebuildable from the log (§1.1): projections are
  disposable, the log is authoritative. The chronicle is physically never
  deleted; immutability is a hard invariant (§9.2).
- **Settled record schema** (incremental-by-design): every record
  carries `{id, day/date, scope, type, payload, visibility, provenance}`.
    - `id` — deterministic `(pass_id, step_seq)` (§9.1), not an ID-grammar
      entity id (§1.2);
    - `day/date` — in-game calendar day (§3 calendar module); `scope` — the
      scope the event belongs to (§1.2 `scope` domain);
    - `type` — event kind, extensible by registration;
    - `payload` — the change itself;
    - `visibility` — GM-only vs player-facing (§1.6);
    - `provenance` — observed / simulated / authored (every write carries it).
      Records are indexed by `(day, scope, type)` for recall queries.
- **Rebuild strategy.** Rebuild derived state from the last checkpoint
  (§1.7) and replay only the divergent range; full replay from genesis is
  the last resort, not the norm (§9.2).
- **Failed passes never commit.** Stage-then-commit (§9.2) means a failed
  pass simply never reaches `dolt_commit` — DoltLite-native truncation; no
  rollback surgery on the log.
- **Runtime split.** A cheap runtime store holds ephemeral turn state;
  the campaign store holds the materialized working state (§1.3). Sync is
  transactional with event application: `request → validate → apply`
  (§0/§8) appends the event _and_ updates store records in one committed
  unit; content-hash-keyed assets and journal files (§1.3, §1.7) are
  immutable — they are only ever added by hash, never updated in place.
- **In-memory derived state.** `imbl` persistent structures back the O(1)
  in-memory derived-state roots; the store file remains the durable record
  (§1.7).

### 1.6 Visibility layer

- **Cross-cutting on every entity and event:** each carries a visibility
  tag — GM-only vs player-facing (§1.1). Nothing is secret by omission:
  hidden content is present and tagged, never absent (§1.1).
- **Consumers.** The layer drives hidden events, secret lore, belief
  disclosure, and post-tick report filtering (§5, §7.1): derived state and
  reports are filtered through visibility tags rather than storing
  parallel secret copies.

### 1.7 Checkpoint & snapshot mechanics (DoltLite)

- **DoltLite is the versioned-store foundation** (core T1 deliverable):
  the official dolthub Rust crate (beta; SQLite 3.55 base; prolly-tree
  storage). ONE file per campaign holds chronicle + derived state + graph
  tables + vec1 embeddings (§6). `doltlite` is the sole new runtime
  dependency (rationale in the Decisions log, docs/architecture.md);
  `imbl` is for in-memory roots only (§1.5).
- **Stage-then-commit per §9.2:** _staged_ = SQL transaction + `dolt_add`
  staging; _committed_ = `dolt_commit` at checkpoint barriers — atomic and
  crash-safe (spike-verified). Every pass declares its checkpoint: a
  DoltLite ref over the campaign store.
- **User-facing git vocabulary** (user-facing surface over this
  mechanism): _tag_ = save (a named immutable ref to a checkpoint),
  _branch_ = what-if fork, _rewind_ = move a ref back to a checkpoint +
  idempotent replay of the divergent event range, _regenerate_ =
  discard + re-invoke (bad-observation branch, §9.2). Forward navigation =
  replay of the divergent range.
- **Replay/recovery identity keys on CONTENT hashes** —
  `dolt_hashof_table`, stable across processes. DoltLite commit hashes are
  nondeterministic: never use them as identity (§1.1, §9.2).
- **Ref grammar (finalized):** refs extend §1.2 by adding kinds under the
  registered `save` domain — never a parallel mechanism:
  `save.checkpoint.<slug>` (pass checkpoint; slug derived deterministically
  from the pass id, §9.1, so checkpoint refs are reproducible across
  replay), `save.tag.<slug>` (a save — named immutable ref to a checkpoint),
  `save.branch.<slug>` (a what-if fork). Slugs and uniqueness follow §1.2
  validation rules; no positional references anywhere.
- **Shared-asset relationship:** `assets/` and `journal/` files (§1.3)
  live at shared content-hash-keyed roots; the store record references
  the hash — assignment is state, pixels are assets (§4). Content
  addressing dedupes identical files across stories; the shared campaign
  database is the single versioned unit (§1.3).
- **Constraints:** one write transaction touches one file-backed DB
  (ATTACH interop is read-mostly); format v12 is frozen-but-beta —
  exact-version readers; durable writes run ~1.6× slower than stock
  SQLite — immaterial at turn-based volumes.

### 1.8 Migrations & retirement

- **Schema versioning:** `schema_version` lives in the manifest (§1.3);
  migrations are an append-only single-step chain — never reuse retired
  IDs (§1.2).
- **Tombstones:** removed content is tombstoned (map in the store);
  references to tombstones are reported as "retired" — distinct from
  "missing" in the dangling-reference report (§1.2 policy).
- **Format tolerance:** tagged formats skip unknown fields (forward
  compatibility); too-new saves are refused cleanly with a named reason,
  never partially loaded.
- **Baseline provenance** for Game A/B divergence is already recorded per
  campaign in the manifest (§1.3).

## 3. World & lore (T2 — complete)

World-side subsystems: two-tier lore, the rule repository, the
campaign-defined scope hierarchy (locations), the pluggable calendar
module, and the event model (flags + dependency/scheduling data). All
of it builds on the §1 foundations — stable IDs (§1.2),
materialization (§1.3), the chronicle (§1.5), visibility (§1.6), the
DoltLite campaign store (§1.7) — with no parallel mechanisms; §3.7
demonstrates the §1.1 expressiveness check for every subsystem here.

### 3.1 Two-tier lore

Lore is content about the world: places, items, histories, customs,
secrets. Two runtime tiers, distinguished by _origin and mutability
policy_ — after materialization both tiers live as records in the
campaign store (§1.3); the tier is a field on the record, not a second
storage location.

- **Static tier — the universe's fixed points.** Ships with the
  baseline; materialized into the campaign at creation (§1.3) like all
  baseline content. Present in every story of the game; changed only by
  deliberate GM-directed edits — themselves AI proposals under
  `request → validate → apply` (§1.1) recorded in the chronicle (§1.5)
  — never by ordinary play.
- **Evolving tier — what play changes.** Relationships, territorial
  control, reputations, discoveries: campaign-mutable lore created and
  edited through play as proposals (§1.1), applied atomically with
  their chronicle events (§1.5).
- **"Versioned" means baseline packaging — never per-edit versioning**
  (user-confirmed). The lifecycle answers three questions:
    - _What ships:_ the baseline ships the static tier — immutable,
      read-only content (§1.3), committed to `main` once and branched
      per story at creation.
    - _What each app version adds:_ a new app version ships a new
      baseline with added/updated static lore; only _new_ campaigns
      materialize from it — in-progress campaigns are untouched (§1.3).
      Baseline provenance (which baseline a campaign was created from) is
      recorded in the manifest (§1.3, §1.8).
    - _What play evolves:_ the evolving tier — per-campaign records in
      the campaign store, diverging independently per campaign (Game A /
      Game B, §1.3).
- **Lore records.** `lore.*` IDs (§1.2 — e.g., `lore.item.silver-key`;
  kinds such as `entry`/`item`/`topic` registered per baseline). Each
  record carries body/payload, scope/location anchors (§3.3), a
  visibility tag (§1.6), and a tier marker (static/evolving). Secret
  lore is present and tagged GM-only — never absent (§1.1, §1.6).
- **Storage.** Lore rows are tables in the campaign store (§1.7);
  baseline provenance distinguishes materialized-static from
  campaign-authored records (§1.3).

### 3.2 Rule repository

Rules are **versioned baseline data modules** shipped with the
baseline and materialized with the campaign like all baseline content
(§1.3). Rules are data records in the campaign store (§1.7), not code
paths: code provides the evaluation machinery, rules declare content.

- **Rule content kinds** (kinds under the registered `rule` domain,
  §1.2):
    - _Check rules_ (`rule.check.*`) — dice rolls, skill checks, opposed
      rolls: what is rolled, against what, with which modifiers.
    - _Hard-stat trackers_ (`rule.tracker.*`) — tracked stats that feed
      checks; code owns stat state (§1.1), rules declare what is tracked.
    - _Resolution procedures_ (`rule.procedure.*`) — ordered resolution
      steps for conflicts and complex outcomes.
- **Modules are records:** `rule.module.<slug>` groups rules under a
  named set (combat, exploration, …); every rule record references its
  module by stable ID. Module membership is data (a referencing field),
  never positional order (§1.2).
- **Selection + extension:** at creation the player selects rule
  modules (§1.4 — rule-set selection; recorded in the manifest, §1.3);
  selected modules materialize into the campaign store. Campaigns may
  **extend** with campaign-authored rules using the same grammar
  (§1.2 lifecycle — code assigns IDs at creation); extensions carry
  campaign provenance (§1.3) so baseline and campaign rules remain
  distinguishable.
- **References are stable IDs, never positional** (§1.1, §1.2): a
  check referencing a tracker or another check names `rule.*` IDs; the
  two-pass dangling-ID policy (§1.2) applies at apply time and at
  load/rebuild. In-pack `refs` entries also double as materialization
  order edges: entries must form a DAG under in-pack refs, and a cyclic
  ref set fails story materialization with a named `Invalid` listing
  the stuck ids (sample-pack exercise 2026-12-19, game_system_gaps.md
  G-18). Keep semantic cross-references out of `refs` unless they are
  genuine ordering dependencies.
- **Versioning:** rule modules ship and version with the baseline's
  migration chain (§1.8) — again baseline packaging, no per-edit
  versioning (§3.1).
- **Consumption:** the AI-GM fetches applicable rules via tools (§8)
  and performs checks under them; code owns dice and stat state
  (§1.1 — AI proposes, code disposes).

### 3.3 Locations & scope hierarchy

Location is a **campaign-defined scope hierarchy expressed as data** —
data, not schema. Campaigns declare their own scope kinds and labels at
creation (§1.4 — scope/setting declarations); the hierarchy is stored
as records in the campaign store (§1.7).

- **Scope kinds are declared data:** each campaign declares its scope
  kinds and labels (fantasy: plane → world → region → settlement →
  site; sci-fi: sector → planet → settlement → …). Kind declarations
  reference their parent kind by stable ID — the hierarchy tree is
  data, never hard-coded.
- **Scope instances are records** with `scope.*` IDs (§1.2 — e.g.,
  `scope.plane.materi`, `scope.settlement.tharren`), each referencing
  its parent scope instance by ID.
- **Entities/events anchor to scopes via stable IDs:** characters,
  orgs, items, and events reference the scope/location they belong to
  by ID — the §1.5 chronicle record schema already carries a `scope`
  field. Queries like "everything in scope X" are indexed lookups on
  the store, never positional tree walks (§1.2).
- **Cross-scope travel is data, not code:** travel between scopes
  (planes, planets) is governed by rule modules (§3.2) — travel rules
  declare gates, conditions, and costs as data records referencing
  `scope.*` and `rule.*` IDs. Code evaluates; rules declare.
- **Validation:** scope declarations are creation inputs (§1.4) —
  validated against the ID grammar and the baseline's manifest before
  materialization completes.

### 3.4 Calendar module

The calendar system is a **pluggable module**: a standard handle
surface that all calendar-dependent functionality depends on, with
concrete systems as declared implementations of that surface.

- **Standard handle surface** (the contract every implementation
  provides):
    - _Structure declaration_ — epochs, weeks, months, years, day
      length; declared as data, not hard-coded cycles.
    - _Date arithmetic_ — add/subtract/compare dates in the declared
      structure; duration arithmetic respects declared month/week
      lengths.
    - _Day-rollover detection_ — decides when an in-game day ends; this
      is the day-rollover tick trigger (§7.1).
    - _Formatting/rendering_ — in-fiction and player-friendly renderings
      of a date.
    - _Festival/hook points_ — declared named dates that other systems
      (events, §3.5) anchor to.
- **Declared implementations.** Concrete calendars are declarations/
  implementations registered against the surface. **Default: 7-day
  week, 12-month system**, shipped with the baseline. Fantasy calendars
  are alternative declarations/implementations of the same surface —
  consumers never special-case a concrete calendar.
- **Selection + storage.** The selected calendar module is recorded in
  the manifest (§1.3 — manifest selections; chosen at creation, §1.4);
  the module's declared structure lives as records in the campaign
  store (§1.7). Calendar content uses a registered domain — `cal.*`
  (added by domain registration, §1.2 extensibility; e.g.,
  `cal.module.standard-7-12` for the default).
- **Consumers depend on the surface, never on a concrete calendar:**
  chronicle records carry `day/date` in the module's date type (§1.5);
  scheduled events (§3.5) store dates as module dates; the
  day-rollover tick (§7.1) asks the module when the day changes.

### 3.5 Event model & flags

Authored/planned events are **entities** with `event.*` IDs (§1.2 —
e.g., `event.scheduled.harvest-fair`; kinds such as `scheduled`
registered per baseline), distinct from chronicle records, which are
log entries addressed by `(pass_id, step_seq)` (§1.2, §1.5).

- **Event flags** — every event record carries:
    - _Player-agreed_ — settled by agreement of the player(s)/GM.
    - _Undecided_ — proposed, not yet settled; open for negotiation.
    - _World event_ — a world-level occurrence affecting scope-level
      state, not just one location.
    - _Hidden_ — storyteller-only. This flag **maps onto the §1.6
      visibility layer**: hidden is a GM-only visibility tag on the event
      record — nothing secret by omission; hidden content is present and
      tagged, never absent (§1.1, §1.6).
- **Day-scoped by construction:** event records carry the in-game date
  (module date type, §3.4) and a scope anchor (§3.3). Two query
  classes, both single-store (§1.7) with no parallel mechanisms:
  **history queries** ("what happened on day N in scope S", "all
  events of type T this week") are served by the §1.5 chronicle
  `(day, scope, type)` index; **schedule queries** over planned events
  (records carrying `scheduled_date`, §3.6) are event-table lookups in
  the campaign store.
- **Storage + lifecycle:** event records are tables in the campaign
  store (§1.7); when an event fires or changes, the resulting state
  change is a chronicle event (§1.5) applied via `request → validate →
apply` (§1.1). Dependency/scheduling metadata (§3.6) hangs off the
  event record as data, so the simulation loop (§7) reasons about
  scheduled events without parsing prose.

### 3.6 Event dependencies & scheduling data

Scheduled events carry dependency/scheduling metadata so the
simulation loop can detect when a scheduled event stops making sense
(e.g., supply line disrupted → a construction completion date must
shift). This section defines the **data shape**; the adjustment
_algorithm_ is T6 (§7.2 — schedule adjustments: propose → GM applies).

- **Scheduling fields** on an event record:
    - `scheduled_date` — the target in-game date, in the calendar
      module's date type (§3.4);
    - `window` — optional earliest/latest acceptable dates, same date
      type;
    - `status` — derived from the flags (§3.5): agreed vs undecided.
- **Prerequisites** — a list of conditions that must hold for the
  event to proceed, each referenced by stable ID (§1.2), never
  positional:
    - references to other events (`event.*` IDs — "happens after X");
    - references to state conditions (state predicates by ID — "supply
      line intact"); state predicates and resource classes are
      baseline-registered domains (`pred`, `resclass`) via the §1.2
      registration clause (the mechanism `cal` uses, §3.4). These
      domains are baseline-only: the pack format has no declaration
      surface for `pred.*`/`resclass.*` records, packs cannot extend
      them, and a pack-authored prereq referencing one dangles —
      fatal at story creation under the §1.2 dangling policy. Pack
      content can only express `event.*` prereqs and `item.catalog.*`
      resource requirements (sample-pack exercise 2026-12-19,
      game_system_gaps.md G-19);
    - references to scope/location state (§3.3 — "the region is
      contested").
- **Resource requirements** — a list of required resources, each an
  `item.*` reference (§1.2) with quantity, or a `resclass.*` reference
  (registered in §3.6 above); code owns resource state (§1.1).
- **Cascade consumption (T6):** the day-rollover tick (§7.1) and the
  simulation loop (§7) read these fields to detect broken
  prerequisites and propose schedule adjustments — proposals flow
  through `request → validate → apply` (§1.1) and §7.2's propose → GM
  applies flow. §3 defines what is stored, not how adjustments are
  computed.
- **Storage:** dependency/scheduling fields are columns/records in the
  campaign store's event tables (§1.7); references resolve under the
  §1.2 dangling-ID policy.

### 3.7 Expressiveness check (§1.1)

Every §3 subsystem maps cleanly onto §1 primitives — no parallel
mechanisms:

- **IDs:** lore, rules, scopes, and events all use the §1.2 grammar
  with registered domains (`lore`, `rule`, `scope`, `event`) plus the
  registered `cal` (§3.4) and `pred`/`resclass` (§3.6); `loc` stays
  registered-but-unused — locations are expressed as `scope` instances
  (§3.3); stable references only, no positional references anywhere
  (§1.2).
- **Materialization:** baseline static lore (§3.1) and selected rule
  modules (§3.2) ship with the baseline and materialize into campaigns
  at creation (§1.3, §1.4); baseline provenance is recorded in the
  manifest (§1.3, §1.8).
- **Storage:** all §3 data — lore rows, rule modules, scope trees,
  calendar declarations, event records, dependency fields — lives as
  tables/records in the single DoltLite campaign store (§1.7); no
  second store, no side files.
- **History:** event firing and schedule changes are chronicle events
  (§1.5) applied under `request → validate → apply` (§1.1); cross-day
  recall uses the `(day, scope, type)` index, never a second log.
- **Visibility:** hidden events and secret lore are §1.6 visibility
  tags on present records — nothing secret by omission (§1.1).
- **Modules:** calendar (§3.4) and rule modules (§3.2) are declared,
  selected-by-ID, extensible content — the same module pattern the
  foundations apply to prompts/profiles (§1.3 manifest selections),
  not bespoke subsystem code.

## 4. Entities (T3 — complete)

Character-side subsystems: character records, typed relationship edges,
organizations with a cohesion model, the item catalog vs owned inventory,
avatar/portrait assets, and voice samples. All of it builds on the §1
foundations — stable IDs (§1.2), materialization (§1.3), the chronicle
(§1.5), visibility (§1.6), the single DoltLite campaign store (§1.7) —
with no parallel mechanisms; §4.7 demonstrates the §1.1 expressiveness
check for every subsystem here.

### 4.1 Character records & layering

- **Records.** Every character is a record in the campaign store (§1.7)
  with a `char.*` ID (§1.2; kinds `npc`/`pc` registered). Baseline and
  campaign-created characters use the same grammar; code assigns IDs to
  campaign-created characters at creation (§1.2 lifecycle).
- **Two layers: baseline archetypes vs campaign records.**
    - Baseline archetypes ship packaged with the baseline — immutable,
      read-only content materialized into stories at creation
      (§1.3) like all baseline content; provenance recorded in the manifest
      (§1.3, §1.8).
    - The campaign record is the single canonical mutable record for that
      character in that game — one record, no dual records (§1.1): the
      layering kills the "baseline's Amelia vs the campaign's Amelia"
      conflict at the entity level.
    - **References, not duplication:** the campaign record _references_
      baseline entries by stable ID for immutable content (authored
      background, typical attire, archetype personality); mutable fields
      live on the campaign record. Deliberate GM-directed edits to baseline
      content are AI proposals under `request → validate → apply` (§1.1)
      recorded in the chronicle (§1.5) — the same lifecycle the static tier
      of lore uses (§3.1).
- **Field table.** Every character record carries these field groups;
  groups that reference other stores do so by stable ID, never by
  duplication:

    | Field group          | Fields                                                                                              | Notes                                                                                                                                 |
    | -------------------- | --------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
    | Basics               | name, age, gender, pronouns, species/race, titles/roles, occupation                                 | Baseline; name/title changes are campaign events (§1.5)                                                                               |
    | Appearance — short   | concise physical description for prose                                                              | Injected into narration context on appearance                                                                                         |
    | Appearance — long    | detailed physical description for image generation                                                  | Feeds avatar/portrait image-gen prompts (§8.1); distinct from the prose-short form                                                    |
    | Attire               | typical attire (baseline reference); current outfit (campaign state)                                | Current outfit feeds the scene tracker (§6.1)                                                                                         |
    | Personality          | traits, temperament, values, motivations                                                            | Motivations are core; drive simulation behavior (§7)                                                                                  |
    | Speech               | speech patterns, register, vocabulary, verbal tics                                                  | Conditions narration; pairs with voice samples (§4.6)                                                                                 |
    | Interests            | hobbies, likes/dislikes, goals-adjacent preferences                                                 | Drive NPC choices during simulation ticks (§7)                                                                                        |
    | Background           | authored history and backstory                                                                      | Baseline reference; campaign events append chronicle-linked entries (§1.5)                                                            |
    | Rule-system scores   | stat/skill values keyed by `rule.tracker.*` IDs (§3.2)                                              | Present when a rule module is selected (§3.2); `rule.check.*` consume scores by stable ID; code owns resolution and stat state (§1.1) |
    | State                | current location (`scope.*` ID, §3.3), health/conditions, status flags (dead, imprisoned, missing…) | Campaign state; changes are chronicle events (§1.5)                                                                                   |
    | Secrets & boundaries | secrets, taboos, will/won't behaviors                                                               | Each carries a §1.6 visibility tag — GM-only secrets are present and tagged, never absent (§1.1); feeds knowledge & belief (§5)       |
    | Relationships        | typed edges (§4.2)                                                                                  | Referenced by edge ID, never duplicated in the record                                                                                 |
    | Inventory            | owned items (§4.4)                                                                                  | References into inventory records, not duplicated                                                                                     |
    | Reputation           | per-faction standing (§5)                                                                           | References §5 reputation by ID; seam only — T4 owns that system                                                                       |
    | Avatar               | avatar asset reference (§4.5)                                                                       | Store record references a content-hash-keyed asset (§1.3)                                                                             |
    | Portrait image       | portrait asset reference (§4.5)                                                                     | UI pulls it and shows it next to text spoken by this character                                                                        |
    | Voice samples        | example-dialogue references (§4.6)                                                                  | Narration conditioning; retrieved on appearance                                                                                       |

- **Visibility is cross-cutting on fields.** Secrets/boundaries and any
  GM-only field carry §1.6 visibility tags; nothing is secret by omission
  (§1.1) — the layer filters what the player-facing surface sees, never a
  second stored copy.
- **State changes are events.** Every mutation to a campaign character
  field is an AI proposal under `request → validate → apply` (§1.1),
  applied atomically with its chronicle event (§1.5) in one committed
  unit.

### 4.2 Typed relationship edges

- **Edges are records**, not fields embedded in character records: each
  edge is a row in the campaign store's edge table (§1.7) with its own
  stable ID under the `rel` domain — registered via the §1.2 extensibility
  clause, the same mechanism `cal` (§3.4) and `pred`/`resclass` (§3.6)
  use (e.g., `rel.edge.alia-sworn-to-jane`; kinds registered per
  baseline). Character records reference their edges by ID (§4.1).
- **Edge fields:**
    - _endpoints_ — `from`/`to` referencing `char.*` or `org.*` IDs, with
      **direction** recorded: directed edges (one-way: vassal→liege,
      lover→beloved) vs symmetric edges (siblings, treaty partners);
    - _kind_ — the relation type (family, ally, rival, employer, creditor,
      …), registered data, extensible by registration — never hard-coded;
    - _strength_ — graded intensity of the tie (numeric/level);
    - _evolution_ — a time series of kind/strength changes with in-game
      dates in the calendar module's date type (§3.4), so ties drift and
      decay over play and the history of a relationship is queryable;
    - _believed-by_ — whose knowledge of the edge this is: the set of
      `char.*`/`org.*` IDs that believe the edge holds, optionally pointing
      at a `belief.*` record (§1.2 registers `belief`; the belief system
      itself is owned by §5 — §4 stores only the pointer). This ties into
      §1.6 visibility: the edge record carries its own visibility tag, while
      believed-by is per-witness knowledge — an NPC can act on a relationship
      that isn't true, because truth lives in the edge and belief in the
      witness.
- **Derivable views.** Relationship lists, family trees, and diplomacy
  webs are _derived views_ computed over the edge table by graph
  traversal — never stored separately, never a second record. The edge
  table is plain SQL in the store (endpoint columns, kind, strength),
  which supports the adopted traversal pattern: recursive CTEs over plain
  SQL (the SqliteGraph pattern, §6 — user-confirmed 2026-12-11; query
  mechanics are elaborated in T5). The data model here guarantees only that edges are
  addressable by stable ID, typed, and traversable.
- **Mutations are events.** Edges are created/updated/retired as chronicle
  events under `request → validate → apply` (§1.1, §1.5); retired edges
  are tombstoned (§1.8) and references to them report as "retired",
  distinct from "missing" (§1.2 dangling-ID policy).
- **Anchoring.** Edges may anchor to scopes via `scope.*` references
  (§3.3 — "this feud belongs to region X"), consistent with §3.3's
  entity-to-scope anchoring; indexed lookups, never positional walks.

### 4.3 Organizations & cohesion

- **Org records.** Organizations are records with `org.*` IDs (§1.2;
  kinds registered per baseline — guild, faction, cult, company…) stored
  in the campaign store (§1.7), with the same two-layer pattern as §4.1:
  baseline org archetypes ship packaged; campaign records are the
  canonical mutable record and reference baseline entries by stable ID —
  references, not duplication.
- **Fields:** name; purpose/mandate; structure — leadership and offices
  as references to `char.*` IDs (§4.1); membership — a list of `char.*`
  IDs, an explicit ordered reference list, never positional (§1.2); scope
  anchor (`scope.*`, §3.3); visibility tag (§1.6). Orgs participate in
  relationship edges as endpoints (§4.2 — diplomacy webs).
- **Cohesion model** — an org acts as a coherent agent only to the extent
  it is cohesive. The model is defined here as stored inputs plus
  observable outputs; the computation mapping inputs to output is
  simulation-side (§7):
    - _Inputs (all stored as data, all references to existing records):_
      leadership quality (references to leader `char.*` records and their
      rule-system scores, §3.2/§4.1); resource stock (references to
      `item.catalog.*` entries with quantities — the same references §3.6
      resource requirements use); internal conflict (edge records of
      discord/hostility kinds among member `char.*` IDs, §4.2); external
      pressure (chronicle events and scope-state references, §1.5/§3.3);
      reputation (§5 — seam only: cohesion reads per-faction standing by
      `rep.*` ID; T4 owns the reputation system, §4 defines nothing of it).
    - _Observable outputs:_ a cohesion level/score (e.g., cohesive →
      strained → fractured) that is campaign state — its current value is
      stored, and changes are chronicle events (§1.5). Consumers: the
      simulation loop (§7) reads cohesion to decide how an org acts
      (cooperative org vs disorganized rabble) and how it responds to player
      actions; the AI-GM reads it as context.
- **No second mechanism:** cohesion adds no new entity kinds beyond its
  output value — every input is a reference to records already defined
  here or in §3/§5.

### 4.4 Item catalog vs owned inventory

- **Two layers, same pattern as §4.1/§4.3:** the baseline **item
  catalog** (`item.catalog.*` — immutable, ships with the baseline,
  materialized at creation, §1.3) vs campaign **owned inventory**
  (`item.owned.*` — mutable records). Both kinds are the registered
  `catalog`/`owned` kinds under `item` in the §1.2 grammar.
- **Catalog entries** carry name, description, category, a resource-class
  reference (`resclass.*`, §3.6), and authored properties. Baseline
  provenance distinguishes materialized entries (§1.3); catalog entries
  never change mid-campaign.
- **Inventory entries reference the catalog by stable ID:** each
  `item.owned.*` record carries an `item.catalog.*` reference + quantity +
  owner (`char.*` or `org.*` ID) + a location anchor (`scope.*`, §3.3).
  Quantity and location are campaign-mutable fields; the referenced
  catalog entry is immutable.
- **Consistency with §3.6:** event resource requirements reference
  `item.*` IDs with quantity or `resclass.*` — the same `item.catalog.*`
  namespace inventory entries reference, so dependency/scheduling checks
  (§3.6) resolve against the same records the inventory reads. One item
  namespace, no parallel catalogs.
- **Mutations are events:** acquisition, consumption, transfer, and
  loss are chronicle events under `request → validate → apply` (§1.1,
  §1.5); code owns resource state (§1.1), the inventory stores ownership.

### 4.5 Avatars & portraits (asset mechanism)

- **Assignment is state; pixels are assets** (§1.3, §1.7): asset files
  live at the shared content-hash-keyed `assets/` root (§1.3); the store
  record (the character field) references
  the hash. Snapshots are content-addressed, so unchanged image files
  dedupe across checkpoints (§1.7).
- **Avatar** — a character's representative image; every character
  (npc and pc) can carry one. Presentation layer, not authoritative
  state; kept consistent with the appearance descriptions (§4.1).
- **Portrait image** — the record field the UI pulls and displays next to
  the character's spoken text. Same asset mechanism as avatars; portraits
  can also be generated from the long appearance description via the
  image-generation module (§8.1) — generation produces a new
  content-hash-keyed asset; the assignment remains a store record.
- **Lifecycle:** assets are only ever added by hash, never updated in
  place (§1.5); the shared campaign database is the versioned unit
  (§1.3, §1.7), so avatar/portrait assignments rewind, branch, and
  tag with the rest of state (§1.7).

### 4.6 Voice samples

- **What they are:** short authored example dialogue per character
  (SillyTavern `mes_example` lesson) used to condition the narration model
  on that character's speaking style — they pair with the speech-patterns
  field (§4.1) and feed the same narration context on appearance.
- **Where they live:** per §1.3, voice samples are presentation assets —
  files at the shared content-hash-keyed `assets/` root; the assignment
  (which samples belong to which
  character) is a store record on the character in the campaign layer,
  referencing the hashes (§4.5's mechanism applies verbatim).
- **Retrieval, not context bloat:** samples are retrieved on appearance
  rather than kept hot in context (§6 — recall pipeline); they condition
  narration style and are never treated as authoritative state.

### 4.7 Expressiveness check (§1.1)

Every §4 subsystem maps cleanly onto §1 primitives and §3 anchors — no
parallel mechanisms:

- **IDs:** characters, orgs, and items use the §1.2 grammar with the
  registered `char`/`org`/`item` domains (kinds `npc`/`pc`, `catalog`/
  `owned`, …); relationship edges use the `rel` domain registered via the
  §1.2 extensibility clause — the same path `cal` (§3.4) and
  `pred`/`resclass` (§3.6) took; believed-by points at `belief.*` records
  §5 will own; stable references only, no positional references anywhere.
- **Layering:** baseline archetypes, org archetypes, and the item catalog
  ship packaged and materialize at creation (§1.3, §1.4); campaign
  records are the single canonical mutable record per entity and
  _reference_ baseline entries by ID (§1.1 — no dual records); baseline
  provenance is recorded in the manifest (§1.3, §1.8).
- **Storage:** all §4 data — character fields, edge rows, org records,
  inventory entries, asset assignments, voice-sample assignments — lives
  as tables/records in the single DoltLite campaign store (§1.7);
  relationship views are derivable by recursive CTEs over plain SQL
  (SqliteGraph pattern, §6); pixels are content-hash-keyed assets in
  `assets/` (§1.3), assignment is state.
- **History:** every mutation to a character, edge, org, or inventory
  entry is a chronicle event applied under `request → validate → apply`
  (§1.1, §1.5); the chronicle remains the single immutable log.
- **Visibility:** secrets, GM-only fields, and hidden edges carry §1.6
  visibility tags on present records — nothing secret by omission;
  believed-by separates what is true from who knows it (§4.2, §5 seam).
- **Rule interlock:** character scores key on `rule.tracker.*` IDs and
  are consumed by `rule.check.*` from the §3.2 rule repository — entities
  plug into the rule system by stable ID, never by embedded logic.

## 5. Narrative state (T4 — complete)

The narrative layer records what the story is doing: long-term plot
arcs, short-term threads/quests with progress clocks and deadlines, the
knowledge/belief system ("who knows what"), and reputation/standing.
Everything here is **data shape only** — all §5 records are tables in
the single DoltLite campaign store (§1.7), every mutation is a chronicle
event applied under `request → validate → apply` (§1.1, §1.5), and every
record carries a §1.6 visibility tag. Simulation consumption (how ticks
adjust deadlines, how revelations are paced, how NPC decisions weigh
standing) belongs to §7/T6 — §5 defines what is stored, never how it is
computed.

### 5.1 Long-term arcs

- **Purpose.** Arcs are the long-term plot frame — storylines spanning
  many scenes and threads (`arc.plot.the-siege-of-redmere`-style IDs;
  the `arc` domain is registered in §1.2, kinds registered per baseline).
  They give the campaign a durable record of what the story is _about_,
  distinct from the per-commitment tracking of threads (§5.2).
- **Fields:**
    - _status_ — the arc's lifecycle state (proposed/active/resolved/
      abandoned — enum values registered per baseline); status changes are
      chronicle events (§1.5), never in-place field edits;
    - _stakes_ — what the arc is about: references to `scope.*` IDs
      (§3.3), `org.*`/`char.*` IDs (§4), and/or state conditions by `pred`
      ID (§3.6 registration) — never prose-only stakes;
    - _participants_ — explicit ordered reference lists of `char.*`/`org.*`
      IDs, never positional (§1.2);
    - _linked events_ — the arc's chronicle footprint: references to
      chronicle records by `(pass_id, step_seq)` (§1.2's chronicle
      addressing exception) and/or planned `event.*` IDs (§3.5) that serve
      as scheduled beats; "everything that advanced arc X" is a chronicle
      query, not a second list;
    - _scope anchor_ — optional `scope.*` reference (§3.3), the same
      anchoring pattern §4.2 edges use.
- **Visibility.** Arc records carry §1.6 visibility tags: GM-only
  scaffolding arcs are present and tagged, never absent (§1.1);
  player-facing arcs surface in reports filtered through §1.6 (§7.1).
- **Chapters seam (§7.3 — T6-owned).** Chapters — structural groupings
  of arcs/beats into playable units — are owned by §7.3/T6 and are not
  defined here. §5 defines only the seam: an arc record may reference a
  `chapter.*` ID (domain registered in §1.2) when one exists; T6 defines
  what a chapter is, how beats group into it, and how chapters pace
  simulation. No chapter mechanics live in §5.
- **Mutations are events.** Arc creation, status changes, participant
  joins/leaves, and stake updates are chronicle events under
  `request → validate → apply` (§1.1, §1.5); retired arcs are tombstoned
  (§1.8) and references to them report as "retired" (§1.2).

### 5.2 Threads & quests

- **Purpose.** Threads are short-term, player-facing commitments —
  quests, favors, investigations (`thread.quest.smuggler-run`-style IDs;
  the `thread` domain is registered in §1.2, kinds registered per
  baseline). Each thread carries a progress clock and, optionally, a
  deadline.
- **Fields:**
    - _objective_ — the completion condition: state conditions by `pred`
      ID (§3.6 registration), chronicle events that must occur, or both —
      machine-checkable, never prose alone;
    - _giver & participants_ — ordered reference lists of `char.*`/`org.*`
      IDs (§1.2, never positional);
    - _clock_ — a Blades-style progress clock, computable from the
      chronicle (below);
    - _deadline_ — optional, expressed through the §3.5/§3.6 scheduling
      mechanics (below);
    - _status_ — open/complete/failed/abandoned (enum registered per
      baseline); status changes are chronicle events (§1.5).
- **Progress clocks — computable from the chronicle.** A clock is
  `{size, filled}` — total segments vs filled — with no hidden mutable
  counter:
    - `size` is an authored constant on the thread record (set at creation;
      changes are chronicle events);
    - progress is recorded as chronicle events of a registered type
      (`thread.progress` — §1.5 types are extensible by registration),
      each carrying an **increment** — `(thread ID, segments gained,
evidence)` — never a cumulative snapshot; corrections and undo are
      recorded as further compensating events (a negative increment),
      never by rewriting the log;
    - the current `filled` value is a **derived projection**: the sum of
      segment increments across the thread's linked progress events —
      rebuildable from the log (§1.1 event sourcing); the materialized
      value is disposable, the log is authoritative;
    - every filled segment therefore carries provenance into a chronicle
      record — no counter the log cannot explain.
- **Deadlines via §3.5/§3.6 mechanics.** A deadline reuses the §3.6
  scheduling-field shape (`scheduled_date` + `window`, in the calendar
  module's date type, §3.4) as data on the thread record, or links to a
  planned `event.*` record (§3.5) whose date serves as the deadline —
  referenced by stable ID, never embedded. Deadline status (on-track vs
  overdue) is a derived view computed against the current in-game date;
  the comparison and adjustment algorithms belong to §7.2 (T6) — §5
  stores the data, not the computation.
- **Mutations are events.** Thread creation, progress, completion,
  failure, and deadline changes are chronicle events under
  `request → validate → apply` (§1.1, §1.5); retired threads are
  tombstoned (§1.8), references report as "retired" (§1.2).

### 5.3 Knowledge & belief

- **Purpose.** Belief records are per-character and per-org epistemic
  state — "who knows what" — the mechanism that keeps NPCs from acting
  on secrets they never learned and paces hidden-event revelation
  (§1.6 consumers; §7.1 report filtering). The `belief` domain is
  already registered in §1.2 (§4.2 stores only pointers to belief
  records; §5 owns the records).
- **Record shape.** Each `belief.*` record carries:
    - _subject_ — what is believed: a chronicle record reference
      (`(pass_id, step_seq)`, §1.2's chronicle addressing exception), a
      relationship edge (`rel.edge.*`, §4.2), an entity (`char.*`/`org.*`/
      `item.*`), a reputation record (`rep.*`, §5.4), or a state condition
      by `pred` ID (§3.6) — belief is always anchored to something
      addressable;
    - _holder_ — the `char.*` or `org.*` ID whose epistemic state this
      is; org-level beliefs ("the guild knows the shipment was diverted")
      are first-class;
    - _stance_ — held/disbelieved/uncertain (enum registered per
      baseline);
    - _evidence_ — an ordered reference list of chronicle record ids
      grounding the belief, each carrying its own provenance tag
      (observed/simulated/authored, §1.5); evidence links are append-only
      — new evidence appends records or links, never edits old ones;
    - _scope anchor_ — optional `scope.*` reference (§3.3) — "known in
      region X" — the same anchoring pattern §4.2 edges use.
- **Truth vs belief.** The same split §4.2 applies to edges: truth
  lives in the referenced record (the event, the edge), belief lives in
  the holder record — an NPC can act on a false belief. §4.2's
  believed-by sets are query views over belief records whose subject is
  that edge (§4 stores the pointer, §5 owns the record; both resolve
  under the §1.2 dangling-ID policy).
- **Hidden-event revelation without retroactive edits.**
    - Hidden events exist as chronicle records tagged GM-only (§1.6; the
      §3.5 hidden flag maps onto that tag) — present and tagged, never
      absent (§1.1);
    - Revelation is **append-only**: a disclosure event appends a new
      chronicle record and creates/updates holder belief records pointing
      at the hidden event's id — the underlying record is never edited,
      so pacing is controlled solely by when disclosure is proposed (AI
      proposes, code disposes, §1.1);
    - Replay safety: belief state is a projection over an append-only
      record set (§1.5), so rewinding replays disclosure history exactly
      (§1.7) — no secret leaks through a partially replayed edit.
- **Disclosure state.** Belief records carry §1.6 visibility tags
  (GM-only vs player-facing), and telling is itself a chronicle event:
  a disclosure event names holder, subject, and recipient and applies
  under `request → validate → apply` (§1.1). Player-facing reports are
  filtered through these tags (§7.1) — no parallel secret copies (§1.6).
- **Mutations are events.** Every belief gain, loss, stance change, and
  disclosure is a chronicle event (§1.5); belief records live in the
  campaign store (§1.7) like every other §5 record.

### 5.4 Reputation & standing

- **Purpose.** Reputation records capture standing keyed by
  (entity, faction org) — how a `char.*` or `org.*` is regarded by a
  given faction (`rep` domain registered in §1.2). Reputation makes
  "the guild trusts you" a queryable fact, not prose.
- **Record shape.** One `rep.*` record per (holder, faction) pair:
    - _holder_ — the `char.*` or `org.*` ID whose reputation is at
      stake;
    - _faction_ — the `org.*` ID whose view is measured (§4.3 orgs);
    - _standing_ — a graded numeric score; the current value is a
      **derived projection** — a disposable materialized value (§1.1),
      recomputable from the recorded delta history;
    - _delta history_ — the chronicle events that moved standing, each
      with evidence (the causing chronicle record, `(pass_id, step_seq)`)
      and a provenance tag (§1.5) — no hidden counter the log cannot
      explain, the same principle as §5.2's clocks;
    - uniqueness: exactly one **live** record per (holder, faction) pair
      — a new faction is a new record, never a new field on an old one;
      a retired record is tombstoned (§1.8), and a later record for the
      same pair (e.g., a re-formed faction) takes a fresh slug — retired
      IDs are never reused (§1.2).
- **Visibility.** rep records carry §1.6 tags: GM-only records for
  hidden faction opinions; player-facing records surface what a
  character knows of their own standing. Belief about reputation is
  itself a belief: a character's belief about their standing is a
  `belief.*` record (§5.3) whose subject is a `rep.*` record — true
  standing and believed standing stay separate.
- **Cohesion seam (§4.3).** §4.3 defines cohesion as reading
  per-faction standing by `rep.*` ID; this section owns the reputation
  side of that seam: rep records are queryable by faction org id and
  the current standing projection is the input cohesion reads. The
  cohesion computation itself (inputs → level, e.g. cohesive → strained
  → fractured) stays simulation-side per §4.3/§7 — §5 adds nothing to
  it and defines no new entity kinds (§4.3's "no second mechanism"
  clause).
- **Mutations are events.** Standing changes are chronicle events with
  delta + evidence under `request → validate → apply` (§1.1, §1.5);
  retired reputations are tombstoned (§1.8), references report as
  "retired" (§1.2).

### 5.5 Expressiveness check (§1.1)

Every §5 subsystem maps cleanly onto §1 primitives — no parallel
mechanisms:

- **IDs:** arcs, threads, beliefs, and reputations all use the §1.2
  grammar with registered domains (`arc`, `thread`, `belief`, `rep`);
  kinds register per baseline; `chapter.*` references point at the §7.3
  seam (T6-owned); stable references only, no positional references
  anywhere (§1.2).
- **Storage:** all §5 data — arc records, thread records, clock
  progress events, belief records, evidence links, rep records — lives
  as tables/records in the single DoltLite campaign store (§1.7); no
  second store, no side files.
- **History:** every mutation — arc status, thread progress, belief
  gain/disclosure, rep deltas — is a chronicle event applied under
  `request → validate → apply` (§1.1, §1.5); clocks, deadline status,
  and standing are derived projections rebuildable from the log
  (§1.1 event sourcing), never hidden mutable counters.
- **Visibility:** hidden-event revelation is append-only disclosure
  under §1.6 tags on records already present (§1.1; the §3.5 hidden
  flag maps onto that tag); belief and rep reports are filtered through
  the visibility layer (§1.6 consumers, §7.1) — no parallel secret
  copies.
- **§3 anchors:** deadlines reuse the §3.6 scheduling-field shape
  (`scheduled_date`/`window`) with the §3.4 calendar date type;
  completion conditions and arc stakes reference `pred` state
  conditions (§3.6 registration); scope anchors use `scope.*` (§3.3);
  scheduled beats are planned `event.*` records (§3.5).
- **§4 anchors:** §4.2 believed-by pointers resolve to belief records
  owned here (§4 stores the pointer, §5 owns the record); participants
  and faction endpoints are `char.*`/`org.*` references (§4.1, §4.3);
  reputation is the §4.3 cohesion input by `rep.*` ID — the seam is
  defined from both sides, and cohesion computation stays simulation-
  side.
- **No simulation:** §5 stores data shapes only — deadline-overrun
  detection, revelation pacing, NPC decisions weighing standing, and
  cohesion's consumption of reputation are §7/T6 concerns.

## 6. Runtime & memory (T5 — complete)

The runtime memory machinery: how millions of chat points (§0 scale
target) are stored, recalled, compressed, and assembled into GM
prompts without degrading. Everything below lives as records/tables in
the ONE versioned campaign store file (§1.7); mutations are chronicle
events (§1.5); visibility is tagged where applicable (§1.6); every
multi-step flow is stages on the §9 spine.

- **Subsection map:** §6.1 per-turn summary & scene-tracker pipeline;
  §6.2 prompt configurations & inspection; §6.3 store selection matrix
  (authoritative home of the store decision — §0 points here); §6.4
  recall & embedding pipeline; §6.5 memory compression/summarization
  tiers; §6.6 layered context assembly; §6.7 model connection profiles
  & role wiring.
- **Database-choice note (Data Bank lesson):** when selecting the
  database/stores (§6.3), ensure whole-document-style retrieval — what ST's
  Data Bank offers (querying large reference material on demand) — is
  handled inherently by what we already do (semantic lookup + recall over
  lore/chronicle/state), and packaged up from there. No separate document
  store; the retrieval pipeline is the single retrieval surface.
- **Three-way memory split:** fixed knowledge (rules/lore; semantic lookup),
  episodic history (similarity + recency retrieval), authoritative state
  (exact, injected verbatim every turn, never fuzzy-retrieved).
- **One file, many logical stores.** Authoritative state, the chronicle
  (§1.5), graph edges — separate `rel.edge.*` records (§4.2), never
  fields embedded in character records — and vec1 embeddings all live in
  the same versioned file (§6.3); "multi-store" means multiple LOGICAL
  stores, not multiple engines.
- **Retrieval is semantic, not keyword-triggered.** The pipeline decides
  relevance at runtime via embedding similarity rather than hand-tuned
  trigger keys (recorded decision; ST World Info contrast and revisit
  conditions: §6.4, Appendix B).

### 6.1 Per-turn summary & scene-tracker pipeline

After the GM processes a turn, its output passes through a two-stage
pipeline before returning control to the player:

1. **Summary model:** produces a user-facing summary of the turn, displayed
   underneath the GM output in the UI (SillyTavern/QVLink-style).
2. **Scene-tracker extraction:** a further summarization step produces a
   structured **scene tracker** (JSON), capturing time, location, weather,
   topics (topic/tone/theme), and physically-present characters with
   outfit and posture/interaction. The **default schema** is the
   user-approved JSON Schema below; the schema is **configurable in the
   UI** (select/customize; candidate schemas are validated as JSON
   Schema and versioned with saves).

    ```json
    {
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "SceneTracker",
        "description": "Schema for tracking roleplay scene details",
        "type": "object",
        "properties": {
            "time": {
                "type": "string",
                "description": "Format: HH:MM:SS; MM/DD/YYYY (Day Name). Use the date and time given in the story and advance them only as far as events imply; if unsure, keep the previous value."
            },
            "location": {
                "type": "string",
                "description": "Specific scene location with increasing specificity. Use only places named or clearly implied in the story."
            },
            "weather": {
                "type": "string",
                "description": "Weather outside and temperature, only if stated or clearly implied by the story; otherwise keep the previous value or write unspecified."
            },
            "topics": {
                "type": "object",
                "description": "Topic, tone, and theme of the current interaction",
                "properties": {
                    "primaryTopic": {
                        "type": "string",
                        "description": "1-2 word main topic of interaction"
                    },
                    "emotionalTone": {
                        "type": "string",
                        "description": "Dominant emotional tone of scene"
                    },
                    "interactionTheme": {
                        "type": "string",
                        "description": "Type of character interaction"
                    }
                },
                "required": [
                    "primaryTopic",
                    "emotionalTone",
                    "interactionTheme"
                ]
            },
            "characters": {
                "type": "array",
                "x-ztracker-idKey": "name",
                "description": "Only characters physically present in the current scene, by name.",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Character name as used in the story"
                        },
                        "outfit": {
                            "type": "string",
                            "description": "Clothing the story has explicitly stated this character is wearing right now. Keep earlier stated clothing unless the story changes it. Never infer clothing from typical attire or descriptions, and never add garments or accessories that were not stated. Write unspecified if not stated."
                        },
                        "postureAndInteraction": {
                            "type": "string",
                            "description": "What the character is physically doing right now, taken from the latest messages: position, action, and who they are interacting with, in one short phrase. Write unspecified if not stated."
                        }
                    },
                    "required": ["name", "outfit", "postureAndInteraction"]
                }
            }
        },
        "required": ["time", "location", "weather", "topics", "characters"]
    }
    ```

The tracker is queued as part of the next turn's context (the per-turn
state layer), ready when the player starts typing — inspired by
SillyTavern's zTracker, but a distinct mechanism.

Design properties:

- **Derived/ephemeral projection:** rebuildable from chronicle + entity
  state; authoritative state remains entity records + chronicle.
- **Feeds the simulation loop:** tracker time drives in-fiction time
  tracking and day-rollover detection; presence lists feed player
  anchoring and the tick's "who interacted with the player" tracking;
  topics feed recall salience.
- **Model roles:** summary and tracker extraction run on configurable
  model profiles (dedicated roles, or shared with the summarization role).
- **Orchestration:** expressed on the pipeline spine & recovery (§9) —
  this is the spine's first concrete consumer.

### 6.2 Prompt configurations & inspection

- **Prompt configurations:** named, versioned prompt templates per model
  role (narration, summarization, scene-tracker extraction, simulation
  passes, recall queries). Each template declares: slot/variable
  placeholders (PC state, scene tracker, rules, calendar-rendered date,
  lore excerpts…), ordered content blocks, injection positions (including
  a post-history "final instructions" slot — SillyTavern's Post-History
  Instructions lesson), and per-block token budgets. Prompt
  configurations bind to model profiles; campaigns select a configuration
  set at creation and may tune within guardrails.
- **Prompt inspection:** every assembled prompt is itemizable — the
  player/GM can view exactly what was sent to a model, per layer/block,
  with token usage (SillyTavern prompt-itemization lesson). Essential for
  debugging a multi-layer assembly pipeline.

### 6.3 Store selection matrix

Authoritative home of the store decision (§0 points here): per data
type, which mechanism in the ONE versioned DoltLite campaign file (§1.7)
holds it, and why. DoltLite was adopted 2026-12-11 after the verification
spike (Decisions log, docs/architecture.md); stock-SQLite interop via
ATTACH stays read-mostly.

- **Authoritative state → versioned SQL tables.** Entity/record tables
  (§4) are plain versioned tables in the campaign store: exact queries,
  referential integrity, native stage-then-commit. Rationale: state is
  authoritative and must be injected verbatim every turn (§6.6) — exact
  storage, never fuzzy; versioning comes free from DoltLite, so
  rewind/branch of state costs nothing extra (§1.7).
- **Chronicle → append-only versioned table.** Event records (§1.5) live
  in their own table indexed by `(day, scope, type)`; immutability is a
  hard invariant and failed passes simply never commit (§9.2).
  Rationale: append-only writes are exactly what DoltLite stages well;
  file versioning gives per-checkpoint history of the log itself.
- **Graph edges → edge table traversed by recursive CTEs (SqliteGraph
  pattern).** Edges are separate `rel.edge.*` record rows (§4.2 — not
  fields embedded in character records); traversal (family trees,
  diplomacy webs, relationship lists) runs as recursive CTEs/views over
  the plain SQL edge table — the SqliteGraph pattern, user-confirmed
  2026-12-11. Rationale: relationship data is relational (typed
  endpoints, strength, believed-by) and already in the store; a second
  graph database would be a second record. Derived views are never
  stored separately (§4.2).
- **Embeddings → vec1 vector index.** Each retrievable unit (chat point,
  lore excerpt, summary — §6.4/§6.5) carries its embedding in a vec1
  column. Rationale: vec1 is DoltLite's built-in vector index, so
  embeddings get versioning/rollback for free — rewind restores them in
  sync with the data they describe, no second store to keep consistent.
  Flat index suffices below ~512 vectors per hot-set (§6.4 scale notes).
- **Asset references → hash columns, pixels on disk.** `assets/` and
  `journal/` files are content-hash-keyed (§1.3, §1.7); store records
  reference the hash. Rationale: assignment is state, pixels are assets —
  content-addressed files dedupe across checkpoints; the store never
  holds binary blobs.
- **Single write path, one file per write.** All writes go through one
  write path: stage = SQL transaction + `dolt_add`; commit =
  `dolt_commit` at the pass's checkpoint barrier (§1.7, §9.2). The
  constraint is honored: one write transaction touches one file-backed
  DB — which is exactly why every logical store above is tables in the
  same file, not separate engines.
- **Schema versioning.** `schema_version` lives in the manifest (§1.3,
  §1.8); migrations are an append-only single-step chain; the
  scene-tracker schema versions with saves (§6.1).

### 6.4 Recall & embedding pipeline

Recall is the retrieval path for episodic history and fixed knowledge:
semantic (embedding-similarity) retrieval by default — not keyword-
triggered. Rationale (recorded decision): authors write lore once and
the pipeline decides relevance at runtime, instead of hand-tuning trigger
keys (SillyTavern's World Info instead uses keyword/regex triggers with
insertion order, position, probability, and recursion — Appendix B).
Revisit only if keyword-triggered injection proves necessary (e.g.,
precise mechanical rules that must fire on exact terms).

- **Pipeline shape (stages on the §9 spine).** Turn event → salience
  scoring → bucketing → compression check (§6.5) → scene-aware
  retrieval → ranked recall items for context assembly (§6.6). Each
  step is a named pure stage returning `(context, effects)` (§9.1);
  model calls are journaled effects (§9.2), recovery via the shared path.
- **Embedding generation.** New/changed retrievable units (chat points,
  lore, summaries §6.5) are embedded via the **embedding role profile**
  (§6.7) at write time, inside the same pass that stages the record —
  one write path (§6.3), embeddings versioned with the data (§6.3).
  Backfill/re-embedding is a scheduled pass, idempotent by content hash.
- **Salience scoring.** Deterministic first pass over candidates:
  recency decay, topic weight from the scene tracker (§6.1),
  protected-list/canon-anchor boosts (§7.1), relationship-strength
  signals (§4.2), player-attention signals (explicit recall requests).
  Salience is a derived score — stored as a column on the record,
  recomputable from the chronicle, never the only copy (§1.1).
- **Buckets & scene-aware retrieval.** Candidates are bucketed by source
  (episodic history vs fixed knowledge vs authoritative-state pointers)
  and retrieved per bucket: vec1 similarity search for episodic/semantic,
  `(day, scope, type)` index queries for the chronicle, exact ID lookups
  for state. Scene context (current location, present characters §6.1,
  active scope §3.3) biases retrieval toward the scene's scope and
  neighbors.
- **Scale notes (millions of chat points).** vec1 flat index suffices
  below ~512 vectors per hot-set; recall never scans the whole chronicle
  — it queries the hot window (recent days + active scopes + salient
  anchors). If hot-sets grow: partition the vector index by scope/day,
  retain the hot window, older ranges degrade to chronicle queries +
  summaries (§6.5). Chat points are append-only; compaction is a tier
  transition (§6.5), never a deletion (§1.5).
- **Consumers.** Recall items feed context assembly (§6.6); the same
  scene-tracker signals feed day-rollover detection (§7.1 step 1);
  simulation passes consume recalled knowledge as input (§7).

### 6.5 Memory compression/summarization tiers

Memory compression keeps recall and assembly within budget: raw
material is progressively condensed, while the chronicle itself stays
immutable (§1.5). Tiers are data shapes in the campaign store (§6.3);
transitions between tiers are pipeline stages on the §9 spine (§9.1),
scheduled by volume/day thresholds or run as background passes.

- **Tier 0 — raw chronicle & chat points.** The append-only log and full
  chat records (§1.5, §6.4). Never deleted, never rewritten; the
  authoritative source for everything above.
- **Tier 1 — turn summaries.** Per-turn user-facing summaries produced
  by the per-turn pipeline's summary stage (§6.1), stored as records
  referencing source chronicle ids.
- **Tier 2 — scene/arc summaries.** Aggregations of Tier 1 + chronicle
  ranges into scene-level and arc-level digests (scenes/NPCs/plot
  threads/world facts — the §6.6 memory-snapshot layer).
- **Tier 3 — distilled snapshots.** Periodic compressed snapshots of
  campaign memory state (per-scope world-fact digests, NPC "soul"
  records) that context assembly can load cheaply.
- **Transitions are stages.** Tier promotion (0→1 at turn end, §6.1;
  1→2 at scene/arc boundaries or the day-rollover tick, §7.1; 2→3 as a
  scheduled distillation pass) runs as named pure stages returning
  `(context, effects)` (§9.1): summarization-model calls are effects,
  tier records are store writes inside the pass's checkpoint (§9.2). A
  failed transition simply never commits — the lower tier stays intact.
- **Provenance preserved.** Every summary record carries the source
  chronicle ids / lower-tier ids it derives from; recall can always drill
  down from a summary to raw records (§6.4), and rebuild/re-summation is
  possible from Tier 0 (§1.1).
- **Soul records survive compression.** NPC "soul" records (goals, voice,
  boundaries, relationships, secrets, memory hooks) are exempt from
  compression decay — re-injected verbatim into every snapshot involving
  that NPC, updated via `request → validate → apply` (§8), never via
  summarization.

### 6.6 Layered context assembly

Context assembly builds the GM prompt from layers, stable top to
ephemeral bottom, each with a **configurable token budget** (assembly
fits budget by dropping lowest-salience items per layer — never
mid-item silent truncation).

- **Layer 1 — stable rules.** Rule sets, core lore, persona/canvas
  notes, prompt-configuration blocks (§6.2). Changes rarely; cached
  across turns; budget consumed last.
- **Layer 2 — memory snapshot.** Compressed memory: scene/arc digests,
  world facts, soul records (§6.5 Tier 2/3), selected fixed-knowledge
  lookups (§6.4). Rebuilt at scene boundaries and day rollover (§7.1);
  loaded from distilled snapshots where possible.
- **Layer 3 — per-turn state.** Active PCs, inventory, time/date
  (calendar module §3.4), today's events, and scene-tracker output
  (§6.1) — queued as the next turn's context, ready when the player
  starts typing. Authoritative state is injected verbatim, never
  fuzzy-retrieved (§6.3).
- **Scene-bounded GM context.** The GM tier receives the Layer 3
  authoritative-state slice (active PCs, inventory, time/date, today's
  events, scene-tracker output) as injected context, bounded by the
  active scene: O(active scene), never O(all ids) — no bulk id-roster
  injection.
- **Budgets are config, not code.** Per-layer and per-block budgets live
  in the prompt-configuration record (§6.2), versioned with the campaign
  and tunable within guardrails; the overflow policy (drop lowest-
  salience first, then compress Tier 2 items into Tier 3 digests §6.5)
  is deterministic.
- **Itemized output feeds inspection.** Every assembly emits an itemized
  manifest — layer/block, source ids, token usage — exactly as sent
  (§6.2 prompt inspection), keeping the multi-layer pipeline debuggable
  and giving recall (§6.4) its salience feedback.
- **Orchestration.** Assembly is a stage on the §9 spine: context in,
  assembled prompt + manifest out as effects; recovery via the shared
  path (§9.2). The per-turn pipeline (§6.1) and day-rollover tick (§7.1)
  are consumers invoking it.

### 6.7 Model connection profiles & role wiring

Model access follows SillyTavern-style configurable connections (§0):
each tooling need is wired to a **role**, and each role maps to a
configurable **profile** — a record in the app-level model config file
(`models.toml`), not in the campaign store (§6.3).

- **Roles:** narration (GM), embedding (recall vector generation, §6.4),
  summarization (tier transitions, §6.5), scene-tracker (extraction,
  §6.1), simulation passes (§7). Roles are stable identifiers; profiles
  are swappable per campaign.
- **Profile records (app config file):** endpoint/base URL, model id,
  wire format (OpenAI-compatible chat completions or text completions;
  embeddings endpoints for the embedding role), API-key _reference_ —
  an env-var name, never an inline secret — generation parameters
  (temperature, max tokens, optional top-p/stop), and **source class —
  self-hosted or web** (both first-class; switching a role between them
  is a config change, not code).
- **Config file:** `models.toml` (TOML), discovered beside the
  executable at launch; `ST_MODELS_CONFIG` env / `--models-config`
  flag override the location. Loaded once at startup; edits (e.g.,
  adding a profile) save back to the same file atomically. Secrets stay
  in the environment the file references — the config stays shareable
  (SillyTavern keeps keys in a separate secret store; same lesson).
- **Wiring:** §6.4 embedding stages, §6.5 summarization stages, §6.6
  assembly (prompts the narration profile), and §6.1 summary/tracker
  stages each resolve role → profile at stage run; bindings are recorded
  in the prompt configuration (§6.2) and journaled per observation
  (§9.2), so replay reproduces the exact model.
- **Fallback & quality tiers.** Profiles may declare a fallback profile
  per role (e.g., web fallback for self-hosted; cheaper summarization
  profiles for Tier 2 digests). Profile resolution is an effect, so a
  failure surfaces as a named-step failure with a restore checkpoint
  (§9.1/§9.2).
- **Acceptance seam.** The §6.1 scene-tracker schema is the contract
  between memory and the simulation loop: its time/location/presence
  output feeds §7.1 date-change detection and presence/anchoring inputs;
  its topics feed recall salience (§6.4).

## 7. Simulation loop & chapters (T6 — complete)

The simulation loop advances the world between and beneath player
sessions. The day-rollover tick (§7.1) is the flagship flow on the §9
spine; schedule adjustments (§7.2) land §3.6's deferred adjustment
algorithm; chapters (§7.3) close and distill periods of history.
Everything below lives as records/tables in the ONE versioned campaign
store (§1.7); mutations are chronicle events (§1.5); visibility is
tagged (§1.6); every multi-step flow is named pure stages returning
`(context, effects)` on the §9.1 spine, recovered via the shared §9.2
path.

- **Subsection map:** §7.1 day-rollover tick; §7.2 schedule adjustments
  (propose → GM applies); §7.3 chapters & distillation; §7.4 tick
  checkpointing & the granularity decision; §7.5 simulation fidelity
  (LOD) & budgets; §7.6 player anchoring & provenance; §7.7 bookkeeping
  passes (inputs/outputs); §7.8 orchestration, recovery & ID domains.

### 7.1 Day-rollover tick (user-confirmed)

In-fiction day/time is tracked as the chat progresses. **When the date rolls
over, play pauses and the simulation runs**, then a largely-hidden progress
report is shown (the steps of world-state incrementing, outputs hidden;
then an awareness check against the PC's knowledge displayed as a short
digest — see "Post-tick report" below), then normal play resumes. **If a reply was cut off, it
is completed before returning control to the player** so the story isn't
broken mid-sentence.

Tick phases (ordering user-confirmed 2026-12-11 — date-change detection
comes first, because detection is what triggers the pause; deterministic
code passes first, LLM narrative passes second):

1. **Detect date change** — in-fiction date crossing is detected from the
   scene tracker / chat progression; this detection is what triggers the
   pause.
2. Pause play (a cut-off reply is completed first).
3. Collect the day's chronicle entries; compute deterministic deltas
   (deadlines, clocks, obligations).
4. Simulate the world: loop organizations and important NPCs to advance
   world state.
5. Calendar reconciliation: inspect future events against the new state;
   propose adjustments where dependencies broke.
6. Summarize & consolidate: daily summary for record keeping; memory
   management — all specific details retained for recall, but only what's
   needed stays hot.
7. Emit new chronicle events (with provenance) and publish the
   "what changed while you were away" report.

Design requirements:

- **Idempotent/replayable ticks** — crash mid-tick, rerun, same result:
    - the tick declares its checkpoint as a DoltLite ref
      (`save.checkpoint.<slug>`, slug derived deterministically from the
      pass id, §1.7); the day's writes are staged in a SQL transaction and
      committed atomically at the phase barrier (`dolt_add` + `dolt_commit`,
      §9.2) — a failed phase simply never commits (§1.5);
    - recovery reruns the shared §9.2 path: restore the checkpoint, replay
      the chronicle range, and re-inject journaled model observations
      (`{pass_id, step_seq, profile_id, input_hash, output, …}`) instead of
      re-invoking models — replay identity keys on content hashes, never
      DoltLite commit hashes (§1.7); a bad simulated output takes the
      bad-observation branch (discard + re-invoke, §9.2);
    - rerunning a tick from its checkpoint reproduces the same events
      because inputs (chronicle range, journaled observations, store state
      at the checkpoint) are fixed — event ids are deterministic
      `(pass_id, step_seq)` (§9.1).
- **Multi-day skip/catch-up semantics:** skipping days (or catching up
  after absence) is the same mechanism as a normal tick — one batched
  pass per window (below), with one checkpoint per simulated day (§7.4;
  the batched pass issues day-scoped pass ids so each day's checkpoint
  ref stays unique and deterministic): a failure mid-window loses only
  the failed day, and the rerun replays
  the window deterministically from the last good day checkpoint.
- **Multi-day batching (user-confirmed):** when advancing several days at
  once (e.g., skipping a week), process all days in a single batched pass
  — one sweep over orgs/NPCs/bookkeeping across the whole window — rather
  than running the full tick loop once per day.
- **Fidelity tiers (LOD) with budget caps:** player-adjacent and
  active-thread entities get simulation attention; the player's own day is
  live-played, and player-adjacent simulation runs as a **compressed day**
  (not full scene-level detail). Background world advances abstractly via
  clocks/plans. Configurable per-tick LLM budget.
- **Player anchoring:** simulation must never contradict player-observed
  events; entities the player interacted with that day are anchored.
- **Provenance:** every tick write flagged simulated / observed / authored;
  supports "why did this happen" audits.
- **Bookkeeping passes** (each with defined inputs/outputs): deadlines &
  clocks advance; obligations/promises/favors come due; information
  propagation (off-screen events spread as rumor along relationship edges —
  feeds the belief system); relationship drift for distant pairs;
  resource/supply drift; plot-thread review (wake/stall/advance);
  world-consistency checks (e.g., dead NPC at an event, conflicting
  events) flagged for GM resolution.
- **Safety valves:** simulation must not resolve active plot threads or
  drastically alter player-adjacent NPCs without consent. **Protected
  lists (categories adopted, user-confirmed 2026-12-11):** player-agreed
  events, PC-owned state (inventory, relationships, known facts), and
  canon anchors (explicitly established as immutable). Ticks may propose
  changes to protected items that need approval.
- **Post-tick report (user-confirmed):** largely hidden from the player —
  show the _steps_ being taken to increment world state (feedback that
  things are happening) while their outputs stay hidden; once outputs are
  determined, run an **awareness check** against the PC's knowledge/beliefs
  (§5.3 belief records: holder, stance, evidence) and display a short
  "what your character knows/notices" digest — the "what changed while you
  were away" report. Things the character has declared knowledge of are
  shown; GM-only outputs are not. The digest is filtered through the §1.6
  visibility tags and §5.3 disclosure state — no parallel secret copies —
  and each shown item traces to its chronicle record (§1.5).
- **Orchestration:** the tick is the pipeline spine's flagship flow (§9,
  §7.8); checkpoint granularity inside multi-day batched passes is
  decided in §7.4 (per-day).

### 7.2 Schedule adjustments (user-confirmed: propose → GM applies)

When simulation invalidates a scheduled event, the tick **flags the
inconsistency and proposes an adjustment with reasoning**; the AI-GM applies
it as a recorded, justified change. No silent auto-cascades.

This section owns the adjustment _algorithm_ deferred by §3.6 (which
defines the data shape only). Authority model throughout:
`request → validate → apply` (§1.1) — AI proposes, deterministic code
disposes.

- **Calendar dependency inspection (tick phase 5).** The tick reads §3.6
  scheduling fields (`scheduled_date`, `window`, prerequisites, resource
  requirements) for events due or falling inside the simulated window and
  evaluates each prerequisite against current projected state: `pred`
  state predicates, referenced `event.*` ids, `item.*`/`resclass.*`
  resource checks (§4.4 inventory is the resource-state source), and scope
  conditions (§3.3). Date/window comparisons run through the calendar
  module's date arithmetic (§3.4) — consumers never special-case a
  concrete calendar.
- **Detection.** A broken prerequisite, a window violation, or a resource
  shortfall raises an **inconsistency flag** (GM-visible, carried as a
  chronicle record, §1.5) — flags are never auto-applied.
- **Proposal shape.** Each adjustment proposal carries: the target event
  id; the proposed change (new `scheduled_date`/window, prerequisite
  substitution, resource substitution); the reasoning — the broken
  prerequisite plus evidence chronicle ids; and the **computed dependent
  set** (events whose §3.6 prerequisites reference the target — a cascade
  is proposed as one bundle, never auto-applied event-by-event).
- **Validate.** Deterministic code validates every proposal before apply:
  ID grammar and dangling-reference policy (§1.2), date/window arithmetic
  (§3.4), resource quantities against §4.4 records, and protected-list
  invariants (§7.1) — player-agreed events (§3.5 flags) require player
  confirmation before their adjustment may apply.
- **Apply.** The AI-GM (or the player, for protected items) applies an
  accepted proposal as a recorded, justified change: one committed unit
  (§1.5 runtime split) that appends the chronicle event (carrying the
  reasoning and evidence links, provenance `authored`/`simulated`) and
  updates the event record's scheduling fields (§3.6). Rejected proposals
  remain flags — the log records both the proposal and its disposition.
- **World-consistency checks share this flow.** Non-schedule
  inconsistencies (a dead NPC referenced by an event, conflicting events
  on one date, dangling references from the §1.2 load report) are raised
  by the bookkeeping passes (§7.7) as the same flag → proposal →
  `request → validate → apply` flow; the final reconcile stage (§9.2)
  flags residual ones for GM resolution instead of silently applying
  changes.

### 7.3 Chapters (user-confirmed: manual close + auto-suggest)

A chapter closes a period of history and distills it (e.g., spring semester
→ summer closes spring semester). Goal: context management + bookmarks to
move events along.

- **Membership & pacing (completes the §5.1 seam).** A chapter is defined
  as the chronicle range between two close boundaries; beats and arcs group
  into it by membership — any arc whose events fall inside the range
  belongs to that chapter, and the close pass sets each such arc's
  `chapter.*` ref (§5.1) to the closing chapter, where it remains as a
  permanent pointer. Pacing ruling: chapters manage memory and bookmarks,
  they do not gate simulation — the day-rollover tick runs unchanged
  across chapter boundaries, and a close never pauses or conditions the
  loop.
- **Close triggers:** player/GM can close manually; the system also
  **auto-suggests** close-worthy moments — scoped to **longer arcs with
  natural seams** (semester end, arc resolved), not scene- or day-scale
  (daily digests already cover those; user-confirmed 2026-12-11);
  the player confirms distillation.
- **Chapter close is itself a chronicle event.**
- **Memory hierarchy:** raw chronicle → daily digests → chapter distillate
  → campaign bible (static facts that persist). Higher tiers feed context
  assembly; all tiers remain recall-queryable.
- **State-vs-history rule:** only _history_ distills on chapter close —
  live state (relationships, org cohesion, inventories, beliefs,
  reputation) survives intact.
- **Bookmarks/checkpoints:** chapter boundaries are state snapshots —
  natural save points and natural branch points (ties into the baseline /
  campaign divergence model). Closed content stays retrievable via recall,
  just not hot in context.
- **Close flow (manual + auto-suggest, both player-confirmed).** Auto-
  suggest evaluates seam candidates — arc resolved (§5.1 status), term-end
  markers from the calendar module's festival/hook points (§3.4), clusters
  of completed threads (§5.2) — and emits a close _suggestion_; an actual
  close requires explicit player confirmation (the pass sits in
  paused-for-approval, §9.1). Manual close skips detection but runs the
  same close pipeline.
- **Close is a stage on the spine.** The chapter-close pass is named pure
  stages returning `(context, effects)` (§9.1): collect chronicle range →
  distill → commit checkpoint + tag → archive; recovery rides the shared
  §9.2 path (a failed distillation never commits — the lower tiers stay
  intact, §6.5).
- **Distillation pipeline (rides §6.5 tier transitions).** Chapter close
  promotes Tier 1 turn summaries and Tier 2 scene/arc digests over the
  chapter's chronicle range into Tier 3 distilled snapshots (per-scope
  world-fact digests, campaign-bible entries); summarization-model calls
  are effects resolved through the §6.7 role→profile wiring. Provenance is
  preserved: every distillate record references the source chronicle ids
  it derives from (§6.5), so recall can always drill from distillate to
  raw records.
- **Hierarchy mapping.** raw chronicle = Tier 0; daily digests = the 1→2
  transition run at the day-rollover tick (§6.5, §7.1); chapter distillate
  = Tier 3; campaign bible = persistent Tier 3 records (static facts that
  survive chapter close and feed assembly Layers 1–2, §6.6). Higher tiers
  feed context assembly; all tiers remain recall-queryable.
- **State-vs-history rule, concretized.** Only _history_ distills — what
  happened; _state_ survives — what is true now. Live state (relationship
  edges §4.2, org cohesion §4.3, inventories §4.4, beliefs §5.3,
  reputation §5.4) is never distilled away or archived. Acceptance shape:
  chapter close yields a distillate + a checkpoint, archived detail stays
  queryable, and live state survives intact.
- **Bookmark handles (ties to §7.4).** Chapter close commits a checkpoint
  ref (`save.checkpoint.*`, §1.7) and writes a named tag (`save.tag.*`) —
  the tag handle for the boundary; the checkpoint doubles as a fork point
  for what-if branches (`save.branch.*`). Rewind/regenerate map onto the
  §9.2 vocabulary over the same refs.
- **Retrieval of closed content.** Closed chapters are never deleted —
  the chronicle is physically never deleted (§1.5) and records stay in
  the store; retrieval reuses the single §6.4 recall pipeline over the
  `(day, scope, type)` index with distillate drill-down (§6.5). Closed
  content is simply not _hot_ in Layer 2 assembly anymore (§6.6).

### 7.4 Tick checkpointing & granularity decision (T6 — §9.4 acceptance)

The §9.4 seam leaves checkpoint granularity inside multi-day batched
passes to T6 (per-phase or per-day, never per-step). **Decision:
per-day granularity** — one checkpoint ref per simulated in-game day,
committed atomically at that day's phase barrier.

- **Rationale.**
    - Per-day aligns recovery with the user-facing unit ("the world as of
      day N"), the calendar module's day type (§3.4), and the daily-digest
      tier transition (§6.5, §7.1 phase 6) — one coherent artifact per day.
    - Journal re-injection (§9.2) already makes re-running a day cheap:
      journaled observations are replayed instead of re-invoking models, so
      per-phase checkpoints would buy little recovery precision.
    - Per-phase refs would multiply ref bookkeeping ~7× per day (a week
      skip ≈ 49+ refs) with no user-visible benefit — refs are stable,
      non-positional handles (§1.2), and a flood of micro-refs degrades the
      tag/branch UX rather than helping it.
    - Within a day the pass still stage-then-commits (§9.2): a crash mid-day
      never commits a partial day (ACID barrier), and the rerun replays only
      the failed day from the last good day checkpoint — "one failure cannot
      lose the whole window" (§9.4) holds at day granularity.
- **Handle exposure (acceptance criterion).**
    - _Chapter close_ exposes a **tag** handle: `save.tag.<slug>` — a named
      immutable ref to the chapter-close checkpoint (§1.7, §7.3).
    - _Per-day boundaries_ expose **branch/rewind** handles: each day
      checkpoint (`save.checkpoint.<slug>`, slug derived deterministically
      from the pass id) is a legal fork point for `save.branch.<slug>`
      what-if branches and a rewind target. Multi-day batched passes
      (§7.1) issue **day-scoped pass ids** — one per simulated in-game day,
      incorporating the date — so each day yields a unique deterministic
      checkpoint ref under §1.2 uniqueness, and replays reproduce the same
      refs.
- **Recovery ops map onto §9.2 vocabulary over these refs:** _tag_ = save
  (named immutable ref), _branch_ = what-if fork at a day/chapter
  checkpoint, _rewind_ = move a ref back to a checkpoint + idempotent
  replay of the divergent event range, _regenerate_ = bad-observation
  branch (discard a journaled output + re-invoke). Replay identity keys on
  content hashes, never DoltLite commit hashes (§1.7).

### 7.5 Simulation fidelity (LOD) & budgets

Simulation attention is tiered by salience and bounded by configurable
budgets — the §6.6 "budgets are config, not code" principle applied to
world simulation. Fidelity is always bounded: the tick degrades fidelity,
never correctness (anchoring §7.6, protected lists §7.1).

- **Fidelity tiers (LOD).**
    - _Player-adjacent — compressed-day pass:_ entities the player
      interacted with or that share the player's scope that day get
      simulation attention as a **compressed day** (key decisions, state
      deltas, belief updates) — never full scene-level detail; the player's
      own day is live-played by the per-turn pipeline (§6.1), not simulated.
    - _Active-thread entities:_ threads/arcs with advancing clocks, due
      deadlines, or open obligations (§5.1/§5.2) get prioritized simulation
      attention within their allocation.
    - _Background world:_ advances abstractly via clocks, plans, and
      org-level batch passes — deterministic bookkeeping (§7.7) plus
      occasional batched organization simulation; no per-entity model calls.
- **Budgets are config.** Per-tick LLM budget and per-tier allocation
  live in the prompt-configuration record (§6.2, §6.6 — versioned with the
  campaign, tunable within guardrails); the simulation role's profile is
  wired per §6.7 (role → profile resolved at stage run). Tier selection
  is deterministic: anchored and active-thread entities are simulated
  first; the budget cap decides how far down the salience order the tick
  reaches.
- **Overflow policy.** When the budget binds, the tick demotes the
  lowest-salience items to a lower LOD tier (or to deterministic
  bookkeeping only) — never mid-item silent truncation (§6.6); demotions
  are recorded so the report and audits can explain what was simulated
  how.
- **Itemized simulation manifest.** Every tick emits an itemized record —
  entity, tier, budget consumed, profile binding, source ids — mirroring
  the assembly manifest pattern (§6.6), keeping simulation debuggable and
  giving the post-tick report (§7.1) its step list.

### 7.6 Player anchoring & provenance

- **Anchoring rule (acceptance criterion): simulation must never
  contradict player-observed events.** Mechanically:
    - Observed events are immutable simulation inputs: chronicle records in
      the window carrying provenance `observed` (§1.5) are fixed context for
      every simulation stage — the log is authoritative (§1.1), so simulation
      reasons over them and never rewrites them.
    - **Anchored entities:** entities the player interacted with that day
      (presence output of the scene tracker, §6.7 acceptance seam; chronicle
      records of player activity) are anchored. Simulated writes touching an
      anchored entity are validated against the day's observed records under
      `request → validate → apply` (§1.1); a contradicting write is rejected
      at validation and the pass re-plans or flags the conflict for GM
      resolution — it never lands silently.
    - Distant entities may diverge freely, but must stay consistent with the
      observed world state (e.g., a background org cannot act on knowledge
      its members never gained — belief gating, §5.3); the reconcile stage
      (§9.2) flags residual inconsistencies instead of silently applying
      fixes.
    - Anchoring composes with the safety valves: protected lists (§7.1 —
      player-agreed events, PC-owned state, canon anchors) are enforced as
      invariants at step boundaries (§9.2); ticks may _propose_ changes to
      protected items that need approval.
- **Provenance flags on every tick write.** Every chronicle record the
  tick emits carries its provenance tag — `simulated` (world-pass output),
  `observed` (player-visible event), or `authored` (GM/player decision)
  (§1.5 schema). Consequences:
    - "why did this happen" audits: every simulated delta traces to its
      `(pass_id, step_seq)`, journaled observation, and evidence ids (§9.2);
    - downstream consumers key on provenance: the awareness check (§5.3)
      weighs evidence by tag, the post-tick report filters by visibility
      (§1.6, §7.1), and chapter distillation (§7.3) preserves the tags it
      summarizes.

### 7.7 Bookkeeping passes (inputs/outputs)

Deterministic bookkeeping runs inside the tick (phase 3) and the multi-day
batch window; every pass is a named pure stage (§9.1) with explicit
inputs and outputs — outputs are chronicle events (§1.5) or proposals,
never silent mutations. All passes read and write the single campaign
store (§1.7), and all respect protected-list invariants (§7.1, §9.2).

- **Deadlines & clocks advance (§5.2).**
    - _Inputs:_ open `thread.*` records (clock `size`, deadline via §3.6
      scheduling fields or a linked `event.*`), `thread.progress` increment
      events in the window, the current calendar-module date (§3.4).
    - _Outputs:_ recomputed `filled` projection (sum of increments — derived
      and disposable, §5.2), deadline status (on-track/overdue) as a derived
      view, and status-change events: completion checked against objective
      `pred` conditions, overdue flags, failure/abandonment proposals.
- **Obligations, promises & favors come due.**
    - _Inputs:_ open commitment records — obligations are thread-shaped
      commitments, a registered kind under the `thread` domain (§5.2 kinds
      are registered per baseline; no new ID domain needed), carrying the
      same deadline fields; window chronicle events that satisfy or break
      objectives.
    - _Outputs:_ due/overdue flags and fulfillment proposals as chronicle
      events; unmet obligations feed plot-thread review (below) and the §7.2
      flag flow.
- **Information propagation (§5.3).**
    - _Inputs:_ window chronicle events (visibility tags, scope anchors),
      the `rel.edge.*` table (§4.2 — edge kind/strength), `belief.*` holder
      records (§5.3).
    - _Outputs:_ rumor-spread proposals along relationship edges —
      disclosure events appending belief records for holders whose scope
      anchor and edge tie make them plausible hearers; append-only, so
      replay reproduces propagation exactly (§5.3).
- **Relationship drift (§4.2).**
    - _Inputs:_ `rel.edge.*` records (kind, strength, evolution series) and
      the window's interactions involving the endpoints (observed +
      simulated chronicle records).
    - _Outputs:_ edge evolution entries (kind/strength changes with in-game
      dates, §4.2) as chronicle events; drift is bounded for player-adjacent
      pairs — PC-owned relationships are protected state (§7.1) and change
      only via proposal + approval.
- **Resource drift (§4.4).**
    - _Inputs:_ `item.owned.*` records (quantity, owner, location anchor),
      `resclass.*` consumption/production rules, org supply state (§4.3),
      window consumption events.
    - _Outputs:_ quantity/location adjustments (consumption, production,
      spoilage, loss) as chronicle events; code owns resource state (§1.1);
      org-level supply changes feed §3.6 resource-requirement checks (§7.2).
- **Plot-thread review (§5.1/§5.2).**
    - _Inputs:_ open arc/thread records (status, clocks, deadlines), clock
      deltas from the passes above, the window's chronicle range.
    - _Outputs:_ wake/stall/advance assessments as chronicle events; arc
      advancement and thread resolution are proposals only — the safety
      valves (§7.1) forbid the simulation resolving active plot threads
      without consent.
- **World-consistency checks.**
    - _Inputs:_ projected state at the window's end, the chronicle range,
      the §1.2 dangling-reference report, upcoming `event.*` records.
    - _Outputs:_ GM-visible inconsistency flags (dead NPC at an event,
      conflicting events on one date, broken scope assumptions) routed into
      the §7.2 flag → proposal → apply flow; residual ones are flagged by
      the reconcile stage (§9.2), never auto-applied.

### 7.8 Orchestration, recovery & ID domains

- **Stages on the spine.** The day-rollover tick, multi-day batched
  passes, chapter close, and schedule-adjustment application are all
  passes on the §9 pipeline spine: ordered sequences of named,
  individually testable pure stages returning `(context, effects)`
  (§9.1), executed by the one hand-rolled `flow` runner (§9.3 — no
  framework, no hidden scheduling). Pass lifecycle states are first-class
  (§9.1): the tick's pause for cut-off reply completion, protected-list
  approvals (§7.1), and chapter-close confirmation (§7.3) are all
  paused-for-approval — never special cases.
- **Recovery: one shared path.** All §7 flows recover via §9.2 only —
  ACID commit barrier → checkpoint restore + truncation → journal
  re-injection (with the bad-observation branch) → reconcile against
  protected-list invariants. No per-flow recovery conventions; the
  convergence test (failed pass → recover → clean final state) guards the
  shared path (§9.2).
- **One store, evented, visible.** Every §7 record — thread clocks,
  beliefs, edges, event scheduling fields, chapter distillates,
  checkpoints — lives in the ONE DoltLite campaign store (§1.7); every
  mutation is a chronicle event (§1.5); hidden content is present and
  tagged, never absent (§1.6). No parallel mechanisms anywhere in §7.
- **ID domains: all reused, none new (flagged).** T6 needs no new domain
  registrations: chapters use `chapter` (registered §1.2); checkpoints,
  tags, and branches use the `save` domain's ref grammar (§1.7);
  obligations are thread kinds (§5.2, registered per baseline);
  simulation artifacts that are log entries rather than referenced
  entities use the chronicle `(pass_id, step_seq)` addressing (§1.2
  exception). If future tick work needs entity-like records, they register
  per the §1.2 extensibility clause — the mechanism `cal` (§3.4) and
  `pred`/`resclass` (§3.6) already use.

## 8. Tooling surface (T7 — complete)

The AI-GM tool surface: a tool catalog per subsystem — read/query tools
and propose-write tools; every write goes through
`request → validate → apply`, itself a 3-step pipeline on the §9.1
stage contract (§9.4).

- **Subsection map:** §8.1 image-generation module (pluggable, UI
  toggle); §8.2 tool contract & conventions; §8.3 tool catalog (grouped
  by subsystem); §8.4 simulation & chapter controls.
- Catalog coverage: calendar & events (§3.4/§3.5), rules & checks
  (§3.2), lore (§3.1), locations/scopes (§3.3), characters, orgs &
  inventory (§4), narrative state (§5), memory & recall (§6.4/§6.5),
  saves & versioning (§1.7), simulation & chapter controls (§8.4),
  pipeline & prompts (§6.1/§6.2/§6.7), image generation (§8.1 pointer).
- Per-turn pipeline stages (summary + scene-tracker extraction) wired
  to model profiles; scene-tracker schema versioned with saves;
  default schema embedded (§6.1) with UI-selectable schema
  configuration (§8.3 pipeline group).
- Prompt configuration: inspect assembled prompt itemization (§6.2);
  select/tune prompt configurations within guardrails (§8.3).

### 8.1 Image-generation module (pluggable; UI toggle)

- **Pluggable module,** same philosophy as the calendar module (§3): a
  standard handle surface — `generateImage(prompt, options) → asset` —
  with swappable provider implementations. Enabled/disabled via a UI
  setting; when off (or on failure), the UI degrades gracefully (no
  generated portraits; placeholder/initials fallback).
- **Default module: Perchance-based (researched 2026-12-11).**
    - `perchance.org/text-to-image-plugin` is a client-side plugin whose
      engine is Perchance's hosted image-generation endpoint
      (`image-generation.perchance.org/api/generate`, Stable Diffusion
      based, free, no API key). `perchance.org/ai-portrait-generator` is
      a generator _built on_ that plugin (portrait-focused prompts/UI),
      not a standalone library — so we leverage the engine, not import
      the page.
    - Integration approach: implement a provider adapter that talks to the
      Perchance endpoint (porting the plugin's minimal request shape) as
      the default implementation. Do not vendor the whole plugin — its
      client code is coupled to Perchance's servers.
    - Caveats: free hosted service with no SLA and no official external
      API guarantee (community/MCP wrappers exist); image terms follow the
      Stable Diffusion license that Perchance applies. Acceptable for a
      default; the adapter interface exists precisely so another provider
      (paid API, local Stable Diffusion) can replace it without touching
      game state.
- **Game integration:** portrait/avatar prompts are composed from the
  character record (§4): long appearance description + typical attire +
  an art-style setting. Generated images are stored through the avatar
  asset mechanism (§4) — shared content-hash-keyed asset root (§1.3) — and
  can be regenerated or replaced by authored assets.

### 8.2 Tool contract & conventions

Two tool classes, one authority model (§1.1 — AI proposes; code
disposes):

- **READ/QUERY tools (R).** Pure reads over the campaign store (§1.7):
  no side effects, no chronicle entries, no checkpoint impact. Results
  are filtered through the §1.6 visibility layer — GM-only content is
  present in the store and filtered from player-facing results, never
  absent (§1.1). Implemented R tools are served as MCP tools (task
  0011); see the hosting split at the top of §8.3.
- **PROPOSE-WRITE tools (W).** Every mutation flows
  `request → validate → apply`: the AI-GM proposes a typed request;
  deterministic code validates it (ID grammar §1.2, reference
  resolution under the dangling-ID policy §1.2, visibility and
  protected-list invariants §7.1); code applies it as a chronicle
  event (§1.5) inside the pass's staged commit (§9.2). The AI never
  writes state directly.
- **Propose-write IS the stage pipeline.** Each W tool's
  `request → validate → apply` path is a 3-step pass on the §9.1
  spine: named pure stages returning `(context, effects)`; validation
  is code-owned per the authority model; a failure surfaces as a pass
  outcome with a restore checkpoint and recovers via the shared §9.2
  path.
- **Declarations.** Every catalog entry declares its validated apply
  path and the § that specifies the data it touches. Tool results
  feeding GM context ride the §6.6 layered assembly; tool errors
  surface as structured findings (named step + reason), never silent.
- **Id contract (model-facing).** Every id-bearing tool's model-facing
  contract — description + input schema, single-sourced in the shared
  MCP library crate `mcp/common` — states the §1.2 id format and a
  discovery path: list mode (omit the id) and, where supported,
  name-fragment search.
- **Discovery extends, never adds tools.** Id-bearing queries accept an
  optional name-fragment search parameter (deterministic ordering,
  bounded result count); the 15-name catalog and its pinned order are
  unchanged — discovery extends existing tools, it does not add tool
  names.
- **Id errors steer.** Unknown/malformed id errors surface as structured
  findings: named reason + recovery action (which tool/mode to call
  next) — never silent, never dead text. This enforces the "never
  silent" declaration above on the MCP read path.

### 8.3 Tool catalog

Tools are grouped by subsystem. Each entry: `tool_name` (snake_case,
§1.2 style) — purpose — class (R read/query, W propose-write) — apply
path / § ref. Every W entry's apply path runs through the §8.2
contract; R entries state the query surface they read.

Tool-class hosting split (task 0011, 2026-12-17; recorded in
`docs/architecture.md`): the 15 currently-implemented R tools are the
MCP-exposed set — served by 8 standalone stdio MCP server crates
(calendar, rules, characters, edges, orgs, items, narrative, lore)
reading the campaign store READ_ONLY through the shared `mcp/common`
core (lore is name-only until the §1.6 visibility wiring). The 8
unimplemented R tools (`memory_recall`, `memory_tier_query`,
`memory_drill_down`, `profile_query`, `prompt_inspect`,
`save_list_checkpoints`, `scope_query`, `scope_travel_check`) are
reclassified as HARNESS-INTERNAL context/recall tools, not MCP. W
tools are unchanged: the §9 pipeline applies them; never MCP.

- **Calendar & events (§3.4–§3.6).**
    - `calendar_read_date` — R — current in-game date, formatted per the
      calendar module's handle surface (§3.4).
    - `event_list_for_day` — R — chronicle events for any day/scope via
      the `(day, scope, type)` index (§3.5).
    - `event_history_query` — R — cross-day history queries ("what
      happened on day N in scope S", "events of type T this week")
      (§3.5).
    - `event_schedule_inspect` — R — planned events with scheduling
      fields, prerequisites, resource requirements (§3.6).
    - `event_create` — W — create a scheduled `event.*` record (flags,
      module date, scope anchor); validated apply: §1.2 grammar +
      dangling-ID resolution; chronicle event (§3.5).
    - `event_set_flags` — W — set player-agreed/undecided/world/hidden
      flags; apply: flag update on the event record + chronicle event;
      hidden maps to the §1.6 visibility tag (§3.5).
    - `event_reschedule` — W — change `scheduled_date`/`window`; apply:
      §3.6 scheduling fields as a chronicle event.
- **Rules & checks (§3.2).**
    - `rule_fetch_applicable` — R — fetch rule modules/checks applicable
      to the current context (§3.2).
    - `check_perform` — W — perform a check under a `rule.check.*`
      record; code owns dice and stat state; apply: result recorded as a
      chronicle event (§3.2).
    - `tracker_read` — R — hard-stat tracker values keyed by
      `rule.tracker.*` IDs (§3.2, §4.1). *(Clarification 2026-12-12,
      user-confirmed: the values are §4.1 character state, so this is a
      character lookup keyed by tracker IDs, not a rules-domain query.
      Landed 2026-12-13 (task 0007-T10): the catalog name stays under
      Rules & checks, but the query is served by the character MCP seam
      reading character stat state — the named deferral is gone.)*
    - `tracker_update` — W — propose a tracked-stat change; apply:
      code-owned stat state update + chronicle event (§3.2).
- **Lore (§3.1).**
    - `lore_query` — R — static + evolving lore records by ID/topic/
      scope anchor; visibility-filtered (§1.6) (§3.1).
    - `lore_propose_edit` — W — GM-directed edit to the static tier or
      an evolving-tier record; apply: chronicle event, atomic with its
      state change (§3.1).
- **Locations & scopes (§3.3).**
    - `scope_query` — R — scope kinds/instances, "everything in scope X"
      as indexed lookups (§3.3).
    - `scope_travel_check` — R — evaluate travel gates/conditions/costs
      from `rule.*` records against scope state; code evaluates, rules
      declare (§3.3).

- **Characters (§4).**
    - `char_query` — R — character records and field groups (§4.1);
      visibility-filtered on GM-only fields/secrets (§1.6).
    - `char_state_update` — W — location/health/status-flag changes;
      apply: chronicle event, one committed unit (§4.1).
    - `char_appearance_update` — W — short/long appearance, current
      outfit; apply: chronicle event; long form feeds §8.1 image-gen
      prompts (§4.1).
    - `char_motivation_update` — W — motivation/goal changes driving
      simulation behavior; apply: chronicle event (§4.1, §7).
    - `edge_query` — R — relationship edges and derived views (family
      trees, diplomacy webs) via recursive CTEs over the edge table
      (§4.2, §6.3).
    - `edge_upsert_retire` — W — create/update/retire typed `rel.edge.*`
      records (kind, strength, direction); apply: chronicle events,
      retirement tombstoned (§4.2, §1.8).
- **Organizations (§4.3).**
    - `org_query` — R — org records, membership lists, cohesion level
      (§4.3).
    - `org_cohesion_update` — W — propose cohesion input/output changes;
      apply: chronicle event; computation mapping stays simulation-side
      (§4.3, §7).
- **Inventory (§4.4).**
    - `inventory_query` — R — owned items by owner/scope; catalog-entry
      lookup by `item.catalog.*` ID (§4.4).
    - `item_transfer` — W — acquisition, consumption, transfer, loss;
      apply: chronicle event updating quantity/owner/location; code owns
      resource state (§4.4).
- **Narrative (§5).**
    - `arc_query` — R — arc status/stakes/participants/linked events
      (§5.1); visibility-filtered (§1.6).
    - `arc_status_update` — W — arc status transitions (proposed →
      active → resolved/abandoned); apply: chronicle event (§5.1).
    - `thread_query` — R — threads, derived clock `filled` values,
      deadline status vs the current in-game date (§5.2).
    - `thread_progress` — W — advance a thread's clock; apply: append a
      `thread.progress` increment event (corrections are compensating
      events, never rewrites); `filled` stays a derived projection
      (§5.2).
    - `belief_query` — R — belief records by holder/subject/stance
      (§5.3); believed-by views resolve pointers (§4.2).
    - `belief_disclose` — W — append-only disclosure event naming holder,
      subject, recipient; apply: chronicle event + belief records
      (§5.3).
    - `rep_query` — R — rep records by (holder, faction) with standing
      projection (§5.4).
    - `rep_adjust` — W — standing delta with evidence; apply: chronicle
      event; standing is a derived projection (§5.4).

- **Memory & recall (§6.4/§6.5).**
    - `memory_recall` — R — semantic (embedding-similarity) recall over
      episodic history and fixed knowledge; scene-biased retrieval
      (§6.4).
    - `memory_tier_query` — R — tier records: turn summaries, scene/arc
      digests, distilled snapshots (§6.5).
    - `memory_drill_down` — R — walk a summary record's provenance links
      back to source chronicle ids (§6.5).
- **Saves & versioning (§1.7, §7.4).**
    - `save_list_checkpoints` — R — list `save.checkpoint.*` refs (per-
      day pass checkpoints) and tags (§1.7, §7.4).
    - `save_tag` — W — create a `save.tag.<slug>` named immutable ref at
      a checkpoint; apply: ref record validated against the §1.2/§1.7
      ref grammar.
    - `save_branch` — W — fork a `save.branch.<slug>` what-if ref at a
      day/chapter checkpoint; apply: ref record under the §1.7 ref
      grammar (§7.4).
    - `save_rewind` — W — move a ref back to a checkpoint + idempotent
      replay of the divergent event range; apply: §9.2 recovery path
      (§1.7).
    - `save_regenerate` — W — bad-observation branch: discard a journaled
      model output and re-invoke; apply: §9.2.
- **Pipeline & prompts (§6.1/§6.2/§6.7).**
    - Per-turn summary + scene-tracker extraction are pipeline stages
      (§6.1), not GM-proposed writes: each resolves its role → profile at
      stage run (§6.7) and commits within the pass checkpoint (§9.2);
      the scene-tracker schema versions with saves (§6.1, §6.3).
    - `prompt_inspect` — R — itemized manifest of the assembled prompt:
      layer/block, source ids, token usage, exactly as sent (§6.2,
      §6.6).
    - `prompt_config_select` — W — select/tune a prompt configuration
      set within guardrails; apply: configuration record update,
      versioned with the campaign (§6.2).
    - `profile_query` — R — role → profile bindings and fallback
      declarations (§6.7).
- **Image generation (§8.1).** No separate catalog entry — the
  image-generation module (§8.1) is invoked by the pipeline/UI, and
  portrait/avatar assignment follows the asset mechanism (§4.5).

### 8.4 Simulation & chapter controls

Control surface over the §7 flows, expressed with the same §8.2
contract: inspection controls are R; controls that start or settle
state run on the §9 spine with their §-specified apply path.

- **Simulation controls (§7.1/§7.2).**
    - `tick_trigger` — start the day-rollover tick (or a multi-day
      batched pass); the pass runs on the §9.1 spine with per-day
      checkpoint refs (§7.1, §7.4).
    - `tick_inspect` — R — pass lifecycle state (running/paused-for-
      approval/failed/recovering/done, §9.1) and the post-tick report
      (§7.1).
    - `consistency_flag_resolve` — W — resolve residual inconsistencies
      the reconcile stage flagged (§9.2 step 4) via a corrective
      chronicle event; apply: the §9.2 reconcile path.
    - `schedule_adjustment_review` — R — inspect proposed schedule
      adjustments (broken prerequisites, §3.6); the GM applies or
      rejects each through §7.2's propose → GM-applies flow.
- **Chapter controls (§7.3).**
    - `chapter_open` — W — open a chapter: the chronicle range between
      two close boundaries begins; apply: chapter record + arc membership
      as chronicle events (§7.3, §5.1 seam).
    - `chapter_close` — W — manual close (or player-confirmed auto-
      suggestion); apply: distills history, sets arc `chapter.*` refs,
      emits the close chronicle event, and exposes the chapter-close
      tag handle (§7.3, §7.4).
    - `chapter_distill` — W — run the distillation pass over a closed
      range (daily digests → chapter distillate → campaign bible);
      apply: §6.5 tier transitions as §9.1 stages (§7.3).
    - `checkpoint_list` — R — list save refs at chapter/day boundaries
      (delegates to `save_list_checkpoints`, §8.3) (§7.4).

## 9. Orchestration: pipeline spine & recovery

Cross-cutting objective (adopted 2026-12-11 after two rounds of design
research — user-approved): every multi-step flow — the per-turn pipeline
(§6.1), the day-rollover tick (§7.1), the `request → validate → apply`
write path (§8), and save/restore — is expressed as an **explicit,
ordered pipeline of named, individually testable steps over a typed pass
context**, executed by one small shared runner: a hand-rolled `flow`
module (~150 LOC, zero new dependencies — deliberately not a workflow
engine). Flows read top-to-bottom as the ordered series of events they
are; no hidden control flow.

### 9.1 Stage contract

- A **pass** is an ordered sequence of named stages over a typed context
  value. Each stage is pure: it takes the context and returns
  `(context, Vec<Effect>)` — effects (model calls, store writes, asset
  emission) are values the runner performs, keeping stages individually
  testable and the observation journal a first-class value.
- The runner returns an inspectable **pass outcome**: success, or failure
  at a named step with a restore checkpoint.
- Passes expose a typed lifecycle — running, paused-for-approval, failed,
  recovering, done — so pause/approval states (cut-off replies, approval
  of protected-list changes) are first-class, not special cases.
- Event ids are deterministic (`(pass_id, step_seq)`), sufficient for
  single-process replay; stronger claim-before-effect idempotency only if
  T6 shows it is needed.

### 9.2 Recovery: shifting back to a clean final state

Recovery is one executed, shared path — not a per-flow convention:

1. **ACID commit barrier.** A pass's database-side effects commit in a
   transaction; an in-flight failure aborts cleanly (first line).
2. **Checkpoint + stage-then-commit.** Every pass declares its checkpoint
   (a DoltLite ref over the campaign store). Events are staged in a SQL
   transaction and committed atomically at the phase barrier via
   DoltLite's native `dolt_add` + `dolt_commit`, which commits data and
   version together (user-confirmed 2026-12-11 — the chronicle is
   physically never deleted; immutability is a hard invariant, and failed
   passes simply never commit; spike-verified crash/rollback semantics).
   The git-flavored vocabulary is the user-facing surface over this
   mechanism: _staged_ = the SQL transaction + DoltLite staging,
   _committed_ = `dolt_commit`, _rewind_ = move back to a checkpoint ref
    - replay chronicle from position, _fork_ = branch ref at a checkpoint,
      _regenerate_ = bad-observation branch (discard + re-invoke). Replay
      identity keys on content hashes (table hashes), never DoltLite commit
      hashes (nondeterministic). Forward navigation is idempotent replay of
      the divergent event range (§9.1 determinism). On failure a
      shared `recover` helper restores the checkpoint and re-runs the pass
      deterministically from the chronicle with journal re-injection.
3. **Journal re-injection.** Model outputs are journaled as observations
   (`{pass_id, step_seq, profile_id, input_hash, output, model, timestamp}`,
   append-only sidecar at the shared `journal/` root (§1.3)); replay re-injects recorded outputs
   instead of re-invoking models. Because replay would otherwise re-inject
   a journaled _bad_ output verbatim, passes also carry an explicit
   **bad-observation branch**: discard the observation and re-invoke, or
   the GM resolves via a corrective event.
4. **Reconcile.** Protected lists (player-agreed events, PC-owned state,
   canon anchors — §7.1) are enforced as invariants at step boundaries,
   and a final reconcile stage flags residual inconsistencies for GM
   resolution instead of silently applying changes.

Layered recovery order: database transaction → checkpoint restore +
truncation → journal re-injection → reconcile (post-commit). A
convergence test (failed pass → recover → clean final state) guards the
shared path.

### 9.3 Scope guard

The spine is a convention plus a ~150-line module, not a framework: no
plugin registries, no dynamic dispatch, no hidden scheduling.
Workflow/durable-execution engines, actor systems, tower-style middleware
stacks, and incremental-computation rebuilds were evaluated as
orchestration substrates and rejected (second source of truth; ops burden
against the single-deployable-unit rule; shape mismatch; append-only
inputs leave nothing to invalidate). The chronicle/journal design already
_is_ a journal/replay system — the spine only formalizes it. Research
memos and the rejection rationale are summarized in the Decisions log
(docs/architecture.md).

### 9.4 Consumers

- §6.1 per-turn pipeline — first concrete consumer (T5).
- §7.1 day-rollover tick — flagship flow; T6 decides checkpoint
  granularity inside multi-day batched passes (per-phase/per-day, never
  per-step, so one failure cannot lose the whole window).
- §8 tooling surface — `request → validate → apply` is itself a 3-step
  pipeline; the tool catalog reuses the same stage shape (T7).
- Save/restore and campaign creation flows.

## 10. Roadmap & open questions

Implementation phasing (FINAL — T7): foundation before subsystems;
each phase references the design sections that specify it and its
dependencies.

1. **Foundations (§1–2):** stable IDs (§1.2), materialized campaign
   lifecycle + creation inputs (§1.3–1.4), chronicle (§1.5), visibility
   (§1.6), DoltLite store + checkpoint mechanics (§1.7), migrations
   (§1.8), and the minimal §9 flow runner (§9.1–9.3 — pulled forward
   from Phase 5 per user decision 2026-12-11; later phases extend it) —
   everything depends on it.
2. **World & lore (§3):** rule repository (§3.2), scope hierarchy
   (§3.3), calendar module (§3.4), events + scheduling data (§3.5–3.6);
   static lore rides §1.3 materialization. Depends on: foundations.
3. **Entities (§4):** characters (§4.1), relationship edges (§4.2),
   orgs + cohesion (§4.3), inventory (§4.4), assets + voice samples
   (§4.5–4.6). Depends on: foundations + §3 anchors (scopes, rules,
   resource classes).
4. **Narrative (§5):** arcs (§5.1), threads/clocks (§5.2), beliefs
   (§5.3), reputation (§5.4). Depends on: §3 scheduling data + §4
   entities.
5. **Runtime & memory (§6):** store selection matrix (§6.3), per-turn
   pipeline (§6.1), prompt configurations (§6.2), recall/embeddings
   (§6.4), compression tiers (§6.5), context assembly (§6.6), profiles
   (§6.7). Depends on: §1.5/§1.7 + the record types to store and
   recall; the §9 flow module (landed minimal in Phase 1) gains its
   first consumer here — the per-turn pipeline — plus journal
   re-injection wiring; shared infrastructure thereafter.
6. **Simulation & chapters (§7):** day-rollover tick (§7.1), schedule
   adjustments (§7.2), chapters (§7.3), per-day checkpointing (§7.4),
   LOD/budgets + anchoring + bookkeeping (§7.5–7.7). Depends on: all
   prior phases (ticks read §3–§5 state; chapters distill §6 tiers).
7. **Tooling & UX completion (§8):** tool contract + catalog
   (§8.2–8.3), simulation/chapter controls (§8.4), image-generation
   module (§8.1). Depends on: every subsystem — tools are the surface
   over them.

Open questions (tracked; resolved in tickets):

- [x] ID grammar — RESOLVED: `<domain>.<kind>.<slug>` adopted
      (user-confirmed 2026-12-11, §1–2); exact grammar + validation
      finalized in T1.
- [x] Checkpoint/snapshot mechanics for materialized stories —
      RESOLVED (research verdict + DoltLite spike, 2026-12-11): git-
      flavored vocabulary (staged/committed/tag/branch/rewind/fork/
      regenerate) over the §9.2 stage-then-commit mechanism; saves =
      named immutable tags; what-if = branch refs. Mechanism: DoltLite
      (version-controlled SQLite fork) — adopted after a verification
      spike confirmed atomic stage-then-commit, one-file storage for
      chronicle+state+graph+vec1, and working Rust integration; hand-
      rolled CAS-over-SQLite rejected (would rebuild versioning, diffing,
      and vector storage by hand). T1 finalizes the concrete ref grammar + how folder assets relate to refs.
- [x] Chronicle schema & derived-state rebuild performance at millions of
      events — RESOLVED: incremental by design (user-confirmed 2026-12-11):
      event record {id=(pass_id,step_seq), day/date, scope, type, payload,
      visibility, provenance}, indexed (day,scope,type); derived state
      rebuilds from last checkpoint + later events; full replay is a last
      resort, not an operating mode.
- [x] Campaign variable store (ST getvar/setvar lesson) — RESOLVED: not
      needed; existing resources already cover it (chronicle events,
      authoritative state, entity records). No separate variable store.
- [x] Source-document/archive layer (ST Data Bank lesson) — RESOLVED: no
      separate document layer. Instead, the database choice (T5 store
      selection matrix) must ensure that whole-document-style retrieval —
      the capability a Data Bank offers — is covered inherently by the
      existing retrieval pipeline (semantic lookup over lore/chronicle/
      state), packaged up from there. See the note in §6.
- [x] Calendar module handle surface & default implementation — RESOLVED:
      standard surface as-is (user-confirmed 2026-12-11): structure
      declaration, date arithmetic, day-rollover detection, formatting,
      data-driven festival hooks; default implementation 7-day week /
      12-month (§3).
- [x] Graph store for relationship queries — RESOLVED: SqliteGraph, a
      lightweight SQLite-backed graph layer (recursive CTEs/views);
      relationship data lives in edge records (`rel.edge.*`, §4.2 —
      graph queries per §6.3).
- [x] Scene-tracker JSON schema finalization (T5) — RESOLVED: default
      schema adopted (user-provided, embedded in §6.1); schema
      configurable in the UI; candidate schemas validated + versioned
      with saves.
- [x] Tick phase ordering — RESOLVED: detection-first ordering adopted
      (user-confirmed 2026-12-11, §7.1) incl. multi-day batching.
- [x] Tick replay mechanics — RESOLVED: subsumed by §9 (chronicle-
      checkpoint replay + journal re-injection + bad-observation branch).
- [x] Pass journal / LLM observation record shape — RESOLVED: journal
      sidecar + re-invoke adopted (user-confirmed 2026-12-11): append-only
      journal {pass_id, step_seq, profile_id, input_hash, output, model,
      timestamp} at the shared `journal/` root (§1.3) (prunable
      once superseded); bad observation default = discard + re-invoke, GM
      corrective event when load-bearing.
- [x] Chronicle truncation semantics for failed passes — RESOLVED:
      stage-then-commit adopted (user-confirmed 2026-12-11, §9.2) —
      DoltLite-native via `dolt_commit` (failed passes never commit, so
      nothing is truncated); git vocabulary is the user-facing surface.
- [x] Checkpoint granularity for multi-day batched passes (T6) —
      RESOLVED: per-day granularity (§7.4) — one checkpoint ref per
      simulated in-game day, committed at that day's phase barrier;
      chapter close exposes a tag handle, day boundaries expose
      branch/rewind handles (§1.7 ref grammar).
- [x] Chapter auto-suggest heuristics — RESOLVED: hybrid, scoped to
      longer arcs with natural seams, not scene/day scale (§7.3).
- [x] Protected-list categories — RESOLVED: player-agreed events,
      PC-owned state, canon anchors (§7.1); enforcement mechanics remain
      T6 design.
- [ ] Tool permission tiers — OPEN (surfaced by T7 tool design): §8
      defines GM-facing tool classes, but player-facing vs GM-facing
      permission tiers (which controls a player may invoke directly —
      e.g., save/rewind vs tick trigger) are not yet specified;
      candidate resolution: gate §8.4 controls through the §1.6
      visibility layer plus a player/GM authority split.

## Appendix A: design inputs from research

Patterns gathered during discovery that inform this design:

- **Catalog/state split:** shipped content read-only; saves store deltas
  ("if a value can differ between two saves it doesn't belong in the
  catalog"). Two-pass ID resolve; dangling-ID policy.
- **AI never owns state:** propose → validate → apply; code rolls dice,
  clamps attitude changes (±1 step/scene on a fixed scale).
- **Three-way memory split:** fixed knowledge (rules/lore, semantic lookup),
  episodic history (similarity + recency), authoritative state (exact SQL,
  injected verbatim every turn, never fuzzy-retrieved).
- **Event sourcing:** append-only immutable event log = source of truth;
  world state derived by applying events; separate cheap runtime store for
  turn state (Tapestria pattern).
- **Layered context assembly:** stable rules layer → compressed memory
  snapshot (scenes/NPCs/plot threads/world facts) → per-turn state (active
  PCs, inventory, time, today's events); memory pipeline: turn event →
  salience filter → buckets → compression → scene-aware retrieval. NPC
  "soul" record survives compression (AiChatTrpg BP1–BP3).
- **Sheet-vs-state split** with per-NPC memories + believed flags (lies
  stored, revealed by code); time as code-owned minutes-since-day-1 with
  rendered mirror; deadlines + Blades-style clocks (dmbot).
- **Save engineering:** persistent vs derived vs transient classification;
  `schema_version` + append-only single-step migration chain; never reuse
  retired IDs; tombstone map for removed content; tagged formats skip
  unknown fields; refuse too-new saves cleanly.
- **Worldbuilding tooling** (World Anvil / LegendKeeper / Kanka / Campfire):
  custom fantasy calendars, scaled parallel timelines, family trees &
  diplomacy webs auto-derived from relationship edges, GM-only secret
  layers, reusable content blocks, autolinkers/backlinks.
- **Academic:** KG-based character persistence (arXiv 2612.02922);
  structured knowledge trees for epistemic pacing in detective games
  (who-knows-what controls revelation); schema-governed knowledge pipelines
  (G-KMS); GraphRAG; MythKernel evidence-bound beliefs, scoped notes,
  disclosure management; MemBook Session–Chapter–Memory Point hierarchy;
  hierarchical LLM summarization for long-form narrative (ACL 2025);
  hierarchical memory consolidation for persistent NPC personality.
- **AI-DM practice:** NarrativeEngine-P detects narrative jumps and runs
  background ticks to advance NPC goals, resolve faction conflicts, and
  update world state so the world believably moves forward.

## Appendix B: input-surface analysis (SillyTavern lessons learned)

Deep analysis (2026-12-11) of what inputs this simulation RPG needs to
work, grounded in SillyTavern's input surface: character cards, World
Info/lorebooks, prompt manager/context templates, macros & variables,
Data Bank, personas. Conclusions folded into the sections above; this
appendix records the reasoning.

### Input classes

1. **Authoring inputs (baseline, shipped; immutable):** static lore,
   characters, orgs, locations + scope declarations, item catalog, calendar
   declarations, rule modules (rule repository, §3), prompt configurations
   (§6.2).
2. **Campaign-creation inputs (player choices):** baseline selection,
   scope/setting declarations, player character/persona, avatar assets,
   rule-set & prompt-configuration selection, campaign start message +
   opening variants (§1–2).
3. **Play-time inputs:** player turn text; meta-commands (calendar/rule/
   inventory queries); declarations & consents (player-agreed events,
   chapter closes, protected lists).
4. **System-internal inputs:** scene tracker (§6.1), authoritative-state
   injection, recall retrieval results.
5. **Simulation inputs:** tick budgets, fidelity/LOD tiers, protected
   lists (§7.1).

### ST feature → our design mapping

| SillyTavern input                                                            | Lesson                                                | Where it lands                                                                                                       |
| ---------------------------------------------------------------------------- | ----------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Character card (desc, personality, scenario)                                 | Always-in-context core definition, token-budget aware | Entity records + context assembly (§6)                                                                               |
| First message / alternate greetings                                          | Opening defines style; variants as branch points      | Campaign start message (§1–2)                                                                                        |
| Example dialogue (mes_example)                                               | Voice consistency via samples, evicted when full      | Voice samples (§4)                                                                                                   |
| Character's Note / Author's Note                                             | Depth-pinned persistent guidance                      | Prompt configurations injection positions (§6.2)                                                                     |
| Post-History Instructions                                                    | Final-instruction slot has high priority              | §6.2 post-history slot                                                                                               |
| World Info (keys, order, position, probability, inclusion groups, recursion) | Conditional, budgeted, ordered lore injection         | Recall pipeline + context assembly (§6); activation config is an authoring input                                     |
| WI sources: global / character / persona / chat                              | Layered lore scopes                                   | Baseline vs campaign vs per-entity lore                                                                              |
| Data Bank (resource docs)                                                    | Source documents backing lore                         | Resolved: no separate layer — database choice makes whole-document retrieval inherent to existing pipeline (§6, §10) |
| Prompt manager + itemization                                                 | Configurable prompt building; inspect what was sent   | Prompt configurations + inspection (§6.2)                                                                            |
| Macros {{char}} {{user}} {{time}} {{date}}, {{roll}}                         | Template variables incl. calendar-derived             | §6.2 slots; calendar module (§3)                                                                                     |
| Variables getvar/setvar (local/global/character/chat scope)                  | Lightweight bookkeeping without schema churn          | Resolved: existing resources cover it — no separate variable store (§10)                                             |
| Personas (name/desc/avatar/lore)                                             | User-side identity object                             | PC/persona setup (§1–2)                                                                                              |
| Avatars (card + persona)                                                     | Portrait per entity                                   | Avatar system (§4)                                                                                                   |
| API presets / connection settings                                            | Per-role model + parameter wiring                     | Model profiles (§6)                                                                                                  |
| Talkativeness / group-chat shaping                                           | N/A — single GM, no multi-char auto-order             | Not adopted                                                                                                          |

### Gaps this analysis closed

- Rule repository was missing as a dedicated design element → §3.
- Prompt configurations/inspection were implied by model profiles but
  unspecified → §6.2.
- Campaign start message / creation-input assembly was unspecified → §1–2.
- Avatar system was absent → §4.
- Voice samples (character speaking-style conditioning) were absent → §4.
- Deliberately not adopted: WI-style keyword-triggered injection —
  recorded explicitly in §6 (semantic retrieval is our default; keyword
  triggers only if they prove necessary).
- Resolved: campaign variable store (getvar/setvar) — existing resources
  (chronicle, authoritative state, entity records) already cover the
  bookkeeping it provided; no separate store (§10).
- Resolved: Data-Bank source documents — no separate layer; the T5
  database choice must make that retrieval capability inherent to the
  existing pipeline (§6, §10).
