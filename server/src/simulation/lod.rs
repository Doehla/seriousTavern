//! LOD planner (0010-T5): deterministic fidelity-tier selection, budget
//! accounting, and the itemized simulation manifest (§7.5:1643-1677).
//! PURE library — the planner holds NO `Store`: drivers pre-read and
//! inject plain data ([`LodInputs`]) so stage purity survives (the
//! tick.rs:88-90 precedent). No wall clock, no randomness: the injected
//! day rides [`LodInputs`], deadline statuses are computed driver-side
//! against it (threads/dal.rs:781).
//!
//! # Tiers (§3.1; T4 seam contract §6)
//!
//! [`LodTier`] is 1:1 with the [`SimulationBudget`] tier fields — NOT
//! the memory {1,2,3} vocab (memory/dal.rs is a DIFFERENT vocabulary).
//! Assignment: PlayerAdjacent = entities anchored that day (§7.6:
//! 1687-1689) + threads whose participants include the PC +
//! player-agreed events (protected cat-1); ActiveThread = advancing
//! clocks, overdue deadlines, or open obligations; Background = the
//! rest (distant chars/orgs, dormant threads — org-level batch, no
//! per-entity model calls, §7.5:1659-1661). The PC itself is never a
//! candidate (its day is live-played, §7.5:1650-1655).
//!
//! # Budget accounting (§3.2) + demotion (§3.3)
//!
//! Cost = [`estimate_tokens`] over the item's per-tier content skeleton
//! (player-adjacent: compressed-day delta block; active-thread:
//! clock/deadline delta block; background: bookkeeping note) — the ONE
//! estimator (no second estimator, no f64). Items are admitted in
//! salience order while the tier cap AND the total budget allow;
//! `budget_tokens` is the HARD cap (Σ tier caps > total is legal; total
//! binds first, prompt_config/mod.rs:369-372) — when it binds, the
//! reach-down stops in salience order and the tail is demoted, never
//! truncated mid-item (§7.5:1667-1668). An item that does not fit is
//! demoted WHOLE to the next-lower tier (cheaper skeleton), else to
//! [`Disposition::Bookkeeping`] (zero LLM consumption — the floor;
//! removal never happens). Every demotion is RECORDED via
//! `demoted_from` + the manifest `demotion_count` — never silent
//! (§7.5:1669-1673).
//!
//! # Salience order (§3.1)
//!
//! PlayerAdjacent > ActiveThread > Background; within a tier a total
//! order on (protected-first, deadline-pressure rank, entity id string)
//! — anchored/protected sort highest (demoted LAST), never insertion
//! order, never wall clock.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::arcs::ArcStatus;
use crate::ids::EntityId;
use crate::prompt_config::{SimulationBudget, estimate_tokens};
use crate::threads::{DeadlineStatus, ThreadStatus};

// --- tier vocabulary (§3.1; wire tokens = T4 seam names) ----------------------

/// One LOD fidelity tier — 1:1 with the [`SimulationBudget`] fields;
/// wire tokens `player_adjacent`/`active_thread`/`background` (NOT the
/// memory {1,2,3} vocab).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LodTier {
    /// Compressed-day pass for entities the player interacted with /
    /// sharing their scope (§7.5:1650-1655).
    PlayerAdjacent,
    /// Advancing clocks, due/overdue deadlines, open obligations
    /// (§7.5:1656-1658).
    ActiveThread,
    /// Org-level batch pass; no per-entity model calls (§7.5:
    /// 1659-1661).
    Background,
}

/// What happens to a candidate under the budget: simulated content
/// (the model sees it) vs. deterministic bookkeeping only (zero LLM
/// consumption — the demotion floor, §3.3; the bookkeeping WRITES are
/// T6-T8's stages — T5 only RECORDS the disposition).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// Simulated at the item's tier (content reaches the model).
    Simulated,
    /// Demoted all the way down: bookkeeping only, zero tokens.
    Bookkeeping,
}

// --- planner inputs (plain data; all driver-side pre-reads, §3) ----------------

