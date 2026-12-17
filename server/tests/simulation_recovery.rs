//! T13 Coder C: convergence + recovery + seam tests (T-f/T-g/T-h).
//!
//! Direct-drive convention: the tick pass runs through the RAW flow
//! runner (`flow::run` / `flow::recover` / `flow::recover_journal`)
//! with the driver's executor chain inlined verbatim (tick.rs:1151-
//! 1155), skipping driver-level work (calendar advance, tier-1
//! promotion, routed apply, sidecar). Convergence claims therefore
//! cover tick_pass-owned state (chronicle rows + checkpoint refs);
//! the Fingerprint summaries/calendar components are trivially equal
//! (empty/0 on both stores — documented deviation).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::calendar::{get_current_day, init_play_state};
use serious_tavern::chronicle::{self, ChronicleRecord, Provenance, RecordFilter, Visibility};
use serious_tavern::flow::{
    Effect, EffectExecutor, FlowError, Journal, Outcome, recover, recover_journal, run,
};
use serious_tavern::ids::EntityId;
use serious_tavern::memory::{SummaryRecord, list_summaries};
use serious_tavern::pipeline::PipelineCommitExecutor;
use serious_tavern::simulation::{
    DigestItem, LodManifest, LodPlan, T9SeamInputs, T13SeamInputs, TickContext, ValidationGate,
    ValidationGateExecutor, anchored_entities, bookkeeping_t8_preloads,
    bookkeeping_window_preloads, digest_items_for_audience, tick_pass, tick_pass_id,
};
use serious_tavern::store::Store;
use serious_tavern::store::executor::DoltStoreExecutor;
use serious_tavern::store::refs::RefKind;

// --- fixtures ----------------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// simulation_tick.rs:49 convention with the `st-simrec-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-simrec-{}-{}-{}.doltlite",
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
        Store::create(&self.path).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Test-scoped temp journal root (wiring.rs TempRoot pattern): unique
/// per test, removed on drop.
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-simrec-journal-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
        let _ = fs::remove_dir_all(&dir); // stale from a failed run
        fs::create_dir_all(&dir).expect("create temp journal dir");
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The PC fixture identity (§1.2 grammar: `<domain>.<kind>.<slug>`).
fn pc() -> EntityId {
    EntityId::parse("pc.hero.hero").expect("pc fixture parses")
}

/// The journal fixture (simulation_tick.rs:157-158): deterministic
/// clock — no wall clock anywhere in these tests.
fn journal_at(root: &Path) -> Journal {
    Journal::with_clock(root, || "t0".to_string())
}

// --- smoke (fixture sanity) ---------------------------------------------------

#[test]
fn fixtures_smoke() {
    let tmp = TempStore::new("smoke");
    let store = tmp.create();
    init_play_state(&store, 0).expect("init play state");
    let pc = pc();
    assert_eq!(pc.as_str(), "pc.hero.hero");
    let jroot = TempRoot::new("smoke");
    let _journal = journal_at(jroot.path());
    // The calendar reads cleanly on a fresh store (Fingerprint input).
    let _ = get_current_day(&store).expect("current day");
}

// --- direct-drive helpers -----------------------------------------------------

/// Build the TickContext for one simulated day, faithful to the
/// driver's pre-pass (tick.rs:1040-1055): the SHARED T7/T8 preload
/// helpers over the same single-day window `[day_after, day_after]`,
/// empty-world inputs for everything else, a non-empty
/// `simulated_output` (simulate_stage fails on empty), and a
/// hand-built EMPTY LOD plan (all fields pub; identical across the
/// stores under comparison — avoids plan_lod/template dependencies).
fn tick_context<'a>(
    store: &'a Store,
    pass_id: &str,
    day_before: i64,
    day_after: i64,
    pc: &EntityId,
    conflict_refs: Vec<String>,
) -> TickContext<'a> {
    let t7 = bookkeeping_window_preloads(store, "day_tick", (day_after, day_after), pass_id)
        .expect("T7 preloads");
    let t8 =
        bookkeeping_t8_preloads(store, "day_tick", (day_after, day_after)).expect("T8 preloads");
    TickContext {
        pass_id: pass_id.to_string(),
        day_before,
        day_after,
        store,
        pc: pc.clone(),
        day_events: Vec::new(),
        future_events: Vec::new(),
        simulated_output: "the simulated narrative".to_string(),
        lod_plan: LodPlan {
            manifest: LodManifest {
                items: Vec::new(),
                total_consumed: 0,
                budget_tokens: 0,
                demotion_count: 0,
            },
        },
        bookkeeping_threads: Vec::new(),
        window_increments: Vec::new(),
        chronicle_keys: BTreeSet::new(),
        player_agreed_events: BTreeSet::new(),
        t7,
        t8,
        t9: T9SeamInputs {
            events: Vec::new(),
            owned_items: Vec::new(),
            catalog: Vec::new(),
            protected: BTreeSet::new(),
            pc_attended: BTreeSet::new(),
            routed: Vec::new(),
        },
        t13: T13SeamInputs {
            pc_beliefs: Vec::new(),
            conflict_refs,
        },
    }
}

