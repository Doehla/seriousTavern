//! 0010-T12 S2 integration suite: the validation gate
//! (`ValidationGateExecutor` + `ValidationGate`) — the §7.6
//! anchoring + provenance validation per the locked S2 design:
//! the gate intercepts simulated chronicle writes carrying
//! `asserted_facts`, checks them against the day's observed
//! `anchoring_facts` (P5: the SAME `anchored_entities` output the
//! LOD planner uses), rejects decidable contradictions (F3b), flags
//! unverifiable assertions, and lands `sim.flag` conflict rows under
//! the `anchoring_conflict` payload key (F7a — the T13 input
//! contract). Pins: the contradiction matrix (all three pairs +
//! value-match consistency), out-of-vocabulary ⇒ flag-only (never
//! silent), P2 pass-through (fact-less rows byte-identical, the gate
//! fires on simulated rows only), conflict-row contract (id
//! `{pass_id}#{step_seq}#anchoring`, Gm/authored, payload shape),
//! strict fact parsing, and replay idempotence (INSERT OR REPLACE).
//! Fully deterministic: real store stack + synthetic effects, no
//! transport, no wall clock.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::{Value as Json, json};
use serious_tavern::chronicle::{ChronicleRecord, Provenance, Visibility, append, append_effect};
use serious_tavern::flow::{Effect, EffectExecutor};
use serious_tavern::ids::EntityId;
use serious_tavern::pipeline::PipelineCommitExecutor;
use serious_tavern::simulation::{
    AnchoringFact, ValidationGate, ValidationGateExecutor, anchored_entities,
};
use serious_tavern::store::{Store, executor::DoltStoreExecutor};

/// Temp store harness — hand-rolled (no tempfile dep; minimal-deps
/// rule), copied from tests/simulation_anchoring.rs with the
/// `st-val-` prefix. Removed on drop.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-val-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        Store::create(&self.path).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid fixture id")
}

const PC: &str = "char.pc.hero";
const BOB: &str = "char.npc.bob";
const CAROL: &str = "char.npc.carol";
const GUILD: &str = "org.facade.guild";
const DAY: i64 = 7;

/// Seed a PC-incident edge so `anchored_entities` grounds the fixture
/// (source 1 anchors the opposite endpoint; the PC is never anchored).
fn seed_edge(store: &Store, edge_id: &str, from: &str, to: &str) {
    store
        .query(
            "INSERT INTO edges (id, label, from_id, to_id, directed, kind, strength, \
             visibility, scope_ref, belief_ref, believed_by) \
             VALUES (?, ?, ?, ?, 1, 'ally', NULL, 'player', NULL, NULL, '[]')",
            &[
                Value::Text(edge_id.to_string()),
                Value::Text("fixture edge".to_string()),
                Value::Text(from.to_string()),
                Value::Text(to.to_string()),
            ],
        )
        .expect("seed edge row");
}

/// One fact object (the F1c contract shape).
fn fact(entity: &str, kind: &str, value: Option<&str>) -> Json {
    let mut obj = json!({ "entity": entity, "kind": kind });
    if let Some(value) = value {
        obj["value"] = json!(value);
    }
    obj
}

/// Seed an observed chronicle row carrying `anchoring_facts` (the
/// gate's pre-read source; `chronicle::append` validates + writes).
fn seed_observed(store: &Store, pass_id: &str, step_seq: usize, facts: Json) {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: DAY,
        scope: "turn".to_string(),
        rtype: "gm_note".to_string(),
        payload: json!({ "anchoring_facts": facts }),
        visibility: Visibility::Gm,
        provenance: Provenance::Observed,
    };
    append(store, &record).expect("seed observed row");
}

/// A synthetic simulated StoreWrite effect carrying `asserted_facts`
/// (the shape simulation stages emit via `append_effect`).
fn simulated_effect(pass_id: &str, step_seq: usize, facts: Json) -> Effect {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: DAY,
        scope: "turn".to_string(),
        rtype: "sim.summary".to_string(),
        payload: json!({ "asserted_facts": facts }),
        visibility: Visibility::Gm,
        provenance: Provenance::Simulated,
    };
    append_effect(&record).expect("simulated effect")
}

