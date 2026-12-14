//! Unit tests for the §9 flow runner (split from the former flat file).

use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, PartialEq, Clone)]
struct Ctx {
    log: Vec<String>,
}

fn pass(stages: Vec<Stage<Ctx>>) -> Pass<Ctx> {
    Pass {
        name: "test",
        stages,
    }
}

fn store(tag: &str) -> Effect {
    Effect::StoreWrite(serde_json::json!({ "table": "t", "tag": tag }))
}

fn asset(tag: &str) -> Effect {
    Effect::EmitAsset(serde_json::json!({ "asset": tag }))
}

#[derive(Debug, PartialEq)]
struct Entry {
    pass_id: String,
    step_seq: usize,
    effect: Effect,
}

/// Captures (pass_id, step_seq, effect) triples; fails designated effects
/// on demand: `fail_at_step` rejects every effect at that step, and
/// `fail_next` is a counter rejecting the next N calls (failed calls are
/// not logged — the convergence test relies on that).
#[derive(Default)]
struct RecordingExecutor {
    log: Vec<Entry>,
    fail_at_step: Option<usize>,
    fail_next: usize,
}

impl RecordingExecutor {
    fn failing_at_step(step: usize) -> Self {
        Self {
            fail_at_step: Some(step),
            ..Self::default()
        }
    }

    fn failing_next(n: usize) -> Self {
        Self {
            fail_next: n,
            ..Self::default()
        }
    }
}

impl EffectExecutor for RecordingExecutor {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        if self.fail_at_step == Some(step_seq) || self.fail_next > 0 {
            if self.fail_next > 0 {
                self.fail_next -= 1;
            }
            return Err(FlowError::Effect {
                pass_id: pass_id.to_string(),
                step_seq,
                message: "executor rejected effect".to_string(),
            });
        }
        self.log.push(Entry {
            pass_id: pass_id.to_string(),
            step_seq,
            effect: effect.clone(),
        });
        Ok(())
    }
}

// Stage bodies must be plain fn pointers (§1), so test stages are named
// fns, not closures.

fn append_zero(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    let mut next = ctx.clone();
    next.log.push("zero".to_string());
    Ok((next, vec![]))
}

fn append_one(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    let mut next = ctx.clone();
    next.log.push("one".to_string());
    Ok((next, vec![]))
}

fn append_two(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    let mut next = ctx.clone();
    next.log.push("two".to_string());
    Ok((next, vec![]))
}

fn emit_w1a1(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    Ok((ctx.clone(), vec![store("w1"), asset("a1")]))
}

fn emit_w2(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    Ok((ctx.clone(), vec![store("w2")]))
}

// 1. Stage ordering: log order = stage order; final context as expected.
#[test]
fn stage_ordering() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: append_zero,
        },
        Stage {
            name: "s1",
            run: append_one,
        },
        Stage {
            name: "s2",
            run: append_two,
        },
    ]);
    let mut executor = RecordingExecutor::default();
    let outcome = run(&p, "pass-1", Ctx { log: vec![] }, &mut executor);
    assert_eq!(
        outcome,
        Outcome::Success {
            pass_id: "pass-1".to_string(),
            context: Ctx {
                log: vec!["zero".into(), "one".into(), "two".into()]
            },
            model_calls: vec![],
        }
    );
    assert_eq!(outcome.lifecycle(), Lifecycle::Done);
    assert!(executor.log.is_empty());
}

// 2. Effect execution order: exact sequence + deterministic ids.
#[test]
fn effect_execution_order() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: emit_w1a1,
        },
        Stage {
            name: "s1",
            run: emit_w2,
        },
    ]);
    let mut executor = RecordingExecutor::default();
    run(&p, "pass-2", Ctx { log: vec![] }, &mut executor);
    assert_eq!(
        executor.log,
        vec![
            Entry {
                pass_id: "pass-2".into(),
                step_seq: 0,
                effect: store("w1")
            },
            Entry {
                pass_id: "pass-2".into(),
                step_seq: 0,
                effect: asset("a1")
            },
            Entry {
                pass_id: "pass-2".into(),
                step_seq: 1,
                effect: store("w2")
            },
        ]
    );
}
fn emit_model(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    Ok((
        ctx.clone(),
        vec![
            Effect::ModelCall(ModelCallEffect {
                profile_id: "profile".to_string(),
                input_hash: "hash".to_string(),
                model: "model".to_string(),
            }),
            store("w0"),
        ],
    ))
}