/// One thread's planning summary (driver pre-read: `list_threads` +
/// `thread_clock` + `deadline_status` on the injected day).
#[derive(Clone, Debug)]
pub struct ThreadSummary {
    /// The thread id.
    pub id: EntityId,
    /// Declared participants (`Thread.participants`, §5.2).
    pub participants: Vec<EntityId>,
    /// Frozen-at-creation status (threads/types.rs:21-26).
    pub status: ThreadStatus,
    /// Honest clock fill sum (`ClockView.filled`, D3 — never clamped).
    pub clock_filled: i64,
    /// Authored clock size (`ClockView.size`).
    pub clock_size: i64,
    /// True when the thread is Open AND carries objective conditions
    /// (§7.5:1656-1658 "open obligations"; the driver folds
    /// `status == Open && !objectives.is_empty()`).
    pub open_objectives: bool,
    /// `deadline_status` on the injected day (threads/dal.rs:781);
    /// `None` when the thread carries no deadline. NOTE: the DAL's
    /// closed vocabulary collapses "due today" into `OnTrack`
    /// (threads/types.rs:240-247 — "the deadline day itself is
    /// OnTrack"), so the planner's deadline-pressure signal is
    /// `Overdue` — the only pressure the injected-day DAL exposes.
    pub deadline: Option<DeadlineStatus>,
}

/// One arc's planning summary (driver pre-read: `list_arcs`).
#[derive(Clone, Debug)]
pub struct ArcSummary {
    /// The arc id.
    pub id: EntityId,
    /// Arc status (`Proposed`/`Active`/`Resolved`/`Abandoned`;
    /// `Active` arcs are open obligations).
    pub status: ArcStatus,
}

/// The planner's injected world snapshot — EVERY field a driver-side
/// pre-read (the planner holds no `Store`). `anchored` is EMPTY in T5
/// (no anchoring resolver exists yet — T12 owns it, tick.rs:349); the
/// seam is in place for T12 to inject scene-tracker/chronicle-anchored
/// ids (§7.6:1687-1689).
#[derive(Clone, Debug)]
pub struct LodInputs {
    /// The PC identity (never a candidate; threads it participates in
    /// are PlayerAdjacent).
    pub pc: EntityId,
    /// The injected in-game day (deadline statuses are computed
    /// driver-side against it — no wall clock).
    pub day: i64,
    /// Profile binding for every manifest item = the resolved
    /// Simulation template's `content_hash` (tick.rs:453 resolution
    /// path via `prompt_config::resolve`; content_hash excludes the
    /// budget — defaults.rs — so the binding is stable across budget
    /// edits, §3.5). Rides the inputs because the pinned
    /// `plan_lod(&LodInputs, &SimulationBudget)` signature has no
    /// third parameter.
    pub profile_binding: String,
    /// Candidate character ids (driver pre-read `list_characters`;
    /// the PC is skipped driver-side AND defensively planner-side).
    pub characters: Vec<EntityId>,
    /// Candidate org ids (driver pre-read `list_orgs`).
    pub orgs: Vec<EntityId>,
    /// Thread summaries (driver pre-read `list_threads` + clocks +
    /// deadline statuses).
    pub threads: Vec<ThreadSummary>,
    /// Arc summaries (driver pre-read `list_arcs`).
    pub arcs: Vec<ArcSummary>,
    /// Entity ids anchored that day (§7.6:1687-1689) — empty in T5
    /// (T12 owns anchoring); anchored entities sort highest in their
    /// tier and are demoted LAST, never dropped (§3.1/§3.3).
    pub anchored: Vec<EntityId>,
    /// Player-agreed event ids (protected cat-1, protected.rs:123 —
    /// driver pre-read `protected_event_ids`); each is a
    /// PlayerAdjacent candidate that is protected (demoted last,
    /// never dropped).
    pub player_agreed: Vec<EntityId>,
}

// --- the itemized manifest (§3.4; mirrors prompt_config's ManifestItem/
// PromptManifest pattern, mod.rs:276-329) --------------------------------------

