//! Unit tests for the §9 flow runner (split from the former flat file).

use super::*;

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