fn fail_s2(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    let _ = ctx;
    Err(FlowError::StageFailed {
        step: "s2",
        message: "boom".to_string(),
    })
}

fn no_effects(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    Ok((ctx.clone(), vec![]))
}

// 3. Model effects are values: never executed; collected into the outcome.
#[test]
fn model_effects_are_values() {
    let p = pass(vec![Stage {
        name: "s0",
        run: emit_model,
    }]);
    let mut executor = RecordingExecutor::default();
    let outcome = run(&p, "pass-3", Ctx { log: vec![] }, &mut executor);
    // executor saw only the StoreWrite — no execute() for the ModelCall
    assert_eq!(
        executor.log,
        vec![Entry {
            pass_id: "pass-3".into(),
            step_seq: 0,
            effect: store("w0"),
        }]
    );
    let expected_call = ModelCallEffect {
        profile_id: "profile".to_string(),
        input_hash: "hash".to_string(),
        model: "model".to_string(),
    };
    match outcome {
        Outcome::Success { model_calls, .. } => {
            assert_eq!(model_calls, vec![(0, expected_call)]);
        }
        other => panic!("expected Success, got {other:?}"),
    }
}

// 4. Failure at named step: stage Err ⇒ Failed naming step/step_seq, with
//    the checkpoint holding the context the failed step received.
#[test]
fn failure_at_named_step() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: append_zero,
        },
        Stage {
            name: "s1",
            run: append_one,
        },
        Stage {
            name: "s2",
            run: fail_s2,
        },
    ]);
    let mut executor = RecordingExecutor::default();
    let outcome = run(&p, "pass-4", Ctx { log: vec![] }, &mut executor);
    assert_eq!(outcome.lifecycle(), Lifecycle::Failed);
    match outcome {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "s2");
            assert_eq!(failure.step_seq, 2);
            assert_eq!(
                failure.error,
                FlowError::StageFailed {
                    step: "s2",
                    message: "boom".to_string(),
                }
            );
            assert_eq!(failure.checkpoint.at_step, 2);
            assert_eq!(failure.checkpoint.pass_id, "pass-4");
            // checkpoint = the context stage s2 received (output of s1)
            assert_eq!(
                failure.checkpoint.context,
                Ctx {
                    log: vec!["zero".into(), "one".into()]
                }
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

// 5. Executor failure: effect at step 1 fails ⇒ Failed with Effect error.
#[test]
fn executor_failure() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: no_effects,
        },
        Stage {
            name: "s1",
            run: emit_w2,
        },
    ]);
    let mut executor = RecordingExecutor::failing_at_step(1);
    let outcome = run(&p, "pass-5", Ctx { log: vec![] }, &mut executor);
    match outcome {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "s1");
            assert_eq!(failure.step_seq, 1);
            assert_eq!(
                failure.error,
                FlowError::Effect {
                    pass_id: "pass-5".to_string(),
                    step_seq: 1,
                    message: "executor rejected effect".to_string(),
                }
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}
fn gate(ctx: &Ctx) -> Result<(Ctx, Vec<Effect>), FlowError> {
    if ctx.log.iter().any(|entry| entry == "approved") {
        let mut next = ctx.clone();
        next.log.push("gated".to_string());
        Ok((next, vec![store("w-gate")]))
    } else {
        Ok((
            ctx.clone(),
            vec![Effect::RequestApproval {
                reason: "need ok".to_string(),
            }],
        ))
    }
}

