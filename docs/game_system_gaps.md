# Game system design gaps

Living audit of shortcomings in the game content pack and rule-system
design (`game_system.md`), surfaced by adapting a real external rule system
to the pack format. Source exercise: the *Mage: The Awakening* sample
setting pack (Mage: The Awakening 1e adaptation, gitignored under
`sample_settings/`, task 0009).

## Purpose

Capture every place where the current design (pack format, rule
repository, id grammar, character/org/item wires) strains against a
rules-heavy tabletop system, so the design can be adjusted with evidence
rather than anecdote. This doc is updated in place as findings are
confirmed or new ones surface; superseded findings are rewritten, not
kept as history (history lives in git).

## Method

Build a complete, playable-baseline content pack for a real published
rule system strictly within the existing format contract (no code
changes), and record every friction point, workaround, and unforced
error. Each finding must cite concrete evidence: a pack artifact, a
loader/types source location, or a design-doc section.

## Findings

<!-- Filled by task 0009 T6. Format per finding:
### G-<n>: <title>
- Evidence: <concrete pointer>
- Impact: <what breaks or strains>
- Severity: low | medium | high
- Suggested direction: <adjustment idea, non-binding>
-->

Findings below were surfaced by the task-0009 sample-pack exercise:
G-1…G-17 are the research seeds from the task gap log
(`docs/tasks/0009-mage-sample-setting-pack.md`, gitignored flow state),
dispositioned in place with construction evidence; G-18/G-19 are new,
surfaced by the T5 materialization exercise. Working-doc references cite
that file by line; engine references cite `file:line` at the time of the
audit (2026-12-19). Status values: OPEN, MITIGATED-BY-`<artifact>`,
RESOLVED, DOC-FIX-RECOMMENDED. Fold-ins (T4 thinness F-1…F-5, F-T5-1…4,
OBSERVATION-2, CG-8) are mapped under "Seed mapping" at the end of this
section.

### G-1: Rule bodies are free-form JSON

- **Status**: OPEN
- **Description**: Rule-entry bodies are untyped JSON (`RuleWire.body:
  Value`); the loader validates id grammar and ref resolvability but no
  body semantics. A typo'd tracker ref or misspelled field inside a body
  is invisible to the loader and surfaces only when the AI-GM misreads
  the rule at runtime.
