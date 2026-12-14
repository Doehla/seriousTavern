//! The summary stage (§6.1 stage 1; 0009-T4 D2): a pure named step that
//! never does model I/O inline. Run 1 (no cached output) builds the prompt
//! and emits [`Effect::ModelCall`]; run 2 — after the driver's finalize
//! cached the model output — consumes it: empty output is a named
//! [`PipelineError::SummaryEmpty`] failure, otherwise the turn's summary
//! lands as a Player-tagged chronicle record (D6, §1.6).

use serde_json::json;

use crate::campaign::sha256_hex;
use crate::chronicle::{ChronicleRecord, Provenance, Visibility, append_effect};
use crate::flow::{Effect, FlowError, ModelCallEffect};

use super::context::TurnContext;
use super::error::PipelineError;

/// Stable step name (§9.1: failure reports name it).
pub const SUMMARY_STAGE: &str = "summary";
/// The summary record's step index; the pass order is fixed in [`super`].
pub const SUMMARY_STEP_SEQ: usize = 0;

fn stage_error(e: PipelineError) -> FlowError {
    FlowError::StageFailed {
        step: SUMMARY_STAGE,
        message: e.to_string(),
    }
}

fn flow_stage_error(message: String) -> FlowError {
    FlowError::StageFailed {
        step: SUMMARY_STAGE,
        message,
    }
}

/// Deterministic prompt (no wall clock): instruction + transcript, oldest
/// first. Replay identity keys on its content hash (D5).
pub fn prompt(ctx: &TurnContext) -> Result<String, FlowError> {
    let mut p = String::from(
        "Summarize the roleplay conversation below for the player in two \
         to four sentences. Reply with the summary text only.\n",
    );
    for msg in &ctx.transcript {
        p.push_str(&format!("{}: {}\n", msg.role, msg.content));
    }
    Ok(p)
}

/// The `summary` stage (composed into the `turn_pipeline` pass in
/// [`super`]). Run 1: build the prompt, stash it for finalize, request the
/// model call. Run 2: the raw model text is cached on the context — empty
/// is a named failure (a summary is user-facing; never a blank write),
/// otherwise it becomes the Player-tagged chronicle record (D6).
pub fn run(ctx: &TurnContext) -> Result<(TurnContext, Vec<Effect>), FlowError> {
    let mut next = ctx.clone();
    let effect = match &ctx.summary_output {
        None => {
            // Run 1: request the model call; finalize executes/replays it.
            let p = prompt(ctx)?;
            next.summary_prompt = Some(p.clone());
            Effect::ModelCall(ModelCallEffect {
                profile_id: ctx.summary_call.profile_id.clone(),
                input_hash: sha256_hex(p.as_bytes()),
                model: ctx.summary_call.model.clone(),
            })
        }
        Some(output) => {
            // Run 2: validate + record (named failure on empty output).
            if output.trim().is_empty() {
                return Err(stage_error(PipelineError::SummaryEmpty));
            }
            let record = ChronicleRecord {
                pass_id: ctx.pass_id.clone(),
                step_seq: SUMMARY_STEP_SEQ,
                day: ctx.day,
                scope: "turn".to_string(),
                rtype: "summary".to_string(),
                payload: json!({ "summary": output }),
                visibility: Visibility::Player,
                provenance: Provenance::Simulated,
            };
            append_effect(&record)
                .map_err(|e| flow_stage_error(format!("chronicle append failed: {e}")))?
        }
    };
    Ok((next, vec![effect]))
}