// 6. Deterministic ids across replays: same pass_id ⇒ byte-equal recorded
//    sequences; different pass_id ⇒ different ids.
#[test]
fn deterministic_ids_across_replays() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: emit_w1a1,
        },
        Stage {
            name: "s1",
            run: emit_w2,
        },
    ]);
    let mut exec_a = RecordingExecutor::default();
    let mut exec_b = RecordingExecutor::default();
    run(&p, "same-id", Ctx { log: vec![] }, &mut exec_a);
    run(&p, "same-id", Ctx { log: vec![] }, &mut exec_b);
    assert_eq!(exec_a.log, exec_b.log);
    let mut exec_c = RecordingExecutor::default();
    run(&p, "other-id", Ctx { log: vec![] }, &mut exec_c);
    assert_ne!(exec_a.log, exec_c.log);
    assert!(exec_c.log.iter().all(|entry| entry.pass_id == "other-id"));
}
// 7. Lifecycle transitions + pause/resume round-trip + resume clamp.
#[test]
fn lifecycle_pause_resume_round_trip() {
    let p = pass(vec![Stage {
        name: "gate",
        run: gate,
    }]);
    let mut executor = RecordingExecutor::default();
    let paused = run(&p, "pass-7", Ctx { log: vec![] }, &mut executor);
    assert_eq!(paused.lifecycle(), Lifecycle::PausedForApproval);
    match &paused {
        Outcome::Paused {
            resume_step,
            context,
            pass_id,
        } => {
            assert_eq!(*resume_step, 0);
            assert_eq!(pass_id, "pass-7");
            assert_eq!(context, &Ctx { log: vec![] });
        }
        other => panic!("expected Paused, got {other:?}"),
    }
    // Approval granted: resume re-runs the pausing step from resume_step.
    let approved = Ctx {
        log: vec!["approved".to_string()],
    };
    let resumed = resume(&p, "pass-7", approved, 0, &mut executor);
    assert_eq!(resumed.lifecycle(), Lifecycle::Done);
    assert_eq!(
        executor.log,
        vec![
            Entry {
                pass_id: "pass-7".into(),
                step_seq: 0,
                effect: Effect::RequestApproval {
                    reason: "need ok".to_string()
                },
            },
            Entry {
                pass_id: "pass-7".into(),
                step_seq: 0,
                effect: store("w-gate")
            },
        ]
    );
    match resumed {
        Outcome::Success { context, .. } => {
            assert_eq!(
                context,
                Ctx {
                    log: vec!["approved".into(), "gated".into()]
                }
            );
        }
        other => panic!("expected Success, got {other:?}"),
    }
    // Defensive clamp: out-of-range resume_step fails the pass.
    let clamped = resume(&p, "pass-7", Ctx { log: vec![] }, 5, &mut executor);
    match clamped {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "resume");
            assert!(matches!(failure.error, FlowError::StageFailed { .. }));
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}
// 8. Convergence (failed → recover → clean state): fail-counter executor
//    fails the first effect call (at step 1); recover() re-runs from the
//    checkpoint with identical ids; the shared executor log ends equal to
//    a single clean run's log — each effect exactly once.
#[test]
fn convergence_failed_then_recover() {
    let p = pass(vec![
        Stage {
            name: "s0",
            run: no_effects,
        },
        Stage {
            name: "s1",
            run: emit_w1a1,
        },
    ]);
    let mut executor = RecordingExecutor::failing_next(1);
    let failed = run(&p, "pass-8", Ctx { log: vec![] }, &mut executor);
    assert_eq!(failed.lifecycle(), Lifecycle::Failed);
    match &failed {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "s1");
            assert_eq!(failure.step_seq, 1);
            assert_eq!(failure.checkpoint.at_step, 1);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    // the failed call is not logged; nothing else executed yet
    assert!(executor.log.is_empty());
    // recover re-runs from the checkpoint with the same pass_id/step_seq
    let recovered = recover(&p, failed, &mut executor);
    assert_eq!(recovered.lifecycle(), Lifecycle::Done);
    let mut clean_executor = RecordingExecutor::default();
    let clean = run(&p, "pass-8", Ctx { log: vec![] }, &mut clean_executor);
    assert_eq!(recovered, clean);
    // shared executor log == clean run log: each effect exactly once,
    // replayed ids identical
    assert_eq!(executor.log, clean_executor.log);
    assert_eq!(
        executor.log,
        vec![
            Entry {
                pass_id: "pass-8".into(),
                step_seq: 1,
                effect: store("w1")
            },
            Entry {
                pass_id: "pass-8".into(),
                step_seq: 1,
                effect: asset("a1")
            },
        ]
    );
}
// 9. recover() on non-failed outcomes is total: returned unchanged.
#[test]
fn recover_on_non_failed_is_passthrough() {
    let p = pass(vec![Stage {
        name: "s0",
        run: emit_w2,
    }]);
    let mut executor = RecordingExecutor::default();
    let success = run(&p, "pass-9", Ctx { log: vec![] }, &mut executor);
    let logged = executor.log.len();
    let recovered = recover(&p, success, &mut executor);
    assert_eq!(
        recovered,
        Outcome::Success {
            pass_id: "pass-9".to_string(),
            context: Ctx { log: vec![] },
            model_calls: vec![],
        }
    );
    assert_eq!(executor.log.len(), logged); // nothing re-executed
    let gate_pass = pass(vec![Stage {
        name: "gate",
        run: gate,
    }]);
    let paused = run(&gate_pass, "pass-9", Ctx { log: vec![] }, &mut executor);
    let logged = executor.log.len();
    let recovered = recover(&gate_pass, paused, &mut executor);
    match recovered {
        Outcome::Paused { resume_step, .. } => assert_eq!(resume_step, 0),
        other => panic!("expected unchanged Paused, got {other:?}"),
    }
    assert_eq!(executor.log.len(), logged);
}
// 9b. recover() guard: a Failed checkpoint past the end of the stage
//     list is returned unchanged — re-running would vacuously succeed
//     without executing any stage.
#[test]
fn recover_out_of_range_checkpoint_is_unchanged() {
    let p = pass(vec![Stage {
        name: "s0",
        run: no_effects,
    }]);
    let mut executor = RecordingExecutor::default();
    let stale = Outcome::Failed(Failure {
        step: "s0",
        step_seq: 7,
        error: FlowError::StageFailed {
            step: "s0",
            message: "boom".to_string(),
        },
        checkpoint: Checkpoint {
            pass_id: "pass-9b".to_string(),
            at_step: 7,
            context: Ctx { log: vec![] },
        },
    });
    let recovered = recover(&p, stale.clone(), &mut executor);
    assert_eq!(recovered, stale);
    assert!(executor.log.is_empty());
}

