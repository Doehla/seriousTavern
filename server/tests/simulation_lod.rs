//! 0010-T5 integration suite: the LOD planner (PURE — no Store, no
//! wall clock, no network; `plan_lod` takes plain injected data). Pins
//! design-brief §5 items 1-4: deterministic tier assignment + salience
//! order (item 1), overflow demotes WHOLE with `demoted_from` recorded
//! and the manifest covering every entity + source ids (item 2), the
//! total cap binding before tier caps with reach-down stopping in
//! salience order (item 3), protected/anchored items demoted LAST and
//! never dropped with bookkeeping as the floor (item 4). §5 item 5
//! (serialization through the tick/batch seams) lives as fixture
//! extensions in tests/simulation_tick.rs + tests/simulation_batch.rs.
//!
//! Implementation facts pinned here: the ONE estimator
//! (`estimate_tokens` = ceil(chars/4)) against absolute goldens, the
//! per-tier skeleton strings, the inclusive admission rule
//! (`tier_used + cost <= tier_cap AND total_used + cost <= budget_tokens`),
//! and `fidelity_directives`' exact rendering (OQ-1 option (a)).

use serious_tavern::arcs::ArcStatus;
use serious_tavern::ids::EntityId;
use serious_tavern::prompt_config::{SimulationBudget, estimate_tokens};
use serious_tavern::simulation::{
    ArcSummary, Disposition, LodInputs, LodPlan, LodTier, ThreadSummary, fidelity_directives,
    plan_lod,
};
use serious_tavern::threads::{DeadlineStatus, ThreadStatus};

// --- fixtures (pure data; EntityId::parse is grammar-only, no store) ----

fn ent(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid fixture id")
}

fn budget(total: u32, pa: u32, at: u32, bg: u32) -> SimulationBudget {
    SimulationBudget {
        budget_tokens: total,
        player_adjacent_tokens: pa,
        active_thread_tokens: at,
        background_tokens: bg,
    }
}

/// An empty world: only the PC identity (never a candidate).
fn inputs() -> LodInputs {
    LodInputs {
        pc: ent("char.pc.hero"),
        day: 7,
        profile_binding: "binding-hash".to_string(),
        characters: Vec::new(),
        orgs: Vec::new(),
        threads: Vec::new(),
        arcs: Vec::new(),
        anchored: Vec::new(),
        player_agreed: Vec::new(),
    }
}

fn thread(
    raw: &str,
    participants: &[&str],
    clock_filled: i64,
    deadline: Option<DeadlineStatus>,
    open_objectives: bool,
) -> ThreadSummary {
    ThreadSummary {
        id: ent(raw),
        participants: participants.iter().map(|p| ent(p)).collect(),
        status: ThreadStatus::Open,
        clock_filled,
        clock_size: 4,
        open_objectives,
        deadline,
    }
}

fn arc(raw: &str, status: ArcStatus) -> ArcSummary {
    ArcSummary {
        id: ent(raw),
        status,
    }
}