- **Evidence**: server/src/game/types.rs:64-65 (`body: Value`, "Free-form
  entry body"); loader.rs validates ids/refs only (no body schema exists);
  T2 authored 54 entries whose bodies are prose+JSON with no schema
  (seed: working doc L262-263).
- **Impact**: silent semantic errors in the rule repository; no
  machine-checkable rule content; every downstream consumer must
  re-parse prose.
- **Severity**: high
- **Suggested direction**: per-kind body schemas (check/tracker/procedure),
  or a lint/dry-run pass that resolves intra-body refs (pairs with G-15).

### G-2: No first-class spell/rote entity

- **Status**: OPEN (workaround in use: rotes-as-items)
- **Description**: The pack format has no spell/rote entity type; spells
  must ride item/lore/rule bodies. T2 sharpened this: the phrase "spell
  level" appears 0× in the 1e book (grep re-verified 2026-12-19); the real
  structure is 5 gating layers (per-Arcanum spell lists; Magical
  Proficiency chart; 5-dot cap + Arcana Mastery by Gnosis; rote rating =
  highest required Arcanum; per-cast factor ladders). The pack encodes the
  layers, but no first-class spell entity exists to hang any of them on —
  rotes ride as `item.catalog.*` entries. Fold-ins confirm the absence is
  systemic: F-1 — "focused item" has 0 book hits, so that item slot is a
  marked-up triple mapping (Order Tools / Enhanced-Item merits), not a
  book rule; F-4 — grimoires are spell-created objects with no sample
  grimoire in the book, so the pack's grimoire is sample-original;
  F-5 — artifacts "cannot be created by mages" (book L6952-6955; Merit
  purchases), so encoding one as a catalog item is a workaround parallel
  to rotes-as-items.
- **Evidence**: sample pack `items.json` entries
  `item.catalog.rote-supernal-vision` / `rote-control-light` (rotes as
  items); t4-spec-B.md §6.1 L548-569 (F-1…F-5); working doc L308-313
  (G-2/G-3 CONFIRMED + sharpened); grep "focused item" = 0 hits in the
  extracted 1e text (1.8 MB, `/tmp/opencode/mta/mta.txt`).
- **Impact**: spell structure (factors, rotes, gating layers) is not
  queryable; every spell-like object needs a bespoke body convention;
  id-grammar slots get filled by non-rule mappings (F-1).
- **Severity**: high
- **Suggested direction**: add a spell/rote content kind (or a documented
  `item.catalog.*` body convention as the normative workaround), so
  gating factors and ratings become structured data.

### G-3: No mechanically resolvable checks (declared boundary, friction recorded)

- **Status**: OPEN (partly a declared design boundary)
- **Description**: Rules are prose+JSON for the AI-GM to consume; the pack
  cannot express mechanically resolvable checks. §3.2 routes resolution
  through the AI-GM by design ("code owns dice and stat state — AI
  proposes, code disposes"), so this is partly intended; the recorded
  friction is that mechanically resolvable structures (factor ladders,
  target numbers, the 5 gating layers of G-2) exist only as prose inside
  body JSON, and the simulation path passes rules to the model as a
  free-text prompt slot.
- **Evidence**: game_system.md §3.2:384-386 (Consumption);
  server/src/simulation/batch.rs:932 (`rules: &'a str` — the window-run
  context carries rules as an opaque prompt string); rule bodies are
  prose (sample pack rules.json); seed: working doc L267-268.
- **Impact**: deterministic re-checking of a roll is impossible without
  re-reading prose; rule fidelity depends on prompt construction.
- **Severity**: medium
- **Suggested direction**: if mechanical resolution is ever wanted, a
  check-DSL subset (modifiers, target numbers, factor tables) inside
  `rule.check.*` bodies; otherwise document the AI-GM-consumption
  contract as normative.

### G-4: Tracker granularity — untyped values, entry-count explosion

- **Status**: OPEN
- **Description**: No typed values — dots are unbounded ints in practice
  and Path/Order are free text; per-skill/per-Arcanum trackers explode
  entry counts (38 of the sample pack's 54 rule entries are one-line
  attribute/skill/Arcanum/resource declarations); character-body ↔
  tracker binding is convention only (§4.1 documents field groups, the
  wire is tolerant JSON).
- **Evidence**: kind-segment count of sample pack rules.json: 54 entries,
  38 one-line declarations (verified 2026-12-19); server/src/characters/
  dal.rs:221-245 (`validate_stats` enforces only `rule.tracker.*` key
  grammar + JSON-number values — no range/step/semantics); seed: working
  doc L269-272.
- **Impact**: rules.json bloats linearly with system vocabulary; a
  "dot" is indistinguishable from any int; two packs can key the same
  stat differently.
- **Severity**: medium
- **Suggested direction**: typed tracker declarations inside
  `rule.tracker.*` bodies (value range, step, semantic type), validated
  at load.

### G-5: External source dependency; citation provenance is operational, not bibliographic

- **Status**: OPEN
- **Description**: Base dice rules + the full skill list live in the
  external WoD Rulebook; a pack cannot cite or require external sources
  (the sample marks external dependency in body prose: generic Willpower
  burn mechanics are "external WoD"). Fold-in OBSERVATION-2 (T3 review):
  citation provenance is operational but not bibliographic — pack "p.N
  (marker N)" labels use the EXTRACTION marker throughout; the
  marker = printed page + 2 offset is established by cross-reference
  only (dump footers carry no printed page numbers), so a reader with
  the physical book needs marker−2. Two source charts are garbled in the
  extraction (Effects-of-Gnosis, marker 78; Paradox Duration, marker 270)
  and must carry explicit garble/AMBIGUITY flags rather than invented
  values; "Seachange" is a GM coinage (0 book matches) and must be marked
  GM-origin in lore.
- **Evidence**: sample pack rules.json:1612/:1684 ("external WoD"
  annotations); working doc L321-332 (citation discipline + OBSERVATION-2
  addendum); t2-spec-B.md:585-593 (CG policy: quote to boundary + flag);
  seed: working doc L273-275.
- **Impact**: packs are not self-contained; citations are reproducible
  against the dump but not against the physical book; garbled source
  tables force flag-carrying workarounds.
- **Severity**: medium
- **Suggested direction**: a pack-level source registry (external sources
  with citation keys + offset conventions), or a normative citation
  convention in game_system.md §3.2.

### G-6: All-or-nothing pack — no minimal or partial packs

- **Status**: OPEN
- **Description**: The pack format requires all eight content files; there
  is no minimal/partial pack (e.g. a rules-only module reusable across
  settings). T1 confirmed this empirically while building the skeleton.
- **Evidence**: server/src/game/loader.rs:592 ("content file and must
  exist on disk (missing ⇒ named io error)") and :610 ("Inventory
  completeness (D2): the pack format requires all eight"); T1 run record
  "all-or-nothing inventory confirmed (G-6 confirmed)" — working doc
  L497-498; seed: working doc L276-277.
- **Impact**: a rules-only module cannot ship or be reused; every setting
  must re-express boilerplate (interlocks with G-14).
- **Severity**: medium
- **Suggested direction**: declared minimal file set + optional content
  files, or module-level pack subsets.

### G-7: No conditional/triggered rule representation

- **Status**: OPEN
- **Description**: Paradox triggers, Willpower-spend effects, and similar
  condition→effect rules exist only as prose inside body JSON; nothing in
  the format can express or fire a trigger.
- **Evidence**: sample pack rules.json entries
  `rule.procedure.paradox-trigger-resolution` and the consolidated
  Willpower-spend entry ("Consolidates EVERY Willpower expenditure the
  book defines …" — rules.json:1684) are prose; seed: working doc
  L278-279.
- **Impact**: the simulation cannot fire, inspect, or schedule triggers;
  the AI-GM must re-read prose on every encounter.
- **Severity**: medium
- **Suggested direction**: a trigger-condition schema on rule records
  (condition predicate → effect), or a dedicated trigger content kind.

### G-8: §4.1 character field groups documented but unenforced; scope-kind chain obligations unenforced at load

- **Status**: OPEN
- **Description**: §4.1 character field groups are documented but
  unenforced — two packs can encode "the same" stats differently (only
  `secrets` shape and `stats` key grammar are write-validated). T3-B
  extended this to scope: the loader does not check that an instance id's
  kind-segment equals its declared kind, and has NO kind-cycle detection
  at load time (the store's `KindCycle` gate exists for later stages
  only) — chain termination is a pack-author obligation, unenforced.
- **Evidence**: server/src/characters/dal.rs:173-198
  (`validate_body`: "Free-form values inside the other field groups are
  not shape-checked"); loader.rs:296-351 (`load_scope`: parent-kind
  existence only, two-pass; unresolved parents go to the dangling report,
  not a hard error) and :643-687; working doc L317-320 (G-8 EXTENDED);
  seed: working doc L280-281.
- **Impact**: cross-pack compatibility is convention; a cyclic scope-kind
  chain loads clean and only bites at a later stage.
- **Severity**: medium
- **Suggested direction**: per-field-group schema validation at load;
  kind-cycle detection moved to load time.

### G-9: Runtime resource state has no representation

- **Status**: OPEN
- **Description**: Mana spend per turn, Wisdom degeneration, Destiny dice
  pools and similar dynamic resources have no pack/baseline
  representation; only static tracker values exist.
- **Evidence**: sample pack ships only static `rule.tracker.*` entries
  (mana/wisdom/willpower/gnosis declarations in rules.json); seed:
  working doc L282-284.
- **Impact**: dynamic resource semantics live only in the AI-GM's
  context; no baseline can enforce spend/recover cadence.
- **Severity**: medium
- **Suggested direction**: resource declarations (initial-value source,
  spend/recover rules) as a content kind, or baseline-registered
  resource domains.

### G-10: Events take bare day numbers and carry no narrative payload

- **Status**: OPEN
- **Description**: Events take bare `scheduled_day: i64` — no
  calendar-relative expressions ("next equinox") and no cross-calendar
  anchoring. Fold-in F-T5-2: `EventWire` has no `label`/`body` — pack
  events are pure scheduling metadata; event narrative must ride lore/
  rule bodies that the event's anchor+prereqs point at.
- **Evidence**: server/src/game/types.rs:68-105 (`EventWire` fields:
  event_id, scope_anchor, scheduled_day, window_start/end, player_agreed,
  undecided, world_event, visibility, prereqs — no label/body); working
  doc L341-344 (F-T5-2); sample pack events.json (4 events, scheduling
  metadata only); seed: working doc L285-286.
- **Impact**: dates are absolute ints decoupled from the calendar module;
  event content is structurally separated from the event record.
- **Severity**: medium
- **Suggested direction**: calendar-relative date expressions; `label`/
  `body` fields on EventWire.

### G-11: Org `stock` refs only catalog items — no abstract resources

- **Status**: OPEN
- **Description**: Org `stock` refs only `item.catalog.*` — no abstract
  resources (Mana, favors, influence) with quantities. In the sample pack
  every org's `stock` array is empty: nothing expressible could stock a
  Sanctum network, Mana source, or political favor.
- **Evidence**: sample pack orgs.json (`"stock": []` on all sampled
  orgs; 7 orgs total); seed: working doc L287-288.
- **Impact**: org power structure is unexpressible; orgs.json cannot
  carry the resource layer a Mage campaign needs.
- **Severity**: low
- **Suggested direction**: a stock-entry shape allowing abstract
  resource refs with quantities (or a separate org-resources file).

### G-12: No visibility/tier concept on rules, scope, calendar, orgs, items

- **Status**: OPEN
- **Description**: Rules have no visibility/tier concept (lore/events
  do) — secret rules cannot be GM-only at pack level. T3-B extended
  this: scope + calendar wires also carry NO visibility/tier fields
  (visibility.rs L36, Gm < Player) — visibility is lore-only (and events
  per seed). Fold-in F-3: OrgWire/ItemWire likewise carry no visibility
  or tier field; org provenance/visibility is a materialization concern.
- **Evidence**: server/src/visibility.rs:36-53 (`Visibility` enum,
  Gm < Player); t4-spec-B.md §1.5/§6.1-F-3 (OrgWire/ItemWire field
  inventory, types.rs:163-168 comment vs game_system.md §1.6/§4.3);
  working doc L314-316 (G-12 EXTENDED); seed: working doc L289-290.
- **Impact**: GM-only rules/orgs/items can only be hidden by convention
  or materialization-time filtering; tier-gated content (e.g. high-
  Arcana secrets) has no pack-level representation.
- **Severity**: medium
- **Suggested direction**: uniform visibility/tier fields across all
  content wires, or a documented materialization-time visibility policy.

### G-13: ID grammar friction — two slug grammars

- **Status**: RESOLVED (DOC-FIX applied 2026-12-19: §1.2 now carries
  the two-grammar per-position table)
- **Description**: §1.2 kebab-case slugs vs game/word-segment slugs with
  underscores — two grammars to keep straight. T1 confirmed: module/
  tracker slugs are word-segments with underscores (`rule.tracker.willpower`)
  while entity ids are kebab-case (`item.catalog.focused-item`); the
  sample pack must mix both correctly in every id.
- **Evidence**: T1 run record "slug = word-segment w/ underscores;
  entity ids = kebab-case — G-13 confirmed" — working doc L497-498;
  game_system.md §1.2; loader.rs word-segment validation; seed: working
  doc L291-292.
- **Impact**: authoring errors; validation must distinguish the two
  grammars per position.
- **Severity**: low
- **Suggested direction**: DOC-FIX — §1.2 should show both grammars
  side-by-side with examples and per-position rules (recommended fix
  text: add a "two grammars" table to §1.2 listing which positions take
  kebab-case slugs vs word-segments).

### G-14: No pack-level modularity/versioning for rules

- **Status**: OPEN
- **Description**: Rule modules cannot be selectively applied or
  versioned; §3.2 module selection is a manual creation-time act with no
  pack support (the manifest lists all eight content files with a single
  pack-level `version`).
- **Evidence**: game_system.md §3.2:366-376 (modules are records;
  selection + extension at creation); sample pack game.json (slug,
  version 1, eight content files — verified) and rules.json (6 modules,
  no per-module version); seed: working doc L293-295.
- **Impact**: no rules-only reuse (interlocks with G-6); a module cannot
  be versioned independently of the pack.
- **Severity**: medium
- **Suggested direction**: per-module version fields + a selection
  manifest, so modules ship and apply selectively.

### G-15: Dev ergonomics — load/materialization validation split; no dry-run

- **Status**: MITIGATED-BY-`server/tests/sample_pack_mta.rs` (load-level
  only; materialization dry-run still missing)
- **Description**: No CLI/dev command loads a pack or dry-runs
  materialization; validation required writing a Rust test. Fold-in
  F-T5-3 sharpens this into a design gap: load-time vs
  materialization-time validation are split — entry-ref acyclicity
  (story_materialize.rs:26/:173-188), secrets shape (characters/dal.rs:
  179-218), and stats-key grammar (:225-245) fire only at
  write/apply time; a pack can load 100% clean and still be
  unmaterializable. Defects D-1 (rule-entry ref cycles: 5 cyclic SCCs
  covering 39 of 54 entries, 45 stuck) and D-2 (6 bare-string `secrets`,
  characters.json L70/145/221/297/372/417) proved it — both found only
  by running create_story on the real pack, never before (game_materialize
  .rs uses hand-rolled fixtures).
- **Evidence**: working doc L334-358 (F-T5-3), L249 (D-1/D-2 closure
  record), L489-498 (T1 harness run); server/tests/game_materialize.rs:52
  /:65 (`fixture_dir`/`write_pack` — hand-rolled fixtures), :436
  (`dangling_pack_rejected`); server/src/campaign/story_materialize.rs:23
  -26/:173-188; server/src/characters/dal.rs:179-218; t5-spec.md §4
  (D-1/D-2 verdicts); seed: working doc L296-298.
- **Mitigation**: the D3 amendment keeps `server/tests/sample_pack_mta.rs`
  as a permanent skip-capable harness (working doc L395/L408) — but it
  exercises `load_game_pack` only, not materialization.
- **Impact**: an unmaterializable pack can ship "clean"; the feedback
  loop for materialization defects is a full create_story run.
- **Severity**: medium (residual after mitigation)
- **Suggested direction**: a dry-run materialization check (CLI flag or
  test helper) that runs the topo orders + write-time gates against a
  pack without a store, and/or a pack-lint command.

### G-16: No creature/entity template

- **Status**: OPEN
- **Description**: Monster statblocks must live as `char.npc.*` body
  conventions; creature stats are not tracker-keyed and the character
  model has no monster shape.
- **Evidence**: sample pack characters.json (12 characters; creature
  content rides `char.npc.*` body conventions — verified 2026-12-19);
  seed: working doc L299-301.
- **Impact**: creature content is invisible to the tracker machinery; no
  standard monster shape exists for reuse across packs.
- **Severity**: medium
- **Suggested direction**: a creature template convention, or an entity-
  type extension that lets non-PC statblocks key trackers.

### G-17: Integration opacity — pack bodies land in free-form store columns

- **Status**: OPEN
- **Description**: Pack bodies land in free-form store columns; nothing
  downstream (store queries, MCP read paths, materialization) can index
  or interpret rule-scored stats or spell structures. `LoadedPack`
  exposes only `pack`/`content_hash`/`dangling` — no semantic index; the
  dangling report itself is never fatal at load. The simulation path
  consumes rules as a free-text prompt slot (batch.rs:932), and events
  are never materialized at pack-apply time (story_materialize.rs:81-82:
  "Event templates are NOT materialized here").
- **Evidence**: server/src/game/loader.rs:37-48 (`LoadedPack` struct +
  "the report itself is never fatal here"); server/src/simulation/
  batch.rs:925-936 (`WindowRun.rules: &'a str`); server/src/campaign/
  story_materialize.rs:81-82; seed: working doc L302-304.
- **Impact**: rule content is usable only by re-reading prose through an
  LLM prompt; no queryable rule/stat index exists for tools or MCP.
- **Severity**: high
- **Suggested direction**: structured columns or a queryable index over
  rule bodies; typed MCP read paths for rule-scored stats.

### G-18: Entry `refs` double as dangling-resolvable refs AND materialization order edges (NEW — F-T5-4)

- **Status**: RESOLVED via DOC-FIX (applied 2026-12-19: §3.2 now
  documents the order-edge contract; option (b)'s `refs`/`after` split
  remains a future alternative if the double duty ever strains)
- **Description**: Entry `refs` serves two roles at once: a
  dangling-resolvable reference (game_system.md §3.2: "a check
  referencing a tracker or another check names `rule.*` IDs") AND a
  materialization ORDER edge — `topo_order` consumes in-pack refs as
  parent edges and fails named-Invalid on cycles ("pack content must be
  acyclic"). The acyclicity obligation is undocumented at pack level:
  §3.2 says nothing about ordering. T2 consequently authored semantic
  cross-refs as order edges — the root cause of defect D-1 (5 cyclic
  SCCs covering 39 of 54 entries, 45 stuck; the T5 repair removed 36
  edges across 11 entries per t5-spec §4.5, recorded at working doc
  L249; count not re-tallied during this audit).
- **Evidence**: server/src/campaign/story_materialize.rs:23-26
  (`topo_order` doc: "Anything left stuck is a dependency cycle — a
  named `Invalid` listing the stuck ids (pack content must be acyclic)")
  and :173-188 (refs filtered to in-set entries become order edges);
  game_system.md §3.2:377-380 (References bullet — dangling policy
  only); working doc L353-358 (F-T5-4); t5-spec.md §4.3/§4.5.
- **Impact**: authors writing semantic cross-references silently create
  ordering constraints; cycles surface only at materialization (see
  G-15); the contract is undiscoverable from the design doc.
- **Severity**: high
- **Suggested direction**: (a) DOC-FIX — extend the §3.2 References
  bullet with: "An in-pack `refs` entry is also a materialization order
  edge: rule entries must form a DAG under in-pack refs; a cyclic ref
  set is a named materialization error. Keep semantic cross-references
  out of `refs` unless they are genuine ordering dependencies." Or
  (b) split `refs` (semantic) from `after`/`requires` (ordering) in the
  wire format.

### G-19: `pred.*` / `resclass.*` prereq classes have no pack declaration surface (NEW — F-T5-1)

- **Status**: OPEN (DOC-FIX applied 2026-12-19: §3.6 now states
  pred/resclass are baseline-only and unreachable from pack content; a
  declaration surface remains an open direction)
- **Description**: §3.6 defines event prerequisites that may reference
  state predicates by ID and resource classes as baseline-registered
  domains (`pred`, `resclass`) — but the pack format has no declaration
  surface for either: the manifest's eight content files carry no
  predicates/resources file. Any such ref therefore lands in the dangling
  report and is FATAL at story creation (story.rs:108-116 refuses any
  pack with non-empty dangling). Packs can only express `event.*` prereqs
  and `item.catalog.*` resource reqs — the T5 design constraint forced
  by this.
- **Evidence**: game_system.md §3.6:496-503 (prereqs reference "state
  predicates by ID … state predicates and resource classes are
  baseline-registered domains (`pred`, `resclass`) via the §1.2
  registration clause"); server/src/campaign/story.rs:107-116 (dangling
  ⇒ `stage_failed`); sample pack game.json (eight content files — no
  predicates/resources file); working doc L335-341 (F-T5-1).
- **Impact**: §3.6's pred/resclass vocabulary is unreachable from pack
  content; any attempt kills story creation outright.
- **Severity**: high
- **Suggested direction**: add declaration files (or a baseline
  registration list shipped with the pack) for `pred`/`resclass`, or
  clarify in §3.6 that these domains are baseline-only and packs cannot
  extend them (DOC-FIX either way).

### Seed mapping

| Source finding | Disposition |
|---|---|
| G-1…G-17 research seeds (working doc L262-304) | confirmed/refined in place — each entry above cites its seed |
| F-T5-1 — `pred.*`/`resclass.*` no declaration surface | NEW G-19 |
| F-T5-2 — EventWire no `label`/`body` | folded into G-10 (extension) |
| F-T5-3 — load/materialization validation split | folded into G-15 (with D-1/D-2 discovery evidence) |
| F-T5-4 — entry `refs` double-duty | NEW G-18 |
| T4 thinness F-1 — "focused item" no 1e rule (0 grep hits) | folded into G-2 (extension) |
| T4 thinness F-2 — rote names ("Peacetime" excluded, 0 hits) | folded into G-2 (confirms rote-as-item workaround) |
| T4 thinness F-3 — OrgWire/ItemWire no visibility/tier | folded into G-12 (extension) |
| T4 thinness F-4 — grimoire is sample-original | folded into G-2 (extension) |
| T4 thinness F-5 — artifacts not craftable (Merit purchases) | folded into G-2 (extension) |
| OBSERVATION-2 — citation provenance operational not bibliographic | folded into G-5 (extension) |
| CG-8 — Manifestation tier-5 boundary note | Open questions (unverified) |

## Open questions

- **CG-8 (unverified — carried from working-doc record)**: Manifestation
  entity tier-5+ text beyond extraction file L32150 was left unread
  during T2; tiers 1-4 were transcribed with a boundary note
  (t2-spec-B.md:589-590; queued for T6 at working doc L577). Whether the
  tier-5+ text contradicts the pack's Manifestation encoding is untested.
- **Garbled extraction charts**: Effects-of-Gnosis (marker 78) and
  Paradox Duration (marker 270) are garbled in the extraction and need
  re-extraction against the physical book to resolve; the pack carries
  explicit garble/AMBIGUITY flags per CG policy (working doc L321-324).
- **"Seachange" GM coinage**: 0 book matches; grounded in Fall of
  Atlantis and marked GM-origin in lore — whether to keep or replace it
  is a setting decision, not an engine gap (working doc L324-326).