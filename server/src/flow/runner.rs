//! Runner entry points: run/resume/recover share one executed path (§9.2).

use super::effect::Effect;
use super::executor::EffectExecutor;
use super::journal::journal_lookup;
use super::outcome::{Checkpoint, Failure, FlowError, Outcome};
use super::stage::Pass;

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