/// The per-tier skeleton cost via the ONE estimator — the same format
/// strings lod.rs renders. ABSOLUTE goldens for these strings are
/// pinned by `skeleton_costs_and_estimator_match_goldens`; budget
/// arithmetic in the other tests derives from this helper so the tests
/// stay readable while the goldens pin the numbers.
fn skeleton(tier: LodTier, entity: &str, sources: &[&str]) -> u32 {
    let sources = sources.join(",");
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

/// The entity ids of a manifest, in order.
fn order(plan: &LodPlan) -> Vec<String> {
    plan.manifest
        .items
        .iter()
        .map(|i| i.entity.clone())
        .collect()
}

// --- §5 item 1: deterministic tier assignment + salience order ------------

/// A rich world exercising every assignment rule (§3.1): PC-participant
/// thread → PlayerAdjacent; advancing-clock and Overdue-deadline threads
/// → ActiveThread; dormant thread, distant chars/org, Proposed arc →
/// Background; player-agreed event → PlayerAdjacent + protected. The PC
/// itself (also listed under `characters`) is never a candidate.
fn rich_world() -> LodInputs {
    let mut inputs = inputs();
    inputs.characters = vec![
        ent("char.npc.baker"),
        ent("char.npc.blacksmith"),
        // The PC itself — defensively skipped by the planner.
        ent("char.pc.hero"),
    ];
    inputs.orgs = vec![ent("org.guild.merchants")];
    inputs.threads = vec![
        // PC participant → PlayerAdjacent (pressure: no deadline).
        thread("thread.t.pcquest", &["char.pc.hero"], 0, None, false),
        // Advancing clock → ActiveThread.
        thread("thread.t.clockwork", &["char.npc.baker"], 2, None, false),
        // Overdue deadline → ActiveThread, sorts highest in its tier.
        thread(
            "thread.t.overdue",
            &[],
            0,
            Some(DeadlineStatus::Overdue),
            false,
        ),
        // Dormant → Background.
        thread("thread.t.dormant", &[], 0, None, false),
    ];
    inputs.arcs = vec![
        arc("arc.a.active", ArcStatus::Active),
        arc("arc.a.dormant", ArcStatus::Proposed),
    ];
    inputs.player_agreed = vec![ent("event.e.agreed")];
    inputs
}

/// The FULL expected salience order (tier, then protected-first, then
/// deadline pressure, then entity-id string — a total order):
/// PlayerAdjacent: event.e.agreed (protected) before thread.t.pcquest;
/// ActiveThread: thread.t.overdue (Overdue) first, then arc.a.active
/// before thread.t.clockwork by id; Background: id-sorted.
#[test]
fn plan_lod_is_deterministic_and_orders_by_salience() {
    let inputs = rich_world();
    let budget = SimulationBudget::default();

    // plan_lod twice ⇒ IDENTICAL plan (pure, no wall clock, no
    // randomness — the manifest order IS the salience order).
    let plan = plan_lod(&inputs, &budget);
    let plan2 = plan_lod(&inputs, &budget);
    assert_eq!(plan, plan2, "plan_lod must be deterministic");

    // Input-order independence: same world, reordered vecs ⇒ same plan.
    let mut shuffled = rich_world();
    shuffled.characters.reverse();
    shuffled.threads.reverse();
    shuffled.arcs.reverse();
    assert_eq!(
        plan_lod(&shuffled, &budget),
        plan,
        "salience order must not depend on input order"
    );

    // The pinned salience order, tiers, and salience sources.
    let expected: Vec<(&str, LodTier, Vec<&str>)> = vec![
        (
            "event.e.agreed",
            LodTier::PlayerAdjacent,
            vec!["event.e.agreed"],
        ),
        (
            "thread.t.pcquest",
            LodTier::PlayerAdjacent,
            vec!["thread.t.pcquest"],
        ),
        (
            "thread.t.overdue",
            LodTier::ActiveThread,
            vec!["thread.t.overdue"],
        ),
        ("arc.a.active", LodTier::ActiveThread, vec!["arc.a.active"]),
        (
            "thread.t.clockwork",
            LodTier::ActiveThread,
            vec!["thread.t.clockwork"],
        ),
        ("arc.a.dormant", LodTier::Background, vec!["arc.a.dormant"]),
        ("char.npc.baker", LodTier::Background, vec![]),
        ("char.npc.blacksmith", LodTier::Background, vec![]),
        ("org.guild.merchants", LodTier::Background, vec![]),
        (
            "thread.t.dormant",
            LodTier::Background,
            vec!["thread.t.dormant"],
        ),
    ];
    assert_eq!(
        order(&plan),
        expected.iter().map(|e| e.0.to_string()).collect::<Vec<_>>()
    );
    for (item, (entity, tier, sources)) in plan.manifest.items.iter().zip(&expected) {
        assert_eq!(item.entity.as_str(), *entity);
        assert_eq!(item.tier, *tier, "{entity}: assigned tier");
        assert_eq!(
            item.source_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            *sources,
            "{entity}: salience source ids"
        );
        // Generous budget: everything simulated at its assigned tier.
        assert_eq!(item.disposition, Disposition::Simulated);
        assert_eq!(item.demoted_from, None);
        assert_eq!(item.profile_binding, "binding-hash");
        let src: Vec<&str> = sources.clone();
        assert_eq!(
            item.budget_consumed,
            skeleton(*tier, entity, &src),
            "{entity}: skeleton cost"
        );
    }

    // The PC is never a candidate (defensive planner-side skip).
    assert!(!order(&plan).iter().any(|e| e == "char.pc.hero"));
    // Manifest covers EVERY candidate exactly once; totals reconcile.
    assert_eq!(plan.manifest.items.len(), expected.len());
    assert_eq!(plan.manifest.budget_tokens, budget.budget_tokens);
    let sum: u32 = plan.manifest.items.iter().map(|i| i.budget_consumed).sum();
    assert_eq!(plan.manifest.total_consumed, sum);
    assert_eq!(plan.manifest.demotion_count, 0);
}

// --- §5 item 2: overflow demotes WHOLE, never truncates -------------------

/// A tight PlayerAdjacent tier cap (20) admits event.e.agreed (17) but
/// not thread.t.pcquest (18): phase 2 demotes it WHOLE one step down to
/// ActiveThread (cheaper skeleton fits both remaining caps) — recorded
/// via `demoted_from`, disposition stays Simulated, never truncated
/// mid-item, never silent.
#[test]
fn tier_cap_overflow_demotes_whole_and_records_demoted_from() {
    let inputs = rich_world();
    let budget = budget(8192, 20, 2048, 2048);
    let plan = plan_lod(&inputs, &budget);

    // Every candidate still present (demotion ≠ removal).
    assert_eq!(plan.manifest.items.len(), 10);
    let pcquest = plan
        .manifest
        .items
        .iter()
        .find(|i| i.entity == "thread.t.pcquest")
        .expect("pcquest item");
    assert_eq!(pcquest.tier, LodTier::ActiveThread, "demoted one tier");
    assert_eq!(pcquest.demoted_from, Some(LodTier::PlayerAdjacent));
    assert_eq!(pcquest.disposition, Disposition::Simulated);
    assert_eq!(
        pcquest.budget_consumed,
        skeleton(
            LodTier::ActiveThread,
            "thread.t.pcquest",
            &["thread.t.pcquest"]
        ),
        "cost is the LOWER tier's skeleton — whole, not partial"
    );
    assert_eq!(plan.manifest.demotion_count, 1, "exactly one demotion");

    // Everything else stays at its assigned tier, simulated.
    for item in &plan.manifest.items {
        if item.entity == "thread.t.pcquest" {
            continue;
        }
        assert_eq!(item.demoted_from, None, "{}: silent?", item.entity);
        assert_eq!(item.disposition, Disposition::Simulated);
    }
    // Totals reconcile over the demoted cost.
    let sum: u32 = plan.manifest.items.iter().map(|i| i.budget_consumed).sum();
    assert_eq!(plan.manifest.total_consumed, sum);
    assert!(plan.manifest.total_consumed <= budget.budget_tokens);
}

/// A zero total budget: EVERYTHING lands on the bookkeeping floor —
/// zero consumption, demoted_from recorded per assigned tier, items
/// never dropped or truncated (ticket :154-157).
#[test]
fn zero_total_budget_bookkeeps_everything_without_dropping() {
    let inputs = rich_world();
    let plan = plan_lod(&inputs, &budget(0, 4096, 2048, 2048));

    assert_eq!(plan.manifest.items.len(), 10, "floor never drops items");
    assert_eq!(plan.manifest.total_consumed, 0);
    assert_eq!(plan.manifest.budget_tokens, 0);
    assert_eq!(plan.manifest.demotion_count, 10);
    let expected_assigned = [
        ("event.e.agreed", LodTier::PlayerAdjacent),
        ("thread.t.pcquest", LodTier::PlayerAdjacent),
        ("thread.t.overdue", LodTier::ActiveThread),
        ("arc.a.active", LodTier::ActiveThread),
        ("thread.t.clockwork", LodTier::ActiveThread),
        ("arc.a.dormant", LodTier::Background),
        ("char.npc.baker", LodTier::Background),
        ("char.npc.blacksmith", LodTier::Background),
        ("org.guild.merchants", LodTier::Background),
        ("thread.t.dormant", LodTier::Background),
    ];
    for item in &plan.manifest.items {
        let (_, assigned) = expected_assigned
            .iter()
            .find(|(e, _)| *e == item.entity)
            .unwrap_or_else(|| panic!("unknown {}", item.entity));
        assert_eq!(item.tier, LodTier::Background, "floor tier");
        assert_eq!(item.disposition, Disposition::Bookkeeping);
        assert_eq!(item.budget_consumed, 0, "bookkeeping is zero-cost");
        assert_eq!(item.demoted_from, Some(*assigned), "never silent");
    }
}

// --- §5 item 3: the total cap binds BEFORE tier caps ----------------------

/// Σ tier caps (4096+2048+2048) > total (25): the TOTAL binds first.
/// Only the highest-salience item (event.e.agreed, 17) fits; the
/// reach-down stops there in salience order — thread.t.pcquest (PA,
/// 18) is blocked by the TOTAL (its tier cap is 4096), and the tail is
/// demoted, never truncated.
#[test]
fn total_cap_binds_first_and_reach_down_stops_in_salience_order() {
    let inputs = rich_world();
    let budget = budget(25, 4096, 2048, 2048);
    let plan = plan_lod(&inputs, &budget);

    assert_eq!(
        plan.manifest.budget_tokens, 25,
        "hard total rides the manifest"
    );
    assert_eq!(plan.manifest.total_consumed, 17, "only the first item fits");
    let first = &plan.manifest.items[0];
    assert_eq!(first.entity, "event.e.agreed");
    assert_eq!(first.tier, LodTier::PlayerAdjacent);
    assert_eq!(first.disposition, Disposition::Simulated);
    assert_eq!(first.demoted_from, None);
    assert_eq!(first.budget_consumed, 17);

    // The entire tail is demoted to the floor — in reverse salience
    // order internally, but observable as: nothing else consumed.
    assert_eq!(plan.manifest.demotion_count, 9);
    for item in &plan.manifest.items[1..] {
        assert_eq!(
            item.disposition,
            Disposition::Bookkeeping,
            "{}",
            item.entity
        );
        assert_eq!(item.budget_consumed, 0);
        assert!(item.demoted_from.is_some(), "{}: never silent", item.entity);
    }
    let sum: u32 = plan.manifest.items.iter().map(|i| i.budget_consumed).sum();
    assert_eq!(plan.manifest.total_consumed, sum);
}

// --- §5 item 4: protected sorts first, demoted LAST, never dropped --------

/// Two protected (player-agreed) items compete for a tight PA cap that
/// admits only the first; the UNPROTECTED PC thread is demoted FIRST in
/// phase 2 (reverse salience) and its demotion consumes the last budget
/// — so the protected event.e.zebra, demoted LAST, no longer fits and
/// lands on the bookkeeping floor. This is the observable proof that
/// protected items are demoted after everything below them in salience
/// (had zebra been demoted first it would have FIT: 17 + 17 ≤ 35).
#[test]
fn protected_items_sort_first_and_are_demoted_last_never_dropped() {
    let mut inputs = inputs();
    inputs.player_agreed = vec![ent("event.e.agreed"), ent("event.e.zebra")];
    inputs.threads.push(thread(
        "thread.t.pcquest",
        &["char.pc.hero"],
        0,
        None,
        false,
    ));
    // PA cap 33 admits event.e.agreed (17) but blocks BOTH the second
    // protected item (34 > 33) and the unprotected one. Total 35 leaves
    // exactly the AT skeleton cost (18) for ONE phase-2 demotion.
    let budget = budget(35, 33, 100, 100);
    let plan = plan_lod(&inputs, &budget);

    assert_eq!(
        order(&plan),
        vec!["event.e.agreed", "event.e.zebra", "thread.t.pcquest",],
        "protected sort highest within the tier"
    );

    let agreed = &plan.manifest.items[0];
    assert_eq!(agreed.tier, LodTier::PlayerAdjacent);
    assert_eq!(agreed.disposition, Disposition::Simulated);
    assert_eq!(agreed.demoted_from, None);

    let pcquest = &plan.manifest.items[2];
    assert_eq!(
        pcquest.tier,
        LodTier::ActiveThread,
        "demoted WHOLE one step"
    );
    assert_eq!(pcquest.demoted_from, Some(LodTier::PlayerAdjacent));
    assert_eq!(pcquest.disposition, Disposition::Simulated);
    assert_eq!(pcquest.budget_consumed, 18);

    // Protected demoted LAST: by the time its turn comes the budget is
    // gone ⇒ bookkeeping floor — but still PRESENT (never dropped).
    let zebra = &plan.manifest.items[1];
    assert_eq!(zebra.tier, LodTier::Background, "floor tier");
    assert_eq!(zebra.disposition, Disposition::Bookkeeping);
    assert_eq!(zebra.budget_consumed, 0);
    assert_eq!(zebra.demoted_from, Some(LodTier::PlayerAdjacent));
    assert_eq!(plan.manifest.total_consumed, 17 + 18);
    assert_eq!(plan.manifest.demotion_count, 2);
}

// --- §5 item 4 (anchored branch) + upsert merge ---------------------------

/// An entity that is BOTH a plain character and anchored-that-day
/// dedups to ONE candidate: the anchored branch's PlayerAdjacent +
/// protected upgrade wins the merge, and its own id rides as the
/// salience source (the plain branch carried none). This is the T12
/// anchoring seam (`LodInputs.anchored` — empty in T5 by design).
#[test]
fn anchored_entities_merge_to_player_adjacent_protected_with_own_source() {
    let mut inputs = inputs();
    inputs.characters = vec![ent("char.npc.baker")];
    inputs.anchored = vec![ent("char.npc.baker")];
    let plan = plan_lod(&inputs, &budget(100, 100, 100, 100));

    assert_eq!(
        plan.manifest.items.len(),
        1,
        "dedup: one candidate per entity"
    );
    let item = &plan.manifest.items[0];
    assert_eq!(item.entity, "char.npc.baker");
    assert_eq!(item.tier, LodTier::PlayerAdjacent, "anchored upgrade wins");
    assert_eq!(item.source_ids, vec!["char.npc.baker".to_string()]);
    assert_eq!(item.disposition, Disposition::Simulated);
    assert_eq!(item.demoted_from, None);
    assert_eq!(
        item.budget_consumed,
        skeleton(
            LodTier::PlayerAdjacent,
            "char.npc.baker",
            &["char.npc.baker"]
        )
    );
}

// --- implementation facts: estimator, skeletons, admission, directives ----

/// The ONE estimator (`estimate_tokens` = ceil(chars/4), integer-only)
/// and ABSOLUTE skeleton-cost goldens for the exact tier strings
/// lod.rs renders (28-char PA/AT prefix, 18-char BG prefix,
/// ` [sources: ` joiner).
#[test]
fn skeleton_costs_and_estimator_match_goldens() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);

    // Empty sources: "[sources: ]" (the joiner keeps its space).
    // "compressed-day delta block: char.npc.baker [sources: ]" = 54 ⇒ 14.
    assert_eq!(skeleton(LodTier::PlayerAdjacent, "char.npc.baker", &[]), 14);
    // "clock/deadline delta block: char.npc.baker [sources: ]" = 54 ⇒ 14.
    assert_eq!(skeleton(LodTier::ActiveThread, "char.npc.baker", &[]), 14);
    // "bookkeeping note: char.npc.baker [sources: ]" = 44 ⇒ 11.
    assert_eq!(skeleton(LodTier::Background, "char.npc.baker", &[]), 11);

    // With the entity's own id as salience source.
    // PA: 72 chars ⇒ 18; AT: 76 ⇒ 19; BG: 66 ⇒ 17.
    assert_eq!(
        skeleton(
            LodTier::PlayerAdjacent,
            "thread.t.pcquest",
            &["thread.t.pcquest"]
        ),
        18
    );
    assert_eq!(
        skeleton(
            LodTier::ActiveThread,
            "thread.t.clockwork",
            &["thread.t.clockwork"]
        ),
        19
    );
    assert_eq!(
        skeleton(
            LodTier::Background,
            "thread.t.clockwork",
            &["thread.t.clockwork"]
        ),
        17
    );
}

