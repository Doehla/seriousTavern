//! 0010-T12 S3 integration suite: the audit resolver
//! (`resolve_audit`) — the AC7 leg-3 drill (spec §7.6:1707-1708): a
//! simulated delta's chronicle row resolves to its (pass_id, step_seq)
//! origin + the journaled model observation + the citing evidence ids.
//! Pins the F6(a) contract: read-only drill, zero schema change,
//! library-only; stored cells (never the id string) are the authority
//! for the origin; missing journal/evidence legs resolve as None/empty
//! (the drill is mechanical — ANY row resolves, provenance reported
//! verbatim); unknown ids are a named not-found; evidence order is
//! deterministic ((belief_id, seq)). Fully deterministic: real store +
//! journal sidecar in a temp dir, fixed clock, no wall clock.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;
use serious_tavern::chronicle::{ChronicleRecord, Provenance, Visibility, append};
use serious_tavern::flow::{Journal, JournalRecord};
use serious_tavern::simulation::{AuditError, EvidenceRef, resolve_audit};
use serious_tavern::store::Store;

/// Temp store harness — hand-rolled (no tempfile dep; minimal-deps
/// rule), copied from tests/simulation_anchoring.rs with the
/// `st-aud-` prefix. Removed on drop.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-aud-{}-{}-{}.doltlite",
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

/// Temp journal-root harness: a unique directory per test (the sidecar
/// root is created on demand by `Journal::append`). Fixed clock (D5):
/// every stamp is `t0`, so nothing in the suite reads a wall clock.
struct TempJournal {
    path: PathBuf,
}

impl TempJournal {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-aud-journal-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
        TempJournal { path }
    }

    fn journal(&self) -> Journal {
        Journal::with_clock(&self.path, || "t0".to_string())
    }
}

impl Drop for TempJournal {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// --- seed helpers ---------------------------------------------------------------

/// Seed a simulated chronicle row (the delta's authorization record)
/// via `chronicle::append` (validated write; the shape the simulation
/// pipeline commits).
fn seed_delta_row(store: &Store, pass_id: &str, step_seq: usize, day: i64) {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: "turn".to_string(),
        rtype: "sim.summary".to_string(),
        payload: json!({ "text": "simulated delta" }),
        visibility: Visibility::Gm,
        provenance: Provenance::Simulated,
    };
    append(store, &record).expect("seed delta row");
}

/// Seed one `belief_evidence` row (raw INSERT; the table is created by
/// `Store::create` — beliefs ensure_tables). Insert-only D3 side.
fn seed_evidence(store: &Store, belief_id: &str, seq: i64, pass_id: &str, step_seq: usize) {
    store
        .query(
            "INSERT INTO belief_evidence (belief_id, seq, pass_id, step_seq, provenance) \
             VALUES (?, ?, ?, ?, 'simulated')",
            &[
                Value::Text(belief_id.to_string()),
                Value::Integer(seq),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq as i64),
            ],
        )
        .expect("seed evidence row");
}

/// The journal record the sim pass would have appended for the delta.
fn journal_record(pass_id: &str, step_seq: usize) -> JournalRecord {
    JournalRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        profile_id: "profile.main".to_string(),
        input_hash: "hash-input".to_string(),
        output: json!({ "summary": "simulated delta" }),
        model: "model.x".to_string(),
        timestamp: "t0".to_string(),
    }
}

// --- the drill --------------------------------------------------------------------

/// T-c (AC7 leg 3): the audit query resolves a simulated delta back to
/// its (pass_id, step_seq) + journaled observation + evidence ids —
/// all three legs in one trail.
#[test]
fn audit_resolves_delta_to_origin_observation_and_evidence() {
    let store_tmp = TempStore::new("resolve");
    let store = store_tmp.create();
    let journal_tmp = TempJournal::new("resolve");
    let journal = journal_tmp.journal();

    seed_delta_row(&store, "sim_pass", 3, 7);
    let record = journal_record("sim_pass", 3);
    journal.append(&record).expect("journal append");
    seed_evidence(&store, "belief.fact.b1", 1, "sim_pass", 3);

    let trail = resolve_audit(&store, &journal, "sim_pass#3").expect("drill resolves");

    // Legs 0/1: the row's stored origin, verbatim.
    assert_eq!(trail.row_id, "sim_pass#3");
    assert_eq!(trail.pass_id, "sim_pass");
    assert_eq!(trail.step_seq, 3);
    assert_eq!(trail.day, 7);
    assert_eq!(trail.rtype, "sim.summary");
    assert_eq!(trail.provenance, "simulated");
    // Leg 2: the journaled observation (keys match the row's exactly).
    assert_eq!(trail.observation, Some(record));
    // Leg 3: the evidence ids citing the origin.
    assert_eq!(
        trail.evidence,
        vec![EvidenceRef {
            belief_id: "belief.fact.b1".to_string(),
            seq: 1,
            provenance: "simulated".to_string(),
        }]
    );
}