// 10. journal_lookup stub: None for any input (Phase-1 contract).
#[test]
fn journal_lookup_stub_returns_none() {
    assert_eq!(journal_lookup("any-pass", 0), None);
    assert_eq!(journal_lookup("any-pass", usize::MAX), None);
    assert_eq!(journal_lookup("", 0), None);
}

// --- 0009-T1: journal sidecar I/O + replay re-injection -------------------------

/// Test-scoped journal root: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempRoot {
    dir: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "st-flow-journal-{}-{}-{}",
            std::process::id(),
            n,
            label
        ));
        let _ = std::fs::remove_dir_all(&dir); // stale from a failed run
        std::fs::create_dir_all(&dir).expect("create temp journal dir");
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    /// Journal handle with a FIXED clock (D5): timestamps deterministic.
    fn journal(&self) -> Journal {
        Journal::with_clock(self.path(), || "t0".to_string())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn record(pass_id: &str, step_seq: usize, input_hash: &str) -> JournalRecord {
    JournalRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        profile_id: "profile".to_string(),
        input_hash: input_hash.to_string(),
        output: serde_json::json!({ "text": format!("out-{pass_id}-{step_seq}") }),
        model: "model".to_string(),
        timestamp: "t0".to_string(),
    }
}

fn call(input_hash: &str) -> ModelCallEffect {
    ModelCallEffect {
        profile_id: "profile".to_string(),
        input_hash: input_hash.to_string(),
        model: "model".to_string(),
    }
}