/// Fail-counter executor wrapper (the flow/tests.rs:61-85
/// RecordingExecutor pattern): counts `execute()` calls; at call
/// `fail_at_call` it returns `FlowError::Effect` WITHOUT delegating.
/// `restore()` delegates to the inner executor — the trait's default
/// is a no-op, and a wrapper that swallowed the T3 hook would break
/// recovery semantics.
struct FailCounter<E> {
    inner: E,
    fail_at_call: usize,
    calls: usize,
}

impl<E: EffectExecutor> EffectExecutor for FailCounter<E> {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        self.calls += 1;
        if self.calls == self.fail_at_call {
            return Err(FlowError::Effect {
                pass_id: pass_id.to_string(),
                step_seq,
                message: "injected executor failure (T13 C)".to_string(),
            });
        }
        self.inner.execute(pass_id, step_seq, effect)
    }

    fn restore(&mut self, pass_id: &str) -> Result<(), FlowError> {
        self.inner.restore(pass_id)
    }
}

/// The checkpoint barrier the driver runs after a successful pass
/// (tick.rs:1218-1220 verbatim): anchors `save.checkpoint.sim-tick-d<day>`
/// and commits the pass's staged writes.
fn barrier(store: &Store, pass_id: &str) {
    store
        .checkpoint(pass_id, &format!("day tick {pass_id}"))
        .expect("checkpoint barrier");
}

/// One CLEAN day on `store`: direct drive through the raw runner with
/// the driver's executor chain (tick.rs:1151-1155 verbatim — gate
/// preload, DoltStoreExecutor, PipelineCommitExecutor,
/// ValidationGateExecutor), Success asserted, checkpoint barrier
/// applied. Driver-level work (calendar advance, tier-1 promotion,
/// routed apply, sidecar) is intentionally SKIPPED — see module doc.
fn drive_clean_day(store: &Store, pc: &EntityId, day: i64) {
    let pass_id = tick_pass_id(day).expect("tick pass id");
    let outcome = {
        let pass = tick_pass();
        let ctx = tick_context(store, &pass_id, day - 1, day, pc, Vec::new());
        let anchored = anchored_entities(store, pc, day).expect("anchored entities");
        let gate = ValidationGate::preload(store, anchored, day).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(store);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let mut executor = ValidationGateExecutor::new(commit, gate);
        run(&pass, &pass_id, ctx, &mut executor)
    };
    assert!(
        matches!(outcome, Outcome::Success { .. }),
        "day {day} clean drive must succeed"
    );
    barrier(store, &pass_id);
}

/// Raw committed-row count for one pass (the P5 literal probe): a raw
/// engine connection sees COMMITTED state only — the
/// simulation_batch.rs:215-222 raw-connection pattern.
fn raw_pass_count(path: &Path, pass_id: &str) -> i64 {
    use doltlite::{Connection, Value as DoltValue};
    let conn = Connection::open(path).expect("raw open");
    conn.query_row(
        "SELECT COUNT(*) FROM chronicle WHERE pass_id = ?",
        &[DoltValue::Text(pass_id.to_string())],
    )
    .expect("count")
    .and_then(|row| row.get(0).and_then(|v| v.as_i64()))
    .expect("integer count")
}

