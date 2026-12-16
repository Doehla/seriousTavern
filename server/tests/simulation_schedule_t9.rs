//! 0010-T9a integration suite: the schedule adjustment core layer
//! (`server/src/simulation/schedule.rs`) — the §7.2 flow's flag →
//! propose → validate → apply → dispose machinery, CORE ONLY (no seam
//! wiring; T9b dispatches). Test groups pin (design §5, items 1-5/7/10
//! as adjusted by §8.3):
//!
//! 1. R1 window-violation detection + nearest-bound proposals;
//! 2. R2 prereq-ordering detection + max-effective-date proposals,
//!    ONE proposal per dependent (multi-broken-prereq pin);
//! 3. the FULL transitive dependent bundle (A3: X<-Y<-Z recompute);
//! 4. R3 resource-shortfall detection (flag-only, A5) — item.* and
//!    resclass.* id-domain rules;
//! 5. cyclic-data totality: plan-time refusal (flag WITHOUT proposal,
//!    `dependency_cycle:<ids>` evidence) — no hang, no panic;
//! 6. validation NAMED reasons (BadTargetId/UnknownTarget/InvalidDate/
//!    WindowOrder/DependencyCycle — NO ConfirmationRequired, §8.3);
//! 7. apply happy path: byte-identical non-scheduling columns, BOTH
//!    provenances pinned (A8: Authored + Simulated);
//! 8. the reject path: event rows UNCHANGED + a "rejected" disposition
//!    + the original flags/proposals still reported;
//! 9. the `event_dispositions` carrier: upsert = latest wins (§8.2);
//!    bundle members get NO record (they ride the target's);
//! 10. determinism: shuffled preloads ⇒ byte-identical serde output
//!     (§3.7 — sorted outputs, no wall clock);
//! 11. the pure merge helper's routing partition (A7 passthrough);
//! 12. `schedule_preloads` horizon + protected preload (T8 pinned
//!     horizon: window + 7 upcoming days);
//! 13. apply atomicity: mid-unit failure (reused pass addressing ⇒
//!     DuplicateId at the chronicle append) ⇒ FULL rollback — event
//!     rows + carrier byte-stable (§5 item 4; A8 one transaction).
//!
//! Discipline: literal-pin (hardcoded expected values — no re-derivation
//! of the module's own logic), deterministic (no network/wall-clock/RNG),
//! store-scoped temp files removed on drop (simulation_batch.rs
//! TempStore precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::calendar::Date;
use serious_tavern::chronicle;
use serious_tavern::ids::EntityId;
use serious_tavern::items::{CatalogItem, OwnedItem, Provenance as ItemProvenance};
use serious_tavern::simulation::{
    ApplyDecision, ApplyRequest, Confirmation, DependentAdjustment, DispositionRecord,
    ScheduleApplyError, ScheduleChange, ScheduleFlagKind, ScheduleInspectInput, ScheduleProposal,
    ScheduleValidationError, apply_schedule_adjustment, get_disposition, plan_schedule_adjustments,
    schedule_preloads, validate_proposal,
};
use serious_tavern::store::{
    EventRecord, ResourceReq, Store, create_event, get_event, update_event,
};
use serious_tavern::visibility::Visibility;

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// copied from tests/simulation_batch.rs with the `st-simt9-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simt9-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        let _ = fs::remove_file(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Build the scope fixture events anchor against: one region kind +
/// instance (the canonical anchor — events.rs precedent).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Day-number helper: grammar-valid dates only in tests (negative days
/// are corrupt-row territory — the InvalidDate validation test pins one
/// explicitly).
fn day(n: i64) -> Date {
    Date::try_from_day_number(n).expect("valid day number")
}

/// EntityId parse helper (test ids are grammar-valid by construction).
fn eid(s: &str) -> EntityId {
    EntityId::parse(s).expect("valid entity id")
}

/// Canonical event record builder: a plain event anchored at
/// `scope.region.theland`; tests override only what they exercise
/// (events.rs `ev` precedent).
fn ev(id: &str, scheduled: i64) -> EventRecord {
    EventRecord {
        event_id: eid(id),
        scope_anchor: eid("scope.region.theland"),
        scheduled_date: day(scheduled),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    }
}

/// Empty protected/pc-attendance sets (A1 notify inputs — tests that
/// exercise player-facing marking pass non-empty sets explicitly).
fn no_sets() -> (BTreeSet<EntityId>, BTreeSet<EntityId>) {
    (BTreeSet::new(), BTreeSet::new())
}

/// The empty item side (R3-neutral inputs — pure planner tests).
fn no_items() -> (Vec<OwnedItem>, Vec<CatalogItem>) {
    (Vec::new(), Vec::new())
}

// --- R1: window violation detection + nearest-bound proposals (§3.3) -----------------

#[test]
fn r1_window_violation_flags_and_proposes_nearest_bound() {
    // Literal pins (§5 test 1): scheduled outside the window ⇒ flag +
    // proposal to the NEAREST bound (before start ⇒ start; after end ⇒
    // end). Sorted outputs: flags by (kind, target), proposals by
    // (target, rule token).
    let mut late = ev("event.plot.late", 10);
    late.window_start = Some(day(5));
    late.window_end = Some(day(8));
    let mut early = ev("event.plot.early", 2);
    early.window_start = Some(day(5));
    early.window_end = Some(day(8));
    let events = vec![late, early];
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    // Report carries the window + injected "now" (no wall clock).
    assert_eq!(report.window, (0, 20));
    assert_eq!(report.day, 3);
    assert!(report.routed.is_empty()); // A7: merge helper folds driver-side

    // Flags: both R1, sorted by target id ("early" < "late").
    assert_eq!(report.flags.len(), 2);
    let f_early = &report.flags[0];
    let f_late = &report.flags[1];
    assert_eq!(f_early.kind, ScheduleFlagKind::WindowViolation);
    assert_eq!(f_early.target, "event.plot.early");
    assert_eq!(f_early.subjects, vec!["event.plot.early".to_string()]);
    assert_eq!(
        f_early.evidence,
        vec![
            "r1_window_violation:event.plot.early:scheduled_day=2:bound=window_start:bound_day=5"
                .to_string()
        ]
    );
    assert_eq!(
        f_early.message,
        "event event.plot.early is scheduled on day 2, outside its window \
         (window_start day 5)"
    );
    assert!(!f_early.player_facing); // A1: empty notify sets
    assert_eq!(f_late.kind, ScheduleFlagKind::WindowViolation);
    assert_eq!(f_late.target, "event.plot.late");
    assert_eq!(
        f_late.evidence,
        vec![
            "r1_window_violation:event.plot.late:scheduled_day=10:bound=window_end:bound_day=8"
                .to_string()
        ]
    );

    // Proposals: one per violation, to the NEAREST bound; sorted by
    // (target, rule token) — "early" first.
    assert_eq!(report.proposals.len(), 2);
    let p_early = &report.proposals[0];
    let p_late = &report.proposals[1];
    assert_eq!(p_early.target, "event.plot.early");
    assert_eq!(p_early.change.new_scheduled_date, Some(5));
    assert_eq!(p_early.change.window_start, None);
    assert_eq!(p_early.change.window_end, None);
    assert_eq!(
        p_early.reasoning,
        "R1 window violation: move to the nearest window bound"
    );
    assert!(p_early.dependents.is_empty());
    assert_eq!(p_late.target, "event.plot.late");
    assert_eq!(p_late.change.new_scheduled_date, Some(8));
    assert_eq!(p_late.reasoning, p_early.reasoning);
}

