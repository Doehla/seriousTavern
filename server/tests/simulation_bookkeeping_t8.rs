//! 0010-T8a integration suite: the T8 PURE planners (design brief
//! 0010-T8 §5 — store-free: inputs are constructed directly; no
//! TempStore, no wall clock, no network, no RNG). Pins: the B1
//! report-only contract (inputs unchanged after planning; reports are
//! the output), the pinned resource rule table + unknown⇒None default
//! (B2), the literal drift math incl. honest negatives (B3), the
//! closed proposal/flag vocabularies with player adjacency (B4), the
//! dead-NPC arc+location joins with (character, event) dedupe (B5/B6),
//! the narrow date-scope conflict rule + dangling surfacing (B7), and
//! determinism (byte-identical replays, input-order independence).

use serious_tavern::arcs::{Arc, ArcStatus, LinkedEventRef};
use serious_tavern::calendar::Date;
use serious_tavern::characters::{CharacterRecord, Provenance as CharProvenance};
use serious_tavern::ids::{DanglingEntry, DanglingReport, EntityId, RefStatus};
use serious_tavern::items::{CatalogItem, OwnedItem, Provenance as ItemProvenance};
use serious_tavern::orgs::{
    CohesionInputs, CohesionPressure, Org, OrgStructure, Provenance as OrgProvenance, StockItem,
};
use serious_tavern::simulation::{
    ConsistencyInput, ConsistencyKind, DeadlineClockItem, DeadlineClockItemKind,
    DeadlineClockReport, ObligationItem, ObligationItemKind, ObligationReport, PlotAssessmentKind,
    PlotReviewInput, PlotSubjectKind, ResourceDriftInput, ResourceDriftOrigin, RuleClass,
    ThreadState, WindowActivity, merge_dangling_reports, plan_consistency, plan_plot_review,
    plan_resource_drift, resource_rule,
};
use serious_tavern::store::EventRecord;
use serious_tavern::threads::{ClockView, Thread, ThreadStatus};
use serious_tavern::visibility::Visibility;

// --- fixtures (pure data; EntityId::parse is grammar-only, no store) ----

fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid fixture id")
}

fn date(day: i64) -> Date {
    Date::try_from_day_number(day).expect("non-negative day")
}

fn catalog_item(id: &str, category: &str, resclass: Option<&str>) -> CatalogItem {
    CatalogItem {
        catalog_id: eid(id),
        name: format!("item {id}"),
        description: String::new(),
        category: category.to_string(),
        resclass_ref: resclass.map(eid),
        properties: serde_json::Value::Null,
        provenance: ItemProvenance::Campaign,
    }
}

fn owned(id: &str, catalog: &str, qty: i64, owner: &str, scope: Option<&str>) -> OwnedItem {
    OwnedItem {
        owned_id: eid(id),
        catalog_ref: eid(catalog),
        qty,
        owner_id: eid(owner),
        scope_ref: scope.map(eid),
    }
}

fn org(id: &str, stock: Vec<StockItem>) -> Org {
    Org {
        id: eid(id),
        kind: "faction".to_string(),
        label: format!("org {id}"),
        purpose: String::new(),
        provenance: OrgProvenance::Campaign,
        archetype_ref: None,
        scope_ref: None,
        visibility: Visibility::Gm,
        structure: OrgStructure {
            leadership: Vec::new(),
            offices: std::collections::BTreeMap::new(),
        },
        membership: Vec::new(),
        cohesion_inputs: CohesionInputs {
            stock,
            conflicts: Vec::new(),
            pressure: CohesionPressure::default(),
            rep: Vec::new(),
        },
        cohesion_level: "0".to_string(),
    }
}

fn stock(item: &str, qty: i64) -> StockItem {
    StockItem {
        item_ref: eid(item),
        qty,
    }
}

fn arc(
    id: &str,
    status: ArcStatus,
    participants: &[&str],
    links: Vec<LinkedEventRef>,
    scope: Option<&str>,
) -> Arc {
    Arc {
        id: eid(id),
        status,
        stakes: Vec::new(),
        participants: participants.iter().map(|p| eid(p)).collect(),
        linked_events: links,
        scope_anchor: scope.map(eid),
        chapter_ref: None,
        visibility: Visibility::Gm,
    }
}

fn event(id: &str, scope: &str, day: i64) -> EventRecord {
    EventRecord {
        event_id: eid(id),
        scope_anchor: eid(scope),
        scheduled_date: date(day),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: Visibility::Gm,
        prereqs: Vec::new(),
        resource_reqs: Vec::new(),
    }
}

fn character(id: &str, location: Option<&str>, flags: Option<Vec<&str>>) -> CharacterRecord {
    CharacterRecord {
        id: eid(id),
        label: format!("char {id}"),
        kind: "npc".to_string(),
        provenance: CharProvenance::Campaign,
        archetype_ref: None,
        body: serde_json::json!({}),
        location: location.map(eid),
        health: None,
        status_flags: flags.map(|f| f.into_iter().map(str::to_owned).collect()),
        stats: serde_json::json!({}),
        avatar_ref: None,
        portrait_ref: None,
        voice_refs: Vec::new(),
    }
}

fn dangling(pairs: &[(&str, RefStatus)]) -> DanglingReport {
    DanglingReport {
        entries: pairs
            .iter()
            .map(|(id, status)| DanglingEntry {
                id: eid(id),
                status: *status,
            })
            .collect(),
    }
}