/// One manifest item — the per-entity LOD decision. Covers EVERY
/// candidate + every demotion (ticket :155-156), serde_json-
/// serializable.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LodManifestItem {
    /// The candidate entity id (string form — the manifest is wire
    /// data; `EntityId` has no serde impl).
    pub entity: String,
    /// The tier the item ENDED at (for a Bookkeeping item, the floor
    /// tier `Background` — the last real tier of the demotion chain;
    /// `disposition` records the bookkeeping floor).
    pub tier: LodTier,
    /// Tokens consumed at the final tier ([`estimate_tokens`] over the
    /// tier skeleton); ZERO for [`Disposition::Bookkeeping`].
    pub budget_consumed: u32,
    /// The resolved Simulation template `content_hash` (§3.4).
    pub profile_binding: String,
    /// The threads/arcs/events that made the entity salient: the
    /// thread/arc/event's own id for those candidates; the entity's
    /// own id for anchored entities (T5 carries no finer anchoring
    /// provenance); EMPTY for plain Background chars/orgs (no
    /// salience source).
    pub source_ids: Vec<String>,
    /// The tier the item was ASSIGNED before demotion (`None` when it
    /// stayed at its assigned tier with [`Disposition::Simulated`] —
    /// every demotion is recorded here, never silent, §3.3).
    pub demoted_from: Option<LodTier>,
    /// Simulated vs. bookkeeping-only (§3.3).
    pub disposition: Disposition,
}

/// The itemized simulation manifest (§7.5:1674-1677): per-entity
/// fidelity decisions in SALIENCE order (deterministic).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LodManifest {
    /// One item per candidate, in salience order.
    pub items: Vec<LodManifestItem>,
    /// Σ `budget_consumed` over all items (≤ `budget_tokens`).
    pub total_consumed: u32,
    /// The HARD total budget the plan was allocated against.
    pub budget_tokens: u32,
    /// How many items were demoted (`demoted_from.is_some()`).
    pub demotion_count: usize,
}

/// The planner's output: the manifest (the tick driver additionally
/// folds per-entity fidelity directives into the prompt via
/// [`fidelity_directives`] — OQ-1 option (a), adjudicated 2026-12-14).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LodPlan {
    /// The itemized manifest for this day's simulation.
    pub manifest: LodManifest,
}

// --- internal planning machinery ------------------------------------------------

/// Tier index into the budget-usage vector (PlayerAdjacent = 0,
/// ActiveThread = 1, Background = 2 — salience order).
fn tier_index(tier: LodTier) -> usize {
    match tier {
        LodTier::PlayerAdjacent => 0,
        LodTier::ActiveThread => 1,
        LodTier::Background => 2,
    }
}

/// The configured cap for a tier — 1:1 with the [`SimulationBudget`]
/// fields (READ-ONLY on T4's config; no new fields, §3.5).
fn tier_cap(budget: &SimulationBudget, tier: LodTier) -> u32 {
    match tier {
        LodTier::PlayerAdjacent => budget.player_adjacent_tokens,
        LodTier::ActiveThread => budget.active_thread_tokens,
        LodTier::Background => budget.background_tokens,
    }
}

/// The deterministic wire token for a tier (the T4 seam names).
fn tier_token(tier: LodTier) -> &'static str {
    match tier {
        LodTier::PlayerAdjacent => "player_adjacent",
        LodTier::ActiveThread => "active_thread",
        LodTier::Background => "background",
    }
}

/// The demotion chain (§3.3): the next-lower tier, or `None` = the
/// [`Disposition::Bookkeeping`] floor (zero-cost; always fits).
fn demote(tier: LodTier) -> Option<LodTier> {
    match tier {
        LodTier::PlayerAdjacent => Some(LodTier::ActiveThread),
        LodTier::ActiveThread => Some(LodTier::Background),
        LodTier::Background => None,
    }
}

/// Deadline-pressure rank (salience within a tier): Overdue sorts
/// highest, then a live deadline, then none.
fn deadline_pressure(deadline: Option<DeadlineStatus>) -> u8 {
    match deadline {
        Some(DeadlineStatus::Overdue) => 0,
        Some(DeadlineStatus::OnTrack) => 1,
        None => 2,
    }
}

/// The per-tier simulated-content skeleton (§3.2): a deterministic
/// content-shape block per tier; cost runs through [`estimate_tokens`]
/// — the ONE estimator (no second estimator, no f64). The skeleton is
/// the CONTENT SHAPE the tier would simulate (the real per-entity
/// deltas are T6-T8's stages; T5 accounts the shape, §3.3).
fn skeleton_cost(tier: LodTier, entity: &str, source_ids: &[String]) -> u32 {
    let sources = source_ids.join(",");
    let text = match tier {
        LodTier::PlayerAdjacent => {
            format!("compressed-day delta block: {entity} [sources: {sources}]")
        }
        LodTier::ActiveThread => {
            format!("clock/deadline delta block: {entity} [sources: {sources}]")
        }
        LodTier::Background => format!("bookkeeping note: {entity} [sources: {sources}]"),
    };
    estimate_tokens(&text)
}