// T1-1. Roundtrip: append N → load_pass in order; lookup by (pass_id,
// step_seq); cross-pass isolation; absent step = Ok(None); invalid pass id
// rejected by the filename-safety grammar (D1/A2).
#[test]
fn journal_roundtrip_and_isolation() {
    let root = TempRoot::new("roundtrip");
    let journal = root.journal();
    for step in 0..3 {
        journal
            .append(&record("pass_a", step, &format!("h{step}")))
            .expect("append");
    }
    journal
        .append(&record("pass_b", 0, "hb0"))
        .expect("append pass_b");

    // load_pass: file order, own pass only.
    let loaded = journal.load_pass("pass_a").expect("load_pass");
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded[1].step_seq, 1);
    assert_eq!(loaded[2].input_hash, "h2");

    // lookup by key; cross-pass isolation.
    let hit = journal.lookup("pass_a", 2).expect("lookup").expect("hit");
    assert_eq!(hit.input_hash, "h2");
    let b = journal.lookup("pass_b", 0).expect("lookup").expect("hit");
    assert_eq!(b.input_hash, "hb0");
    assert!(journal.lookup("pass_a", 5).expect("lookup").is_none()); // absent step
    assert!(journal.load_pass("pass_missing").expect("load").is_empty());

    // Invalid pass ids (filename safety): rejected everywhere.
    assert!(matches!(
        journal.lookup("../escape", 0),
        Err(JournalError::InvalidPassId { pass_id }) if pass_id == "../escape"
    ));
    assert!(matches!(
        journal.append(&record("BAD_ID", 0, "h")),
        Err(JournalError::InvalidPassId { .. })
    ));
    assert!(matches!(
        journal.remove_pass(""),
        Err(JournalError::InvalidPassId { .. })
    ));
}

// T1-2. Replay fidelity / zero model calls (D3, decision-fn level; transport
// exec lands T4/T8): hit + matching hash → Reinject (verbatim, no new
// append); mismatch → ReInvoke(Stale); absent → ReInvoke(Absent). The
// journaled run over a seeded sidecar re-injects: sidecar byte-identical,
// no live executor call, call still collected as a value (A4: replay is
// observable via journal state + decision fn, not a new Outcome field).
#[test]
fn replay_decision_and_reinject_zero_reappend() {
    // pure decision fn
    let stored = record("pass_a", 0, "hash-1");
    assert_eq!(
        replay_decision(Some(&stored), &call("hash-1")),
        ReplayDecision::Reinject
    );
    assert_eq!(
        replay_decision(Some(&stored), &call("hash-2")),
        ReplayDecision::ReInvoke(BadReason::Stale)
    );
    assert_eq!(
        replay_decision(None, &call("hash-1")),
        ReplayDecision::ReInvoke(BadReason::Absent)
    );

    // journaled run over a seeded sidecar: Reinject ⇒ zero re-append.
    let root = TempRoot::new("reinject");
    let journal = root.journal();
    journal.append(&record("pass_a", 0, "hash")).expect("seed");
    let before = std::fs::read(root.path().join("pass_a.jsonl")).expect("read");

    let p = pass(vec![Stage {
        name: "s0",
        run: emit_model, // emits ModelCall(input_hash "hash") + StoreWrite
    }]);
    let mut executor = RecordingExecutor::default();
    let outcome = run_journal(&p, "pass_a", Ctx { log: vec![] }, &mut executor, &journal)
        .expect("run_journal");
    match outcome {
        Outcome::Success { model_calls, .. } => {
            assert_eq!(model_calls.len(), 1); // call collected as a value
        }
        other => panic!("expected Success, got {other:?}"),
    }
    // zero live calls beyond the StoreWrite: the ModelCall never executes.
    assert_eq!(executor.log.len(), 1);
    // Reinject is idempotent: the sidecar is untouched (no new append).
    let after = std::fs::read(root.path().join("pass_a.jsonl")).expect("read");
    assert_eq!(before, after);
}