fn thread_state(id: &str, status: ThreadStatus, participants: &[&str]) -> ThreadState {
    ThreadState {
        thread: Thread {
            id: eid(id),
            status,
            objective: Vec::new(),
            giver: eid("char.giver.one"),
            participants: participants.iter().map(|p| eid(p)).collect(),
            clock_size: 4,
            deadline: None,
            visibility: Visibility::Gm,
        },
        clock: ClockView {
            size: 4,
            filled: 4,
            segments: Vec::new(),
        },
        deadline: None,
        deadline_effective_day: None,
    }
}

fn deadline_item(
    thread: &str,
    kind: DeadlineClockItemKind,
    evidence: &[&str],
) -> DeadlineClockItem {
    DeadlineClockItem {
        thread: thread.to_string(),
        kind,
        filled: 4,
        size: 4,
        deadline_status: None,
        deadline_day: None,
        protected_deadline: false,
        evidence: evidence.iter().map(|s| s.to_string()).collect(),
    }
}

fn obligation_item(thread: &str, kind: ObligationItemKind, evidence: &[&str]) -> ObligationItem {
    ObligationItem {
        thread: thread.to_string(),
        kind,
        filled: 4,
        size: 4,
        deadline_status: None,
        deadline_day: None,
        protected_deadline: false,
        evidence: evidence.iter().map(|s| s.to_string()).collect(),
    }
}

fn activity(scopes: &[&str], events: &[&str], participants: &[&str]) -> WindowActivity {
    WindowActivity {
        record_scopes: scopes.iter().map(|s| s.to_string()).collect(),
        event_ids: events.iter().map(|e| eid(e)).collect(),
        participants: participants.iter().map(|p| eid(p)).collect(),
    }
}

// --- §5 item 5: the pinned rule table (B2/OQ-T8-2) -------------------------

#[test]
fn resource_rule_pins_known_classes_and_defaults_to_none() {
    // Known resclass refs — the pinned literals (§3.3.1). Ids are
    // 3-segment; the lookup keys on the KIND segment.
    for (resclass, class, delta) in [
        ("resclass.perishable.smoke", RuleClass::Spoilage, -2),
        ("resclass.food.bread", RuleClass::Consumption, -1),
        ("resclass.fuel.oil", RuleClass::Consumption, -1),
        ("resclass.raw_material.ore", RuleClass::Production, 1),
        ("resclass.tool.chisel", RuleClass::Loss, -1),
    ] {
        let rule = resource_rule(Some(&eid(resclass)), "anything");
        assert_eq!(rule.rule_class, class, "{resclass} class");
        assert_eq!(rule.per_day_delta, delta, "{resclass} delta");
    }
    // resclass_ref None ⇒ category consulted; known categories match.
    assert_eq!(
        resource_rule(None, "food").rule_class,
        RuleClass::Consumption
    );
    assert_eq!(resource_rule(None, "raw_material").per_day_delta, 1);
    // Unknown/absent ⇒ None — NEVER guess (B2), and NO category
    // fallback when resclass_ref is present (pinned lookup order).
    assert_eq!(
        resource_rule(Some(&eid("resclass.artifact.relic")), "food").rule_class,
        RuleClass::None
    );
    assert_eq!(resource_rule(None, "artifact").rule_class, RuleClass::None);
    assert_eq!(resource_rule(None, "").rule_class, RuleClass::None);
    assert_eq!(resource_rule(None, "").per_day_delta, 0);
}

// --- §5 item 1: resource drift literal pins + report-only (B1/B2/B3) -------

