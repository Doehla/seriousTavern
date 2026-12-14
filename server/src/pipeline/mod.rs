//! Per-turn pipeline (0009-T4; gs §6.1): the FIRST consumer of the §9
//! spine (gs:1148-49).
//!
//! Two named pure stages — `summary` + `scene_tracker` — composed into one
//! `turn_pipeline` pass (D2). Model I/O never happens inline: stages emit
//! [`Effect::ModelCall`](crate::flow::Effect::ModelCall) values, and the
//! [`run_turn_pipeline`] driver (A1: minimal emit→finalize; no HTTP
//! wiring) executes or replays them through the T1 journal (D5/D7), then
//! re-enters the stages with cached outputs so they emit their chronicle
//! records (D3/D6). The driver consumes the replay decisions the runner
//! discards (runner.rs:302; F6 — T8 generalizes).

pub mod context;
pub mod error;
pub mod summary;
pub mod tracker;
mod validate;
pub mod wiring;

pub use context::{CallSpec, TurnContext};
pub use error::PipelineError;
pub use tracker::{QueuedTracker, SCENE_TRACKER_SCHEMA, SceneTracker, Topics, TrackerCharacter};
pub use wiring::{
    JournaledCall, PipelineCommitExecutor, WiredTurnReport, assemble_phase, exec_journaled_call,
    finalize_discarded_observation, gm_disposition_for_discard, pipeline_bad_obs_predicate,
    recall_phase, resolve_role_profile, run_wired_turn,
};

use crate::flow::{
    EffectExecutor, FlowError, Journal, JournalError, JournalRecord, Outcome, Pass, ReplayDecision,
    Stage, replay_decision, run_journal,
};
use crate::llm::{ChatMsg, LlmClient, Role};
use serde_json::Value;

/// The per-turn pass: stage order is FIXED — step_seq = index in this
/// vector (summary 0, scene_tracker 1); finalize maps step_seq → LLM role
/// from it (D5).
pub fn turn_pipeline_pass() -> Pass<TurnContext> {
    Pass {
        name: "turn_pipeline",
        stages: vec![
            Stage {
                name: summary::SUMMARY_STAGE,
                run: summary::run,
            },
            Stage {
                name: tracker::TRACKER_STAGE,
                run: tracker::run,
            },
        ],
    }
}