// T1-3a. Corrupt fixtures (D4): unparseable line / missing field are
// skipped for valid keys; a step with no valid record but corrupt lines
// nearby surfaces Corrupt; load_pass keeps only valid lines; a trailing
// partial line (crash mid-write) is ignored.
#[test]
fn corrupt_lines_skip_and_surface() {
    let root = TempRoot::new("corrupt");
    let journal = root.journal();
    std::fs::write(
        root.path().join("pass_a.jsonl"),
        concat!(
            "{\"pass_id\":\"pass_a\",\"step_seq\":0,\"profile_id\":\"p\",\"input_hash\":\"h0\",\"output\":{},\"model\":\"m\",\"timestamp\":\"t0\"}\n",
            "not json at all\n",
            "{\"pass_id\":\"pass_a\",\"step_seq\":1,\"profile_id\":\"p\"}\n",
            "{\"pass_id\":\"pass_a\",\"step_seq\":2", // trailing partial: no newline
        ),
    )
    .expect("write fixture");

    // corrupt lines skipped: the valid record for step 0 still resolves.
    let hit = journal.lookup("pass_a", 0).expect("lookup").expect("hit");
    assert_eq!(hit.input_hash, "h0");
    // no valid record for the step, but the sidecar holds corruption →
    // surfaced as Corrupt (runner maps it to ReInvoke(Corrupt), never Err).
    assert!(matches!(
        journal.lookup("pass_a", 5),
        Err(JournalError::Corrupt { .. })
    ));
    // load_pass is lenient: only the valid line survives.
    assert_eq!(journal.load_pass("pass_a").expect("load").len(), 1);
}

// T1-3b. Discard under append-only (D4/A6): NO in-place deletion — a
// re-invoke appends a fresh record for the same (pass_id, step_seq) and
// lookup returns the LAST valid record (last-write-wins).
#[test]
fn reappend_supersedes_last_write_wins() {
    let root = TempRoot::new("supersede");
    let journal = root.journal();
    let stale = record("pass_b", 0, "old-hash");
    journal.append(&stale).expect("append stale");
    let mut fresh = record("pass_b", 0, "new-hash");
    fresh.timestamp = "t1".to_string();
    fresh.output = serde_json::json!({ "text": "fresh" });
    journal.append(&fresh).expect("append fresh");

    // last valid wins; history kept (append-only, file granularity prune = D6).
    let hit = journal.lookup("pass_b", 0).expect("lookup").expect("hit");
    assert_eq!(hit.input_hash, "new-hash");
    assert_eq!(journal.load_pass("pass_b").expect("load").len(), 2);
    let text = std::fs::read_to_string(root.path().join("pass_b.jsonl")).expect("read");
    assert_eq!(text.lines().count(), 2);

    // hash mismatch vs a new call → ReInvoke(Stale) (replay identity keys
    // on content).
    assert_eq!(
        replay_decision(Some(&hit), &call("other")),
        ReplayDecision::ReInvoke(BadReason::Stale)
    );
}

// T1-3c. Corrupt sidecar never fails the run (D4): the journaled path
// discards + re-invokes; only I/O errors / invalid pass ids propagate.
#[test]
fn journaled_run_discards_corrupt_without_error() {
    let root = TempRoot::new("corrupt-run");
    let journal = root.journal();
    std::fs::write(root.path().join("pass_c.jsonl"), "{ broken\n").expect("write fixture");

    let p = pass(vec![Stage {
        name: "s0",
        run: emit_model,
    }]);
    let mut executor = RecordingExecutor::default();
    let outcome = run_journal(&p, "pass_c", Ctx { log: vec![] }, &mut executor, &journal)
        .expect("corrupt is discarded, not Err");
    assert!(matches!(outcome, Outcome::Success { .. }));
}

