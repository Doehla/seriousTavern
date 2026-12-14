//! Runner entry points: run/resume/recover share one executed path (§9.2).

use super::effect::Effect;
use super::executor::EffectExecutor;
use super::journal::{
    BadReason, Journal, JournalError, ReplayDecision, journal_lookup, replay_decision,
};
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
        return resume_out_of_range(pass, pass_id, context, resume_step);
    }
    execute(pass, pass_id, context, resume_step, executor)
}

/// The resume out-of-range defensive clamp outcome (shared by [`resume`] and
/// [`resume_journal`], 0009-T1 D2: behavior identical to the Phase-1 inline
/// clamp). Only call when `resume_step >= pass.stages.len()`.
fn resume_out_of_range<C>(
    pass: &Pass<C>,
    pass_id: &str,
    context: C,
    resume_step: usize,
) -> Outcome<C> {
    // Note: this defensive clamp reuses FlowError::StageFailed under a
    // synthetic "resume" step name rather than a dedicated variant; a
    // later ticket may add FlowError::ResumeOutOfRange if consumers need
    // to tell the two apart.
    let message = format!(
        "resume_step {resume_step} out of range (pass has {} stages)",
        pass.stages.len()
    );
    Outcome::Failed(Failure {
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
    })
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

// --- journaled entry points (0009-T1, ADDITIVE — D2) -------------------------------
//
// The Phase-1 surface above keeps its exact signatures and behavior (stub
// consult, total Outcome); the journaled variants add the journal sidecar I/O
// on top. `pass_id` must satisfy the §1.2 word-segment grammar (it names the
// sidecar file — A2 caller contract); violations surface as
// [`JournalError::InvalidPassId`] at the first ModelCall consult.

/// [`run`] with journal re-injection (§9.2 item 3; 0009-T1 D3): the
/// ModelCall arm consults `journal` instead of the Phase-1 stub. Err =
/// journal I/O failure (corrupt sidecars are discarded, not Err — D4).
pub fn run_journal<C>(
    pass: &Pass<C>,
    pass_id: &str,
    context: C,
    executor: &mut impl EffectExecutor,
    journal: &Journal,
) -> Result<Outcome<C>, JournalError> {
    execute_journal(pass, pass_id, context, 0, executor, journal)
}

/// [`resume`] with journal re-injection. Same defensive clamp as `resume`
/// (shared via [`resume_clamped`], D2).
pub fn resume_journal<C>(
    pass: &Pass<C>,
    pass_id: &str,
    context: C,
    resume_step: usize,
    executor: &mut impl EffectExecutor,
    journal: &Journal,
) -> Result<Outcome<C>, JournalError> {
    if resume_step >= pass.stages.len() {
        return Ok(resume_out_of_range(pass, pass_id, context, resume_step));
    }
    execute_journal(pass, pass_id, context, resume_step, executor, journal)
}

/// [`recover`] with journal re-injection: re-entering the executed path at
/// the checkpoint with identical `(pass_id, step_seq)` ids makes re-injection
/// automatic on recovery (D3). Mirrors `recover()` exactly — non-Failed
/// outcomes and out-of-range checkpoints pass through unchanged; a failed
/// restore passes the failed outcome through (replaying over divergent state
/// is worse than not replaying).
pub fn recover_journal<C>(
    pass: &Pass<C>,
    failed: Outcome<C>,
    executor: &mut impl EffectExecutor,
    journal: &Journal,
) -> Result<Outcome<C>, JournalError> {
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
            if executor.restore(&pass_id).is_err() {
                return Ok(Outcome::Failed(Failure {
                    step,
                    step_seq,
                    error,
                    checkpoint: Checkpoint {
                        pass_id,
                        at_step,
                        context,
                    },
                }));
            }
            execute_journal(pass, &pass_id, context, at_step, executor, journal)
        }
        other => Ok(other),
    }
}

/// The journaled executed path (mirrors [`execute`]; the stub consult at the
/// ModelCall arm becomes the journal consult here — D3). Journal I/O errors
/// propagate as Err; stage/effect failures keep the total Failed-outcome
/// shape, and `Outcome::Success.model_calls` stays frozen (A4: replay is
/// observable via journal state + [`replay_decision`], not a new field).
fn execute_journal<C>(
    pass: &Pass<C>,
    pass_id: &str,
    mut context: C,
    from_step: usize,
    executor: &mut impl EffectExecutor,
    journal: &Journal,
) -> Result<Outcome<C>, JournalError> {
    let mut model_calls = Vec::new();
    for (step_seq, stage) in pass.stages.iter().enumerate().skip(from_step) {
        let (next, effects) = match (stage.run)(&context) {
            Ok(pair) => pair,
            Err(error) => return Ok(failed(stage.name, step_seq, error, pass_id, context)),
        };
        for effect in effects {
            let pause = match &effect {
                Effect::ModelCall(call) => {
                    // Design §5 step 4 / 0009-T1 D3 hook: consult the journal
                    // for a recorded observation before collecting the call.
                    // Reinject ⇒ the recorded output is re-injected verbatim —
                    // no live call, no new append (idempotent). ReInvoke ⇒ a
                    // fresh call + record; the record append lands with the
                    // live output (transport exec = T4/T8). T1 pins the
                    // decision; the call is still collected as a value.
                    let _decision = consult(journal, pass_id, step_seq, call)?;
                    model_calls.push((step_seq, call.clone()));
                    false
                }
                other => {
                    if let Err(error) = executor.execute(pass_id, step_seq, other) {
                        return Ok(failed(stage.name, step_seq, error, pass_id, context));
                    }
                    matches!(other, Effect::RequestApproval { .. })
                }
            };
            if pause {
                return Ok(Outcome::Paused {
                    pass_id: pass_id.to_string(),
                    context: next,
                    resume_step: step_seq,
                });
            }
        }
        context = next;
    }
    Ok(Outcome::Success {
        pass_id: pass_id.to_string(),
        context,
        model_calls,
    })
}

/// The journaled consult (D3/D4): [`Journal::lookup`] + the pure
/// [`replay_decision`]. A corrupt sidecar for the step maps to
/// `ReInvoke(BadReason::Corrupt)` — discard + re-invoke, never an Err; only
/// I/O failures and invalid pass ids propagate.
fn consult(
    journal: &Journal,
    pass_id: &str,
    step_seq: usize,
    call: &super::effect::ModelCallEffect,
) -> Result<ReplayDecision, JournalError> {
    match journal.lookup(pass_id, step_seq) {
        Ok(record) => Ok(replay_decision(record.as_ref(), call)),
        Err(JournalError::Corrupt { .. }) => Ok(ReplayDecision::ReInvoke(BadReason::Corrupt)),
        Err(other) => Err(other),
    }
}