/// The admission rule is INCLUSIVE on both caps: an item is admitted
/// while `tier_used + cost <= tier_cap AND total_used + cost <=
/// budget_tokens` (equality fits); one token short and the item is
/// demoted WHOLE (never truncated, never dropped).
#[test]
fn admission_is_inclusive_at_both_caps() {
    let mut inputs = inputs();
    inputs.player_agreed = vec![ent("event.e.agreed")]; // PA cost 17

    // Total == cost exactly: admitted.
    let at_total = plan_lod(&inputs, &budget(17, 100, 100, 100));
    assert_eq!(
        at_total.manifest.items[0].disposition,
        Disposition::Simulated
    );
    assert_eq!(at_total.manifest.total_consumed, 17);
    // Total one short: the demotion chain also fails ⇒ floor.
    let under_total = plan_lod(&inputs, &budget(16, 100, 100, 100));
    assert_eq!(
        under_total.manifest.items[0].disposition,
        Disposition::Bookkeeping
    );
    assert_eq!(under_total.manifest.items[0].budget_consumed, 0);

    // Tier cap == cost exactly: admitted.
    let at_cap = plan_lod(&inputs, &budget(100, 17, 100, 100));
    assert_eq!(at_cap.manifest.items[0].disposition, Disposition::Simulated);
    // Tier cap one short: demoted WHOLE one step down (AT skeleton
    // 17 fits the generous AT cap) — recorded, still simulated.
    let under_cap = plan_lod(&inputs, &budget(100, 16, 100, 100));
    assert_eq!(under_cap.manifest.items[0].tier, LodTier::ActiveThread);
    assert_eq!(
        under_cap.manifest.items[0].demoted_from,
        Some(LodTier::PlayerAdjacent)
    );
    assert_eq!(
        under_cap.manifest.items[0].disposition,
        Disposition::Simulated
    );
}