// T1-4. Prune hooks (D6, API only — no scheduler): remove_pass deletes the
// sidecar and reports false when absent; prune_superseded is predicate-only
// (caller policy) and leaves stray/invalid-grammar files alone.
#[test]
fn prune_hooks() {
    let root = TempRoot::new("prune");
    let journal = root.journal();
    journal.append(&record("pass_a", 0, "h")).expect("append a");
    journal.append(&record("pass_b", 0, "h")).expect("append b");
    // strays in the root: non-sidecar + invalid-grammar stem — untouched.
    std::fs::write(root.path().join("notes.txt"), "x").expect("write stray");
    std::fs::write(root.path().join("BAD.jsonl"), "x").expect("write stray");
    // F5: a DIRECTORY with a valid-grammar stem is skipped by the scan.
    std::fs::create_dir(root.path().join("pass_c.jsonl")).expect("create dir stray");

    assert!(journal.remove_pass("pass_a").expect("remove"));
    assert!(!root.path().join("pass_a.jsonl").exists());
    assert!(!journal.remove_pass("pass_a").expect("remove again")); // false when absent

    let removed = journal
        .prune_superseded(|id| id == "pass_b" || id == "pass_c")
        .expect("prune");
    assert_eq!(removed, vec!["pass_b".to_string()]); // deterministic (sorted)
    assert!(!root.path().join("pass_b.jsonl").exists());
    assert!(root.path().join("notes.txt").exists());
    assert!(root.path().join("BAD.jsonl").exists());
    assert!(root.path().join("pass_c.jsonl").is_dir()); // non-file skipped

    // absent root: empty results, no errors.
    let ghost = TempRoot::new("prune-ghost");
    let absent_root = ghost.path().join("does-not-exist");
    let ghost_journal = Journal::with_clock(&absent_root, || "t0".to_string());
    assert!(
        ghost_journal
            .prune_superseded(|_| true)
            .expect("prune")
            .is_empty()
    );
    assert!(!ghost_journal.remove_pass("nope").expect("remove"));
}

// T1-5. Determinism (D5): with_clock(fixed) ⇒ byte-identical sidecars for
// identical records; the prod default only needs to produce a usable stamp
// (wall clock never asserted — rules/dal precedent).
#[test]
fn fixed_clock_yields_byte_identical_files() {
    let root_a = TempRoot::new("det-a");
    let root_b = TempRoot::new("det-b");
    let ja = Journal::with_clock(root_a.path(), || "fixed-ts".to_string());
    let jb = Journal::with_clock(root_b.path(), || "fixed-ts".to_string());
    assert_eq!(ja.timestamp(), "fixed-ts");
    for journal in [&ja, &jb] {
        for step in 0..2 {
            let mut rec = record("pass_a", step, "h");
            rec.timestamp = journal.timestamp(); // caller-set, never I/O (D5)
            journal.append(&rec).expect("append");
        }
    }
    let fa = std::fs::read(root_a.path().join("pass_a.jsonl")).expect("read a");
    let fb = std::fs::read(root_b.path().join("pass_a.jsonl")).expect("read b");
    assert_eq!(fa, fb);

    // prod default: usable non-empty stamp, appends work (no value asserted).
    let prod = Journal::new(root_a.path());
    assert!(!prod.timestamp().is_empty());
    prod.append(&record("pass_prod", 0, "h")).expect("append");
}

// T1-6 (vocabulary). load_bearing defaults false ⇒ silent discard;
// load-bearing discards map to GmCorrective, others to DiscardReinvoke
// (D4; chronicle emission wired T4/T8).
#[test]
fn load_bearing_and_gm_disposition() {
    assert!(!load_bearing(false, true)); // not bad → not load-bearing
    assert!(load_bearing(true, true)); // bad + committed downstream → load-bearing
    assert!(!load_bearing(true, false)); // default: silent discard + re-invoke

    let obs = DiscardedObservation {
        pass_id: "pass_a".to_string(),
        step_seq: 0,
        reason: BadReason::Stale,
        load_bearing: true,
    };
    assert_eq!(gm_disposition(&obs), GmDisposition::GmCorrective);
    let silent = DiscardedObservation {
        load_bearing: false,
        ..obs
    };
    assert_eq!(gm_disposition(&silent), GmDisposition::DiscardReinvoke);
}

// T1-6 (regression, A1): the stub free fn stays None for any input — the
// non-journaled path is untouched (pinned above at
// journal_lookup_stub_returns_none; run/resume/recover signatures and
// behavior are additive-preserved per D2).
#[test]
fn nonjournaled_run_ignores_journal_sidecars() {
    let root = TempRoot::new("regression");
    let journal = root.journal();
    journal
        .append(&record("pass_a", 0, "hash"))
        .expect("append");

    // The plain Phase-1 surface never reads sidecars: same outcome with or
    // without a seeded journal (stub consult stays None).
    let p = pass(vec![Stage {
        name: "s0",
        run: emit_model,
    }]);
    let mut executor = RecordingExecutor::default();
    let outcome = run(&p, "pass_a", Ctx { log: vec![] }, &mut executor);
    assert!(matches!(outcome, Outcome::Success { .. }));
    assert_eq!(journal_lookup("pass_a", 0), None);
}

