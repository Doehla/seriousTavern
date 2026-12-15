//! 0010-T7a integration suite: the bookkeeping T7 PURE planners
//! (design brief 0010-T7 §5 — store-free: inputs are constructed
//! directly; no TempStore, no wall clock, no network). Pins: the A4
//! plausibility tie (scope match ∧ hearer = edge endpoint), the A8
//! pinned tokens (stance `uncertain`, provenance `simulated`), the OQ-
//! T7-5 belief-id digest form (grammar-valid, replay-stable), the A5
//! drift trigger (scope_ref ∈ window scopes; NULL never drifts), the
//! A6 player-adjacency proposal-only rule, the OQ-T7-6 bounded delta
//! (±1, sign from a pinned digest), seq continuation (first slot 1),
//! the `day_after` stamp, converging skips (replay-exactness), and
//! input-order independence (byte-identical reports).

use std::collections::BTreeSet;

use serious_tavern::edges::EdgeRecord;
use serious_tavern::ids::EntityId;
use serious_tavern::simulation::{
    DriftInput, PropagationExisting, PropagationInput, WindowChronicleRecord, plan_drift,
    plan_propagation,
};
use serious_tavern::visibility::Visibility;

// --- fixtures (pure data; EntityId::parse is grammar-only, no store) ----

fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("grammar-valid fixture id")
}

fn edge(id: &str, from: &str, to: &str, scope: Option<&str>, strength: Option<i64>) -> EdgeRecord {
    EdgeRecord {
        id: eid(id),
        label: format!("label of {id}"),
        from_id: eid(from),
        to_id: eid(to),
        directed: false,
        kind: "ally".to_string(),
        strength,
        visibility: Visibility::Gm,
        scope_ref: scope.map(eid),
        belief_ref: None,
        believed_by: Vec::new(),
    }
}

fn record(pass: &str, step: i64, scope: &str, vis: Visibility) -> WindowChronicleRecord {
    WindowChronicleRecord {
        pass_id: pass.to_string(),
        step_seq: step,
        day: 7,
        scope: scope.to_string(),
        visibility: vis,
        rtype: "sim.test_event".to_string(),
    }
}

fn scopes(raw: &[&str]) -> BTreeSet<String> {
    raw.iter().map(|s| s.to_string()).collect()
}

fn keys(pairs: &[(&str, i64)]) -> BTreeSet<(String, i64)> {
    pairs.iter().map(|(a, b)| (a.to_string(), *b)).collect()
}

fn no_existing() -> PropagationExisting {
    PropagationExisting {
        belief_ids: BTreeSet::new(),
        evidence_keys: BTreeSet::new(),
    }
}

// Pinned OQ-T7-5 digest literals (sha256 of "{pass}|{step}|{holder}",
// first 32 hex chars, `p`-prefixed) — recomputed independently.
const ALIA_D3: &str = "belief.prop.p977f5366465f55bfeba9359e84d9fdec";
const BOB_D3: &str = "belief.prop.p4ef1361de4cd4c4402358eea5d8a48de";
// --- §5 test 1: plausible-hearer propagation (A4/A8/A9) ---------------------

