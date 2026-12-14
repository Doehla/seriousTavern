//! Scene-tracker typed mirror + the user-approved JSON schema (0009-T4
//! D4; gs:1064-1132). The schema const is pinned byte-identical to the
//! spec by the golden-diff test (AC3); UI customization is out of T4
//! scope (A3) — this const is the ONLY schema source for now.

use serde::{Deserialize, Serialize};

/// The scene-tracker topic/tone/theme block (all strings; camelCase on
/// the wire per the schema).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Topics {
    /// 1-2 word main topic of interaction.
    pub primary_topic: String,
    /// Dominant emotional tone of scene.
    pub emotional_tone: String,
    /// Type of character interaction.
    pub interaction_theme: String,
}

/// One physically-present scene character (schema `x-ztracker-idKey`:
/// `name`; all fields required, "unspecified" when the story states none).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerCharacter {
    /// Character name as used in the story.
    pub name: String,
    /// Clothing explicitly stated right now ("unspecified" if not stated).
    pub outfit: String,
    /// What they are physically doing right now ("unspecified" if not
    /// stated).
    pub posture_and_interaction: String,
}

/// Validated scene tracker (typed mirror of the schema; D4). Produced by
/// [`crate::pipeline::validate::SceneTracker::from_json`], which refuses
/// anything that deviates from [`SCENE_TRACKER_SCHEMA`] — no silent
/// defaults (D4 guardrail).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneTracker {
    /// HH:MM:SS; MM/DD/YYYY (Day Name) — advanced only as events imply.
    pub time: String,
    /// Specific scene location, increasing specificity.
    pub location: String,
    /// Weather + temperature, or "unspecified".
    pub weather: String,
    /// Topic, tone, and theme of the current interaction.
    pub topics: Topics,
    /// Only characters physically present in the current scene, by name.
    pub characters: Vec<TrackerCharacter>,
}

/// Next-turn handoff (D3; gs:1134-36): the validated tracker queued as
/// context for the NEXT turn — the tracker is derived/ephemeral (its
/// authoritative home is the visibility-tagged chronicle record), and T7
/// owns injecting this into per-turn prompts. `pass_id` + `day` pin where
/// it came from (journal/chronicle observability; A4: no new journal
/// field).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedTracker {
    /// Pass that produced the tracker.
    pub pass_id: String,
    /// In-story day the tracker describes.
    pub day: i64,
    /// The validated tracker itself.
    pub tracker: SceneTracker,
}

/// The user-approved scene-tracker JSON schema, gs:1065-1131 verbatim
/// (base-indented exactly as in the doc so the golden-diff test pins byte
/// identity; AC3). Embedded as a const: UI customization is out of T4
/// scope (A3, gs:1059-62).
pub const SCENE_TRACKER_SCHEMA: &str = r##"    {
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "SceneTracker",
        "description": "Schema for tracking roleplay scene details",
        "type": "object",
        "properties": {
            "time": {
                "type": "string",
                "description": "Format: HH:MM:SS; MM/DD/YYYY (Day Name). Use the date and time given in the story and advance them only as far as events imply; if unsure, keep the previous value."
            },
            "location": {
                "type": "string",
                "description": "Specific scene location with increasing specificity. Use only places named or clearly implied in the story."
            },
            "weather": {
                "type": "string",
                "description": "Weather outside and temperature, only if stated or clearly implied by the story; otherwise keep the previous value or write unspecified."
            },
            "topics": {
                "type": "object",
                "description": "Topic, tone, and theme of the current interaction",
                "properties": {
                    "primaryTopic": {
                        "type": "string",
                        "description": "1-2 word main topic of interaction"
                    },
                    "emotionalTone": {
                        "type": "string",
                        "description": "Dominant emotional tone of scene"
                    },
                    "interactionTheme": {
                        "type": "string",
                        "description": "Type of character interaction"
                    }
                },
                "required": [
                    "primaryTopic",
                    "emotionalTone",
                    "interactionTheme"
                ]
            },
            "characters": {
                "type": "array",
                "x-ztracker-idKey": "name",
                "description": "Only characters physically present in the current scene, by name.",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Character name as used in the story"
                        },
                        "outfit": {
                            "type": "string",
                            "description": "Clothing the story has explicitly stated this character is wearing right now. Keep earlier stated clothing unless the story changes it. Never infer clothing from typical attire or descriptions, and never add garments or accessories that were not stated. Write unspecified if not stated."
                        },
                        "postureAndInteraction": {
                            "type": "string",
                            "description": "What the character is physically doing right now, taken from the latest messages: position, action, and who they are interacting with, in one short phrase. Write unspecified if not stated."
                        }
                    },
                    "required": ["name", "outfit", "postureAndInteraction"]
                }
            }
        },
        "required": ["time", "location", "weather", "topics", "characters"]
    }"##;