/// What one successful turn produced (D3/D6).
#[derive(Debug, Clone)]
pub struct TurnResult {
    /// User-facing summary text (its chronicle record carries
    /// `Visibility::Player`, D6).
    pub summary: String,
    /// Validated scene tracker (its Gm-tagged chronicle record is the
    /// authoritative home, D3).
    pub tracker: SceneTracker,
    /// Next-turn handoff: the tracker queued as context (A2; gs:1134-36 —
    /// T7 owns prompt injection).
    pub queued: QueuedTracker,
}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) for pass ids —
/// hand-rolled mirror of the journal's guard (no regex dep): the driver
/// refuses ids that could never name a sidecar. Pub so the grammar
/// cross-pin test (T4 review F2) can assert agreement with the journal's
/// private mirror (flow/journal.rs:89-97) over a fixed corpus.
pub fn valid_pass_id(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Defensive mapping: [`PipelineError`] is closed (D4), so journal I/O
/// failures surface as executor-style effect failures on the pass.
fn journal_error(pass_id: &str, e: JournalError) -> PipelineError {
    PipelineError::StageFailed(FlowError::Effect {
        pass_id: pass_id.to_string(),
        step_seq: 0,
        message: format!("journal error: {e}"),
    })
}

fn unexpected_step(pass_id: &str, step_seq: usize) -> PipelineError {
    PipelineError::StageFailed(FlowError::Effect {
        pass_id: pass_id.to_string(),
        step_seq,
        message: "model call for unknown step in turn_pipeline pass".to_string(),
    })
}

/// The non-Success outcome of a run, as the named flow error it is (§9.1).
fn outcome_error(outcome: &Outcome<TurnContext>) -> FlowError {
    match outcome {
        Outcome::Failed(f) => f.error.clone(),
        Outcome::Paused { resume_step, .. } => FlowError::StageFailed {
            step: "turn_pipeline",
            message: format!("unexpected pause at step {resume_step}"),
        },
        Outcome::Success { .. } => FlowError::StageFailed {
            step: "turn_pipeline",
            message: "unexpected success where failure expected".to_string(),
        },
    }
}

/// Re-invoke one journaled call (the D5 ReInvoke path), bounded 1 retry
/// (A4): a live failure retries exactly once; the second failure is the
/// named failure ([`PipelineError::ModelCall`] — the LlmError is mapped,
/// never swallowed, D4). Role + prompt come from the fixed step order
/// (D5) and the prompt run 1 stashed on the context.
async fn invoke_bounded(
    client: &LlmClient,
    step_seq: usize,
    ctx: &TurnContext,
) -> Result<String, PipelineError> {
    let (role, prompt) = match step_seq {
        summary::SUMMARY_STEP_SEQ => (Role::Summarization, ctx.summary_prompt.as_deref()),
        tracker::TRACKER_STEP_SEQ => (Role::SceneTracker, ctx.tracker_prompt.as_deref()),
        other => return Err(unexpected_step(&ctx.pass_id, other)),
    };
    let prompt = match prompt {
        Some(p) => p,
        None => {
            return Err(PipelineError::StageFailed(FlowError::Effect {
                pass_id: ctx.pass_id.clone(),
                step_seq,
                message: "missing cached prompt for re-invocation".to_string(),
            }));
        }
    };
    let msgs = [ChatMsg::user(prompt)];
    match client.chat(role, &msgs).await {
        Ok(text) => Ok(text),
        // Bounded 1 retry (A4): the second failure is named, not looped.
        Err(_) => client
            .chat(role, &msgs)
            .await
            .map_err(PipelineError::ModelCall),
    }
}

/// Run one turn of the §6.1 pipeline (A1: minimal emit→finalize driver;
/// HTTP wiring comes later).
///
/// 1. Validate the pass id (word-segment grammar, D7);
/// 2. Run the pass — stages emit ModelCall values (run 1; no store writes
///    yet, the executor stays untouched);
/// 3. Finalize each call through the journal (D5/D7): Reinject re-uses the
///    recorded output verbatim (zero transport calls); ReInvoke re-invokes
///    the model (bounded 1 retry → named failure, A4) and appends a fresh
///    record (last-write-wins supersedes). A Corrupt sidecar maps to
///    ReInvoke per the journal's caller contract (journal.rs:339-341;
///    T4 review F1) — the bounded machinery below supersedes the bad line;
/// 4. Re-enter the stages with cached outputs (run 2) — they validate and
///    emit the chronicle records through the executor (D3/D4/D6);
/// 5. Return the summary + validated tracker + next-turn handoff.
pub async fn run_turn_pipeline(
    ctx: TurnContext,
    client: &LlmClient,
    journal: &Journal,
    executor: &mut impl EffectExecutor,
) -> Result<TurnResult, PipelineError> {
    let pass_id = ctx.pass_id.clone();
    if !valid_pass_id(&pass_id) {
        return Err(PipelineError::PassIdInvalid(pass_id));
    }
    let pass = turn_pipeline_pass();

    // --- run 1: stages emit ModelCall values (D2) --------------------------
    let outcome = run_journal(&pass, &pass_id, ctx, executor, journal)
        .map_err(|e| journal_error(&pass_id, e))?;
    let (mut context, model_calls) = match outcome {
        Outcome::Success {
            context,
            model_calls,
            ..
        } => (context, model_calls),
        other => return Err(PipelineError::StageFailed(outcome_error(&other))),
    };

    // --- finalize: journal-aware execution of each model call (D5/D7) ------
    let mut summary_output: Option<String> = None;
    let mut tracker_output: Option<String> = None;
    for (step_seq, call) in &model_calls {
        if *step_seq != summary::SUMMARY_STEP_SEQ && *step_seq != tracker::TRACKER_STEP_SEQ {
            return Err(unexpected_step(&pass_id, *step_seq));
        }
        // T4 review F1 (caller contract, journal.rs:339-341): a Corrupt
        // lookup means the sidecar holds no VALID record for the step
        // (last-valid-wins — any valid record supersedes corruption), so
        // treat it as absent and take the bounded ReInvoke path below:
        // re-invoke + append supersedes the bad line (§9.2 discard +
        // re-invoke). Io / InvalidPassId stay hard failures.
        let record = match journal.lookup(&pass_id, *step_seq) {
            Ok(record) => record,
            Err(JournalError::Corrupt { .. }) => None,
            Err(e) => return Err(journal_error(&pass_id, e)),
        };
        let output = match replay_decision(record.as_ref(), call) {
            ReplayDecision::Reinject => {
                // Reuse the recorded output verbatim — no live call, no
                // append (idempotent; §9.2 L2118-2121).
                record
                    .as_ref()
                    .and_then(|r| r.output.as_str())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        PipelineError::StageFailed(FlowError::Effect {
                            pass_id: pass_id.clone(),
                            step_seq: *step_seq,
                            message: "journal record output is not a string".to_string(),
                        })
                    })?
            }
            ReplayDecision::ReInvoke(_) => {
                let text = invoke_bounded(client, *step_seq, &context).await?;
                journal
                    .append(&JournalRecord {
                        pass_id: pass_id.clone(),
                        step_seq: *step_seq,
                        profile_id: call.profile_id.clone(),
                        input_hash: call.input_hash.clone(),
                        output: Value::String(text.clone()),
                        model: call.model.clone(),
                        timestamp: journal.timestamp(),
                    })
                    .map_err(|e| journal_error(&pass_id, e))?;
                text
            }
        };
        if *step_seq == summary::SUMMARY_STEP_SEQ {
            summary_output = Some(output);
        } else {
            tracker_output = Some(output);
        }
    }
    if summary_output.is_none() || tracker_output.is_none() {
        return Err(PipelineError::StageFailed(FlowError::Effect {
            pass_id: pass_id.clone(),
            step_seq: 0,
            message: "pipeline produced no output for a stage".to_string(),
        }));
    }

    // --- run 2: re-enter stages with cached outputs → chronicle records ----
    context.summary_output = summary_output;
    context.tracker_output = tracker_output;
    let outcome = run_journal(&pass, &pass_id, context, executor, journal)
        .map_err(|e| journal_error(&pass_id, e))?;
    let final_ctx = match outcome {
        Outcome::Success { context, .. } => context,
        other => return Err(PipelineError::StageFailed(outcome_error(&other))),
    };

    // --- results: run 2 validated the tracker output and set the
    // next-turn handoff on the context (D3); lift it verbatim. -------------
    let summary = final_ctx
        .summary_output
        .clone()
        .ok_or_else(|| unexpected_step(&pass_id, summary::SUMMARY_STEP_SEQ))?;
    let queued = final_ctx
        .queued_tracker
        .clone()
        .ok_or_else(|| unexpected_step(&pass_id, tracker::TRACKER_STEP_SEQ))?;
    let tracker = queued.tracker.clone();
    Ok(TurnResult {
        summary,
        tracker,
        queued,
    })
}