#[test]
fn propagation_gives_both_endpoints_of_a_scope_match_a_belief() {
    let edges = [edge(
        "rel.edge.ally",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        Some(3),
    )];
    let recs = [record(
        "sim_tick_d7",
        3,
        "scope.tavern.main",
        Visibility::Gm,
    )];
    let pc = eid("char.pc.hero");
    let input = PropagationInput {
        window_records: &recs,
        edges: &edges,
        existing: &no_existing(),
        pc: &pc,
    };
    let report = plan_propagation(&input);

    // Both endpoints hear, sorted by id; ids are the pinned digests.
    assert_eq!(report.appends.len(), 2);
    assert_eq!(report.appends[0].holder, "char.alia.red");
    assert_eq!(report.appends[0].belief_id, ALIA_D3);
    assert_eq!(report.appends[1].holder, "char.bob.blue");
    assert_eq!(report.appends[1].belief_id, BOB_D3);
    // Subject anchors + scope + inherited visibility (A9).
    for a in &report.appends {
        assert_eq!(a.pass_id, "sim_tick_d7");
        assert_eq!(a.step_seq, 3);
        assert_eq!(a.scope_anchor, "scope.tavern.main");
        assert_eq!(a.visibility, Visibility::Gm);
        // A8 pins: hearsay stance, never confirmed.
        assert_eq!(a.stance, "uncertain");
        // The pinned id form must be a grammar-valid `belief.*` id.
        let parsed = EntityId::parse(&a.belief_id).expect("pinned id is grammar-valid");
        assert_eq!(parsed.domain(), "belief");
    }
    // One evidence append per belief, first slot 1, simulated (A8).
    assert_eq!(report.evidence.len(), 2);
    for e in &report.evidence {
        assert_eq!(e.seq, 1);
        assert_eq!(e.provenance, "simulated");
        assert_eq!(e.pass_id, "sim_tick_d7");
        assert_eq!(e.step_seq, 3);
    }
    assert_eq!(report.hearer_count, 2);
    assert_eq!(report.source_count, 1);
}

#[test]
fn propagation_needs_a_scope_match_and_null_scopes_never_tie() {
    // One edge with a DIFFERENT scope, one with NULL scope_ref — neither
    // may tie to the record (A4 requires scope_ref == record scope).
    let edges = [
        edge(
            "rel.edge.ally",
            "char.alia.red",
            "char.bob.blue",
            Some("scope.keep.main"),
            Some(3),
        ),
        edge(
            "rel.edge.ghost",
            "char.carol.green",
            "char.dave.gray",
            None,
            None,
        ),
    ];
    let recs = [record(
        "sim_tick_d7",
        3,
        "scope.tavern.main",
        Visibility::Player,
    )];
    let pc = eid("char.pc.hero");
    let input = PropagationInput {
        window_records: &recs,
        edges: &edges,
        existing: &no_existing(),
        pc: &pc,
    };
    let report = plan_propagation(&input);
    assert!(report.appends.is_empty());
    assert!(report.evidence.is_empty());
    // The record was still CONSIDERED (source_count counts distinct
    // window records, whether or not anything tied).
    assert_eq!(report.source_count, 1);
    assert_eq!(report.hearer_count, 0);
}

#[test]
fn propagation_dedups_window_records_and_inherits_the_firsts_visibility() {
    let edges = [edge(
        "rel.edge.ally",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        None,
    )];
    // Same (pass_id, step_seq) twice — the duplicate must be dropped.
    let recs = vec![
        record("sim_tick_d7", 3, "scope.tavern.main", Visibility::Player),
        record("sim_tick_d7", 3, "scope.tavern.main", Visibility::Gm),
    ];
    let pc = eid("char.pc.hero");
    let input = PropagationInput {
        window_records: &recs,
        edges: &edges,
        existing: &no_existing(),
        pc: &pc,
    };
    let report = plan_propagation(&input);
    assert_eq!(report.source_count, 1);
    assert_eq!(report.appends.len(), 2);
    for a in &report.appends {
        // Inherited from the FIRST record kept for the key (A9).
        assert_eq!(a.visibility, Visibility::Player);
    }
}

#[test]
fn propagation_converges_when_the_beliefs_already_exist() {
    let edges = [edge(
        "rel.edge.ally",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        Some(3),
    )];
    let recs = [record(
        "sim_tick_d7",
        3,
        "scope.tavern.main",
        Visibility::Gm,
    )];
    let pc = eid("char.pc.hero");
    // Both derived ids already in the store ⇒ replay emits NOTHING
    // (apply_write is a PLAIN INSERT — duplicates are hard errors).
    let existing = PropagationExisting {
        belief_ids: [ALIA_D3.to_string(), BOB_D3.to_string()]
            .into_iter()
            .collect(),
        evidence_keys: keys(&[(ALIA_D3, 1), (BOB_D3, 1)]),
    };
    let input = PropagationInput {
        window_records: &recs,
        edges: &edges,
        existing: &existing,
        pc: &pc,
    };
    let report = plan_propagation(&input);
    assert!(report.appends.is_empty());
    assert!(report.evidence.is_empty());
    assert_eq!(report.hearer_count, 0);
    assert_eq!(report.source_count, 1);
}