#[test]
fn resource_drift_projects_literal_deltas_and_writes_nothing() {
    let catalog = [
        catalog_item("item.catalog.bread", "food", Some("resclass.food.bread")),
        catalog_item(
            "item.catalog.ale",
            "perishable",
            Some("resclass.perishable.ale"),
        ),
        catalog_item("item.catalog.chisel", "tool", None),
        catalog_item("item.catalog.rag", "artifact", None),
    ];
    let owned = [
        owned(
            "item.owned.bread-stack",
            "item.catalog.bread",
            5,
            "char.alia.red",
            Some("scope.tavern.main"),
        ),
        owned(
            "item.owned.ale-barrel",
            "item.catalog.ale",
            10,
            "char.bob.blue",
            None,
        ),
        owned(
            "item.owned.rag-pile",
            "item.catalog.rag",
            3,
            "char.alia.red",
            None,
        ),
        owned(
            "item.owned.ghost",
            "item.catalog.missing",
            9,
            "char.bob.blue",
            None,
        ),
    ];
    let orgs = [org(
        "org.guild.hammers",
        vec![
            stock("item.catalog.chisel", 1),
            stock("item.catalog.rag", 7),
        ],
    )];

    // B1 no-mutation: snapshot the raw inputs, plan, compare.
    let owned_before = owned.clone();
    let orgs_before = orgs.clone();
    let catalog_before = catalog.clone();

    let input = ResourceDriftInput {
        owned_items: &owned,
        catalog: &catalog,
        orgs: &orgs,
        window: (10, 13), // days_in_window = 13 - 10 = 3 (half-open pin)
    };
    let report = plan_resource_drift(&input);

    // B1: the planner mutated NOTHING — inputs are byte-equal.
    assert_eq!(owned, owned_before, "owned items untouched");
    assert_eq!(orgs, orgs_before, "orgs untouched");
    assert_eq!(catalog, catalog_before, "catalog untouched");

    // Literal pins (§3.3.2/§3.3.3): delta = per_day * 3; qty honest.
    assert_eq!(report.drift_count, 3);
    assert_eq!(report.none_count, 3); // rag + ghost-owned + org rag
    assert_eq!(report.items.len(), 3);
    // Sorted by (origin id, catalog ref): owned ids before org id.
    let ale = &report.items[0];
    assert_eq!(
        ale.origin,
        ResourceDriftOrigin::Owned {
            owned_id: "item.owned.ale-barrel".to_string(),
            owner_id: "char.bob.blue".to_string(),
        }
    );
    assert_eq!(ale.rule_class, RuleClass::Spoilage);
    assert_eq!(ale.per_day_delta, -2);
    assert_eq!(ale.days_in_window, 3);
    assert_eq!(ale.projected_delta, -6);
    assert_eq!(ale.projected_qty, 4); // 10 - 6, never clamped
    assert_eq!(ale.resclass_ref.as_deref(), Some("resclass.perishable.ale"));
    assert_eq!(ale.scope_ref, None);

    let bread = &report.items[1];
    assert_eq!(
        bread.origin,
        ResourceDriftOrigin::Owned {
            owned_id: "item.owned.bread-stack".to_string(),
            owner_id: "char.alia.red".to_string(),
        }
    );
    assert_eq!(bread.rule_class, RuleClass::Consumption);
    assert_eq!(bread.projected_delta, -3);
    assert_eq!(bread.projected_qty, 2);
    assert_eq!(bread.scope_ref.as_deref(), Some("scope.tavern.main"));

    // Org stock side — honest NEGATIVE projected qty (never clamped).
    let chisel = &report.items[2];
    assert_eq!(
        chisel.origin,
        ResourceDriftOrigin::OrgStock {
            org_id: "org.guild.hammers".to_string(),
        }
    );
    assert_eq!(chisel.rule_class, RuleClass::Loss);
    assert_eq!(chisel.projected_delta, -3);
    assert_eq!(chisel.projected_qty, -2); // 1 - 3 — reported honestly
    assert_eq!(chisel.scope_ref, None);

    // Origin wire shape (serde-tagged contract for the T8b row payload:
    // the internally-tagged enum nests under the `origin` field —
    // tag + variant fields inside the object).
    let ale_json = serde_json::to_value(ale).expect("report item serializes");
    assert_eq!(ale_json["origin"]["origin"], serde_json::json!("owned"));
    assert_eq!(
        ale_json["origin"]["owned_id"],
        serde_json::json!("item.owned.ale-barrel")
    );
    assert_eq!(
        ale_json["origin"]["owner_id"],
        serde_json::json!("char.bob.blue")
    );
    let chisel_json = serde_json::to_value(chisel).expect("report item serializes");
    assert_eq!(
        chisel_json["origin"]["origin"],
        serde_json::json!("org_stock")
    );
    assert_eq!(
        chisel_json["origin"]["org_id"],
        serde_json::json!("org.guild.hammers")
    );
    assert!(chisel_json["origin"].get("owned_id").is_none());

    // Report itself is plain serde data (row-payload content).
    let _ = serde_json::to_string(&report).expect("report serializes");
}

// --- §5 item 2: dead-NPC flags — arc join + location join, dedupe (B5/B6) --

#[test]
fn dead_npc_flags_join_arc_and_location_deduped_by_pair() {
    let characters = [
        // Dead via arc participant of a linked event ⇒ arc join.
        character("char.dead.grocer", None, Some(vec!["dead"])),
        // LIVE control at the event's scope ⇒ no flag.
        character(
            "char.alive.baker",
            Some("scope.market.square"),
            Some(vec![]),
        ),
        // Dead AND at the event's scope AND an arc participant ⇒ BOTH
        // joins fire ⇒ ONE flag (dedupe by (character, event)), evidence
        // carries both routes.
        character(
            "char.dead.spy",
            Some("scope.market.square"),
            Some(vec!["dead"]),
        ),
        // RETIRED ≠ dead (OQ-T8-4): no flag despite the location.
        character(
            "char.retired.ghost",
            Some("scope.market.square"),
            Some(vec!["retired"]),
        ),
    ];
    let events = [
        event("event.festival.harvest", "scope.market.square", 12),
        // Same day, DIFFERENT scope ⇒ no date-scope conflict (narrow
        // rule, §5 item 8 exercised as a side effect).
        event("event.council.summit", "scope.hall.council", 12),
    ];
    let arcs = [arc(
        "arc.plot.grain",
        ArcStatus::Active,
        &["char.dead.grocer", "char.alive.baker", "char.dead.spy"],
        vec![LinkedEventRef::Event(eid("event.festival.harvest"))],
        None,
    )];
    let no_dangling = DanglingReport::default();

    let input = ConsistencyInput {
        events: &events,
        arcs: &arcs,
        characters: &characters,
        dangling: &no_dangling,
        window: (10, 13),
    };
    let report = plan_consistency(&input);

    assert_eq!(report.dead_npc_count, 2);
    assert_eq!(report.dangling_count, 0);
    assert_eq!(report.conflict_count, 0);
    assert_eq!(report.flags.len(), 2);

    // Sorted by (kind token, subjects): grocer before spy.
    let grocer = &report.flags[0];
    assert_eq!(grocer.kind, ConsistencyKind::DeadNpcAtEvent);
    assert_eq!(
        grocer.subjects,
        vec!["char.dead.grocer", "event.festival.harvest"]
    );
    assert_eq!(grocer.evidence, vec!["arc_join:arc.plot.grain"]);
    assert_eq!(grocer.message, "dead character at event");

    // Dedupe: both join routes ⇒ ONE flag, both routes in evidence
    // (sorted: arc_join < location_join).
    let spy = &report.flags[1];
    assert_eq!(
        spy.subjects,
        vec!["char.dead.spy", "event.festival.harvest"]
    );
    assert_eq!(
        spy.evidence,
        vec!["arc_join:arc.plot.grain", "location_join"]
    );

    // Wire tokens (row-payload contract).
    let json = serde_json::to_value(&report).expect("report serializes");
    assert_eq!(
        json["flags"][0]["kind"],
        serde_json::json!("dead_npc_at_event")
    );
}

