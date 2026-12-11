# Serious Tavern — Game State & Context Management System

**Status: design in progress** (task `0001-game-state-system-design`).
This living document records the design agreements made so far. Sections
marked "design pending" are being fleshed out ticket-by-ticket; everything
else is settled direction that the detailed design must honor.

Companion state: `docs/tasks/0001-game-state-system-design.md` (ticket
checklist T1–T7; gitignored flow state) and the Decisions log in
`docs/architecture.md`.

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
- **Persistence:** multi-store by design — SQLite-class relational store
  for authoritative state, vector store for semantic recall of large chat
  histories, selective per data type. Schema versioning + migrations from
  day one.

## 1–2. Foundations (T1 — design pending)

Settled direction:

- **Stable namespaced IDs** for every entity (`char.marlow`,
  `item.emberglass_vial`, `event.*`, `org.*` …). References are by ID,
  never array indices or positions. Explicit dangling-ID policy.
- **Baseline / campaign / delta lifecycle:** the shipped game-state
  baseline (campaign template) is immutable and read-only; each game is a
  campaign that starts from the baseline and stores only deltas. "Game A"
  and "Game B" both start from the same shipped baseline and diverge
  independently. If a value can differ between two saves, it is not in the
  baseline catalog.
- **Immutable event chronicle (event sourcing):** append-only log of
  events is the source of truth; world state is derived by applying events;
  a cheap runtime store holds turn state. Every write carries provenance
  (observed / simulated / authored).
- **Visibility layer:** cross-cutting on every entity — GM-only vs
  player-facing. Drives hidden events, secret lore, belief disclosure, and
  the post-tick report filtering.
- **Save engineering:** `schema_version` + append-only single-step
  migration chain; never reuse retired IDs; tombstone map for removed
  content; tagged formats skip unknown fields; refuse too-new saves
  cleanly.

Open for T1: concrete ID grammar, delta storage format, chronicle schema,
migration mechanics.

## 3. World & lore (T2 — design pending)

- **Three-tier lore:**
  - *Static* — present with every story of the game (part of the universe).
  - *Versioned* — introduced/shipped per game version; part of the shipped
    baseline, still immutable during play.
  - *Evolving* — changes through the story (relationships, territories,
    reputations); lives in campaign state.
- **Locations/places:** anchors for characters, orgs, events; hierarchy
  (region → place → scene?) TBD in T2.
- **Calendar:** custom calendar structures (fantasy months/weekdays/years);
  day-scoped events; querying other days. Event flags: **player-agreed,
  undecided, world event, hidden (storyteller-only)**.
- **Event dependencies:** events/tasks carry prerequisites and resource
  conditions so the simulation loop can detect when a scheduled event stops
  making sense (e.g., supply line disrupted → construction completion date
  must shift).

## 4. Entities (T3 — design pending)

- **Characters:** motivations, appearance, traits, state; per-NPC memory
  with importance and *believed* flags (lies are stored as believed-false;
  revealed by code, not memory).
- **Relationships:** typed edges (direction, kind, strength, evolution);
  family trees and diplomacy webs are *views derived* from edge data, not
  stored separately.
- **Organizations:** records like characters, plus a **cohesion model** —
  inputs (leadership, resources, internal conflicts, external pressure…)
  and observable outputs (cooperative org vs disorganized rabble) that
  affect how orgs act in simulation and how they respond to player actions.
- **Inventory:** authored **item catalog** (baseline, immutable) vs
  **owned inventory** (campaign state referencing catalog by stable ID).

## 5. Narrative state (T4 — design pending)

- **Long-term arcs:** plot threads with status, stakes, scheduled beats.
- **Short-term threads/quests:** progress clocks (size/filled, Blades-style)
  and deadlines, computable from the chronicle.
- **Knowledge & belief:** "who knows what" — evidence-bound beliefs, scoped
  notes, disclosure state; controls hidden-event revelation pacing and
  prevents NPCs knowing secrets they shouldn't.
- **Reputation/standing:** per faction; feeds org cohesion and NPC behavior.

## 6. Runtime & memory (T5 — design pending)

- **Store selection matrix:** per data type — SQLite (authoritative state),
  vector store (recall over millions of chat points), graph (relationship
  queries?), derived views — each choice justified.
- **Three-way memory split:** fixed knowledge (rules/lore; semantic lookup),
  episodic history (similarity + recency retrieval), authoritative state
  (exact, injected verbatim every turn, never fuzzy-retrieved).