/// Drive one effect through the real executor stack with a gate
/// preloaded exactly the way the drivers wire it (P5: the same
/// `anchored_entities` output).
fn run_gated(
    store: &Store,
    pass_id: &str,
    step_seq: usize,
    effect: &Effect,
) -> Result<(), serious_tavern::flow::FlowError> {
    let anchored = anchored_entities(store, &id(PC), DAY).expect("anchored set");
    let gate = ValidationGate::preload(store, anchored, DAY).expect("gate preload");
    let mut dolt = DoltStoreExecutor::new(store);
    let commit = PipelineCommitExecutor::new(&mut dolt);
    let mut executor = ValidationGateExecutor::new(commit, gate);
    executor.execute(pass_id, step_seq, effect)
}

/// Raw chronicle readback: `(id, type, provenance, visibility, payload)`
/// per row, ordered by id. Bypasses record validation so the contract
/// pins observe the stored cells verbatim.
fn raw_rows(store: &Store) -> Vec<(String, String, String, String, Json)> {
    let rows = store
        .query(
            "SELECT id, type, provenance, visibility, payload FROM chronicle ORDER BY id",
            &[],
        )
        .expect("raw chronicle read");
    rows.into_iter()
        .map(|row| {
            let cell = |i: usize| {
                row.get(i)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            let payload = serde_json::from_str(&cell(4)).unwrap_or(Json::Null);
            (cell(0), cell(1), cell(2), cell(3), payload)
        })
        .collect()
}

/// A fact parsed for the pure-comparator units.
fn observed(entity: &str, kind: &str, value: Option<&str>) -> AnchoringFact {
    AnchoringFact {
        entity: id(entity),
        kind: kind.to_string(),
        value: value.map(id),
    }
}

fn gate_with(anchored: &[&str], observed_facts: Vec<AnchoringFact>) -> ValidationGate {
    ValidationGate::new(
        anchored.iter().map(|a| id(a)).collect::<BTreeSet<_>>(),
        observed_facts,
    )
}

// --- comparator units (pure; no store) ------------------------------------------

#[test]
fn comparator_rejects_every_contradiction_pair() {
    let gate = gate_with(
        &[BOB, CAROL, GUILD],
        vec![
            observed(BOB, "death", None),
            observed(CAROL, "incident", None),
            observed(GUILD, "ownership", Some(BOB)),
            observed(BOB, "location", Some(GUILD)),
        ],
    );
    // death(E) + activity(E)
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "activity".into(),
        value: None,
    }]);
    assert!(matches!(verdict, serious_tavern::simulation::RowVerdict::Reject(c) if c.len() == 1));
    // incident(E) + activity(E)
    let verdict = gate.check(&[AnchoringFact {
        entity: id(CAROL),
        kind: "activity".into(),
        value: None,
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Reject(_)
    ));
    // ownership(V)=O + ownership_change(V)=W, W≠O
    let verdict = gate.check(&[AnchoringFact {
        entity: id(GUILD),
        kind: "ownership_change".into(),
        value: Some(id(CAROL)),
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Reject(_)
    ));
    // location(E)=L + location_move(E)=M, M≠L
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "location_move".into(),
        value: Some(id(CAROL)),
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Reject(_)
    ));
}

#[test]
fn comparator_value_matches_are_consistent() {
    let gate = gate_with(
        &[BOB, GUILD],
        vec![
            observed(GUILD, "ownership", Some(BOB)),
            observed(BOB, "location", Some(GUILD)),
        ],
    );
    // ownership_change to the SAME owner ⇒ consistent, never flagged.
    let verdict = gate.check(&[AnchoringFact {
        entity: id(GUILD),
        kind: "ownership_change".into(),
        value: Some(id(BOB)),
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Pass
    ));
    // location_move to the SAME location ⇒ consistent.
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "location_move".into(),
        value: Some(id(GUILD)),
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Pass
    ));
}

#[test]
fn comparator_flags_unverifiable_and_scopes_to_anchored() {
    // Out-of-vocabulary ASSERTED kind ⇒ flag-only (F1/F3b: never silent).
    let gate = gate_with(&[BOB], vec![]);
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "telepathy".into(),
        value: None,
    }]);
    assert!(matches!(verdict, serious_tavern::simulation::RowVerdict::Flag(c) if c.len() == 1));
    // Out-of-vocabulary OBSERVED kind on a matching entity ⇒ flag-only.
    let gate = gate_with(&[BOB], vec![observed(BOB, "rumor", None)]);
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "activity".into(),
        value: None,
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Flag(_)
    ));
    // P5 scope: an assertion about a NON-anchored entity passes even
    // when it would contradict an observation.
    let gate = gate_with(&[BOB], vec![observed(CAROL, "death", None)]);
    let verdict = gate.check(&[AnchoringFact {
        entity: id(CAROL),
        kind: "activity".into(),
        value: None,
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Pass
    ));
    // In-vocabulary assertion with no matching observation ⇒ pass.
    let gate = gate_with(&[BOB], vec![]);
    let verdict = gate.check(&[AnchoringFact {
        entity: id(BOB),
        kind: "activity".into(),
        value: None,
    }]);
    assert!(matches!(
        verdict,
        serious_tavern::simulation::RowVerdict::Pass
    ));
}