#[test]
fn dead_npc_arc_join_needs_the_event_in_the_set() {
    // Dead participant, but the linked event is OUTSIDE the preloaded
    // set (window+upcoming horizon, §3.5.1) ⇒ no flag.
    let characters = [character("char.dead.grocer", None, Some(vec!["dead"]))];
    let events = [event("event.council.summit", "scope.hall.council", 12)];
    let arcs = [arc(
        "arc.plot.grain",
        ArcStatus::Active,
        &["char.dead.grocer"],
        vec![LinkedEventRef::Event(eid("event.festival.harvest"))],
        None,
    )];
    let no_dangling = DanglingReport::default();
    let input = ConsistencyInput {
        events: &events,
        arcs: &arcs,
        characters: &characters,
        dangling: &no_dangling,
        window: (10, 13),
    };
    let report = plan_consistency(&input);
    assert_eq!(report.dead_npc_count, 0);
    assert!(report.flags.is_empty());
}

// --- §5 item 3: thread resolution surfaces as PROPOSAL ONLY (B4) -----------

/// Raw-dump snapshot of the thread preloads (ThreadState carries no
/// PartialEq; compare the consumed fields instead — id/status/
/// participants are everything the planner may read).
fn thread_snapshot(states: &[ThreadState]) -> Vec<(String, ThreadStatus, Vec<EntityId>)> {
    states
        .iter()
        .map(|state| {
            (
                state.thread.id.as_str().to_owned(),
                state.thread.status.clone(),
                state.thread.participants.clone(),
            )
        })
        .collect()
}

#[test]
fn thread_completion_surfaces_as_proposal_only_and_writes_nothing() {
    let pc = eid("char.pc.hero");
    let threads = [thread_state(
        "thread.plot.bakery",
        ThreadStatus::Open,
        &["char.pc.hero"],
    )];
    let deadline = DeadlineClockReport {
        items: vec![deadline_item(
            "thread.plot.bakery",
            DeadlineClockItemKind::Completion,
            &["clock full"],
        )],
    };
    let obligations = ObligationReport { items: Vec::new() };
    let arcs: Vec<Arc> = Vec::new();
    let events: Vec<EventRecord> = Vec::new();
    let window_activity = activity(&[], &[], &[]);

    // B1 no-mutation: snapshot the raw inputs, plan, compare.
    let threads_before = thread_snapshot(&threads);
    let deadline_before = deadline.clone();

    let input = PlotReviewInput {
        deadline_report: &deadline,
        obligation_report: &obligations,
        threads: &threads,
        arcs: &arcs,
        window_activity: &window_activity,
        pc: &pc,
        window: (10, 13),
        events: &events,
    };
    let report = plan_plot_review(&input);

    // B1: nothing mutated — thread status/participants and the T6
    // reports are byte-equal after planning.
    assert_eq!(
        thread_snapshot(&threads),
        threads_before,
        "threads untouched"
    );
    assert_eq!(deadline, deadline_before, "T6 deadline report untouched");

    // The proposal SAYS advance; nothing is resolved (no write channel
    // exists — the safety valve is structural, B4).
    assert_eq!(report.assessments.len(), 1);
    let item = &report.assessments[0];
    assert_eq!(item.subject_kind, PlotSubjectKind::Thread);
    assert_eq!(item.subject_id, "thread.plot.bakery");
    assert_eq!(item.kind, PlotAssessmentKind::AdvanceProposal);
    assert!(item.player_adjacent, "pc participates ⇒ adjacent");
    assert_eq!(item.evidence, vec!["clock full".to_string()]);
    assert_eq!(report.advance_count, 1);
    assert_eq!(
        report.stall_count + report.wake_count + report.pred_blocked_count,
        0
    );

    // Wire tokens (row-payload contract).
    let json = serde_json::to_value(item).expect("assessment serializes");
    assert_eq!(json["subject_kind"], serde_json::json!("thread"));
    assert_eq!(json["kind"], serde_json::json!("advance_proposal"));
}

// --- §5 item 4: heuristic matrix — threads half (B4) ------------------------

