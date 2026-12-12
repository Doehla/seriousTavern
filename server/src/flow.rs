//! Minimal §9 flow runner (docs/game_system.md §9.1–9.3): named stages over
//! a typed pass context, one shared executed path for run/resume/recover,
//! deterministic `(pass_id, step_seq)` event ids. No plugin registries, no
//! dynamic dispatch, no hidden scheduling (§9.3).

use std::fmt;

// --- stages & passes ---------------------------------------------------------

/// Pure stage: context in, (new context, effects out). Err = named failure.
pub type StageFn<C> = fn(&C) -> Result<(C, Vec<Effect>), FlowError>;

/// One named step of a pass (§9.1); `Stage` exists only to name the step.
pub struct Stage<C> {
    /// Stable step name (failure reports name it, §9.1).
    pub name: &'static str,
    /// Pure stage body.
    pub run: StageFn<C>,
}

/// Ordered sequence of named stages over one typed context (§9.1).
pub struct Pass<C> {
    /// Pass name (informational; event ids come from pass_id + step_seq).
    pub name: &'static str,
    /// Stages in execution order; `step_seq` = index in this vector.
    pub stages: Vec<Stage<C>>,
}

// --- effects (values; §9.1) ---------------------------------------------------

/// Recorded model-call value (§9.1); never executed in Phase 1 — collected
/// into [`Outcome::Success`] and journaled in Phase 5 (§9.2 item 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCallEffect {
    /// Profile that would serve the call.
    pub profile_id: String,
    /// Hash of the call input (replay identity keys on content, §9.2).
    pub input_hash: String,
    /// Model identifier.
    pub model: String,
}

/// One effect value a stage returns (§9.1). The runner routes by variant tag
/// only; payloads stay opaque so T3/T4/T6 can evolve their schemas without
/// reworking the runner (§2).
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Model call: recorded as a value, never executed (Phase 1).
    ModelCall(ModelCallEffect),
    /// Store write: opaque payload; the T3 executor interprets it.
    StoreWrite(serde_json::Value),
    /// Asset emission: opaque payload; the T6 executor interprets it.
    EmitAsset(serde_json::Value),
    /// Pause request: the runner honors it with a Paused outcome (§9.1 —
    /// pause/approval first-class, not special cases). Stages must emit it
    /// as their LAST effect: the runner pauses immediately, so any effects
    /// following it in the same step are dropped.
    RequestApproval {
        /// Why the pass needs approval.
        reason: String,
    },
}

// --- executor seam -------------------------------------------------------------

/// Effect executor seam (T3/T6 plug in real executors; same trait, new impl).
/// One method in Phase 1 — T3 adds a restore hook when the store exists (OQ-3).
pub trait EffectExecutor {
    /// Perform one effect. Err ⇒ the pass fails at this step.
    fn execute(&mut self, pass_id: &str, step_seq: usize, effect: &Effect)
    -> Result<(), FlowError>;

    /// Restore hook (T3, OQ-2/OQ-3 ruling): [`crate::flow::recover`] calls
    /// this before replaying a failed pass — truncate divergent state so
    /// replay starts from the pass's checkpoint (§9.2). Default no-op keeps
    /// runners and test executors unchanged; `DoltStoreExecutor` overrides
    /// (abort stale txn + rewind to the checkpoint ref).
    fn restore(&mut self, _pass_id: &str) -> Result<(), FlowError> {
        Ok(())
    }
}

// --- outcomes, lifecycle, errors ----------------------------------------------

/// Pass lifecycle states (§9.1); exhaustive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// Stage(s) executing (transient, inside the runner).
    Running,
    /// A stage requested approval; [`Outcome::lifecycle`] maps Paused here.
    PausedForApproval,
    /// Failed at a named step with a restore checkpoint.
    Failed,
    /// Transient: visible only inside `recover()`; never returned by
    /// run/resume.
    Recovering,
    /// Pass completed.
    Done,
}

/// Restore checkpoint: the context the step at `at_step` received (§9.2).
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint<C> {
    /// Caller-supplied pass id, carried through recovery (§3).
    pub pass_id: String,
    /// 0-based step index this checkpoint guards.
    pub at_step: usize,
    /// Context value at the stage boundary.
    pub context: C,
}

/// Failure detail: named step + error + checkpoint (§9.1 "failure at a named
/// step with a restore checkpoint").
#[derive(Debug, Clone, PartialEq)]
pub struct Failure<C> {
    /// Stable name of the failing stage.
    pub step: &'static str,
    /// 0-based step index of the failing stage.
    pub step_seq: usize,
    /// Stage vs effect failure + deterministic message.
    pub error: FlowError,
    /// The context the failed step received.
    pub checkpoint: Checkpoint<C>,
}