// T1-R1 (F1). Pin the D3 journal hook at the run level: the consult at the
// ModelCall arm is the ONLY place the journaled path touches the journal
// (and validates the pass id), so a grammar-invalid id surfaces as
// Err(InvalidPassId). Without the consult the run would be Ok(Success) —
// the pass_id is only embedded into outcomes on the non-journaled path —
// so this test fails if the hook is removed: a real pin, not a tautology.
#[test]
fn run_journal_invalid_pass_id_is_err() {
    let root = TempRoot::new("invalid-pass-id");
    let journal = root.journal();
    let p = pass(vec![Stage {
        name: "s0",
        run: emit_model,
    }]);
    let mut executor = RecordingExecutor::default();
    let result = run_journal(&p, "BAD_ID", Ctx { log: vec![] }, &mut executor, &journal);
    match result {
        Err(JournalError::InvalidPassId { pass_id }) => assert_eq!(pass_id, "BAD_ID"),
        other => panic!("expected Err(InvalidPassId), got {other:?}"),
    }
    assert!(executor.log.is_empty()); // failed at the consult, before any effect
}

/// Test executor whose restore hook fails (F2: `recover_journal`'s
/// restore-failure arm); execute() records entries for the "nothing
/// replayed" assertion. Otherwise a plain default-effect executor.
#[derive(Default)]
struct FailingRestoreExecutor {
    executed: Vec<Entry>,
}

impl EffectExecutor for FailingRestoreExecutor {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        self.executed.push(Entry {
            pass_id: pass_id.to_string(),
            step_seq,
            effect: effect.clone(),
        });
        Ok(())
    }

    fn restore(&mut self, _pass_id: &str) -> Result<(), FlowError> {
        Err(FlowError::StageFailed {
            step: "restore",
            message: "rewind failed".to_string(),
        })
    }
}

// T1-R1 (F2). resume_journal smoke: the out-of-range clamp arm shares the
// Phase-1 `resume_out_of_range` helper — same defensive Failed outcome
// (mirrors the clamp assertion in lifecycle_pause_resume_round_trip).
#[test]
fn resume_journal_out_of_range_clamp() {
    let root = TempRoot::new("resume-clamp");
    let journal = root.journal();
    let p = pass(vec![Stage {
        name: "gate",
        run: gate,
    }]);
    let mut executor = RecordingExecutor::default();
    let clamped = resume_journal(
        &p,
        "pass-r1",
        Ctx { log: vec![] },
        5,
        &mut executor,
        &journal,
    )
    .expect("clamp is not a journal error");
    match clamped {
        Outcome::Failed(failure) => {
            assert_eq!(failure.step, "resume");
            assert!(matches!(failure.error, FlowError::StageFailed { .. }));
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(executor.log.is_empty()); // clamp fires before any stage runs
}

// T1-R1 (F2). recover_journal smoke: the restore-failure arm passes the
// failed outcome through unchanged — no replay over divergent state
// (mirrors Phase-1 recover()'s restore guard).
#[test]
fn recover_journal_restore_failure_passes_through() {
    let root = TempRoot::new("recover-restore");
    let journal = root.journal();
    let p = pass(vec![Stage {
        name: "s0",
        run: emit_w2,
    }]);
    let mut executor = FailingRestoreExecutor::default();
    let failed = Outcome::Failed(Failure {
        step: "s0",
        step_seq: 0,
        error: FlowError::StageFailed {
            step: "s0",
            message: "boom".to_string(),
        },
        checkpoint: Checkpoint {
            pass_id: "pass-r2".to_string(),
            at_step: 0,
            context: Ctx { log: vec![] },
        },
    });
    let result = recover_journal(&p, failed.clone(), &mut executor, &journal)
        .expect("restore failure is not a journal error");
    assert_eq!(result, failed); // unchanged passthrough
    assert!(executor.executed.is_empty()); // nothing replayed
}