/// Every committed chronicle row (the Fingerprint rows component).
fn all_rows(store: &Store) -> Vec<ChronicleRecord> {
    chronicle::query(
        store,
        &RecordFilter {
            day: None,
            day_range: None,
            scope: None,
            rtype: None,
            visibility: None,
        },
        None,
    )
    .expect("query")
}

/// The committed-ref names of a store, as a set (the registry probe).
fn ref_names(store: &Store) -> BTreeSet<String> {
    store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs")
        .iter()
        .map(|r| r.name.as_str().to_string())
        .collect()
}

/// The committed-state fingerprint for cross-store convergence
/// comparison (simulation_batch.rs:343-358 duplicate): refs, chronicle
/// rows, tier-1 summaries, calendar. Commit hashes are excluded by
/// construction — they differ across two DB files (the
/// simulation_tick.rs test-4 precedent).
#[derive(PartialEq, Debug)]
struct Fingerprint {
    refs: BTreeSet<String>,
    rows: Vec<ChronicleRecord>,
    summaries: Vec<SummaryRecord>,
    calendar: Option<i64>,
}

fn fingerprint(store: &Store) -> Fingerprint {
    Fingerprint {
        refs: ref_names(store),
        rows: all_rows(store),
        summaries: list_summaries(store, Some(1), None).expect("list summaries"),
        calendar: get_current_day(store).expect("current day"),
    }
}

// --- T-f: AC10 convergence twin ------------------------------------------------

/// T-f (AC10): a failed day-2 pass, recovered through `flow::recover`,
/// converges byte-exactly on the clean two-day twin — TWO separate
/// stores (O3: no branch fork mid-comparison), Fingerprint comparison
/// excluding commit hashes.
///
/// Shape adjudication (P5 × non-vacuity): within a single pass, P5
/// ("failed pass leaves zero committed rows pre-recovery") forces the
/// failure at effect call #1 — the collect stage's first effect is the
/// day_start chronicle upsert, which AUTOCOMMITS (the empty world
/// never opens a pass transaction), so any later failure would commit
/// ≥1 row. Non-vacuity comes from cross-pass committed state: day 1
/// runs clean first (its 4 rows commit), so recovery must converge ON
/// TOP of existing state without destroying it.
#[test]
fn t_f_failed_day2_recovers_to_clean_twin() {
    // Store A: the clean twin — both days clean.
    let tmp_a = TempStore::new("tf-twin-a");
    let store_a = tmp_a.create();
    init_play_state(&store_a, 0).expect("init play state");
    let pc = pc();
    drive_clean_day(&store_a, &pc, 1);
    drive_clean_day(&store_a, &pc, 2);

    // Store B: day 1 clean, day 2 fails at its FIRST effect call.
    let tmp_b = TempStore::new("tf-twin-b");
    let store_b = tmp_b.create();
    init_play_state(&store_b, 0).expect("init play state");
    drive_clean_day(&store_b, &pc, 1);

    let pass_id1 = tick_pass_id(1).expect("tick pass id");
    let pass_id2 = tick_pass_id(2).expect("tick pass id");
    // The failing drive — scoped so the failing chain is DROPPED before
    // recovery builds its own fresh chain (single-writer store).
    let failed = {
        let pass = tick_pass();
        let ctx = tick_context(&store_b, &pass_id2, 1, 2, &pc, Vec::new());
        let anchored = anchored_entities(&store_b, &pc, 2).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 2).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let inner = ValidationGateExecutor::new(commit, gate);
        let mut failer = FailCounter {
            inner,
            fail_at_call: 1,
            calls: 0,
        };
        run(&pass, &pass_id2, ctx, &mut failer)
    };

    // The failure landed where the adjudication pins it: collect stage
    // (step 2), the pass's first effect call, injected FlowError::Effect.
    let Outcome::Failed(failure) = &failed else {
        panic!("the day-2 drive must FAIL at effect call #1");
    };
    assert_eq!(failure.step, "collect");
    assert_eq!(failure.step_seq, 2);
    assert!(
        matches!(failure.error, FlowError::Effect { .. }),
        "got {:?}",
        failure.error
    );

    // P5 literal: the failed pass leaves ZERO committed rows
    // pre-recovery (raw committed-state probe).
    assert_eq!(
        raw_pass_count(tmp_b.path(), &pass_id2),
        0,
        "P5: the failed pass must leave zero committed rows pre-recovery"
    );
    // Non-vacuity: day-1's committed rows SURVIVE — recovery converges
    // on top of existing state, not from empty.
    assert_eq!(
        raw_pass_count(tmp_b.path(), &pass_id1),
        4,
        "day-1 rows must survive pre-recovery (non-vacuous)"
    );

    // Recovery through the `recover` arm with a FRESH healthy chain
    // (no wrapper): restore() no-ops (the failed pass never anchored
    // its checkpoint ref — RefError::Unknown ⇒ Ok), then the runner
    // re-executes from the checkpointed collect-stage context.
    let recovered = {
        let anchored = anchored_entities(&store_b, &pc, 2).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 2).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let mut executor = ValidationGateExecutor::new(commit, gate);
        recover(&tick_pass(), failed, &mut executor)
    };
    assert!(
        matches!(recovered, Outcome::Success { .. }),
        "recovery must succeed"
    );
    barrier(&store_b, &pass_id2);

    // Convergence: store B (day1 clean + day2 failed→recovered) is
    // byte-identical to store A (day1 + day2 clean) — refs, rows,
    // summaries, calendar; commit hashes excluded by construction.
    assert_eq!(
        fingerprint(&store_b),
        fingerprint(&store_a),
        "T-f convergence: recovered store must equal the clean twin"
    );
}

