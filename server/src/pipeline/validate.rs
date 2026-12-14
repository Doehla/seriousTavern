//! Strict hand-rolled validation of scene-tracker model output against
//! [`SCENE_TRACKER_SCHEMA`] (0009-T4 D4). Precedent: `threads/types.rs`
//! (refuse missing/wrong-typed keys, no serde `from_value` shortcuts).
//! Guardrail: every deviation yields a named [`PipelineError`] — never
//! silent, never a default tracker.

use serde_json::{Map, Value};

use super::error::PipelineError;
use super::tracker::{SceneTracker, Topics, TrackerCharacter};

const TOP_KEYS: [&str; 5] = ["time", "location", "weather", "topics", "characters"];
const TOPIC_KEYS: [&str; 3] = ["primaryTopic", "emotionalTone", "interactionTheme"];
const CHAR_KEYS: [&str; 3] = ["name", "outfit", "postureAndInteraction"];

fn refuse_unknown(
    obj: &Map<String, Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), PipelineError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(PipelineError::TrackerInvalid {
                field: if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                },
            });
        }
    }
    Ok(())
}

fn req_str(obj: &Map<String, Value>, key: &str, path: &str) -> Result<String, PipelineError> {
    let field = if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    };
    match obj.get(key) {
        None => Err(PipelineError::TrackerInvalid { field }),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(PipelineError::TrackerInvalid { field }),
    }
}

fn req_object<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, PipelineError> {
    match obj.get(key) {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(PipelineError::TrackerInvalid {
            field: key.to_string(),
        }),
    }
}

impl SceneTracker {
    /// Validate + parse one model output. Top level must be a JSON object
    /// ([`PipelineError::TrackerSchemaMismatch`] otherwise); every field is
    /// required, typed, and closed — unknown keys are refused like missing
    /// ones, with the offending dotted path in [`PipelineError::TrackerInvalid`].
    pub fn from_json(value: &Value) -> Result<Self, PipelineError> {
        let obj = value
            .as_object()
            .ok_or(PipelineError::TrackerSchemaMismatch)?;
        refuse_unknown(obj, &TOP_KEYS, "")?;
        let time = req_str(obj, "time", "")?;
        let location = req_str(obj, "location", "")?;
        let weather = req_str(obj, "weather", "")?;

        let topics_obj = req_object(obj, "topics")?;
        refuse_unknown(topics_obj, &TOPIC_KEYS, "topics")?;
        let topics = Topics {
            primary_topic: req_str(topics_obj, "primaryTopic", "topics")?,
            emotional_tone: req_str(topics_obj, "emotionalTone", "topics")?,
            interaction_theme: req_str(topics_obj, "interactionTheme", "topics")?,
        };

        let Value::Array(chars) = obj.get("characters").ok_or(PipelineError::TrackerInvalid {
            field: "characters".to_string(),
        })?
        else {
            return Err(PipelineError::TrackerInvalid {
                field: "characters".to_string(),
            });
        };
        let mut characters = Vec::with_capacity(chars.len());
        for (i, item) in chars.iter().enumerate() {
            let path = format!("characters[{i}]");
            let cobj = item
                .as_object()
                .ok_or_else(|| PipelineError::TrackerInvalid {
                    field: path.clone(),
                })?;
            refuse_unknown(cobj, &CHAR_KEYS, &path)?;
            characters.push(TrackerCharacter {
                name: req_str(cobj, "name", &path)?,
                outfit: req_str(cobj, "outfit", &path)?,
                posture_and_interaction: req_str(cobj, "postureAndInteraction", &path)?,
            });
        }

        Ok(Self {
            time,
            location,
            weather,
            topics,
            characters,
        })
    }
}