- **Recall pipeline:** turn event → salience filter → buckets → compression
  → scene-aware retrieval. NPC "soul" records (goals, voice, boundaries,
  relationships, secrets, memory hooks) survive compression.
- **Context assembly (layered, budgeted):** stable rules layer → compressed
  memory snapshot (scenes/NPCs/plot threads/world facts) → per-turn state
  (active PCs, inventory, time, today's events). Fits configurable token
  budgets.
- **Model profiles:** per-role model wiring (narration / embeddings /
  summarization), self-hosted or web.

## 7. Simulation loop & chapters (T6 — design pending; direction settled)

### 7.1 Day-rollover tick (user-confirmed)

In-fiction day/time is tracked as the chat progresses. **When the date rolls
over, play pauses and the simulation runs**, then a **visibility-filtered
"what was checked" report** is shown (hiding GM-only details, to show the
system is working), then normal play resumes. **If a reply was cut off, it
is completed before returning control to the player** so the story isn't
broken mid-sentence.

Tick phases (ordering TBD in T6; deterministic code passes first, LLM
narrative passes second):

1. Collect the day's chronicle entries; compute deterministic deltas
   (deadlines, clocks, obligations).
2. Simulate the world: loop organizations and important NPCs to advance
   world state.
3. Calendar reconciliation: inspect future events against the new state;
   propose adjustments where dependencies broke.
4. Summarize & consolidate: daily summary for record keeping; memory
   management — all specific details retained for recall, but only what's
   needed stays hot.
5. Emit new chronicle events (with provenance) and publish the
   "what changed while you were away" report.

Design requirements:

- **Idempotent/replayable ticks** — crash mid-tick, rerun, same result
  (event-sourced replay). Multi-day skip/catch-up semantics defined
  explicitly.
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
  drastically alter player-adjacent NPCs without consent (protected list).

### 7.2 Schedule adjustments (user-confirmed: propose → GM applies)

When simulation invalidates a scheduled event, the tick **flags the
inconsistency and proposes an adjustment with reasoning**; the AI-GM applies
it as a recorded, justified change. No silent auto-cascades.

### 7.3 Chapters (user-confirmed: manual close + auto-suggest)

A chapter closes a period of history and distills it (e.g., spring semester
→ summer closes spring semester). Goal: context management + bookmarks to
move events along.

- **Close triggers:** player/GM can close manually; the system also
  **auto-suggests** close-worthy moments (semester end, arc resolved);
  the player confirms distillation.
- **Chapter close is itself a chronicle event.**
- **Memory hierarchy:** raw chronicle → daily digests → chapter distillate
  → campaign bible (static facts that persist). Higher tiers feed context
  assembly; all tiers remain recall-queryable.
- **State-vs-history rule:** only *history* distills on chapter close —
  live state (relationships, org cohesion, inventories, beliefs,
  reputation) survives intact.
- **Bookmarks/checkpoints:** chapter boundaries are state snapshots —
  natural save points and natural branch points (ties into the baseline /
  campaign divergence model). Closed content stays retrievable via recall,
  just not hot in context.

## 8. Tooling surface (T7 — design pending)

- AI-GM tool catalog per subsystem: read/query tools and propose-write
  tools; every write goes through `request → validate → apply`.
- Simulation controls: trigger/inspect tick, resolve consistency flags,
  review proposed schedule adjustments.
- Chapter controls: open/close/distill, list checkpoints.
- Calendar/rule tools: fetch rules, perform checks under rules, hard-stat
  trackers feeding checks; query events for any day.

## 9. Roadmap & open questions

Implementation phasing (draft — T7 finalizes):

1. Foundations (IDs, chronicle, versioning) — everything depends on it.
2. World + entities (lore, calendar, characters, orgs, inventory).
3. Narrative (arcs, threads, beliefs, reputation).
4. Runtime & memory (stores, recall, context assembly, profiles).
5. Simulation loop & chapters.
6. Tooling surface completion + UX.

Open questions (tracked; resolved in tickets):

- [ ] Concrete ID grammar & delta storage format (T1)
- [ ] Chronicle schema & derived-state rebuild performance at millions of
      events (T1)
- [ ] Graph store needed for relationship queries, or SQL + views enough?
      (T5)
- [ ] Exact tick phase ordering & replay mechanics (T6)
- [ ] Chapter auto-suggest heuristics (T6)
- [ ] Protected-list semantics for simulation safety valves (T6)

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