// --- T-g: both recovery entry arms converge (F7) --------------------------------

/// T-g arm 1 (F7): the `flow::recover` entry arm converges — its own
/// twin, its own stores (failure isolation from T-f). Distinct shape:
/// TWO clean days then day 3 fails at its first effect call (P5 still
/// forces call #1 — see the T-f adjudication note), so recovery must
/// converge across a three-day accumulation. Also pins the checkpoint
/// round-trip: the Failed outcome's checkpoint carries the pass's own
/// id, the failed step index, and the pre-drive context — the exact
/// state `recover()` re-enters from.
#[test]
fn t_g_recover_arm_converges() {
    let tmp_a = TempStore::new("tg-recover-a");
    let store_a = tmp_a.create();
    init_play_state(&store_a, 0).expect("init play state");
    let pc = pc();
    drive_clean_day(&store_a, &pc, 1);
    drive_clean_day(&store_a, &pc, 2);
    drive_clean_day(&store_a, &pc, 3);

    let tmp_b = TempStore::new("tg-recover-b");
    let store_b = tmp_b.create();
    init_play_state(&store_b, 0).expect("init play state");
    drive_clean_day(&store_b, &pc, 1);
    drive_clean_day(&store_b, &pc, 2);

    let pass_id3 = tick_pass_id(3).expect("tick pass id");
    let failed = {
        let pass = tick_pass();
        let ctx = tick_context(&store_b, &pass_id3, 2, 3, &pc, Vec::new());
        let anchored = anchored_entities(&store_b, &pc, 3).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 3).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let inner = ValidationGateExecutor::new(commit, gate);
        let mut failer = FailCounter {
            inner,
            fail_at_call: 1,
            calls: 0,
        };
        run(&pass, &pass_id3, ctx, &mut failer)
    };

    // Checkpoint round-trip: the arm's re-entry state (pass id, failed
    // step index, pre-drive context).
    let Outcome::Failed(failure) = &failed else {
        panic!("the day-3 drive must FAIL at effect call #1");
    };
    assert_eq!(failure.step, "collect");
    assert_eq!(failure.checkpoint.pass_id, pass_id3);
    assert_eq!(failure.checkpoint.at_step, 2);
    assert_eq!(failure.checkpoint.context.pass_id, pass_id3);
    assert_eq!(failure.checkpoint.context.day_before, 2);
    assert_eq!(failure.checkpoint.context.day_after, 3);

    // P5 literal + non-vacuity: zero day-3 rows pre-recovery; both
    // prior days' 4 rows each survive (8 committed rows to converge
    // on top of).
    assert_eq!(
        raw_pass_count(tmp_b.path(), &pass_id3),
        0,
        "P5: the failed pass must leave zero committed rows pre-recovery"
    );
    assert_eq!(
        raw_pass_count(tmp_b.path(), &tick_pass_id(1).expect("tick pass id")),
        4,
        "day-1 rows must survive pre-recovery (non-vacuous)"
    );
    assert_eq!(
        raw_pass_count(tmp_b.path(), &tick_pass_id(2).expect("tick pass id")),
        4,
        "day-2 rows must survive pre-recovery (non-vacuous)"
    );

    // Recovery through the `recover` arm: fresh healthy chain, the
    // failed outcome consumed by value.
    let recovered = {
        let anchored = anchored_entities(&store_b, &pc, 3).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 3).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let mut executor = ValidationGateExecutor::new(commit, gate);
        recover(&tick_pass(), failed, &mut executor)
    };
    assert!(
        matches!(recovered, Outcome::Success { .. }),
        "recovery must succeed"
    );
    barrier(&store_b, &pass_id3);

    assert_eq!(
        fingerprint(&store_b),
        fingerprint(&store_a),
        "T-g recover arm: recovered store must equal the clean twin"
    );
}