#[test]
fn plot_review_thread_matrix_covers_all_four_kinds() {
    let pc = eid("char.pc.hero");
    let threads = [
        thread_state(
            "thread.plot.advance",
            ThreadStatus::Open,
            &["char.pc.hero", "char.alia.red"],
        ),
        thread_state("thread.plot.wake", ThreadStatus::Open, &["char.waker.red"]),
        thread_state("thread.plot.stall", ThreadStatus::Open, &["char.pc.hero"]),
        thread_state("thread.plot.pred", ThreadStatus::Open, &["char.alia.red"]),
        // Closed gate: Completion on a COMPLETE thread ⇒ no item.
        thread_state(
            "thread.plot.closed",
            ThreadStatus::Complete,
            &["char.pc.hero"],
        ),
    ];
    let deadline = DeadlineClockReport {
        items: vec![
            deadline_item(
                "thread.plot.advance",
                DeadlineClockItemKind::Completion,
                &["clock full"],
            ),
            // Both reports defer Pred for the SAME thread ⇒ ONE flag.
            deadline_item(
                "thread.plot.pred",
                DeadlineClockItemKind::CompletionBlockedUnverifiable,
                &["pred.blocker.sigil"],
            ),
            deadline_item("thread.plot.closed", DeadlineClockItemKind::Completion, &[]),
        ],
    };
    let obligations = ObligationReport {
        items: vec![
            obligation_item("thread.plot.wake", ObligationItemKind::Unmet, &[]),
            obligation_item("thread.plot.stall", ObligationItemKind::Unmet, &[]),
            obligation_item(
                "thread.plot.pred",
                ObligationItemKind::CompletionBlockedUnverifiable,
                &[],
            ),
        ],
    };
    let arcs: Vec<Arc> = Vec::new();
    let events: Vec<EventRecord> = Vec::new();
    // char.waker.red shows window activity ⇒ thread.plot.wake WAKES.
    let window_activity = activity(&[], &[], &["char.waker.red"]);
    let input = PlotReviewInput {
        deadline_report: &deadline,
        obligation_report: &obligations,
        threads: &threads,
        arcs: &arcs,
        window_activity: &window_activity,
        pc: &pc,
        window: (10, 13),
        events: &events,
    };
    let report = plan_plot_review(&input);

    // Sorted by (subject id, kind token); exact sequence pins dedupe
    // (pred appears in BOTH reports ⇒ one item) and the Open gate.
    let seen: Vec<(String, PlotAssessmentKind, bool)> = report
        .assessments
        .iter()
        .map(|i| (i.subject_id.clone(), i.kind, i.player_adjacent))
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                "thread.plot.advance".to_string(),
                PlotAssessmentKind::AdvanceProposal,
                true
            ),
            (
                "thread.plot.pred".to_string(),
                PlotAssessmentKind::PredBlockedFlag,
                false
            ),
            (
                "thread.plot.stall".to_string(),
                PlotAssessmentKind::StallFlag,
                true
            ),
            (
                "thread.plot.wake".to_string(),
                PlotAssessmentKind::WakeProposal,
                false
            ),
        ],
        "exact assessment sequence"
    );
    assert_eq!(report.advance_count, 1);
    assert_eq!(report.stall_count, 1);
    assert_eq!(report.wake_count, 1);
    assert_eq!(report.pred_blocked_count, 1);

    // Evidence: thread items carry the T6 item's evidence verbatim;
    // the pred flag's evidence comes from the FIRST (deadline-side)
    // report after stable sort + retain.
    assert_eq!(
        report.assessments[0].evidence,
        vec!["clock full".to_string()]
    );
    assert_eq!(
        report.assessments[1].evidence,
        vec!["pred.blocker.sigil".to_string()]
    );
    assert!(report.assessments[2].evidence.is_empty());
    assert!(report.assessments[3].evidence.is_empty());
}

#[test]
fn plot_review_thread_active_excludes_giver() {
    // 0010-T8 review NIT pin (OQ-T8-6): `thread_active` counts
    // PARTICIPANTS only — the giver is deliberately excluded (threads
    // carry no scope anchor; bookkeeping.rs thread_active doc). A
    // thread whose GIVER shows window activity but whose participants
    // do not is NOT active ⇒ its Unmet obligation yields a STALL flag,
    // never a WAKE proposal. A refactor widening activity to the giver
    // flips this to WakeProposal and fails here.
    let pc = eid("char.pc.hero");
    let threads = [thread_state(
        "thread.plot.giveronly",
        ThreadStatus::Open,
        &["char.bystander.red"],
    )];
    let deadline = DeadlineClockReport { items: vec![] };
    let obligations = ObligationReport {
        items: vec![obligation_item(
            "thread.plot.giveronly",
            ObligationItemKind::Unmet,
            &[],
        )],
    };
    let arcs: Vec<Arc> = Vec::new();
    let events: Vec<EventRecord> = Vec::new();
    // char.giver.one is the thread_state helper's giver — active; the
    // participant char.bystander.red is not.
    let window_activity = activity(&[], &[], &["char.giver.one"]);
    let input = PlotReviewInput {
        deadline_report: &deadline,
        obligation_report: &obligations,
        threads: &threads,
        arcs: &arcs,
        window_activity: &window_activity,
        pc: &pc,
        window: (10, 13),
        events: &events,
    };
    let report = plan_plot_review(&input);
    assert_eq!(report.assessments.len(), 1, "exactly one item");
    assert_eq!(report.assessments[0].subject_id, "thread.plot.giveronly");
    assert_eq!(report.assessments[0].kind, PlotAssessmentKind::StallFlag);
    assert_eq!(report.wake_count, 0, "giver activity never wakes");
    assert_eq!(report.stall_count, 1);
}

// --- §5 item 4: heuristic matrix — arcs half (B4) ---------------------------

