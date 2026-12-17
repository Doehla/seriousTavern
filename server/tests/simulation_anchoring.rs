//! 0010-T12 S1 integration suite: the anchoring resolver
//! (`anchored_entities`) — the §7.6:1687-1689 anchored-set derivation
//! per the §8.1 "read existing data" ruling: PC-incident edges,
//! Active-arc co-participants, PC-held char/org belief subjects, and
//! the day's scene-tracker presence matched against character labels.
//! Pins: the PC itself is never anchored; tracker matching is
//! case-sensitive exact (best-effort); tracker presence is day-scoped
//! while the backbone is standing (union, not fallback — P1 honesty);
//! non-char/org belief subjects are skipped; corrupt subject cells
//! refuse loudly. Fully deterministic: raw fixture INSERTs (the
//! tests/simulation.rs:59 seed pattern), no transport, no wall clock.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;
use serious_tavern::ids::EntityId;
use serious_tavern::simulation::anchored_entities;
use serious_tavern::store::Store;

/// Temp store harness — hand-rolled (no tempfile dep; minimal-deps
/// rule), copied from tests/simulation.rs:26-52 with the `st-anch-`
/// prefix. Removed on drop.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-anch-{}-{}-{}.doltlite",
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

// --- seed helpers (raw INSERTs; gates bypassed on purpose) -------------------

fn seed_char(store: &Store, char_id: &str, label: &str) {
    store
        .query(
            "INSERT INTO characters (id, label, kind, provenance, body, stats) \
             VALUES (?, ?, 'npc', 'campaign', '{}', '{}')",
            &[
                Value::Text(char_id.to_string()),
                Value::Text(label.to_string()),
            ],
        )
        .expect("seed character row");
}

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

fn seed_arc(store: &Store, arc_id: &str, status: &str, participants: serde_json::Value) {
    store
        .query(
            "INSERT INTO arcs (arc_id, status, stakes, participants, linked_events, visibility) \
             VALUES (?, ?, '[]', ?, '[]', 'player')",
            &[
                Value::Text(arc_id.to_string()),
                Value::Text(status.to_string()),
                Value::Text(participants.to_string()),
            ],
        )
        .expect("seed arc row");
}

fn seed_belief(store: &Store, belief_id: &str, holder: &str, subject: serde_json::Value) {
    store
        .query(
            "INSERT INTO beliefs (belief_id, subject, holder, stance, scope_anchor, visibility) \
             VALUES (?, ?, ?, 'holds', NULL, 'player')",
            &[
                Value::Text(belief_id.to_string()),
                Value::Text(subject.to_string()),
                Value::Text(holder.to_string()),
            ],
        )
        .expect("seed belief row");
}

/// Seed a `scene_tracker` chronicle record for `day` carrying the given
/// tracker character names (the tracker.rs:232-243 payload shape).
fn seed_tracker(store: &Store, pass_id: &str, day: i64, names: &[&str]) {
    let characters: Vec<serde_json::Value> = names
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "outfit": "unspecified",
                "postureAndInteraction": "unspecified",
            })
        })
        .collect();
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(format!("{pass_id}#1")),
                Value::Text(pass_id.to_string()),
                Value::Integer(1),
                Value::Integer(day),
                Value::Text("turn".to_string()),
                Value::Text("scene_tracker".to_string()),
                Value::Text(json!({ "characters": characters }).to_string()),
                Value::Text("gm".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed scene_tracker record");
}

const PC: &str = "char.pc.hero";

// --- source 1: PC-incident edges ---------------------------------------------

#[test]
fn edge_source_anchors_the_opposite_endpoint() {
    let tmp = TempStore::new("edges");
    let store = tmp.create();
    seed_edge(&store, "rel.edge.one", PC, "char.npc.bob");
    seed_edge(&store, "rel.edge.two", "char.npc.carol", PC);
    // Not incident to the pc — anchors nothing.
    seed_edge(&store, "rel.edge.three", "char.npc.dave", "char.npc.eve");

    let got = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(
        got.contains(&id("char.npc.bob")),
        "from_id incident anchors"
    );
    assert!(
        got.contains(&id("char.npc.carol")),
        "to_id incident anchors"
    );
    assert!(
        !got.contains(&id("char.npc.dave")),
        "non-incident edges anchor nothing"
    );
    assert!(
        !got.contains(&id("char.npc.eve")),
        "non-incident edges anchor nothing"
    );
    assert!(!got.contains(&id(PC)), "the pc is never anchored");
}

// --- source 2: Active-arc co-participants ------------------------------------

#[test]
fn active_arc_co_participants_anchor_proposed_do_not() {
    let tmp = TempStore::new("arcs");
    let store = tmp.create();
    seed_arc(&store, "arc.main.a1", "active", json!([PC, "char.npc.bob"]));
    seed_arc(
        &store,
        "arc.main.a2",
        "proposed",
        json!([PC, "char.npc.carol"]),
    );
    seed_arc(
        &store,
        "arc.main.a3",
        "resolved",
        json!([PC, "char.npc.dave"]),
    );
    // Active arc WITHOUT the pc — its participants anchor nothing.
    seed_arc(
        &store,
        "arc.main.a4",
        "active",
        json!(["char.npc.eve", "char.npc.frank"]),
    );

    let got = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(
        got.contains(&id("char.npc.bob")),
        "active-arc co-participant anchors"
    );
    assert!(
        !got.contains(&id("char.npc.carol")),
        "proposed arc is not live"
    );
    assert!(!got.contains(&id("char.npc.dave")), "resolved arc is past");
    assert!(
        !got.contains(&id("char.npc.eve")),
        "arc without the pc anchors nothing"
    );
    assert!(
        !got.contains(&id("char.npc.frank")),
        "arc without the pc anchors nothing"
    );
}