// --- executor integration (real store stack, synthetic effects) ----------------

/// T-a: a seeded observed death + an asserted activity about the same
/// entity ⇒ the write is REJECTED (never reaches commit) and the
/// conflict row lands with the full F7a contract (T-f pin rides along).
#[test]
fn rejects_a_contradicting_simulated_write() {
    let tmp = TempStore::new("reject");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);
    seed_observed(&store, "obs.pass", 1, json!([fact(BOB, "death", None)]));

    let effect = simulated_effect("sim.pass", 4, json!([fact(BOB, "activity", None)]));
    run_gated(&store, "sim.pass", 4, &effect).expect("gated execute succeeds (F2a)");

    let rows = raw_rows(&store);
    // F2a: the canonical write never reached the commit.
    assert!(
        rows.iter().all(|(row_id, ..)| row_id != "sim.pass#4"),
        "rejected write must not land: {rows:?}"
    );
    // The observed seed row is untouched (P2).
    assert!(rows.iter().any(|(row_id, ..)| row_id == "obs.pass#1"));
    // T-f: the conflict row contract, verbatim.
    let conflict = rows
        .iter()
        .find(|(row_id, ..)| row_id == "sim.pass#4#anchoring")
        .expect("conflict row landed");
    assert_eq!(conflict.1, "sim.flag");
    assert_eq!(conflict.2, "authored");
    assert_eq!(conflict.3, "gm");
    let envelope = conflict
        .4
        .get("anchoring_conflict")
        .expect("anchoring_conflict key");
    assert_eq!(envelope["verdict"], json!("reject"));
    assert_eq!(envelope["reason"], json!("contradiction"));
    assert_eq!(envelope["row_id"], json!("sim.pass#4"));
    assert_eq!(envelope["pass_id"], json!("sim.pass"));
    assert_eq!(envelope["step_seq"], json!(4));
    assert_eq!(envelope["day"], json!(DAY));
    let facts = envelope["facts"].as_array().expect("facts array");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["entity"], json!(BOB));
    assert_eq!(facts[0]["asserted_kind"], json!("activity"));
    assert_eq!(facts[0]["observed_kind"], json!("death"));
    assert_eq!(facts[0]["verdict"], json!("contradiction"));
    assert!(facts[0]["detail"].as_str().is_some_and(|d| !d.is_empty()));
}

/// T-e: a value-consistent assertion (ownership_change to the SAME
/// owner) commits untouched and lands no conflict row.
#[test]
fn forwards_a_consistent_simulated_write() {
    let tmp = TempStore::new("consistent");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);
    seed_edge(&store, "rel.edge.two", PC, GUILD);
    seed_observed(
        &store,
        "obs.pass",
        1,
        json!([fact(GUILD, "ownership", Some(BOB))]),
    );

    let effect = simulated_effect(
        "sim.pass",
        4,
        json!([fact(GUILD, "ownership_change", Some(BOB))]),
    );
    run_gated(&store, "sim.pass", 4, &effect).expect("gated execute");

    let rows = raw_rows(&store);
    let landed = rows
        .iter()
        .find(|(row_id, ..)| row_id == "sim.pass#4")
        .expect("consistent write commits");
    assert_eq!(landed.2, "simulated");
    assert!(
        rows.iter()
            .all(|(row_id, ..)| !row_id.ends_with("#anchoring")),
        "no conflict row for a consistent write"
    );
}