#[test]
fn r1_inside_window_and_no_window_raise_nothing() {
    // Negative pin: inside the window ⇒ silent; no window ⇒ no R1 at
    // all (both bounds independently optional, §3.6).
    let mut inside = ev("event.plot.inside", 6);
    inside.window_start = Some(day(5));
    inside.window_end = Some(day(8));
    let nowin = ev("event.plot.nowin", 6);
    let events = vec![inside, nowin];
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);
    assert!(report.flags.is_empty());
    assert!(report.proposals.is_empty());
}

// --- R2: prereq ordering + transitive dependent bundles (§3.3/§8.3-A3) ---------------

#[test]
fn r2_prereq_ordering_flags_and_proposes_after_prereq() {
    // Literal pins (§5 test 2): prereq scheduled AFTER its dependent ⇒
    // one flag per broken pair + ONE proposal to max-effective + 1.
    let prereq = ev("event.plot.p", 10);
    let mut dep = ev("event.plot.d", 5);
    dep.prereqs = vec![eid("event.plot.p")];
    let events = vec![dep, prereq]; // input order deliberately NOT id order
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    assert_eq!(report.flags.len(), 1);
    let flag = &report.flags[0];
    assert_eq!(flag.kind, ScheduleFlagKind::PrereqOrdering);
    assert_eq!(flag.target, "event.plot.d");
    // subjects = sorted [dependent, prereq]
    assert_eq!(
        flag.subjects,
        vec!["event.plot.d".to_string(), "event.plot.p".to_string()]
    );
    assert_eq!(
        flag.evidence,
        vec!["r2_prereq_ordering:event.plot.d:event.plot.p:prereq_day=10:dep_day=5".to_string()]
    );
    assert_eq!(
        flag.message,
        "prerequisite event.plot.p (day 10) is scheduled after dependent \
         event.plot.d (day 5)"
    );

    assert_eq!(report.proposals.len(), 1);
    let proposal = &report.proposals[0];
    assert_eq!(proposal.target, "event.plot.d");
    assert_eq!(proposal.change.new_scheduled_date, Some(11)); // 10 + 1
    assert_eq!(proposal.change.window_start, None);
    assert_eq!(proposal.change.window_end, None);
    assert_eq!(
        proposal.reasoning,
        "R2 prerequisite ordering: move after the latest broken prerequisite"
    );
    assert_eq!(
        proposal.evidence,
        vec![
            "r2_prereq_ordering:event.plot.d:event.plot.p:prereq_day=10:proposed_day=11"
                .to_string()
        ]
    );
    assert!(proposal.dependents.is_empty()); // no dependents of the dependent
}

#[test]
fn r2_multi_broken_prereqs_one_proposal_max_eff() {
    // Multi-rule pin (§3.4): TWO flags (one per broken pair) but ONE
    // proposal per dependent — computed against the MAX effective date
    // of all broken prereqs + 1.
    let p1 = ev("event.plot.p1", 8);
    let p2 = ev("event.plot.p2", 10);
    let mut dep = ev("event.plot.d", 5);
    dep.prereqs = vec![eid("event.plot.p1"), eid("event.plot.p2")];
    let events = vec![dep, p1, p2];
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    // Flags sorted by (kind, target, subjects, ...): p1's pair first.
    assert_eq!(report.flags.len(), 2);
    assert_eq!(report.flags[0].target, "event.plot.d");
    assert!(
        report.flags[0]
            .evidence
            .first()
            .unwrap()
            .starts_with("r2_prereq_ordering:event.plot.d:event.plot.p1:")
    );
    assert!(
        report.flags[1]
            .evidence
            .first()
            .unwrap()
            .starts_with("r2_prereq_ordering:event.plot.d:event.plot.p2:")
    );

    // ONE proposal: max(8, 10) + 1 = 11; evidence per broken pair.
    assert_eq!(report.proposals.len(), 1);
    let proposal = &report.proposals[0];
    assert_eq!(proposal.change.new_scheduled_date, Some(11));
    assert_eq!(
        proposal.evidence,
        vec![
            "r2_prereq_ordering:event.plot.d:event.plot.p1:prereq_day=8:proposed_day=11"
                .to_string(),
            "r2_prereq_ordering:event.plot.d:event.plot.p2:prereq_day=10:proposed_day=11"
                .to_string(),
        ]
    );
}

#[test]
fn r2_transitive_bundle_full_closure() {
    // A3 pin: X <- Y <- Z (+ W no-op member). Moving Y to 6 recomputes
    // Z to 7 (max(3, 6+1)) and KEEPS W as a no-op member (recompute 10
    // == current — kept, apply idempotent per member).
    let x = ev("event.plot.x", 5);
    let mut y = ev("event.plot.y", 2);
    y.prereqs = vec![eid("event.plot.x")];
    let mut z = ev("event.plot.z", 3);
    z.prereqs = vec![eid("event.plot.y")];
    let mut w = ev("event.plot.w", 10);
    w.prereqs = vec![eid("event.plot.y")];
    let events = vec![w, z, y, x]; // shuffled input — outputs must sort
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    // One broken pair: (y, x) — x day 5 > y day 2. z/w are ordered.
    assert_eq!(report.flags.len(), 1);
    assert_eq!(report.flags[0].target, "event.plot.y");

    assert_eq!(report.proposals.len(), 1);
    let proposal = &report.proposals[0];
    assert_eq!(proposal.target, "event.plot.y");
    assert_eq!(proposal.change.new_scheduled_date, Some(6)); // 5 + 1

    // Dependent bundle sorted by target id: "event.plot.w" < "event.plot.z".
    assert_eq!(proposal.dependents.len(), 2);
    let w_adj = &proposal.dependents[0];
    let z_adj = &proposal.dependents[1];
    assert_eq!(w_adj.target, "event.plot.w");
    assert_eq!(w_adj.change.new_scheduled_date, Some(10)); // no-op member KEPT
    assert_eq!(
        w_adj.reason,
        "no-op member: recomputed date equals the current scheduled date \
         (kept — apply is idempotent per member)"
    );
    assert_eq!(z_adj.target, "event.plot.z");
    assert_eq!(z_adj.change.new_scheduled_date, Some(7)); // max(3, 6+1)
    assert_eq!(
        z_adj.reason,
        "bundle member: moved from day 3 by transitive recompute (A3)"
    );
}

#[test]
fn r2_dangling_prereq_raises_no_flag() {
    // Division of labour (§5 test 2): a DANGLING event.* prereq raises
    // NO R2 flag (T8 DanglingRef covers it). Pure path — the record is
    // constructed directly (the store gate rejects dangling refs at
    // create time, so the pure planner is the only route).
    let mut dep = ev("event.plot.d", 5);
    dep.prereqs = vec![eid("event.plot.ghost")];
    let events = vec![dep];
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);
    assert!(report.flags.is_empty());
    assert!(report.proposals.is_empty());
}

// --- R3: resource shortfall detection (flag-only, A5) ---------------------------------

fn owned(id: &str, catalog_ref: &str, qty: i64) -> OwnedItem {
    OwnedItem {
        owned_id: eid(id),
        catalog_ref: eid(catalog_ref),
        qty,
        owner_id: eid("char.pc.hero"),
        scope_ref: None,
    }
}