// --- source 3: PC-held belief subjects ---------------------------------------

#[test]
fn belief_subjects_char_org_anchor_other_kinds_skip() {
    let tmp = TempStore::new("beliefs");
    let store = tmp.create();
    seed_belief(
        &store,
        "belief.fact.b1",
        PC,
        json!({ "kind": "char", "id": "char.npc.bob" }),
    );
    seed_belief(
        &store,
        "belief.fact.b2",
        PC,
        json!({ "kind": "org", "id": "org.facade.guild" }),
    );
    // Non-char/org subject kinds carry no LOD-candidate id — skipped.
    seed_belief(
        &store,
        "belief.fact.b3",
        PC,
        json!({ "kind": "edge", "id": "rel.edge.nine" }),
    );
    seed_belief(
        &store,
        "belief.fact.b4",
        PC,
        json!({ "kind": "chronicle", "pass_id": "pass.x", "step_seq": 1 }),
    );
    // Holder gate: a belief held by someone else anchors nothing.
    seed_belief(
        &store,
        "belief.fact.b5",
        "char.npc.carol",
        json!({ "kind": "char", "id": "char.npc.dave" }),
    );

    let got = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(got.contains(&id("char.npc.bob")), "char subject anchors");
    assert!(got.contains(&id("org.facade.guild")), "org subject anchors");
    assert!(
        !got.contains(&id("char.npc.dave")),
        "other holders anchor nothing"
    );
    assert_eq!(got.len(), 2, "edge/chronicle subjects skip; no strays");
}

// --- source 4: scene-tracker presence (exact name→label matching) ------------

#[test]
fn tracker_presence_matches_labels_case_sensitively() {
    let tmp = TempStore::new("tracker");
    let store = tmp.create();
    seed_char(&store, "char.npc.alice", "Alice");
    seed_char(&store, "char.npc.bob", "Bob");
    // "Alice" matches the label exactly; "bob" (case mismatch) and
    // "Nobody" (unmatched free-form name) anchor nothing.
    seed_tracker(&store, "pass_t12", 3, &["Alice", "bob", "Nobody"]);

    let got = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(
        got.contains(&id("char.npc.alice")),
        "exact label match anchors"
    );
    assert!(
        !got.contains(&id("char.npc.bob")),
        "case-sensitive exact match only"
    );
    assert_eq!(got.len(), 1, "unmatched names anchor nothing");
}

// --- day isolation + union semantics (P1: no fallback branching) -------------

#[test]
fn tracker_is_day_scoped_and_backbone_is_standing() {
    let tmp = TempStore::new("day-scope");
    let store = tmp.create();
    seed_char(&store, "char.npc.alice", "Alice");
    seed_edge(&store, "rel.edge.one", PC, "char.npc.carol");
    seed_tracker(&store, "pass_t12", 3, &["Alice"]);

    // Day 3: tracker presence UNION the standing backbone.
    let day3 = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(
        day3.contains(&id("char.npc.alice")),
        "tracker source for day 3"
    );
    assert!(day3.contains(&id("char.npc.carol")), "backbone is standing");

    // Day 4: NO tracker record — the backbone still applies (union,
    // not fallback), and day 3's presence does not leak across days.
    let day4 = anchored_entities(&store, &id(PC), 4).expect("resolver");
    assert!(
        day4.contains(&id("char.npc.carol")),
        "backbone applies on tracker-less days"
    );
    assert!(
        !day4.contains(&id("char.npc.alice")),
        "presence is day-scoped"
    );
}

// --- PC exclusion + corrupt-cell refusal --------------------------------------

#[test]
fn pc_label_match_never_anchors_the_pc() {
    let tmp = TempStore::new("pc-excl");
    let store = tmp.create();
    seed_char(&store, PC, "PC Guy");
    seed_tracker(&store, "pass_t12", 3, &["PC Guy"]);

    let got = anchored_entities(&store, &id(PC), 3).expect("resolver");
    assert!(!got.contains(&id(PC)), "the pc is never an LOD candidate");
    assert!(got.is_empty(), "a lone PC match anchors nothing");
}

#[test]
fn corrupt_belief_subject_refuses_loudly() {
    let tmp = TempStore::new("corrupt");
    let store = tmp.create();
    // A fixture-style non-JSON subject cell (the write path stores
    // strict JSON — beliefs/dal.rs `subject.to_json()`): the resolver
    // refuses loudly, naming the cell (protected.rs precedent).
    store
        .query(
            "INSERT INTO beliefs (belief_id, subject, holder, stance, scope_anchor, visibility) \
             VALUES ('belief.fact.bad', 'pred.check.fixture', ?, 'holds', NULL, 'player')",
            &[Value::Text(PC.to_string())],
        )
        .expect("seed corrupt belief");
    let err = anchored_entities(&store, &id(PC), 3).expect_err("corrupt subject refuses");
    let msg = err.to_string();
    assert!(
        msg.contains("belief subject"),
        "names the offending cell: {msg}"
    );
}