/// F3b flag-only path: an out-of-vocabulary asserted kind lands the
/// flag conflict row AND the write itself still commits.
#[test]
fn flag_only_path_lands_both_rows() {
    let tmp = TempStore::new("flag");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);

    let effect = simulated_effect("sim.pass", 4, json!([fact(BOB, "telepathy", None)]));
    run_gated(&store, "sim.pass", 4, &effect).expect("gated execute");

    let rows = raw_rows(&store);
    assert!(
        rows.iter().any(|(row_id, ..)| row_id == "sim.pass#4"),
        "unverifiable write still commits"
    );
    let conflict = rows
        .iter()
        .find(|(row_id, ..)| row_id == "sim.pass#4#anchoring")
        .expect("flag conflict row landed");
    let envelope = conflict
        .4
        .get("anchoring_conflict")
        .expect("anchoring_conflict key");
    assert_eq!(envelope["verdict"], json!("flag"));
    assert_eq!(envelope["reason"], json!("unverifiable"));
    let facts = envelope["facts"].as_array().expect("facts array");
    assert_eq!(facts[0]["verdict"], json!("unverifiable"));
    assert_eq!(facts[0]["asserted_kind"], json!("telepathy"));
}

/// Replay idempotence: re-running the same gated effect upserts the
/// same conflict-row id (INSERT OR REPLACE) — no duplicate error, no
/// second row, canonical write still absent.
#[test]
fn replay_is_idempotent() {
    let tmp = TempStore::new("replay");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);
    seed_observed(&store, "obs.pass", 1, json!([fact(BOB, "death", None)]));

    let effect = simulated_effect("sim.pass", 4, json!([fact(BOB, "activity", None)]));
    run_gated(&store, "sim.pass", 4, &effect).expect("first run");
    run_gated(&store, "sim.pass", 4, &effect).expect("replay");

    let rows = raw_rows(&store);
    let conflicts = rows
        .iter()
        .filter(|(row_id, ..)| row_id == "sim.pass#4#anchoring")
        .count();
    assert_eq!(conflicts, 1, "exactly one conflict row after replay");
    assert!(rows.iter().all(|(row_id, ..)| row_id != "sim.pass#4"));
    assert_eq!(rows.len(), 2, "observed seed + conflict row only");
}

/// P2 pins: fact-less simulated rows and non-simulated rows (even with
/// contradicting facts) pass through byte-identical — the gate fires
/// on simulated chronicle inserts only.
#[test]
fn factless_and_non_simulated_rows_pass_through() {
    let tmp = TempStore::new("passthrough");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);
    seed_observed(&store, "obs.pass", 1, json!([fact(BOB, "death", None)]));

    // Fact-less simulated row (today's sim.summary shape).
    let factless = ChronicleRecord {
        pass_id: "sim.pass".to_string(),
        step_seq: 5,
        day: DAY,
        scope: "turn".to_string(),
        rtype: "sim.summary".to_string(),
        payload: json!({ "text": "narrative" }),
        visibility: Visibility::Gm,
        provenance: Provenance::Simulated,
    };
    run_gated(
        &store,
        "sim.pass",
        5,
        &append_effect(&factless).expect("effect"),
    )
    .expect("fact-less write commits");

    // Authored row carrying contradicting asserted_facts: the gate
    // never fires on non-simulated provenance.
    let authored = ChronicleRecord {
        pass_id: "sim.pass".to_string(),
        step_seq: 6,
        day: DAY,
        scope: "turn".to_string(),
        rtype: "gm_note".to_string(),
        payload: json!({ "asserted_facts": [fact(BOB, "activity", None)] }),
        visibility: Visibility::Gm,
        provenance: Provenance::Authored,
    };
    run_gated(
        &store,
        "sim.pass",
        6,
        &append_effect(&authored).expect("effect"),
    )
    .expect("authored write commits");

    let rows = raw_rows(&store);
    assert!(rows.iter().any(|(row_id, ..)| row_id == "sim.pass#5"));
    let authored_row = rows
        .iter()
        .find(|(row_id, ..)| row_id == "sim.pass#6")
        .expect("authored row commits");
    assert_eq!(authored_row.2, "authored");
    assert!(
        rows.iter()
            .all(|(row_id, ..)| !row_id.ends_with("#anchoring")),
        "no conflict rows on the pass-through paths"
    );
}

/// Strict parsing: a present-but-malformed fact key is a named effect
/// failure (the protected.rs precedent), never a silent skip.
#[test]
fn malformed_facts_are_a_named_failure() {
    let tmp = TempStore::new("malformed");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, BOB);

    let effect = simulated_effect("sim.pass", 4, json!([{ "kind": "activity" }]));
    let err = run_gated(&store, "sim.pass", 4, &effect).expect_err("malformed fact refuses");
    let message = err.to_string();
    assert!(
        message.contains("entity"),
        "error names the offending cell: {message}"
    );
}