// --- the `scene_tracker` stage (0009-T4 D2/D3/D6) --------------------------------
//
// Pure StageFn shape: run 1 — no cached output — builds the deterministic
// prompt (schema + previous tracker + transcript), stashes it for
// finalize, and emits Effect::ModelCall. Run 2 — finalize cached the raw
// model text — parses + validates it against SCENE_TRACKER_SCHEMA (D4:
// invalid output is a NAMED failure, never a silent default write) and
// emits the chronicle record (`Visibility::Gm`, D6: derived internal
// state for next-turn model context) via append_effect. The validated
// tracker also rides back on the context as the QueuedTracker handoff
// (D3; T7 owns prompt injection).

use crate::campaign::sha256_hex;
use crate::chronicle::{ChronicleRecord, Provenance, Visibility, append_effect};
use crate::flow::{Effect, FlowError, ModelCallEffect};

use super::context::TurnContext;
use super::error::PipelineError;

/// Stable step name (§9.1: failure reports name it).
pub const TRACKER_STAGE: &str = "scene_tracker";
/// The tracker record's step index; the pass order is fixed in [`super`].
pub const TRACKER_STEP_SEQ: usize = 1;

fn stage_error(e: PipelineError) -> FlowError {
    FlowError::StageFailed {
        step: TRACKER_STAGE,
        message: e.to_string(),
    }
}

fn flow_stage_error(message: String) -> FlowError {
    FlowError::StageFailed {
        step: TRACKER_STAGE,
        message,
    }
}

/// Deterministic prompt (no wall clock): instruction + schema verbatim +
/// previous tracker ("keep the previous value" semantics, schema
/// descriptions) + transcript, oldest first. Replay identity keys on its
/// content hash (D5).
pub fn prompt(ctx: &TurnContext) -> Result<String, FlowError> {
    let mut p = String::from(
        "Update the scene tracker JSON for the conversation below. Reply \
         with ONLY a JSON object conforming to this schema:\n",
    );
    p.push_str(SCENE_TRACKER_SCHEMA);
    p.push('\n');
    if let Some(queued) = &ctx.queued_tracker {
        let prev = serde_json::to_string(&queued.tracker)
            .map_err(|e| flow_stage_error(format!("previous tracker serialization failed: {e}")))?;
        p.push_str(&format!("Previous tracker:\n{prev}\n"));
    }
    for msg in &ctx.transcript {
        p.push_str(&format!("{}: {}\n", msg.role, msg.content));
    }
    Ok(p)
}

/// The `scene_tracker` stage (composed into the `turn_pipeline` pass in
/// [`super`]). On success in run 2, [`TurnContext::queued_tracker`] of the
/// RETURNED context is the next-turn handoff (D3) — lifted into the
/// driver's TurnResult (mod.rs), which the stage itself cannot reach.
pub fn run(ctx: &TurnContext) -> Result<(TurnContext, Vec<Effect>), FlowError> {
    let mut next = ctx.clone();
    let effect = match &ctx.tracker_output {
        None => {
            // Run 1: request the model call; finalize executes/replays it.
            let p = prompt(ctx)?;
            next.tracker_prompt = Some(p.clone());
            Effect::ModelCall(ModelCallEffect {
                profile_id: ctx.tracker_call.profile_id.clone(),
                input_hash: sha256_hex(p.as_bytes()),
                model: ctx.tracker_call.model.clone(),
            })
        }
        Some(text) => {
            // Run 2: parse + validate (named failure on any deviation),
            // then the Gm-tagged chronicle record (authoritative home,
            // D3; visibility per §1.6, D6).
            let value: serde_json::Value = serde_json::from_str(text)
                .map_err(|_| stage_error(PipelineError::TrackerSchemaMismatch))?;
            let tracker = SceneTracker::from_json(&value).map_err(stage_error)?;
            // The next-turn handoff (D3/A2): the validated tracker rides
            // back on the context; the driver lifts it into the TurnResult.
            next.queued_tracker = Some(QueuedTracker {
                pass_id: ctx.pass_id.clone(),
                day: ctx.day,
                tracker: tracker.clone(),
            });
            let payload = serde_json::to_value(&tracker)
                .map_err(|e| flow_stage_error(format!("tracker serialization failed: {e}")))?;
            let record = ChronicleRecord {
                pass_id: ctx.pass_id.clone(),
                step_seq: TRACKER_STEP_SEQ,
                day: ctx.day,
                scope: "turn".to_string(),
                rtype: "scene_tracker".to_string(),
                payload,
                visibility: Visibility::Gm,
                provenance: Provenance::Simulated,
            };
            append_effect(&record)
                .map_err(|e| flow_stage_error(format!("chronicle append failed: {e}")))?
        }
    };
    Ok((next, vec![effect]))
}