// --- §5 tests 2-3: drift trigger, player adjacency, bounded delta ----------

#[test]
fn drift_player_adjacent_edges_are_proposals_only() {
    // A6: an edge incident to pc PROPOSALS — no evolution append, no
    // strength change, no RequestApproval (that machinery is T9's).
    let pc = eid("char.pc.hero");
    let edges = [edge(
        "rel.edge.pc-edge",
        "char.pc.hero",
        "char.bob.blue",
        Some("scope.tavern.main"),
        Some(5),
    )];
    let input = DriftInput {
        edges: &edges,
        window_scopes: &scopes(&["scope.tavern.main"]),
        existing_evolution: &BTreeSet::new(),
        existing_drift: &BTreeSet::new(),
        pc: &pc,
        day_after: 9,
    };
    let report = plan_drift(&input);
    assert_eq!(report.proposed, 1);
    assert_eq!(report.drifted, 0);
    assert_eq!(report.proposals[0].edge_id, "rel.edge.pc-edge");
    assert_eq!(
        report.proposals[0].reason,
        "player-adjacent: proposal + approval only"
    );
    assert!(report.appends.is_empty());
}

#[test]
fn drift_mutates_distant_edges_with_a_bounded_dated_append() {
    // rel.edge.ally is NOT incident to pc; day 9's pinned digest says
    // delta = -1 (sha256("rel.edge.ally|9") starts 'f' — odd).
    let pc = eid("char.pc.hero");
    let edges = [edge(
        "rel.edge.ally",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        Some(3),
    )];
    // Preloaded history reaches seq 4 ⇒ the next slot is 5.
    let input = DriftInput {
        edges: &edges,
        window_scopes: &scopes(&["scope.tavern.main"]),
        existing_evolution: &keys(&[("rel.edge.ally", 4)]),
        existing_drift: &BTreeSet::new(),
        pc: &pc,
        day_after: 9,
    };
    let report = plan_drift(&input);
    assert_eq!(report.drifted, 1);
    assert_eq!(report.proposed, 0);
    let a = &report.appends[0];
    assert_eq!(a.edge_id, "rel.edge.ally");
    assert_eq!(a.seq, 5);
    // The only "now": the injected window day — no wall clock.
    assert_eq!(a.day, 9);
    assert_eq!(a.kind, None);
    // A7/OQ-T7-6: bounded ±1 — 3 - 1 = 2 (magnitude always detectable).
    assert_eq!(a.strength, Some(2));
    assert_eq!(a.note.as_deref(), Some("sim drift"));
}

#[test]
fn drift_null_strength_edges_start_from_the_pinned_zero_default() {
    // rel.edge.noscope: day 9's pinned digest says delta = +1 (sha256
    // starts '6' — even); NULL strength ⇒ 0 + 1 = 1, first slot 1.
    let pc = eid("char.pc.hero");
    let edges = [edge(
        "rel.edge.noscope",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        None,
    )];
    let input = DriftInput {
        edges: &edges,
        window_scopes: &scopes(&["scope.tavern.main"]),
        existing_evolution: &BTreeSet::new(),
        existing_drift: &BTreeSet::new(),
        pc: &pc,
        day_after: 9,
    };
    let report = plan_drift(&input);
    assert_eq!(report.drifted, 1);
    let a = &report.appends[0];
    assert_eq!(a.seq, 1);
    assert_eq!(a.strength, Some(1));
    assert_eq!(a.day, 9);
}