/// The drill is mechanical: a row with no journaled call and no citing
/// evidence still resolves (legs 2/3 are None/empty, legs 0/1 intact),
/// and ANY provenance resolves — the simulated-only policy belongs to
/// the gate, not the drill.
#[test]
fn audit_tolerates_unjournaled_and_uncited_rows() {
    let store_tmp = TempStore::new("tolerant");
    let store = store_tmp.create();
    let journal_tmp = TempJournal::new("tolerant");
    let journal = journal_tmp.journal();

    seed_delta_row(&store, "sim_pass", 3, 7);
    let observed = ChronicleRecord {
        pass_id: "obs_pass".to_string(),
        step_seq: 1,
        day: 7,
        scope: "turn".to_string(),
        rtype: "gm_note".to_string(),
        payload: json!({ "text": "observed note" }),
        visibility: Visibility::Gm,
        provenance: Provenance::Observed,
    };
    append(&store, &observed).expect("seed observed row");

    let trail = resolve_audit(&store, &journal, "sim_pass#3").expect("drill resolves");
    assert_eq!(trail.observation, None, "no journaled call ⇒ None leg");
    assert!(trail.evidence.is_empty(), "no citing evidence ⇒ empty leg");
    assert_eq!((trail.pass_id.as_str(), trail.step_seq), ("sim_pass", 3));

    let observed_trail = resolve_audit(&store, &journal, "obs_pass#1").expect("any row resolves");
    assert_eq!(observed_trail.provenance, "observed");
}

/// Unknown ids are a named not-found (never a silent empty trail).
#[test]
fn unknown_row_is_a_named_not_found() {
    let store_tmp = TempStore::new("missing");
    let store = store_tmp.create();
    let journal_tmp = TempJournal::new("missing");
    let journal = journal_tmp.journal();

    let err = resolve_audit(&store, &journal, "ghost#9").expect_err("unknown row refuses");
    assert!(matches!(err, AuditError::NotFound { .. }));
    assert!(
        err.to_string().contains("ghost#9"),
        "error names the offending id: {err}"
    );
}

/// Evidence order is deterministic: rows inserted out of order come
/// back sorted by (belief_id, seq) — the drill never depends on
/// insertion order (AC12 determinism).
#[test]
fn evidence_order_is_deterministic() {
    let store_tmp = TempStore::new("order");
    let store = store_tmp.create();
    let journal_tmp = TempJournal::new("order");
    let journal = journal_tmp.journal();

    seed_delta_row(&store, "sim_pass", 3, 7);
    // Scrambled insertion order on purpose.
    seed_evidence(&store, "belief.fact.b2", 2, "sim_pass", 3);
    seed_evidence(&store, "belief.fact.b1", 2, "sim_pass", 3);
    seed_evidence(&store, "belief.fact.b1", 1, "sim_pass", 3);
    // A row for a DIFFERENT origin must never bleed into this trail.
    seed_evidence(&store, "belief.fact.b9", 1, "other_pass", 1);

    let trail = resolve_audit(&store, &journal, "sim_pass#3").expect("drill resolves");
    let ordered = trail
        .evidence
        .iter()
        .map(|e| (e.belief_id.clone(), e.seq))
        .collect::<Vec<_>>();
    assert_eq!(
        ordered,
        vec![
            ("belief.fact.b1".to_string(), 1),
            ("belief.fact.b1".to_string(), 2),
            ("belief.fact.b2".to_string(), 2),
        ]
    );
}