#[test]
fn plot_review_arc_matrix_stall_advance_and_negative_controls() {
    let pc = eid("char.pc.hero");
    let events = [
        event("event.played.past", "scope.market.square", 8), // <= day_after
        event("event.future.gala", "scope.hall.gala", 20),    // >  day_after
    ];
    let arcs = [
        // No window relevance ⇒ StallFlag.
        arc(
            "arc.plot.stalled",
            ArcStatus::Active,
            &["char.alia.red"],
            Vec::new(),
            None,
        ),
        // Relevant via participant; ALL linked events played out ⇒
        // AdvanceProposal (pc participates ⇒ adjacent).
        arc(
            "arc.plot.advanced",
            ArcStatus::Active,
            &["char.marcher.blue", "char.pc.hero"],
            vec![LinkedEventRef::Event(eid("event.played.past"))],
            None,
        ),
        // Relevant via event_ids, but the linked event is NOT played
        // out ⇒ no item (date gate).
        arc(
            "arc.plot.blocked",
            ArcStatus::Active,
            &[],
            vec![LinkedEventRef::Event(eid("event.future.gala"))],
            None,
        ),
        // Relevant via participant, but NO Event links ⇒ no item.
        arc(
            "arc.plot.nolinks",
            ArcStatus::Active,
            &["char.scribe.green"],
            vec![LinkedEventRef::Chronicle {
                pass_id: "sim_tick_d7".to_string(),
                step_seq: 1,
            }],
            None,
        ),
        // Non-Active status ⇒ never assessed.
        arc(
            "arc.plot.inactive",
            ArcStatus::Proposed,
            &["char.pc.hero"],
            Vec::new(),
            None,
        ),
    ];
    let threads: Vec<ThreadState> = Vec::new();
    let empty_deadline = DeadlineClockReport { items: Vec::new() };
    let empty_obligations = ObligationReport { items: Vec::new() };
    let window_activity = activity(
        &[],
        &["event.future.gala"],
        &["char.marcher.blue", "char.scribe.green"],
    );
    let input = PlotReviewInput {
        deadline_report: &empty_deadline,
        obligation_report: &empty_obligations,
        threads: &threads,
        arcs: &arcs,
        window_activity: &window_activity,
        pc: &pc,
        window: (10, 13),
        events: &events,
    };
    let report = plan_plot_review(&input);

    let seen: Vec<(String, PlotAssessmentKind, bool)> = report
        .assessments
        .iter()
        .map(|i| (i.subject_id.clone(), i.kind, i.player_adjacent))
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                "arc.plot.advanced".to_string(),
                PlotAssessmentKind::AdvanceProposal,
                true
            ),
            (
                "arc.plot.stalled".to_string(),
                PlotAssessmentKind::StallFlag,
                false
            ),
        ],
        "exact arc assessment sequence (blocked/nolinks/inactive emit nothing)"
    );
    assert_eq!(report.advance_count, 1);
    assert_eq!(report.stall_count, 1);
    // Arc items carry no evidence (§3.4.5).
    assert!(report.assessments.iter().all(|i| i.evidence.is_empty()));
}

// --- §5 item 8: narrow consistency rules (OQ-T8-5 / B7) ---------------------

#[test]
fn date_scope_conflict_is_narrow_and_groups_are_flagged_once() {
    let events = [
        // Sharing group: same day AND same scope ⇒ ONE flag listing
        // the whole group (documented generalization of the two-event
        // canonical case).
        event("event.fair.opening", "scope.market.square", 12),
        event("event.fair.closing", "scope.market.square", 12),
        event("event.fair.midday", "scope.market.square", 12),
        // Same day, DIFFERENT scope ⇒ no conflict.
        event("event.rite.midwinter", "scope.hall.council", 12),
        // Same scope, DIFFERENT day ⇒ no conflict.
        event("event.duel.dawn", "scope.market.square", 13),
    ];
    let arcs: Vec<Arc> = Vec::new();
    let characters: Vec<CharacterRecord> = Vec::new();
    let no_dangling = DanglingReport::default();
    let input = ConsistencyInput {
        events: &events,
        arcs: &arcs,
        characters: &characters,
        dangling: &no_dangling,
        window: (10, 13),
    };
    let report = plan_consistency(&input);

    assert_eq!(report.conflict_count, 1);
    assert_eq!(report.flags.len(), 1);
    let flag = &report.flags[0];
    assert_eq!(flag.kind, ConsistencyKind::DateScopeConflict);
    // Subjects sorted; the day rides in evidence.
    assert_eq!(
        flag.subjects,
        vec![
            "event.fair.closing",
            "event.fair.midday",
            "event.fair.opening"
        ]
    );
    assert_eq!(flag.evidence, vec!["12".to_string()]);
    let json = serde_json::to_value(flag).expect("flag serializes");
    assert_eq!(json["kind"], serde_json::json!("date_scope_conflict"));
}

#[test]
fn dangling_refs_are_surfaced_verbatim_not_rederived() {
    let events: Vec<EventRecord> = Vec::new();
    let arcs: Vec<Arc> = Vec::new();
    let characters: Vec<CharacterRecord> = Vec::new();
    // T8 SURFACES the §1.2 report — every entry becomes one flag with
    // the status token as evidence; nothing is re-derived.
    let report_in = dangling(&[
        ("item.catalog.missing", RefStatus::Missing),
        ("char.retired.one", RefStatus::Retired),
    ]);
    let input = ConsistencyInput {
        events: &events,
        arcs: &arcs,
        characters: &characters,
        dangling: &report_in,
        window: (10, 13),
    };
    let report = plan_consistency(&input);

    assert_eq!(report.dangling_count, 2);
    assert_eq!(report.flags.len(), 2);
    // Sorted by (kind token, subjects): char id before item id.
    assert_eq!(report.flags[0].subjects, vec!["char.retired.one"]);
    assert_eq!(report.flags[0].evidence, vec!["retired".to_string()]);
    assert_eq!(report.flags[1].subjects, vec!["item.catalog.missing"]);
    assert_eq!(report.flags[1].evidence, vec!["missing".to_string()]);
    assert!(
        report
            .flags
            .iter()
            .all(|f| f.kind == ConsistencyKind::DanglingRef)
    );
}