/// The expected journal sidecar path for a pass (the
/// simulation_tick.rs:186 convention).
fn sidecar(root: &Path, pass_id: &str) -> PathBuf {
    root.join(format!("{pass_id}.jsonl"))
}

/// T-g arm 2 (F7): the `flow::recover_journal` entry arm converges —
/// its own twin, its own stores (failure isolation). The tick pass
/// has ZERO ModelCall effects, so the journal consult NEVER fires and
/// nothing is journaled: recovery re-enters the executed path with the
/// journal attached and converges exactly like the plain arm. Pinned
/// here: the sidecar file is NOT created (zero journal I/O on this
/// pass shape) — the F7 "both arms converge" claim, with the
/// journal-side inertness proven rather than assumed.
#[test]
fn t_g_recover_journal_arm_converges() {
    let jroot = TempRoot::new("tg-journal");
    let journal = journal_at(jroot.path());

    let tmp_a = TempStore::new("tg-journal-a");
    let store_a = tmp_a.create();
    init_play_state(&store_a, 0).expect("init play state");
    let pc = pc();
    drive_clean_day(&store_a, &pc, 1);
    drive_clean_day(&store_a, &pc, 2);
    drive_clean_day(&store_a, &pc, 3);

    let tmp_b = TempStore::new("tg-journal-b");
    let store_b = tmp_b.create();
    init_play_state(&store_b, 0).expect("init play state");
    drive_clean_day(&store_b, &pc, 1);
    drive_clean_day(&store_b, &pc, 2);

    let pass_id3 = tick_pass_id(3).expect("tick pass id");
    let failed = {
        let pass = tick_pass();
        let ctx = tick_context(&store_b, &pass_id3, 2, 3, &pc, Vec::new());
        let anchored = anchored_entities(&store_b, &pc, 3).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 3).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let inner = ValidationGateExecutor::new(commit, gate);
        let mut failer = FailCounter {
            inner,
            fail_at_call: 1,
            calls: 0,
        };
        run(&pass, &pass_id3, ctx, &mut failer)
    };

    let Outcome::Failed(failure) = &failed else {
        panic!("the day-3 drive must FAIL at effect call #1");
    };
    assert_eq!(failure.step, "collect");
    assert_eq!(failure.checkpoint.at_step, 2);
    // P5 literal + non-vacuity (same pins as arm 1).
    assert_eq!(
        raw_pass_count(tmp_b.path(), &pass_id3),
        0,
        "P5: the failed pass must leave zero committed rows pre-recovery"
    );
    assert_eq!(
        raw_pass_count(tmp_b.path(), &tick_pass_id(1).expect("tick pass id")),
        4,
        "day-1 rows must survive pre-recovery (non-vacuous)"
    );
    assert_eq!(
        raw_pass_count(tmp_b.path(), &tick_pass_id(2).expect("tick pass id")),
        4,
        "day-2 rows must survive pre-recovery (non-vacuous)"
    );

    // Recovery through the `recover_journal` arm: fresh healthy chain
    // + the journal attached. The Ok arm carries the Outcome.
    let recovered = {
        let anchored = anchored_entities(&store_b, &pc, 3).expect("anchored entities");
        let gate = ValidationGate::preload(&store_b, anchored, 3).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store_b);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let mut executor = ValidationGateExecutor::new(commit, gate);
        recover_journal(&tick_pass(), failed, &mut executor, &journal).expect("journal recovery")
    };
    assert!(
        matches!(recovered, Outcome::Success { .. }),
        "journal recovery must succeed"
    );
    // Zero journal I/O on this pass shape: no ModelCall effects ⇒ no
    // sidecar line ⇒ the sidecar file is never created.
    assert!(
        !sidecar(jroot.path(), &pass_id3).exists(),
        "the tick pass must not journal anything (zero ModelCall effects)"
    );
    barrier(&store_b, &pass_id3);

    assert_eq!(
        fingerprint(&store_b),
        fingerprint(&store_a),
        "T-g recover_journal arm: recovered store must equal the clean twin"
    );
}

