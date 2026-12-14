//! Turn context for the per-turn pipeline (0009-T4 D2).
//!
//! Stage bodies are bare `fn` pointers ([`crate::flow::StageFn`]) — no
//! captures — so every piece of state a stage needs rides here: inputs the
//! caller sets, and pipeline scratch the stages/finalize exchange. Model
//! I/O never happens inline in a stage (D2): stages emit
//! [`Effect::ModelCall`](crate::flow::Effect::ModelCall) and the driver's
//! finalize ([`crate::pipeline::run_turn_pipeline`]) executes or replays
//! them, then re-enters the stages with cached outputs.

use crate::llm::ChatMsg;

use super::tracker::QueuedTracker;

/// One model call a stage requests (D5): stages have no registry access,
/// so the caller supplies the profile id + model; finalize journals them
/// verbatim on [`crate::flow::JournalRecord`] (replay identity keys on
/// `input_hash`, which the stage derives from the prompt content).
#[derive(Debug, Clone, PartialEq)]
pub struct CallSpec {
    /// Profile id the call is attributed to (journaled verbatim).
    pub profile_id: String,
    /// Model identifier (journaled verbatim).
    pub model: String,
}

/// Everything one turn of the pipeline knows (D2). Fields after
/// `pipeline scratch` are owned by the stages/finalize handshake, not the
/// caller: run 1 fills the prompts, finalize fills the outputs, run 2
/// consumes them to emit the chronicle records.
#[derive(Debug, Clone)]
pub struct TurnContext {
    // --- caller-set inputs -------------------------------------------------
    /// Pass id this turn runs under (§1.2 word-segment grammar; validated
    /// by the driver). Chronicle records and journal sidecars key on it.
    pub pass_id: String,
    /// In-story day chronicle records are stamped with (§ chronicle).
    pub day: i64,
    /// The conversation so far, oldest first; both stage prompts derive
    /// from it deterministically (no wall clock anywhere).
    pub transcript: Vec<ChatMsg>,
    /// Tracker queued by the PREVIOUS turn (A2; gs:1134-36). T7 owns
    /// prompt injection; T4 carries it and feeds it to the tracker prompt
    /// ("keep the previous value" semantics, schema descriptions).
    pub queued_tracker: Option<QueuedTracker>,
    /// Call spec for the summary stage's model call (role: Summarization).
    pub summary_call: CallSpec,
    /// Call spec for the scene-tracker stage's model call (role:
    /// SceneTracker).
    pub tracker_call: CallSpec,

    // --- pipeline scratch (stages ⇄ finalize handshake) ---------------------
    /// Prompt the summary stage built in run 1 (finalize re-invokes with
    /// exactly these messages when the journal says ReInvoke).
    pub summary_prompt: Option<String>,
    /// Prompt the scene-tracker stage built in run 1.
    pub tracker_prompt: Option<String>,
    /// Summary model output, cached by finalize before run 2.
    pub summary_output: Option<String>,
    /// Raw scene-tracker model output (a JSON string), cached by finalize
    /// before run 2; the tracker stage parses + validates it there.
    pub tracker_output: Option<String>,
}

impl TurnContext {
    /// Fresh turn: no queued tracker, no cached outputs/prompts.
    pub fn new(
        pass_id: &str,
        day: i64,
        transcript: Vec<ChatMsg>,
        summary_call: CallSpec,
        tracker_call: CallSpec,
    ) -> Self {
        Self {
            pass_id: pass_id.to_string(),
            day,
            transcript,
            queued_tracker: None,
            summary_call,
            tracker_call,
            summary_prompt: None,
            tracker_prompt: None,
            summary_output: None,
            tracker_output: None,
        }
    }

    /// Handoff seam (A2): the next turn's context carries this turn's
    /// queued tracker (T7 injects it into prompts; until then the tracker
    /// stage feeds it forward). Transcript/day/call specs are the
    /// caller's; everything scratch resets.
    pub fn next_turn(
        &self,
        pass_id: &str,
        queued: QueuedTracker,
        day: i64,
        transcript: Vec<ChatMsg>,
    ) -> Self {
        Self {
            pass_id: pass_id.to_string(),
            day,
            transcript,
            queued_tracker: Some(queued),
            summary_call: self.summary_call.clone(),
            tracker_call: self.tracker_call.clone(),
            summary_prompt: None,
            tracker_prompt: None,
            summary_output: None,
            tracker_output: None,
        }
    }
}