fn catalog_entry(id: &str, category: &str, resclass: Option<&str>) -> CatalogItem {
    CatalogItem {
        catalog_id: eid(id),
        name: "Test entry".to_string(),
        description: String::new(),
        category: category.to_string(),
        resclass_ref: resclass.map(eid),
        properties: serde_json::json!({}),
        provenance: ItemProvenance::Campaign,
    }
}

#[test]
fn r3_item_shortfall_flags_without_proposals() {
    // Literal pins (§5 test 3): item.catalog.* refs sum owned qty by
    // catalog_ref; `qty: None` = "some" (satisfied iff owned >= 1).
    // FLAG ONLY (A5) — R3 never yields a proposal.
    let mut feast = ev("event.plot.feast", 5);
    feast.resource_reqs = vec![ResourceReq {
        id: eid("item.catalog.bread"),
        qty: Some(3),
    }];
    let mut toast = ev("event.plot.toast", 5);
    toast.resource_reqs = vec![ResourceReq {
        id: eid("item.catalog.wine"),
        qty: None,
    }];
    let events = vec![feast, toast];
    let owned_items = vec![owned("item.owned.bread-stack", "item.catalog.bread", 2)];
    let catalog: Vec<CatalogItem> = vec![]; // item.catalog.* path needs no catalog rows
    let (protected, pc_attended) = no_sets();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    assert_eq!(report.flags.len(), 2);
    // Sorted by (kind, target): feast < toast.
    let f_feast = &report.flags[0];
    let f_toast = &report.flags[1];
    assert_eq!(f_feast.kind, ScheduleFlagKind::ResourceShortfall);
    assert_eq!(f_feast.target, "event.plot.feast");
    assert_eq!(
        f_feast.subjects,
        vec![
            "event.plot.feast".to_string(),
            "item.catalog.bread".to_string()
        ]
    );
    assert_eq!(
        f_feast.evidence,
        vec![
            "r3_resource_shortfall:event.plot.feast:item.catalog.bread:owned=2:required=3"
                .to_string()
        ]
    );
    assert_eq!(f_toast.target, "event.plot.toast");
    assert_eq!(
        f_toast.evidence,
        vec![
            "r3_resource_shortfall:event.plot.toast:item.catalog.wine:owned=0:required=some"
                .to_string()
        ]
    );
    // A5: flag-only — no proposal for either event.
    assert!(report.proposals.is_empty());
}

#[test]
fn r3_resclass_aggregation_and_owned_refs() {
    // resclass.* refs aggregate owned qty of catalog entries whose
    // DERIVED key equals req.id.kind() (resclass_ref.kind() when Some,
    // else category — the resource_rule() key derivation). item.owned.*
    // refs use that record's qty directly (0 when absent). Satisfied
    // reqs raise NOTHING; shortfalls flag (literal pins below).
    let mut class_ok = ev("event.plot.classok", 5);
    class_ok.resource_reqs = vec![ResourceReq {
        id: eid("resclass.food.staple"),
        qty: Some(3), // 2 + 1 = 3 owned — satisfied
    }];
    let mut class_short = ev("event.plot.classshort", 5);
    class_short.resource_reqs = vec![ResourceReq {
        id: eid("resclass.food.staple"),
        qty: Some(4), // 3 < 4 — short
    }];
    let mut owned_ok = ev("event.plot.ownedok", 5);
    owned_ok.resource_reqs = vec![ResourceReq {
        id: eid("item.owned.ration-stack"),
        qty: Some(2), // direct qty 2 — satisfied
    }];
    let mut missing = ev("event.plot.missing", 5);
    missing.resource_reqs = vec![ResourceReq {
        id: eid("item.owned.gone-stack"),
        qty: None, // absent record ⇒ owned 0 < 1 — short
    }];
    let events = vec![missing, owned_ok, class_short, class_ok];
    let catalog = vec![
        catalog_entry("item.catalog.ration", "food", Some("resclass.food.staple")),
        catalog_entry("item.catalog.water", "food", Some("resclass.food.staple")),
        catalog_entry("item.catalog.chisel", "tool", None),
    ];
    let owned_items = vec![
        owned("item.owned.ration-stack", "item.catalog.ration", 2),
        owned("item.owned.water-skin", "item.catalog.water", 1),
        owned("item.owned.chisel", "item.catalog.chisel", 1),
    ];
    let (protected, pc_attended) = no_sets();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    // Exactly TWO flags (the shortfalls), sorted by target:
    // "classshort" < "missing". The satisfied events are silent.
    assert_eq!(report.flags.len(), 2);
    let f_short = &report.flags[0];
    let f_missing = &report.flags[1];
    assert_eq!(f_short.kind, ScheduleFlagKind::ResourceShortfall);
    assert_eq!(f_short.target, "event.plot.classshort");
    assert_eq!(
        f_short.evidence,
        vec![
            "r3_resource_shortfall:event.plot.classshort:resclass.food.staple:owned=3:required=4"
                .to_string()
        ]
    );
    assert_eq!(f_missing.target, "event.plot.missing");
    assert_eq!(
        f_missing.evidence,
        vec![
            "r3_resource_shortfall:event.plot.missing:item.owned.gone-stack:owned=0:required=some"
                .to_string()
        ]
    );
    assert!(report.proposals.is_empty()); // A5: flag-only
}

// --- cyclic data: plan-time refusal totality (§8.3 — no hang, no panic) --------------

#[test]
fn cyclic_data_flag_without_proposal_no_hang() {
    // Totality pin: A <- B <- A (a 2-cycle in the prereq graph). The R2
    // proposal for A cannot be bundled — plan time REFUSES with a named
    // flag (evidence `dependency_cycle:<ids>`) and NO proposal. The
    // visited-set/Kahn machinery makes this total: the test COMPLETING
    // is the no-hang pin.
    let mut a = ev("event.plot.a", 5);
    a.prereqs = vec![eid("event.plot.b")];
    let mut b = ev("event.plot.b", 6);
    b.prereqs = vec![eid("event.plot.a")];
    let events = vec![b, a];
    let (protected, pc_attended) = no_sets();
    let (owned_items, catalog) = no_items();
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);

    // Two flags, both PrereqOrdering, both target "event.plot.a":
    // 1. the cycle refusal (evidence sorts first: "dependency_cycle:..."
    //    < "r2_prereq_ordering:...");
    // 2. the broken-pair flag for (a, b) — b day 6 > a day 5.
    assert_eq!(report.flags.len(), 2);
    assert_eq!(report.flags[0].kind, ScheduleFlagKind::PrereqOrdering);
    assert_eq!(report.flags[0].target, "event.plot.a");
    assert_eq!(
        report.flags[0].evidence,
        vec!["dependency_cycle:event.plot.a,event.plot.b".to_string()]
    );
    assert_eq!(
        report.flags[0].message,
        "event event.plot.a cannot be re-scheduled: dependency cycle among \
         bundle members event.plot.a, event.plot.b (flagged without proposal)"
    );
    assert_eq!(
        report.flags[1].evidence,
        vec!["r2_prereq_ordering:event.plot.a:event.plot.b:prereq_day=6:dep_day=5".to_string()]
    );
    // The refusal REPLACES the proposal — nothing is proposed for A.
    assert!(report.proposals.is_empty());
}