// --- T-h: T12 conflict consumption through the T13 seam -----------------------

/// T-h: T12 conflict rows are consumed through the T13 seam — with
/// `ctx.t13.conflict_refs` populated (production passes EMPTY: the
/// tick path cannot mint conflict rows), the GM-side sim.report row
/// cites the `#anchoring`-suffixed trace refs, and the reader-side
/// audience filter excludes them from the player view.
///
/// Direct-drive shape (module doc): clean single-day drive with the
/// refs injected into the pass context; the sim.report row
/// (`{pass_id}#6`) is the observation point.
#[test]
fn t_h_conflict_refs_flow_through_t13_seam() {
    let tmp = TempStore::new("th-seam");
    let store = tmp.create();
    init_play_state(&store, 0).expect("init play state");
    let pc = pc();
    let pass_id = tick_pass_id(1).expect("tick pass id");
    // T12 conflict-row id grammar: `{pass_id}#{step_seq}#anchoring`
    // (validation.rs:336). Injected through the seam.
    let conflict_ref = format!("{pass_id}#3#anchoring");

    let outcome = {
        let pass = tick_pass();
        let ctx = tick_context(&store, &pass_id, 0, 1, &pc, vec![conflict_ref.clone()]);
        let anchored = anchored_entities(&store, &pc, 1).expect("anchored entities");
        let gate = ValidationGate::preload(&store, anchored, 1).expect("gate preload");
        let mut dolt = DoltStoreExecutor::new(&store);
        let commit = PipelineCommitExecutor::new(&mut dolt);
        let mut executor = ValidationGateExecutor::new(commit, gate);
        run(&pass, &pass_id, ctx, &mut executor)
    };
    assert!(
        matches!(outcome, Outcome::Success { .. }),
        "the seam drive must succeed"
    );
    barrier(&store, &pass_id);

    // The GM-side sim.report row cites the conflict ref.
    let report = all_rows(&store)
        .into_iter()
        .find(|r| r.pass_id == pass_id && r.step_seq == 6 && r.rtype == "sim.report")
        .expect("sim.report row");
    assert_eq!(report.visibility, Visibility::Gm);
    assert_eq!(report.provenance, Provenance::Simulated);

    // Literal pin: the digest carries exactly the injected item.
    let items: Vec<DigestItem> = serde_json::from_value(
        report
            .payload
            .get("digest_items")
            .expect("digest_items key")
            .clone(),
    )
    .expect("digest_items deserialize");
    assert_eq!(
        items,
        vec![DigestItem {
            trace_ref: conflict_ref.clone(),
            visibility: Visibility::Gm,
            provenance: Provenance::Authored,
            kind: "anchoring_conflict".to_string(),
        }],
        "the report must cite the injected T12 conflict ref"
    );

    // The deterministic awareness string (F9-lite).
    assert_eq!(
        report.payload.get("awareness").and_then(|v| v.as_str()),
        Some("awareness digest: 1 item(s), audience gm (0 belief, 1 anchoring-conflict)"),
        "the awareness string must pin the conflict count"
    );

    // Reader-side filter (P3/T-d): the unfiltered (GM) view keeps the
    // item; the player view excludes GM-tagged items.
    assert_eq!(
        digest_items_for_audience(&items, None).len(),
        1,
        "the GM view keeps the conflict item"
    );
    assert!(
        digest_items_for_audience(&items, Some(Visibility::Player)).is_empty(),
        "the player view excludes GM-tagged conflict items"
    );
}