#[test]
fn merge_dangling_reports_sorts_dedupes_and_keeps_status_split() {
    // T8b review MINOR-1: the cross-domain merge is the ONLY pinned
    // dangling merge — pin its contract directly: sort by
    // (status, id) (declaration order: Retired before Missing), dedup
    // by the PAIR so the same id under two statuses survives twice,
    // and collapse exact duplicates across domains.
    let reports = vec![
        // domain A — unsorted input; carries the split-status id
        DanglingReport {
            entries: vec![
                DanglingEntry {
                    id: eid("event.z.z"),
                    status: RefStatus::Missing,
                },
                DanglingEntry {
                    id: eid("event.x.x"),
                    status: RefStatus::Retired,
                },
            ],
        },
        // domain B — event.x.x under a DIFFERENT status (must survive:
        // the dedup key is the (status, id) pair) and an exact
        // duplicate of event.z.z (same status ⇒ collapses to one).
        DanglingReport {
            entries: vec![
                DanglingEntry {
                    id: eid("event.x.x"),
                    status: RefStatus::Missing,
                },
                DanglingEntry {
                    id: eid("event.z.z"),
                    status: RefStatus::Missing,
                },
                DanglingEntry {
                    id: eid("event.a.a"),
                    status: RefStatus::Retired,
                },
            ],
        },
    ];

    let merged = merge_dangling_reports(reports);

    // Pinned output: Retired (declaration order) before Missing;
    // within a status, sorted by id; duplicates collapsed by pair.
    assert_eq!(
        merged.entries,
        vec![
            DanglingEntry {
                id: eid("event.a.a"),
                status: RefStatus::Retired,
            },
            DanglingEntry {
                id: eid("event.x.x"),
                status: RefStatus::Retired,
            },
            DanglingEntry {
                id: eid("event.x.x"),
                status: RefStatus::Missing,
            },
            DanglingEntry {
                id: eid("event.z.z"),
                status: RefStatus::Missing,
            },
        ]
    );
    // Idempotence: re-merging the merged report with itself is a no-op.
    assert_eq!(
        merge_dangling_reports(vec![merged.clone(), merged.clone()]).entries,
        merged.entries
    );
}

// --- §5 item 6: determinism/purity (B8) ------------------------------------

#[test]
fn drift_replay_is_byte_identical_and_day_variation_only_touches_day_fields() {
    // Two identical fixture sets built in DIFFERENT orders — the report
    // is sorted by (origin id, catalog ref), so input order must not
    // leak into the serialized bytes.
    let catalog = [
        catalog_item("item.catalog.bread", "food", Some("resclass.food.bread")),
        catalog_item(
            "item.catalog.ale",
            "perishable",
            Some("resclass.perishable.ale"),
        ),
    ];
    let owned_a = [
        owned(
            "item.owned.bread-stack",
            "item.catalog.bread",
            5,
            "char.alia.red",
            None,
        ),
        owned(
            "item.owned.ale-barrel",
            "item.catalog.ale",
            10,
            "char.bob.blue",
            None,
        ),
    ];
    let owned_b = [
        owned(
            "item.owned.ale-barrel",
            "item.catalog.ale",
            10,
            "char.bob.blue",
            None,
        ),
        owned(
            "item.owned.bread-stack",
            "item.catalog.bread",
            5,
            "char.alia.red",
            None,
        ),
    ];
    let orgs = [org("org.guild.hammers", vec![stock("item.catalog.ale", 2)])];

    let plan = |owned_items: &[OwnedItem]| {
        plan_resource_drift(&ResourceDriftInput {
            owned_items,
            catalog: &catalog,
            orgs: &orgs,
            window: (10, 13),
        })
    };
    let drift_a = plan(&owned_a);
    let drift_b = plan(&owned_b);
    let drift_a2 = plan(&owned_a);
    assert_eq!(
        serde_json::to_string(&drift_a).expect("serializes"),
        serde_json::to_string(&drift_b).expect("serializes"),
        "input order must not leak into the report"
    );
    assert_eq!(
        serde_json::to_string(&drift_a).expect("serializes"),
        serde_json::to_string(&drift_a2).expect("serializes"),
        "replay must be byte-identical"
    );

    // Two different injected days ⇒ outputs differ ONLY via the
    // day-stamped fields (days_in_window, projected_delta,
    // projected_qty) — every other field is identical (§5 item 6).
    let drift_wide = plan_resource_drift(&ResourceDriftInput {
        owned_items: &owned_a,
        catalog: &catalog,
        orgs: &orgs,
        window: (10, 15),
    });
    assert_eq!(drift_wide.drift_count, drift_a.drift_count);
    assert_eq!(drift_wide.none_count, drift_a.none_count);
    assert_eq!(drift_wide.items.len(), drift_a.items.len());
    for (narrow, wide) in drift_a.items.iter().zip(&drift_wide.items) {
        assert_eq!(narrow.origin, wide.origin);
        assert_eq!(narrow.rule_class, wide.rule_class);
        assert_eq!(narrow.per_day_delta, wide.per_day_delta);
        assert_eq!(narrow.resclass_ref, wide.resclass_ref);
        assert_eq!(narrow.scope_ref, wide.scope_ref);
        assert_eq!(wide.days_in_window, narrow.days_in_window + 2);
        assert_eq!(
            narrow.projected_delta,
            narrow.per_day_delta * narrow.days_in_window
        );
        assert_eq!(
            wide.projected_delta,
            wide.per_day_delta * wide.days_in_window
        );
        assert_ne!(
            narrow.projected_qty, wide.projected_qty,
            "day variation must show"
        );
    }
}