/// `fidelity_directives` exact rendering (OQ-1 option (a)): the header
/// line + one line per manifest item in salience order; demoted items
/// carry ` demoted_from={tier}`; an EMPTY manifest renders the EMPTY
/// string (drivers fold non-empty output into the rules slot VALUE).
#[test]
fn fidelity_directives_render_exactly() {
    // Empty world ⇒ empty string (no header, no lines).
    let empty = plan_lod(&inputs(), &budget(100, 100, 100, 100));
    assert_eq!(fidelity_directives(&empty), "");

    // Simulated items: no demoted_from suffix.
    let mut sim_world = inputs();
    sim_world.player_agreed = vec![ent("event.e.agreed")];
    let plan = plan_lod(&sim_world, &budget(100, 100, 100, 100));
    let simulated = fidelity_directives(&plan);
    assert!(simulated.starts_with("[lod-fidelity] per-entity simulation directives:\n"));
    assert!(
        simulated
            .contains("- event.e.agreed: tier=player_adjacent disposition=simulated budget=17\n")
    );
    assert!(!simulated.contains("demoted_from"));

    // Bookkeeping-floor world: the floor tier rides `tier`, the assigned
    // tier rides `demoted_from` — on every demoted line.
    let mut floor_world = inputs();
    floor_world.player_agreed = vec![ent("event.e.agreed")];
    floor_world.characters = vec![ent("char.npc.baker")];
    let plan = plan_lod(&floor_world, &budget(0, 100, 100, 100));
    let expected = concat!(
        "[lod-fidelity] per-entity simulation directives:\n",
        "- event.e.agreed: tier=background disposition=bookkeeping budget=0 \
         demoted_from=player_adjacent\n",
        "- char.npc.baker: tier=background disposition=bookkeeping budget=0 \
         demoted_from=background\n",
    );
    assert_eq!(fidelity_directives(&plan), expected);
}
