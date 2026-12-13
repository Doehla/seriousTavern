//! Baseline fixtures (§1.3, OQ-1: repo fixture, path-loaded):
//! [`BaselineEntity`], [`Opening`], [`Selections`], and [`Baseline`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::errors::{CampaignError, sha256_hex, valid_segment};
use crate::ids::EntityId;

// --- baseline (OQ-1: repo fixture, path-loaded) --------------------------------

/// One entity seeded from the baseline at materialization time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineEntity {
    /// §1.2-grammar id (`domain.kind.slug`), validated on load.
    pub id: String,
    /// Entity kind segment; validated on load.
    pub kind: String,
    /// Entity payload; stored as copied baseline content (OQ-4: no entities
    /// table in Phase 1 — materialization is a file copy).
    pub payload: Value,
}

/// The baseline's opening narration (seeded into the chronicle as `create#0`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Opening {
    /// Opening message text; must be non-empty (validated on load).
    pub message: String,
    /// Optional tone hint for the opening.
    #[serde(default)]
    pub tone: Option<String>,
}

/// The creation-time module selections (OQ-2 manifest keys).
///
/// `game` is the game-pack slug (§3 content source, T9). It defaults on
/// deserialization (§1.8 tolerance): baseline files written before the game
/// selection exist keep parsing — `default_selections` is inert at creation
/// (CreationInput carries its own selections), so an empty default is
/// harmless; creation validates the input's `game` as a word segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selections {
    /// Game-pack slug (word segment; names the directory under games_dir).
    #[serde(default)]
    pub game: String,
    pub ruleset: String,
    pub prompt_config: String,
    pub calendar_module: String,
    pub scene_tracker: String,
}

/// Immutable baseline (campaign template) loaded from disk (§1.3).
pub struct Baseline {
    pub version: u32,
    /// sha256 (hex) of the baseline file's raw bytes — content identity.
    pub content_hash: String,
    pub entities: Vec<BaselineEntity>,
    pub opening: Opening,
    pub default_selections: Selections,
}

/// Wire shape of baseline.json; `content_hash` is computed, not stored.
/// Format tolerance (§1.8): unknown fields are skipped by serde's default
/// — do NOT add `deny_unknown_fields` (pinned by tests/migrations.rs).
#[derive(Deserialize)]
struct BaselineFile {
    version: u32,
    entities: Vec<BaselineEntity>,
    opening: Opening,
    default_selections: Selections,
}

impl Baseline {
    /// Parse + validate baseline JSON already read into memory. The content
    /// hash covers exactly these bytes, so callers that also persist the raw
    /// text must parse from the same string they hash (single-read rule).
    pub fn parse(raw: &str) -> Result<Baseline, CampaignError> {
        let file: BaselineFile = serde_json::from_str(raw)
            .map_err(|e| CampaignError::Invalid(format!("baseline JSON: {e}")))?;
        for entity in &file.entities {
            EntityId::parse(&entity.id).map_err(CampaignError::Id)?;
            if !valid_segment(&entity.kind) {
                return Err(CampaignError::Invalid(format!(
                    "entity kind `{}` outside §1.2 grammar",
                    entity.kind
                )));
            }
        }
        if file.opening.message.trim().is_empty() {
            return Err(CampaignError::Invalid(
                "baseline opening message is empty".to_string(),
            ));
        }
        Ok(Baseline {
            version: file.version,
            content_hash: sha256_hex(raw.as_bytes()),
            entities: file.entities,
            opening: file.opening,
            default_selections: file.default_selections,
        })
    }
}