/// Inspectable pass outcome (§9.1).
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome<C> {
    /// Pass completed; model calls collected as values, keyed by step_seq.
    Success {
        /// Pass id the pass ran under.
        pass_id: String,
        /// Final context.
        context: C,
        /// `(step_seq, call)` for every ModelCall effect, in stage order.
        model_calls: Vec<(usize, ModelCallEffect)>,
    },
    /// Paused at a stage's RequestApproval; resume from `resume_step`.
    Paused {
        /// Pass id the pass ran under.
        pass_id: String,
        /// Context at the pause point: the POST-stage context — the pausing
        /// stage already ran and returned `next`, and `resume()` re-enters
        /// that stage with this context, so stages must tolerate being
        /// re-run with their own output. (Failed checkpoints deliberately
        /// carry the PRE-stage context: `recover()` re-runs the failed step
        /// from the input it originally received.)
        context: C,
        /// Step that requested approval; resume re-runs this step.
        resume_step: usize,
    },
    /// Failed at a named step (§5).
    Failed(Failure<C>),
}

impl<C> Outcome<C> {
    /// Derive the lifecycle state (§9.1); exhaustive match.
    pub fn lifecycle(&self) -> Lifecycle {
        match self {
            Self::Success { .. } => Lifecycle::Done,
            Self::Paused { .. } => Lifecycle::PausedForApproval,
            Self::Failed(_) => Lifecycle::Failed,
        }
    }
}

/// Why a pass failed (§5): stage failure vs executor failure, both with a
/// deterministic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    /// A stage failed (§9.1 named-step failure).
    StageFailed {
        /// Stable name of the failing stage.
        step: &'static str,
        /// Deterministic failure message.
        message: String,
    },
    /// The executor rejected an effect (§9.2 recovery point).
    Effect {
        /// Pass id under which the effect ran.
        pass_id: String,
        /// 0-based step index of the effect.
        step_seq: usize,
        /// Deterministic failure message.
        message: String,
    },
}

impl fmt::Display for FlowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StageFailed { step, message } => write!(f, "stage {step} failed: {message}"),
            Self::Effect {
                pass_id,
                step_seq,
                message,
            } => {
                write!(
                    f,
                    "effect at step {step_seq} of pass {pass_id} failed: {message}"
                )
            }
        }
    }
}

impl std::error::Error for FlowError {}

// --- runner entry points (one shared executed path, §9.2) ----------------------

/// Run a pass from step 0 (§9.1). `pass_id` is caller-supplied and carried
/// through checkpoints so replays are deterministic by construction (§3).
pub fn run<C>(
    pass: &Pass<C>,
    pass_id: &str,
    context: C,
    executor: &mut impl EffectExecutor,
) -> Outcome<C> {
    execute(pass, pass_id, context, 0, executor)
}

/// Continue a Paused outcome from `resume_step` (approval granted; §9.1
/// lifecycle). Out-of-range steps fail the pass (defensive clamp).
pub fn resume<C>(
    pass: &Pass<C>,
    pass_id: &str,
    context: C,
    resume_step: usize,
    executor: &mut impl EffectExecutor,
) -> Outcome<C> {
    if resume_step >= pass.stages.len() {
        // Note: this defensive clamp reuses FlowError::StageFailed under a
        // synthetic "resume" step name rather than a dedicated variant; a
        // later ticket may add FlowError::ResumeOutOfRange if consumers need
        // to tell the two apart.
        let message = format!(
            "resume_step {resume_step} out of range (pass has {} stages)",
            pass.stages.len()
        );
        return Outcome::Failed(Failure {
            step: "resume",
            step_seq: resume_step,
            error: FlowError::StageFailed {
                step: "resume",
                message,
            },
            checkpoint: Checkpoint {
                pass_id: pass_id.to_string(),
                at_step: resume_step,
                context,
            },
        });
    }
    execute(pass, pass_id, context, resume_step, executor)
}