/// One candidate before allocation (planner-internal).
struct Candidate {
    /// The candidate entity.
    entity: EntityId,
    /// The tier §3.1 assigns it (pre-budget).
    assigned: LodTier,
    /// Anchored or player-agreed: sorts highest in its tier, demoted
    /// LAST, never dropped (§3.1/§3.3).
    protected: bool,
    /// Deadline-pressure rank (salience within a tier).
    pressure: u8,
    /// The salience sources (manifest `source_ids`).
    source_ids: Vec<String>,
}

// --- candidate construction (§3.1 assignment) -----------------------------------

/// §3.1 thread tier: PlayerAdjacent when the PC participates;
/// ActiveThread on clock progress, an OVERDUE deadline (the injected-day
/// DAL collapses "due today" into OnTrack — threads/types.rs:240-247 —
/// so Overdue is the only pressure the DAL exposes), or an open
/// obligation; Background (dormant) otherwise.
fn thread_tier(t: &ThreadSummary, pc: &EntityId) -> LodTier {
    if t.participants.iter().any(|p| p == pc) {
        LodTier::PlayerAdjacent
    } else if t.clock_filled > 0 || t.deadline == Some(DeadlineStatus::Overdue) || t.open_objectives
    {
        LodTier::ActiveThread
    } else {
        LodTier::Background
    }
}

/// Insert-or-merge one candidate (dedup: one candidate per entity).
/// Merge rule: protection and the PlayerAdjacent upgrade win; the
/// strongest deadline pressure (lowest rank) survives; existing salience
/// sources are kept — an entity that is BOTH anchored and in a thread
/// already carries its own id as a source (§3.1 sources).
fn upsert(map: &mut BTreeMap<String, Candidate>, cand: Candidate) {
    let key = cand.entity.as_str().to_string();
    match map.get_mut(&key) {
        Some(existing) => {
            existing.protected |= cand.protected;
            if cand.assigned == LodTier::PlayerAdjacent {
                existing.assigned = LodTier::PlayerAdjacent;
            }
            existing.pressure = existing.pressure.min(cand.pressure);
            if existing.source_ids.is_empty() {
                existing.source_ids = cand.source_ids;
            }
        }
        None => {
            map.insert(key, cand);
        }
    }
}

/// Build the deduplicated candidate set (§3.1). The PC is never a
/// candidate (its day is live-played, §7.5:1650-1655) — skipped here
/// defensively even though drivers also skip it.
fn build_candidates(inputs: &LodInputs) -> Vec<Candidate> {
    let mut by_id: BTreeMap<String, Candidate> = BTreeMap::new();
    // Distant chars/orgs: Background, no salience source (plain).
    for id in inputs.characters.iter().chain(inputs.orgs.iter()) {
        if *id == inputs.pc {
            continue;
        }
        upsert(
            &mut by_id,
            Candidate {
                entity: id.clone(),
                assigned: LodTier::Background,
                protected: false,
                pressure: deadline_pressure(None),
                source_ids: Vec::new(),
            },
        );
    }
    // Threads: §3.1 tier; the thread's own id is the salience source.
    for t in &inputs.threads {
        upsert(
            &mut by_id,
            Candidate {
                entity: t.id.clone(),
                assigned: thread_tier(t, &inputs.pc),
                protected: false,
                pressure: deadline_pressure(t.deadline),
                source_ids: vec![t.id.as_str().to_string()],
            },
        );
    }
    // Arcs: Active arcs are open obligations (ActiveThread); the rest
    // are dormant (Background). Arcs carry no deadlines.
    for a in &inputs.arcs {
        upsert(
            &mut by_id,
            Candidate {
                entity: a.id.clone(),
                assigned: if a.status == ArcStatus::Active {
                    LodTier::ActiveThread
                } else {
                    LodTier::Background
                },
                protected: false,
                pressure: deadline_pressure(None),
                source_ids: vec![a.id.as_str().to_string()],
            },
        );
    }
    // Player-agreed events (protected cat-1, protected.rs:123):
    // PlayerAdjacent + protected.
    for id in &inputs.player_agreed {
        upsert(
            &mut by_id,
            Candidate {
                entity: id.clone(),
                assigned: LodTier::PlayerAdjacent,
                protected: true,
                pressure: deadline_pressure(None),
                source_ids: vec![id.as_str().to_string()],
            },
        );
    }
    // Anchored-that-day entities (§7.6:1687-1689): PlayerAdjacent +
    // protected (EMPTY in T5 — T12 owns anchoring).
    for id in &inputs.anchored {
        if *id == inputs.pc {
            continue;
        }
        upsert(
            &mut by_id,
            Candidate {
                entity: id.clone(),
                assigned: LodTier::PlayerAdjacent,
                protected: true,
                pressure: deadline_pressure(None),
                source_ids: vec![id.as_str().to_string()],
            },
        );
    }
    by_id.into_values().collect()
}