// --- validation: NAMED refusal reasons (§3.5/§8.3 — NO ConfirmationRequired) ----------

/// A minimal well-formed proposal (grammar-valid target, positive day).
fn proposal(target: &str, new_day: i64) -> ScheduleProposal {
    ScheduleProposal {
        target: target.to_string(),
        change: ScheduleChange {
            new_scheduled_date: Some(new_day),
            window_start: None,
            window_end: None,
        },
        reasoning: "test reasoning".to_string(),
        evidence: vec!["test:evidence".to_string()],
        dependents: vec![],
        player_facing: false,
    }
}

#[test]
fn validation_named_reasons() {
    // §8.3: the named-reason vocabulary is CLOSED at
    // BadTargetId/UnknownTarget/InvalidDate/WindowOrder/DependencyCycle
    // (+ the Store channel) — ConfirmationRequired is GONE (A1:
    // notify, not gate; the enum has no such variant — this test is the
    // compile-time pin: it would not compile if one were reintroduced).
    let ts = TempStore::new("validation");
    let store = ts.create();
    scope_fixture(&store);

    // (a) BadTargetId: grammar-violating target.
    let bad = ScheduleProposal {
        target: "not an id".to_string(),
        ..proposal("event.plot.x", 5)
    };
    assert!(matches!(
        validate_proposal(&store, &bad),
        Err(ScheduleValidationError::BadTargetId { raw }) if raw == "not an id"
    ));

    // (b) UnknownTarget: grammar-valid but no live event.
    let ghost = proposal("event.plot.ghost", 5);
    assert!(matches!(
        validate_proposal(&store, &ghost),
        Err(ScheduleValidationError::UnknownTarget { event_id })
            if event_id == "event.plot.ghost"
    ));

    // (c) InvalidDate: negative day is the ONLY invalid day number.
    // (Existence is checked FIRST — pinned order — so the target is
    // seeded before this case.)
    let seed = ev("event.plot.x", 5);
    seed_event(&store, &seed);
    let neg = proposal("event.plot.x", -1);
    assert!(matches!(
        validate_proposal(&store, &neg),
        Err(ScheduleValidationError::InvalidDate { day }) if day == -1
    ));

    // (d) WindowOrder: change bounds override stored ones; 10 > 5.
    let bad_window = ScheduleProposal {
        target: "event.plot.x".to_string(),
        change: ScheduleChange {
            new_scheduled_date: Some(6),
            window_start: Some(10),
            window_end: Some(5),
        },
        ..proposal("event.plot.x", 6)
    };
    assert!(matches!(
        validate_proposal(&store, &bad_window),
        Err(ScheduleValidationError::WindowOrder { start, end })
            if start == 10 && end == 5
    ));

    // (e) DependencyCycle: edges re-derived from CURRENT store state
    // over the bundle set. Seed a real 2-cycle: create A (no prereqs),
    // create B (prereq A), then UPDATE A's prereqs to [B] (the update
    // gate sees B live — the create gate cannot express cycles).
    let a = ev("event.plot.a", 5);
    seed_event(&store, &a);
    let mut b = ev("event.plot.b", 6);
    b.prereqs = vec![eid("event.plot.a")];
    seed_event(&store, &b);
    let mut a2 = a.clone();
    a2.prereqs = vec![eid("event.plot.b")];
    update_event(&store, &a2).expect("cycle-seeding update");

    // Bundle {A, B}: both stalled (in-degree 1 each) ⇒ named refusal
    // with the SORTED stalled ids — never a panic/hang.
    let cyclic = ScheduleProposal {
        target: "event.plot.a".to_string(),
        dependents: vec![DependentAdjustment {
            target: "event.plot.b".to_string(),
            change: ScheduleChange {
                new_scheduled_date: Some(8),
                window_start: None,
                window_end: None,
            },
            reason: "test".to_string(),
        }],
        ..proposal("event.plot.a", 7)
    };
    match validate_proposal(&store, &cyclic) {
        Err(ScheduleValidationError::DependencyCycle { ids }) => {
            assert_eq!(
                ids,
                vec!["event.plot.a".to_string(), "event.plot.b".to_string()]
            );
        }
        other => panic!("expected DependencyCycle, got {other:?}"),
    }

    // (f) happy path: the same events WITHOUT the cycle (revert A)
    // validate cleanly.
    let a3 = ev("event.plot.a", 5);
    update_event(&store, &a3).expect("cycle-teardown update");
    assert!(validate_proposal(&store, &proposal("event.plot.a", 7)).is_ok());
}

/// Seed helper (distinct name — `seed` collides with nothing but this
/// keeps the call sites explicit about store writes).
fn seed_event(store: &Store, record: &EventRecord) {
    create_event(store, record).expect("seed event");
}

// --- apply (§3.6/A8: ONE transaction; both provenances pinned) -------------------------

/// Plan the canonical R2 fixture (prereq p day 10; dependent d day 5)
/// and return the single proposal.
fn plan_r2(store: &Store, protected: &BTreeSet<EntityId>) -> ScheduleProposal {
    let p = ev("event.plot.p", 10);
    seed_event(store, &p);
    let mut d = ev("event.plot.d", 5);
    d.player_agreed = true; // agreed + world_event (undecided would
    d.world_event = true; // contradict `player_agreed` — §3.5 flags)
    d.prereqs = vec![eid("event.plot.p")];
    seed_event(store, &d);
    let events = vec![d, p];
    let (pc_attended, owned_items, catalog) = (BTreeSet::new(), vec![], vec![]);
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);
    assert_eq!(report.proposals.len(), 1);
    report.proposals.into_iter().next().unwrap()
}