#[test]
fn drift_two_injected_days_vary_only_by_day_and_digest_delta() {
    // M3 (review fix round 1, design test #6 behavioral purity):
    // changing ONLY `day_after` changes the report only via the
    // day-stamped fields and the digest-driven ±1 delta
    // ([`drift_delta`]). Day 9's digest starts 'f' (odd ⇒ -1); day
    // 14's starts 'a' (even ⇒ +1). Everything else is identical.
    let pc = eid("char.pc.hero");
    let edges = [edge(
        "rel.edge.ally",
        "char.alia.red",
        "char.bob.blue",
        Some("scope.tavern.main"),
        Some(3),
    )];
    let run = |day_after: i64| {
        let input = DriftInput {
            edges: &edges,
            window_scopes: &scopes(&["scope.tavern.main"]),
            existing_evolution: &keys(&[("rel.edge.ally", 4)]),
            existing_drift: &BTreeSet::new(),
            pc: &pc,
            day_after,
        };
        plan_drift(&input)
    };
    let d9 = run(9);
    let d14 = run(14);
    assert_eq!(d9.drifted, 1);
    assert_eq!(d14.drifted, 1);
    assert_eq!(d9.proposed, 0);
    assert_eq!(d14.proposed, 0);
    let a = &d9.appends[0];
    let b = &d14.appends[0];
    // Byte-identical across the two injected days EXCEPT the day stamp
    // and the digest-driven strength delta.
    assert_eq!(a.edge_id, b.edge_id);
    assert_eq!(a.seq, b.seq);
    assert_eq!(a.kind, b.kind);
    assert_eq!(a.note, b.note);
    assert_eq!((a.day, a.strength), (9, Some(2))); // 'f' odd ⇒ -1
    assert_eq!((b.day, b.strength), (14, Some(4))); // 'a' even ⇒ +1
}

#[test]
fn drift_needs_a_window_scope_and_null_scopes_never_drift() {
    // A5: the trigger is scope_ref ∈ window_scopes; an edge whose scope
    // is outside the window, and an edge with NULL scope, never drift.
    let pc = eid("char.pc.hero");
    let edges = [
        edge(
            "rel.edge.ally",
            "char.alia.red",
            "char.bob.blue",
            Some("scope.keep.main"),
            Some(3),
        ),
        edge(
            "rel.edge.ghost",
            "char.carol.green",
            "char.dave.gray",
            None,
            Some(3),
        ),
    ];
    let input = DriftInput {
        edges: &edges,
        window_scopes: &scopes(&["scope.tavern.main"]),
        existing_evolution: &BTreeSet::new(),
        existing_drift: &BTreeSet::new(),
        pc: &pc,
        day_after: 9,
    };
    let report = plan_drift(&input);
    assert!(report.appends.is_empty());
    assert!(report.proposals.is_empty());
    assert_eq!(report.drifted, 0);
    assert_eq!(report.proposed, 0);
}

// --- §5 tests 4/6: replay exactness, order independence, purity ------------

#[test]
fn propagation_reports_are_replay_exact_and_order_independent() {
    let edges = [
        edge(
            "rel.edge.bond",
            "char.carol.green",
            "char.dave.gray",
            Some("scope.tavern.main"),
            None,
        ),
        edge(
            "rel.edge.ally",
            "char.alia.red",
            "char.bob.blue",
            Some("scope.tavern.main"),
            None,
        ),
    ];
    let recs = vec![
        record("sim_tick_d9", 1, "scope.tavern.main", Visibility::Gm),
        record("sim_tick_d7", 3, "scope.tavern.main", Visibility::Player),
    ];
    let pc = eid("char.pc.hero");
    let mk = |edges: &[EdgeRecord], recs: &[WindowChronicleRecord]| {
        plan_propagation(&PropagationInput {
            window_records: recs,
            edges,
            existing: &no_existing(),
            pc: &pc,
        })
    };
    let forward = mk(&edges, &recs);
    // 2 records × 4 endpoints (2 edges × 2) = 8 distinct pairs.
    assert_eq!(forward.appends.len(), 8);
    assert_eq!(forward.hearer_count, 8);
    assert_eq!(forward.source_count, 2);
    // Double run ⇒ byte-identical serialization (replay exactness).
    let again = mk(&edges, &recs);
    assert_eq!(
        serde_json::to_string(&forward).expect("report serializes"),
        serde_json::to_string(&again).expect("report serializes")
    );
    // Reversed input order ⇒ byte-identical report (sorted internally).
    let mut edges_rev = edges;
    let mut recs_rev = recs;
    edges_rev.reverse();
    recs_rev.reverse();
    let reversed = mk(&edges_rev, &recs_rev);
    assert_eq!(
        serde_json::to_string(&forward).expect("report serializes"),
        serde_json::to_string(&reversed).expect("report serializes")
    );
}