// --- allocation machinery (§3.2-§3.3) --------------------------------------------

/// The salience sort key (§3.1): tier first, then protected-first
/// (anchored/protected sort highest => demoted LAST), then the
/// deadline-pressure rank, then the entity id string — a TOTAL order
/// (ids unique after dedup); never insertion order, never wall clock.
fn salience_key(c: &Candidate) -> (usize, u8, u8, &str) {
    (
        tier_index(c.assigned),
        u8::from(!c.protected),
        c.pressure,
        c.entity.as_str(),
    )
}

/// One candidate's final allocation outcome (§3.2-§3.3).
#[derive(Clone, Copy)]
struct Outcome {
    /// The tier the item ENDS at (floor tier for Bookkeeping).
    tier: LodTier,
    /// Tokens consumed (ZERO for Bookkeeping).
    consumed: u32,
    /// Simulated vs. bookkeeping-only.
    disposition: Disposition,
    /// The ASSIGNED tier, when demoted (never silent, §3.3).
    demoted_from: Option<LodTier>,
}

/// Both caps allow `cost` at tier `idx` (§3.2): the tier cap AND the
/// HARD total (`budget_tokens` binds first — Σ tier caps > total is
/// legal, prompt_config/mod.rs:369-372).
fn fits(
    caps: &[u32; 3],
    tier_used: &[u32; 3],
    total_used: u32,
    hard_cap: u32,
    idx: usize,
    cost: u32,
) -> bool {
    tier_used[idx] + cost <= caps[idx] && total_used + cost <= hard_cap
}

/// Record an admission against the usage counters.
fn admit(tier_used: &mut [u32; 3], total_used: &mut u32, idx: usize, cost: u32) {
    tier_used[idx] += cost;
    *total_used += cost;
}

/// §3.3 demotion for a non-admitted item: WHOLE one step down (cheaper
/// skeleton) if that fits BOTH caps, else the [`Disposition::Bookkeeping`]
/// floor (zero cost — always fits; removal never happens). Every path
/// records `demoted_from` — never silent.
fn demote_outcome(
    cand: &Candidate,
    caps: &[u32; 3],
    tier_used: &mut [u32; 3],
    total_used: &mut u32,
    hard_cap: u32,
) -> Outcome {
    if let Some(lower) = demote(cand.assigned) {
        let idx = tier_index(lower);
        let cost = skeleton_cost(lower, cand.entity.as_str(), &cand.source_ids);
        if fits(caps, tier_used, *total_used, hard_cap, idx, cost) {
            admit(tier_used, total_used, idx, cost);
            return Outcome {
                tier: lower,
                consumed: cost,
                disposition: Disposition::Simulated,
                demoted_from: Some(cand.assigned),
            };
        }
    }
    Outcome {
        tier: LodTier::Background,
        consumed: 0,
        disposition: Disposition::Bookkeeping,
        demoted_from: Some(cand.assigned),
    }
}