/// THE recovery entry (§9.2): restore the checkpoint and re-run the pass
/// from `at_step` with the same pass_id and step_seq, so replayed effects
/// carry identical `(pass_id, step_seq)` ids (idempotent replay).
///
/// Takes the outcome by value; non-Failed outcomes are returned unchanged
/// (total defensive arm — recovery is only meaningful for a Failed pass).
/// A Failed outcome whose checkpoint points at/past the end of the stage
/// list is likewise returned unchanged: re-running would vacuously succeed
/// without executing any stage.
pub fn recover<C>(
    pass: &Pass<C>,
    failed: Outcome<C>,
    executor: &mut impl EffectExecutor,
) -> Outcome<C> {
    match failed {
        Outcome::Failed(Failure {
            step,
            step_seq,
            error,
            checkpoint:
                Checkpoint {
                    pass_id,
                    at_step,
                    context,
                },
        }) if at_step < pass.stages.len() => {
            // T3 hook (OQ-2): truncate divergent state before replay (§9.2).
            // A restore failure passes the failed outcome through unchanged
            // (total, like the arm below): replaying over divergent state is
            // worse than not replaying.
            if executor.restore(&pass_id).is_err() {
                return Outcome::Failed(Failure {
                    step,
                    step_seq,
                    error,
                    checkpoint: Checkpoint {
                        pass_id,
                        at_step,
                        context,
                    },
                });
            }
            execute(pass, &pass_id, context, at_step, executor)
        }
        other => other,
    }
}

/// The one shared executed path (§9.2). Stage boundaries are checkpoint
/// points: `context` at the top of each iteration is exactly the context the
/// step received, and is what a failure checkpoint carries. ModelCall effects
/// are collected as values (§2); StoreWrite/EmitAsset/RequestApproval route
/// through the executor; RequestApproval also pauses the pass (§4).
fn execute<C>(
    pass: &Pass<C>,
    pass_id: &str,
    mut context: C,
    from_step: usize,
    executor: &mut impl EffectExecutor,
) -> Outcome<C> {
    let mut model_calls = Vec::new();
    for (step_seq, stage) in pass.stages.iter().enumerate().skip(from_step) {
        let (next, effects) = match (stage.run)(&context) {
            Ok(pair) => pair,
            Err(error) => return failed(stage.name, step_seq, error, pass_id, context),
        };
        for effect in effects {
            let pause = match &effect {
                Effect::ModelCall(call) => {
                    // Design §5 step 4: consult the journal for a recorded
                    // observation before collecting the call. The Phase-1
                    // stub always returns None (no journal I/O), so calls are
                    // always collected as values; Phase 5 re-injects recorded
                    // outputs here instead (§9.2 item 3).
                    let _recorded = journal_lookup(pass_id, step_seq);
                    model_calls.push((step_seq, call.clone()));
                    false
                }
                other => {
                    if let Err(error) = executor.execute(pass_id, step_seq, other) {
                        return failed(stage.name, step_seq, error, pass_id, context);
                    }
                    matches!(other, Effect::RequestApproval { .. })
                }
            };
            if pause {
                return Outcome::Paused {
                    pass_id: pass_id.to_string(),
                    context: next,
                    resume_step: step_seq,
                };
            }
        }
        context = next;
    }
    Outcome::Success {
        pass_id: pass_id.to_string(),
        context,
        model_calls,
    }
}

/// Build a Failed outcome carrying the named step and the context the failed
/// step received (§5).
fn failed<C>(
    step: &'static str,
    step_seq: usize,
    error: FlowError,
    pass_id: &str,
    context: C,
) -> Outcome<C> {
    Outcome::Failed(Failure {
        step,
        step_seq,
        error,
        checkpoint: Checkpoint {
            pass_id: pass_id.to_string(),
            at_step: step_seq,
            context,
        },
    })
}
// --- journal sidecar SHAPE only (§9.2 item 3; wiring = Phase 5 stub) ------------

/// Journal record shape (§9.2 item 3): one per model observation,
/// append-only sidecar under the shared content-hash-keyed journal root
/// (§1.3). Phase 5 appends these and re-injects
/// recorded outputs on replay instead of re-invoking models.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalRecord {
    /// Pass id the observation belongs to.
    pub pass_id: String,
    /// 0-based step index of the call.
    pub step_seq: usize,
    /// Profile that served the call.
    pub profile_id: String,
    /// Hash of the call input.
    pub input_hash: String,
    /// Recorded model output.
    pub output: serde_json::Value,
    /// Model identifier.
    pub model: String,
    /// Deterministic timestamp string (Phase 5 supply).
    pub timestamp: String,
}

/// Stub: always None in Phase 1 (no journal I/O); Phase 5 returns recorded
/// outputs for replay re-injection (§9.2 item 3).
pub fn journal_lookup(_pass_id: &str, _step_seq: usize) -> Option<JournalRecord> {
    None
}
#[cfg(test)]
mod tests {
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
}