#[test]
fn apply_happy_path_authored_rewrites_only_scheduling_fields() {
    // §5 test 4 + A8: apply moves the target; EVERY non-scheduling
    // column rides byte-identical (full-record equality pin); the
    // disposition carrier + ONE chronicle row land (Authored pinned).
    let ts = TempStore::new("apply-authored");
    let store = ts.create();
    scope_fixture(&store);
    let proposal = plan_r2(&store, &BTreeSet::new());
    assert!(!proposal.player_facing);

    let request = ApplyRequest {
        proposal: proposal.clone(),
        decision: ApplyDecision::Apply,
        confirmation: None,
        provenance: chronicle::Provenance::Authored,
        pass_id: "t9-apply-authored".to_string(),
        step_seq: 0,
        day: 3,
    };
    let outcome = apply_schedule_adjustment(&store, &request).expect("apply");
    assert_eq!(outcome.decision, "applied");
    assert_eq!(outcome.disposition_row_id, "t9-apply-authored#0");
    assert_eq!(outcome.updated_events, vec!["event.plot.d".to_string()]);

    // Byte-identical pin: the FULL record equals the fixture with ONLY
    // scheduled_date changed (flags/window/prereqs/visibility ride).
    let after = get_event(&store, &eid("event.plot.d"))
        .expect("get d")
        .expect("d live");
    let mut expected = ev("event.plot.d", 11);
    expected.player_agreed = true;
    expected.world_event = true;
    expected.prereqs = vec![eid("event.plot.p")];
    assert_eq!(after, expected);
    // The prereq is untouched.
    let p_after = get_event(&store, &eid("event.plot.p"))
        .expect("get p")
        .expect("p live");
    assert_eq!(p_after.scheduled_date, day(10));

    // Carrier row (§8.2): target-only, latest decision recorded.
    let disp = get_disposition(&store, "event.plot.d")
        .expect("q disp")
        .expect("row");
    assert_eq!(
        disp,
        DispositionRecord {
            event_id: "event.plot.d".to_string(),
            decision: "applied".to_string(),
            provenance: "authored".to_string(),
            reasoning: Some(proposal.reasoning.clone()),
            evidence: proposal.evidence.clone(),
            day: 3,
        }
    );

    // ONE chronicle row (§3.6/A4): addressing + scope + payload pinned.
    let rows = chronicle::query(
        &store,
        &chronicle::RecordFilter {
            rtype: Some("sim.schedule_disposition".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("chronicle query");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.pass_id, "t9-apply-authored");
    assert_eq!(row.step_seq, 0);
    assert_eq!(row.day, 3);
    assert_eq!(row.scope, "event.plot.d");
    assert_eq!(row.rtype, "sim.schedule_disposition");
    assert_eq!(row.visibility, Visibility::Gm);
    assert_eq!(row.provenance, chronicle::Provenance::Authored);
    assert_eq!(row.payload["decision"], serde_json::json!("applied"));
    assert_eq!(
        row.payload["reasoning"],
        serde_json::json!(proposal.reasoning)
    );
    assert_eq!(
        row.payload["evidence"],
        serde_json::json!(proposal.evidence)
    );
    assert_eq!(row.payload["provenance"], serde_json::json!("authored"));
    assert!(row.payload.get("confirmation").is_none());
}

#[test]
fn apply_simulated_with_confirmation_and_protected_target() {
    // A1 notify-not-gate: a PROTECTED target is marked player-facing at
    // plan time, yet apply proceeds WITHOUT any confirmation (and a
    // SUPPLIED confirmation is recorded, never required). Simulated
    // provenance pinned (A8 — the second half).
    let ts = TempStore::new("apply-simulated");
    let store = ts.create();
    scope_fixture(&store);
    let mut protected = BTreeSet::new();
    protected.insert(eid("event.plot.d"));
    let proposal = plan_r2(&store, &protected);
    assert!(proposal.player_facing); // A1 marking rides the proposal

    let request = ApplyRequest {
        proposal,
        decision: ApplyDecision::Apply,
        confirmation: Some(Confirmation {
            by: "player".to_string(),
            at_day: 2,
        }),
        provenance: chronicle::Provenance::Simulated,
        pass_id: "t9-apply-simulated".to_string(),
        step_seq: 1,
        day: 3,
    };
    let outcome = apply_schedule_adjustment(&store, &request).expect("apply");
    assert_eq!(outcome.decision, "applied");

    let disp = get_disposition(&store, "event.plot.d")
        .expect("q")
        .expect("row");
    assert_eq!(disp.provenance, "simulated");
    let rows = chronicle::query(
        &store,
        &chronicle::RecordFilter {
            rtype: Some("sim.schedule_disposition".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("chronicle query");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provenance, chronicle::Provenance::Simulated);
    assert_eq!(
        rows[0].payload["confirmation"],
        serde_json::json!({ "by": "player", "at_day": 2 })
    );
}

#[test]
fn reject_path_leaves_events_unchanged_and_skips_revalidation() {
    // §5 test 5: reject ⇒ event rows UNCHANGED (byte-identical pin) +
    // a "rejected" disposition + the original flags/proposals still
    // reported (the plan output is untouched by apply — pure). The
    // reject path SKIPS re-validation (a stale/invalid proposal with
    // decision Reject still commits its disposition).
    let ts = TempStore::new("apply-reject");
    let store = ts.create();
    scope_fixture(&store);
    let proposal = plan_r2(&store, &BTreeSet::new());

    // A deliberately INVALID proposal (negative day) — validation would
    // refuse it; the reject path must not re-validate.
    let stale = ScheduleProposal {
        change: ScheduleChange {
            new_scheduled_date: Some(-1),
            window_start: None,
            window_end: None,
        },
        ..proposal
    };
    let request = ApplyRequest {
        proposal: stale,
        decision: ApplyDecision::Reject {
            reason: "gm veto: keep the original date".to_string(),
        },
        confirmation: None,
        provenance: chronicle::Provenance::Authored,
        pass_id: "t9-apply-reject".to_string(),
        step_seq: 0,
        day: 4,
    };
    let outcome = apply_schedule_adjustment(&store, &request).expect("reject");
    assert_eq!(outcome.decision, "rejected");
    assert!(outcome.updated_events.is_empty());

    // Events byte-identical: the dependent still sits on day 5 with
    // every flag intact.
    let after = get_event(&store, &eid("event.plot.d"))
        .expect("get d")
        .expect("d live");
    let mut expected = ev("event.plot.d", 5);
    expected.player_agreed = true;
    expected.world_event = true;
    expected.prereqs = vec![eid("event.plot.p")];
    assert_eq!(after, expected);

    // The disposition records the REJECTION (reasoning = the named
    // reason), provenance split intact.
    let disp = get_disposition(&store, "event.plot.d")
        .expect("q")
        .expect("row");
    assert_eq!(disp.decision, "rejected");
    assert_eq!(
        disp.reasoning,
        Some("gm veto: keep the original date".to_string())
    );
    assert_eq!(disp.day, 4);
    let rows = chronicle::query(
        &store,
        &chronicle::RecordFilter {
            rtype: Some("sim.schedule_disposition".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("chronicle query");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].payload["decision"], serde_json::json!("rejected"));
    assert_eq!(
        rows[0].payload["reasoning"],
        serde_json::json!("gm veto: keep the original date")
    );
}

#[test]
fn apply_path_revalidates_stale_proposal() {
    // The APPLY path re-validates against CURRENT state (unlike the
    // reject path): a stale proposal with decision Apply is refused
    // with the NAMED validation variant — and leaves NO disposition
    // row (one committed unit, A8).
    let ts = TempStore::new("apply-stale");
    let store = ts.create();
    scope_fixture(&store);
    let stale = proposal("event.plot.ghost", 5);
    let request = ApplyRequest {
        proposal: stale,
        decision: ApplyDecision::Apply,
        confirmation: None,
        provenance: chronicle::Provenance::Simulated,
        pass_id: "t9-apply-stale".to_string(),
        step_seq: 0,
        day: 3,
    };
    let err = apply_schedule_adjustment(&store, &request).expect_err("stale apply");
    assert!(matches!(
        err,
        ScheduleApplyError::Validation(ScheduleValidationError::UnknownTarget { event_id })
            if event_id == "event.plot.ghost"
    ));
    assert!(
        get_disposition(&store, "event.plot.ghost")
            .expect("q")
            .is_none()
    );
}

#[test]
fn apply_atomicity_rollback_on_mid_unit_failure() {
    // §5 item 4 + A8: apply is ONE transaction — a mid-apply failure
    // rolls the WHOLE unit back (no partial writes). The stale-apply
    // test above fails at re-validation BEFORE begin(), so it never
    // exercises the abort path; this test drives it via the
    // spike-verified channel: REUSED {pass_id}#{step_seq} addressing ⇒
    // ChronicleError::DuplicateId at the chronicle append (the LAST
    // step of run_apply_unit) — AFTER the event rewrite and the
    // disposition upsert are already staged in the open transaction.
    // Store::abort (ROLLBACK) discards both row edits AND dolt_add
    // staging (db.rs), so the committed state must be byte-stable.
    let ts = TempStore::new("atomic");
    let store = ts.create();
    scope_fixture(&store);

    seed_event(&store, &ev("event.plot.atomic", 5));

    // Unit #1: valid apply at addressing ("t9-atomic", 0), day 3,
    // target day 5 → 7. Commits fully.
    let req1 = ApplyRequest {
        proposal: proposal("event.plot.atomic", 7),
        decision: ApplyDecision::Apply,
        confirmation: None,
        provenance: chronicle::Provenance::Authored,
        pass_id: "t9-atomic".to_string(),
        step_seq: 0,
        day: 3,
    };
    let out1 = apply_schedule_adjustment(&store, &req1).expect("unit 1");
    assert_eq!(out1.decision, "applied");
    assert_eq!(out1.disposition_row_id, "t9-atomic#0");
    assert_eq!(out1.updated_events, vec!["event.plot.atomic".to_string()]);

    // Capture unit #1's committed state — the rollback baseline (a
    // full-record comparison pins EVERY column: EventRecord is
    // PartialEq over all fields).
    let after1 = get_event(&store, &eid("event.plot.atomic"))
        .expect("get")
        .expect("row");
    assert_eq!(after1.scheduled_date, day(7));

    // Unit #2: SAME addressing, DIFFERENT new date (7 → 9), day (3 →
    // 4), and reasoning. Re-validation PASSES (target exists, day 9
    // is calendar-valid, no dependents/windows) — the failure comes
    // MID-UNIT at the chronicle append: ("t9-atomic", 0) already
    // exists ⇒ DuplicateId, after the rewrite + upsert are staged.
    let mut prop2 = proposal("event.plot.atomic", 9);
    prop2.reasoning = "second unit".to_string();
    let req2 = ApplyRequest {
        proposal: prop2,
        decision: ApplyDecision::Apply,
        confirmation: None,
        provenance: chronicle::Provenance::Simulated,
        pass_id: "t9-atomic".to_string(),
        step_seq: 0,
        day: 4,
    };
    let err = apply_schedule_adjustment(&store, &req2).expect_err("unit 2 must fail");

    // (a) the NAMED DuplicateId channel — the message pins the
    //     duplicate id (OQ-5 wording), proving the failure is the
    //     addressing collision mid-unit, not a validation refusal.
    let msg = err.to_string();
    assert!(msg.contains("t9-atomic#0"), "message pins the id: {msg}");
    assert!(matches!(
        err,
        ScheduleApplyError::Chronicle(chronicle::ChronicleError::DuplicateId { id })
            if id == "t9-atomic#0"
    ));

    // (b) the event row is IDENTICAL to unit #1's committed state —
    //     the staged rewrite (day 7 → 9) rolled back; NOT day 9.
    let after2 = get_event(&store, &eid("event.plot.atomic"))
        .expect("get")
        .expect("row");
    assert_eq!(after2, after1);
    assert_eq!(after2.scheduled_date, day(7));

    // (c) THE key abort proof: the in-transaction disposition upsert
    //     ALSO rolled back — the carrier still reads unit #1's
    //     decision/day/reasoning, not unit #2's (day 4 / "second
    //     unit").
    let disp = get_disposition(&store, "event.plot.atomic")
        .expect("q")
        .expect("row");
    assert_eq!(disp.decision, "applied");
    assert_eq!(disp.day, 3);
    assert_eq!(disp.reasoning, Some("test reasoning".to_string()));

    // (d) the chronicle holds EXACTLY unit #1's addressing row — no
    //     partial second unit (history stays consistent with the
    //     carrier: one row, one addressing).
    let rows = chronicle::query(
        &store,
        &chronicle::RecordFilter {
            rtype: Some("sim.schedule_disposition".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("chronicle query");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].pass_id, "t9-atomic");
    assert_eq!(rows[0].step_seq, 0);
    assert_eq!(rows[0].day, 3);
}

// --- the carrier: latest wins (§8.2) + members ride the target --------------------------

#[test]
fn carrier_latest_wins_and_bundle_members_have_no_record() {
    // §8.2 pins: (1) the carrier is subject-keyed — ONE current row per
    // TARGET; (2) latest disposition wins (upsert replaces, never
    // accumulates); (3) bundle members get NO record (they ride the
    // target's). The chronicle keeps the FULL history (two-layer A4).
    let ts = TempStore::new("carrier");
    let store = ts.create();
    scope_fixture(&store);

    // Bundle: x day 5 <- y day 2 <- z day 3 (y broken vs x).
    let x = ev("event.plot.x", 5);
    seed_event(&store, &x);
    let mut y = ev("event.plot.y", 2);
    y.prereqs = vec![eid("event.plot.x")];
    seed_event(&store, &y);
    let mut z = ev("event.plot.z", 3);
    z.prereqs = vec![eid("event.plot.y")];
    seed_event(&store, &z);

    let events = vec![z, y, x];
    let (protected, pc_attended, owned_items, catalog) =
        (BTreeSet::new(), BTreeSet::new(), vec![], vec![]);
    let input = ScheduleInspectInput {
        events: &events,
        owned_items: &owned_items,
        catalog: &catalog,
        protected: &protected,
        pc_attended: &pc_attended,
        window: (0, 20),
        day: 3,
    };
    let report = plan_schedule_adjustments(&input);
    assert_eq!(report.proposals.len(), 1);
    let proposal = report.proposals.into_iter().next().unwrap();
    assert_eq!(proposal.target, "event.plot.y");
    assert_eq!(proposal.dependents.len(), 1);

    // First decision: APPLY (day 3, pass "t9-carrier-a").
    let apply_req = ApplyRequest {
        proposal: proposal.clone(),
        decision: ApplyDecision::Apply,
        confirmation: None,
        provenance: chronicle::Provenance::Simulated,
        pass_id: "t9-carrier-a".to_string(),
        step_seq: 0,
        day: 3,
    };
    let outcome = apply_schedule_adjustment(&store, &apply_req).expect("apply");
    // ALL bundle members rewrite (A3 full closure — sorted output).
    assert_eq!(
        outcome.updated_events,
        vec!["event.plot.y".to_string(), "event.plot.z".to_string()]
    );

    // Byte-identical member rewrite pins: y 2→6 (x+1), z 3→7 (y+1);
    // the prereq x is UNTOUCHED (not a member).
    let y_after = get_event(&store, &eid("event.plot.y"))
        .expect("get")
        .expect("y");
    let mut y_expected = ev("event.plot.y", 6);
    y_expected.prereqs = vec![eid("event.plot.x")];
    assert_eq!(y_after, y_expected);
    let z_after = get_event(&store, &eid("event.plot.z"))
        .expect("get")
        .expect("z");
    let mut z_expected = ev("event.plot.z", 7);
    z_expected.prereqs = vec![eid("event.plot.y")];
    assert_eq!(z_after, z_expected);
    let x_after = get_event(&store, &eid("event.plot.x"))
        .expect("get")
        .expect("x");
    assert_eq!(x_after, ev("event.plot.x", 5));

    // Carrier: ONLY the target has a row; members have NONE.
    let disp = get_disposition(&store, "event.plot.y")
        .expect("q")
        .expect("row");
    assert_eq!(disp.decision, "applied");
    assert_eq!(disp.provenance, "simulated");
    assert_eq!(disp.day, 3);
    assert!(
        get_disposition(&store, "event.plot.z")
            .expect("q z")
            .is_none()
    );
    assert!(
        get_disposition(&store, "event.plot.x")
            .expect("q x")
            .is_none()
    );

    // Second decision on the SAME target: REJECT (day 4, pass "t9-carrier-b").
    let reject_req = ApplyRequest {
        proposal: proposal.clone(),
        decision: ApplyDecision::Reject {
            reason: "second look".to_string(),
        },
        confirmation: None,
        provenance: chronicle::Provenance::Authored,
        pass_id: "t9-carrier-b".to_string(),
        step_seq: 0,
        day: 4,
    };
    let outcome2 = apply_schedule_adjustment(&store, &reject_req).expect("reject");
    assert_eq!(outcome2.decision, "rejected");

    // LATEST WINS: the single carrier row now reads "rejected".
    let disp2 = get_disposition(&store, "event.plot.y")
        .expect("q")
        .expect("row");
    assert_eq!(disp2.decision, "rejected");
    assert_eq!(disp2.provenance, "authored");
    assert_eq!(disp2.reasoning, Some("second look".to_string()));
    assert_eq!(disp2.day, 4);
    // The reject did NOT rewrite any event (y still 6, z still 7).
    let y_final = get_event(&store, &eid("event.plot.y"))
        .expect("get")
        .expect("y");
    assert_eq!(y_final.scheduled_date, day(6));

    // Chronicle keeps BOTH rows (history — ordered by day, pass, step).
    let rows = chronicle::query(
        &store,
        &chronicle::RecordFilter {
            rtype: Some("sim.schedule_disposition".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("chronicle query");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].pass_id, "t9-carrier-a");
    assert_eq!(rows[0].day, 3);
    assert_eq!(rows[0].payload["decision"], serde_json::json!("applied"));
    assert_eq!(rows[1].pass_id, "t9-carrier-b");
    assert_eq!(rows[1].day, 4);
    assert_eq!(rows[1].payload["decision"], serde_json::json!("rejected"));
}

// --- the pure merge helper (A7 passthrough partition) -----------------------------------

use serious_tavern::simulation::{
    ConsistencyFlag, ConsistencyKind, DeadlineClockItem, DeadlineClockItemKind, ObligationItem,
    ObligationItemKind, PlannedDriftProposal, PlotAssessmentItem, PlotAssessmentKind,
    PlotSubjectKind, RoutedItem, merge_routed_items,
};

fn obligation(thread: &str, kind: ObligationItemKind) -> ObligationItem {
    ObligationItem {
        thread: thread.to_string(),
        kind,
        filled: 0,
        size: 1,
        deadline_status: None,
        deadline_day: None,
        protected_deadline: false,
        evidence: vec![],
    }
}

fn deadline_clock(thread: &str, kind: DeadlineClockItemKind) -> DeadlineClockItem {
    DeadlineClockItem {
        thread: thread.to_string(),
        kind,
        filled: 0,
        size: 1,
        deadline_status: None,
        deadline_day: None,
        protected_deadline: false,
        evidence: vec![],
    }
}

fn plot_item(
    subject_kind: PlotSubjectKind,
    subject: &str,
    kind: PlotAssessmentKind,
    adjacent: bool,
) -> PlotAssessmentItem {
    PlotAssessmentItem {
        subject_kind,
        subject_id: subject.to_string(),
        kind,
        player_adjacent: adjacent,
        evidence: vec![],
    }
}

#[test]
fn merge_routed_items_partition_is_pinned() {
    // A7 routing pins (closed source tokens, NO double-routing, sorted
    // by (source, source_ref, subject)):
    // - ConsistencyFlag ⇒ t8_consistency (source_ref = kind token;
    //   subject = subjects.join(","));
    // - ObligationItem Unmet/Overdue ⇒ t6_obligation; Due and
    //   FulfillmentProposal are informational (NOT routed);
    // - CompletionBlockedUnverifiable (obligation OR deadline clock OR
    //   plot PredBlockedFlag) ⇒ t6_pred_blocked (three distinct
    //   message templates);
    // - PlannedDriftProposal ⇒ t7_drift (player_adjacent = true);
    // - remaining PlotAssessmentItem kinds ⇒ t8_plot_review.
    let consistency = vec![ConsistencyFlag {
        kind: ConsistencyKind::DeadNpcAtEvent,
        subjects: vec!["char.pc.hero".to_string(), "event.plot.x".to_string()],
        evidence: vec![],
        message: "dead npc at event".to_string(),
    }];
    let obligations = vec![
        obligation("thr.b", ObligationItemKind::Overdue),
        obligation("thr.a", ObligationItemKind::Unmet),
        obligation("thr.skip1", ObligationItemKind::Due),
        obligation("thr.skip2", ObligationItemKind::FulfillmentProposal),
        obligation("thr.c", ObligationItemKind::CompletionBlockedUnverifiable),
    ];
    let deadlines = vec![
        deadline_clock("thr.skip3", DeadlineClockItemKind::Overdue),
        deadline_clock(
            "thr.d",
            DeadlineClockItemKind::CompletionBlockedUnverifiable,
        ),
    ];
    let drifts = vec![PlannedDriftProposal {
        edge_id: "rel.edge.x".to_string(),
        reason: "drift reason".to_string(),
    }];
    let plots = vec![
        plot_item(
            PlotSubjectKind::Thread,
            "thr.e",
            PlotAssessmentKind::PredBlockedFlag,
            false,
        ),
        plot_item(
            PlotSubjectKind::Arc,
            "arc.f",
            PlotAssessmentKind::StallFlag,
            true,
        ),
    ];

    let routed = merge_routed_items(&consistency, &obligations, &deadlines, &drifts, &plots);

    // Sorted by (source, source_ref, subject) — literal pin of the
    // FULL expected list.
    let expected = vec![
        RoutedItem {
            source: "t6_obligation".to_string(),
            source_ref: "thr.a".to_string(),
            subject: "thr.a".to_string(),
            player_adjacent: false,
            message: "obligation unmet: thread thr.a".to_string(),
        },
        RoutedItem {
            source: "t6_obligation".to_string(),
            source_ref: "thr.b".to_string(),
            subject: "thr.b".to_string(),
            player_adjacent: false,
            message: "obligation overdue: thread thr.b".to_string(),
        },
        RoutedItem {
            source: "t6_pred_blocked".to_string(),
            source_ref: "thr.c".to_string(),
            subject: "thr.c".to_string(),
            player_adjacent: false,
            message: "pred-blocked obligation: thread thr.c".to_string(),
        },
        RoutedItem {
            source: "t6_pred_blocked".to_string(),
            source_ref: "thr.d".to_string(),
            subject: "thr.d".to_string(),
            player_adjacent: false,
            message: "pred-blocked deadline clock: thread thr.d".to_string(),
        },
        RoutedItem {
            source: "t6_pred_blocked".to_string(),
            source_ref: "thr.e".to_string(),
            subject: "thr.e".to_string(),
            player_adjacent: false,
            message: "plot review pred_blocked_flag: subject thr.e".to_string(),
        },
        RoutedItem {
            source: "t7_drift".to_string(),
            source_ref: "rel.edge.x".to_string(),
            subject: "rel.edge.x".to_string(),
            player_adjacent: true,
            message: "drift reason".to_string(),
        },
        RoutedItem {
            source: "t8_consistency".to_string(),
            source_ref: "dead_npc_at_event".to_string(),
            subject: "char.pc.hero,event.plot.x".to_string(),
            player_adjacent: false,
            message: "dead npc at event".to_string(),
        },
        RoutedItem {
            source: "t8_plot_review".to_string(),
            source_ref: "arc.f".to_string(),
            subject: "arc.f".to_string(),
            player_adjacent: true,
            message: "plot review stall_flag: subject arc.f".to_string(),
        },
    ];
    assert_eq!(routed, expected);
}

// --- determinism: shuffled preloads ⇒ byte-identical output (§3.7) ---------------------

#[test]
fn determinism_shuffled_inputs_serialize_byte_identical() {
    // §5 item 10 + §3.7: the planner is a TOTAL function of its inputs —
    // shuffled event/item order yields byte-identical SERIALIZED
    // reports (sorted outputs, no wall clock, no RNG). The non-vacuity
    // pins (4 flags / 3 proposals) keep the equality meaningful.
    use serious_tavern::simulation::ScheduleAdjustmentReport;

    let r1 = {
        let mut e = ev("event.plot.r1", 10);
        e.window_start = Some(day(5));
        e.window_end = Some(day(8));
        e
    };
    let prereq = ev("event.plot.prereq", 10);
    let mut dep = ev("event.plot.dep", 2);
    dep.prereqs = vec![eid("event.plot.prereq")];
    let mut r3 = ev("event.plot.r3", 5);
    r3.resource_reqs = vec![ResourceReq {
        id: eid("item.catalog.bread"),
        qty: Some(3),
    }];
    let bx = ev("event.plot.bx", 5);
    let mut by = ev("event.plot.by", 2);
    by.prereqs = vec![eid("event.plot.bx")];
    let mut bz = ev("event.plot.bz", 3);
    bz.prereqs = vec![eid("event.plot.by")];

    let owned_a = vec![
        owned("item.owned.bread", "item.catalog.bread", 2),
        owned("item.owned.chisel", "item.catalog.chisel", 1),
    ];
    let owned_b = vec![owned_a[1].clone(), owned_a[0].clone()]; // shuffled
    let catalog_a = vec![
        catalog_entry("item.catalog.bread", "food", None),
        catalog_entry("item.catalog.chisel", "tool", None),
    ];
    let catalog_b = vec![catalog_a[1].clone(), catalog_a[0].clone()];

    let events_a = vec![
        r1.clone(),
        dep.clone(),
        prereq.clone(),
        r3.clone(),
        bx.clone(),
        by.clone(),
        bz.clone(),
    ];
    let events_b = vec![
        bz.clone(),
        by.clone(),
        bx.clone(),
        r3.clone(),
        prereq.clone(),
        dep.clone(),
        r1.clone(),
    ];

    let (protected, pc_attended) = no_sets();
    let run = |events: &Vec<EventRecord>,
               oi: &Vec<OwnedItem>,
               cat: &Vec<CatalogItem>|
     -> ScheduleAdjustmentReport {
        let input = ScheduleInspectInput {
            events,
            owned_items: oi,
            catalog: cat,
            protected: &protected,
            pc_attended: &pc_attended,
            window: (0, 20),
            day: 3,
        };
        plan_schedule_adjustments(&input)
    };
    let report_a = run(&events_a, &owned_a, &catalog_a);
    let report_b = run(&events_b, &owned_b, &catalog_b);

    // Non-vacuity pins: 4 flags (r1 window; TWO r2 orderings — dep
    // and by; r3 shortfall), 3 proposals (by first by sort order, with
    // member bz; dep; r1 nearest-bound).
    assert_eq!(report_a.flags.len(), 4);
    assert_eq!(report_a.proposals.len(), 3);
    assert_eq!(report_a.proposals[0].target, "event.plot.by");
    assert_eq!(report_a.proposals[0].dependents.len(), 1);
    assert_eq!(report_a.proposals[1].target, "event.plot.dep");
    assert_eq!(report_a.proposals[2].target, "event.plot.r1");

    // Byte-identical serialization across input orders.
    let json_a = serde_json::to_string(&report_a).expect("serialize a");
    let json_b = serde_json::to_string(&report_b).expect("serialize b");
    assert_eq!(json_a, json_b);
    assert!(json_a.contains("r1_window_violation"));
    assert!(json_a.contains("r2_prereq_ordering"));
    assert!(json_a.contains("r3_resource_shortfall"));
}

// --- schedule_preloads: the T8-pinned horizon + protected preload (§3.2) ---------------

use serious_tavern::characters::{Provenance as CharacterProvenance, create_character};
use serious_tavern::items::{create_catalog_item, create_owned_item};
use serious_tavern::simulation::SchedulePreloadError;
use serious_tavern::store::EventError;

#[test]
fn schedule_preloads_window_horizon_and_protected() {
    // The pinned horizon: window + 7 upcoming days (T8's
    // T8_EVENT_HORIZON_DAYS, cross-referenced). Window (0, 10) ⇒
    // [day 0, day 17] INCLUSIVE (BETWEEN); day 18 is OUT. The
    // protected set = player_agreed events (A1 notify input).
    let ts = TempStore::new("preloads");
    let store = ts.create();
    scope_fixture(&store);

    // Owner gate: the owned item's owner must be a LIVE character.
    let char_id = eid("char.pc.hero");
    create_character(
        &store,
        &char_id,
        char_id.kind(),
        CharacterProvenance::Campaign,
        None,
        "seed",
        &serde_json::json!({}),
        &serde_json::json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    create_catalog_item(
        &store,
        &eid("item.catalog.bread"),
        ItemProvenance::Campaign,
        "Bread",
        "Daily staple.",
        "food",
        None,
        &serde_json::json!({}),
    )
    .expect("seed catalog item");
    create_owned_item(
        &store,
        &eid("item.owned.bread"),
        &eid("item.catalog.bread"),
        2,
        &char_id,
        None,
    )
    .expect("seed owned item");

    seed_event(&store, &ev("event.plot.in", 3));
    let mut edge = ev("event.plot.edge", 17);
    edge.player_agreed = true; // ⇒ protected
    seed_event(&store, &edge);
    seed_event(&store, &ev("event.plot.out", 18)); // beyond the horizon

    let preloads = schedule_preloads(&store, (0, 10)).expect("preloads");
    assert_eq!(preloads.owned_items.len(), 1);
    assert_eq!(preloads.catalog.len(), 1);
    // INCLUSIVE bound: day 17 rides; day 18 does not. DAL order:
    // (scheduled_date, event_id).
    let ids: Vec<String> = preloads
        .events
        .iter()
        .map(|e| e.event_id.as_str().to_string())
        .collect();
    assert_eq!(
        ids,
        vec!["event.plot.in".to_string(), "event.plot.edge".to_string()]
    );
    let mut expected_protected = BTreeSet::new();
    expected_protected.insert(eid("event.plot.edge"));
    assert_eq!(preloads.protected, expected_protected);

    // Negative bound: a named failure (the T8 date_of precedent), not a
    // panic — window.0 = -1 fails the calendar conversion.
    assert!(matches!(
        schedule_preloads(&store, (-1, 10)),
        Err(SchedulePreloadError::Events(EventError::BadDate { raw })) if raw == "-1"
    ));
}