#[test]
fn drift_report_is_replay_exact_and_order_independent() {
    let pc = eid("char.pc.hero");
    let edges = [
        edge(
            "rel.edge.pc-edge",
            "char.pc.hero",
            "char.bob.blue",
            Some("scope.tavern.main"),
            Some(5),
        ),
        edge(
            "rel.edge.bond",
            "char.carol.green",
            "char.dave.gray",
            Some("scope.tavern.main"),
            None,
        ),
        edge(
            "rel.edge.ally",
            "char.alia.red",
            "char.bob.blue",
            Some("scope.tavern.main"),
            Some(3),
        ),
    ];
    let existing = keys(&[("rel.edge.ally", 2)]);
    let mk = |edges: &[EdgeRecord]| {
        plan_drift(&DriftInput {
            edges,
            window_scopes: &scopes(&["scope.tavern.main"]),
            existing_evolution: &existing,
            existing_drift: &BTreeSet::new(),
            pc: &pc,
            day_after: 9,
        })
    };
    let forward = mk(&edges);
    // Sorted by edge id: ally (distant), bond (distant); pc_edge proposes.
    assert_eq!(forward.drifted, 2);
    assert_eq!(forward.proposed, 1);
    assert_eq!(forward.appends[0].edge_id, "rel.edge.ally");
    assert_eq!(forward.appends[0].seq, 3); // max preloaded 2 + 1
    assert_eq!(forward.appends[0].strength, Some(2)); // 3 - 1 (pinned)
    assert_eq!(forward.appends[1].edge_id, "rel.edge.bond");
    assert_eq!(forward.appends[1].seq, 1);
    assert_eq!(forward.appends[1].strength, Some(1)); // 0 + 1 (pinned)
    let again = mk(&edges);
    assert_eq!(
        serde_json::to_string(&forward).expect("report serializes"),
        serde_json::to_string(&again).expect("report serializes")
    );
    let mut edges_rev = edges;
    edges_rev.reverse();
    let reversed = mk(&edges_rev);
    assert_eq!(
        serde_json::to_string(&forward).expect("report serializes"),
        serde_json::to_string(&reversed).expect("report serializes")
    );
}

#[test]
fn empty_inputs_produce_empty_reports() {
    let pc = eid("char.pc.hero");
    let p = plan_propagation(&PropagationInput {
        window_records: &[],
        edges: &[],
        existing: &no_existing(),
        pc: &pc,
    });
    assert!(p.appends.is_empty());
    assert!(p.evidence.is_empty());
    assert_eq!(p.hearer_count, 0);
    assert_eq!(p.source_count, 0);
    let d = plan_drift(&DriftInput {
        edges: &[],
        window_scopes: &BTreeSet::new(),
        existing_evolution: &BTreeSet::new(),
        existing_drift: &BTreeSet::new(),
        pc: &pc,
        day_after: 0,
    });
    assert!(d.appends.is_empty());
    assert!(d.proposals.is_empty());
    assert_eq!(d.drifted, 0);
    assert_eq!(d.proposed, 0);
}