#[test]
fn plot_review_and_consistency_replays_are_byte_identical_and_order_proof() {
    // --- plot review: threads/arcs/T6 reports in two orders ---
    let pc = eid("char.pc.hero");
    let events = [event("event.played.past", "scope.market.square", 8)];
    let threads_a = [
        thread_state("thread.plot.one", ThreadStatus::Open, &["char.pc.hero"]),
        thread_state("thread.plot.two", ThreadStatus::Open, &["char.alia.red"]),
    ];
    let threads_b = [
        thread_state("thread.plot.two", ThreadStatus::Open, &["char.alia.red"]),
        thread_state("thread.plot.one", ThreadStatus::Open, &["char.pc.hero"]),
    ];
    let deadline_a = DeadlineClockReport {
        items: vec![
            deadline_item("thread.plot.one", DeadlineClockItemKind::Completion, &["a"]),
            deadline_item("thread.plot.two", DeadlineClockItemKind::Completion, &["b"]),
        ],
    };
    let deadline_b = DeadlineClockReport {
        items: vec![
            deadline_item("thread.plot.two", DeadlineClockItemKind::Completion, &["b"]),
            deadline_item("thread.plot.one", DeadlineClockItemKind::Completion, &["a"]),
        ],
    };
    let obligations = ObligationReport { items: Vec::new() };
    let arcs_a = [
        arc(
            "arc.plot.adv",
            ArcStatus::Active,
            &["char.pc.hero"],
            vec![LinkedEventRef::Event(eid("event.played.past"))],
            None,
        ),
        arc(
            "arc.plot.stall",
            ArcStatus::Active,
            &["char.alia.red"],
            Vec::new(),
            None,
        ),
    ];
    let arcs_b = [
        arc(
            "arc.plot.stall",
            ArcStatus::Active,
            &["char.alia.red"],
            Vec::new(),
            None,
        ),
        arc(
            "arc.plot.adv",
            ArcStatus::Active,
            &["char.pc.hero"],
            vec![LinkedEventRef::Event(eid("event.played.past"))],
            None,
        ),
    ];
    let window_activity = activity(&[], &[], &["char.pc.hero"]);
    let review = |deadline: &DeadlineClockReport, threads: &[ThreadState], arcs: &[Arc]| {
        plan_plot_review(&PlotReviewInput {
            deadline_report: deadline,
            obligation_report: &obligations,
            threads,
            arcs,
            window_activity: &window_activity,
            pc: &pc,
            window: (10, 13),
            events: &events,
        })
    };
    let ra = review(&deadline_a, &threads_a, &arcs_a);
    let rb = review(&deadline_b, &threads_b, &arcs_b);
    let ra2 = review(&deadline_a, &threads_a, &arcs_a);
    assert_eq!(
        serde_json::to_string(&ra).expect("serializes"),
        serde_json::to_string(&rb).expect("serializes"),
        "plot review: input order must not leak"
    );
    assert_eq!(
        serde_json::to_string(&ra).expect("serializes"),
        serde_json::to_string(&ra2).expect("serializes"),
        "plot review: replay byte-identical"
    );

    // --- consistency: events/characters in two orders ---
    let characters_a = [
        character("char.dead.grocer", None, Some(vec!["dead"])),
        character(
            "char.alive.baker",
            Some("scope.market.square"),
            Some(vec![]),
        ),
    ];
    let characters_b = [
        character(
            "char.alive.baker",
            Some("scope.market.square"),
            Some(vec![]),
        ),
        character("char.dead.grocer", None, Some(vec!["dead"])),
    ];
    let arcs_c = [arc(
        "arc.plot.grain",
        ArcStatus::Active,
        &["char.dead.grocer"],
        vec![LinkedEventRef::Event(eid("event.festival.harvest"))],
        None,
    )];
    let events_a = [
        event("event.festival.harvest", "scope.market.square", 12),
        event("event.council.summit", "scope.hall.council", 12),
    ];
    let events_b = [
        event("event.council.summit", "scope.hall.council", 12),
        event("event.festival.harvest", "scope.market.square", 12),
    ];
    let no_dangling = DanglingReport::default();
    let consistency = |events: &[EventRecord], characters: &[CharacterRecord]| {
        plan_consistency(&ConsistencyInput {
            events,
            arcs: &arcs_c,
            characters,
            dangling: &no_dangling,
            window: (10, 13),
        })
    };
    let ca = consistency(&events_a, &characters_a);
    let cb = consistency(&events_b, &characters_b);
    let ca2 = consistency(&events_a, &characters_a);
    assert_eq!(
        serde_json::to_string(&ca).expect("serializes"),
        serde_json::to_string(&cb).expect("serializes"),
        "consistency: input order must not leak"
    );
    assert_eq!(
        serde_json::to_string(&ca).expect("serializes"),
        serde_json::to_string(&ca2).expect("serializes"),
        "consistency: replay byte-identical"
    );
    // The pinned outcome both orders must produce: ONE dead-NPC flag.
    assert_eq!(ca.dead_npc_count, 1);
    assert_eq!(
        ca.conflict_count, 0,
        "same day, different scopes ⇒ no conflict"
    );
}

#[test]
fn bookkeeping_source_contains_no_clock_or_rng_calls() {
    // Grep-level purity gate (§5 item 6): the whole bookkeeping module
    // must stay clock/RNG-free. Doc comments legitimately MENTION the
    // types (they discuss purity), so the check pins CALL syntax only.
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/simulation/bookkeeping.rs"),
    )
    .expect("bookkeeping source readable");
    for forbidden in [
        "Instant::now",
        "SystemTime::now",
        "thread_rng",
        "rand::random",
    ] {
        assert!(
            !src.contains(forbidden),
            "bookkeeping.rs must stay pure — found `{forbidden}`"
        );
    }
}