/// Plan one day's LOD (§3): assign tiers (§3.1), admit in salience
/// order while the tier cap AND the hard total allow (§3.2), then demote
/// the non-admitted tail STRICTLY lowest-salience first (§3.3). PURE +
/// deterministic: no clock, no randomness — the manifest order IS the
/// salience order, and every simulated entity appears exactly once
/// (ticket :155-156: the manifest covers every candidate + demotion).
pub fn plan_lod(inputs: &LodInputs, budget: &SimulationBudget) -> LodPlan {
    let mut candidates = build_candidates(inputs);
    candidates.sort_by(|a, b| salience_key(a).cmp(&salience_key(b)));

    let caps = [
        tier_cap(budget, LodTier::PlayerAdjacent),
        tier_cap(budget, LodTier::ActiveThread),
        tier_cap(budget, LodTier::Background),
    ];
    let mut tier_used = [0u32; 3];
    let mut total_used = 0u32;
    let n = candidates.len();
    // Per-candidate outcomes, filled phase 1 (admissions) then phase 2
    // (demotions); the manifest is built in forward salience order.
    let mut outcomes: Vec<Option<Outcome>> = vec![None; n];

    // §3.2 phase 1 — admit in salience order. When the total binds,
    // admitting simply stops reaching further down: the tail is demoted
    // in phase 2, never truncated mid-item (§7.5:1667-1668).
    for (idx, cand) in candidates.iter().enumerate() {
        let cost = skeleton_cost(cand.assigned, cand.entity.as_str(), &cand.source_ids);
        let tidx = tier_index(cand.assigned);
        if fits(
            &caps,
            &tier_used,
            total_used,
            budget.budget_tokens,
            tidx,
            cost,
        ) {
            admit(&mut tier_used, &mut total_used, tidx, cost);
            outcomes[idx] = Some(Outcome {
                tier: cand.assigned,
                consumed: cost,
                disposition: Disposition::Simulated,
                demoted_from: None,
            });
        }
    }

    // §3.3 phase 2 — demote the non-admitted tail, strictly
    // lowest-salience first (reverse salience order; anchored/protected
    // sit highest => demoted LAST, and the floor is bookkeeping — they
    // are never dropped either).
    for idx in (0..n).rev() {
        if outcomes[idx].is_none() {
            outcomes[idx] = Some(demote_outcome(
                &candidates[idx],
                &caps,
                &mut tier_used,
                &mut total_used,
                budget.budget_tokens,
            ));
        }
    }

    let mut items = Vec::with_capacity(n);
    let mut demotion_count = 0usize;
    for (idx, cand) in candidates.iter().enumerate() {
        let outcome = outcomes[idx].expect("phases fill every outcome");
        if outcome.demoted_from.is_some() {
            demotion_count += 1;
        }
        items.push(LodManifestItem {
            entity: cand.entity.as_str().to_string(),
            tier: outcome.tier,
            budget_consumed: outcome.consumed,
            profile_binding: inputs.profile_binding.clone(),
            source_ids: cand.source_ids.clone(),
            demoted_from: outcome.demoted_from,
            disposition: outcome.disposition,
        });
    }
    LodPlan {
        manifest: LodManifest {
            items,
            total_consumed: total_used,
            budget_tokens: budget.budget_tokens,
            demotion_count,
        },
    }
}

// --- fidelity directives (OQ-1 option (a), adjudicated 2026-12-14) ---------------

/// Render the per-entity fidelity directives as ONE deterministic text
/// block (EMPTY when the manifest is empty): a header line + one line
/// per manifest item in salience order —
/// `- {entity}: tier={tier} disposition={disposition} budget={tokens}`
/// plus ` demoted_from={tier}` when demoted. The DRIVER folds the block
/// into the `rules` slot VALUE before assembly (tick.rs/batch.rs) —
/// zero config/vocab change; SLOT_VOCABULARY stays closed (T2 D-5
/// guardrail). Computed BEFORE the journaled call so the directives
/// shape the prompt content (and its input_hash) deterministically.
pub fn fidelity_directives(plan: &LodPlan) -> String {
    if plan.manifest.items.is_empty() {
        return String::new();
    }
    let mut out = String::from("[lod-fidelity] per-entity simulation directives:\n");
    for item in &plan.manifest.items {
        let disposition = match item.disposition {
            Disposition::Simulated => "simulated",
            Disposition::Bookkeeping => "bookkeeping",
        };
        let demoted = item
            .demoted_from
            .map(|from| format!(" demoted_from={}", tier_token(from)))
            .unwrap_or_default();
        out.push_str(&format!(
            "- {}: tier={} disposition={} budget={}{}\n",
            item.entity,
            tier_token(item.tier),
            disposition,
            item.budget_consumed,
            demoted,
        ));
    }
    out
}
