//! Creation input (§1.3): [`CreationInput`] with its validation
//! (grammar via the §1.2 word-segment guard; selections ride
//! [`Selections`]).

use super::baseline::Selections;
use super::errors::CampaignError;

// --- creation input (0003-T4: story on the shared store) ------------------------

/// Caller-supplied story-creation request. The baseline lives on `main`
/// (bootstrap committed it, §1.3), so the input carries no baseline path —
/// creation validates against the store's baseline manifest rows.
#[derive(Debug, Clone)]
pub struct CreationInput {
    /// Story id: §1.2 kebab-case slug (store story-name rules); doubles as
    /// the story branch name (story identity = branch, no registry table).
    pub story_id: String,
    /// Human-readable story name (manifest `story.name`).
    pub name: String,
    /// Module selections. `game`, `prompt_config`, and `scene_tracker` must
    /// be non-empty word segments (§1.2 word grammar — selection values are
    /// not branch names, so they do not follow the store's kebab-case
    /// story-name rules); `ruleset` and `calendar_module` carry full ids
    /// (`rule.*`/`cal.*`) validated against the selected game pack in the
    /// creation pack stage (T9 D2).
    pub selections: Selections,
    /// Opening narration for `create#0`; must be non-empty.
    pub start_message: String,
}

impl CreationInput {
    /// §1.4: every input check happens BEFORE story manifest rows are
    /// written and the branch is committed. Story ids go through the
    /// store's story-name validator (single source of truth); word-segment
    /// selections are grammar-checked here — the full-id pack selections
    /// (`ruleset`/`calendar_module`) are checked against the game pack in
    /// the pack stage.
    pub(super) fn validate(&self) -> Result<(), CampaignError> {
        crate::store::validate_story_name(&self.story_id)
            .map_err(|e| CampaignError::Invalid(e.to_string()))?;
        if self.name.trim().is_empty() {
            return Err(CampaignError::Invalid("story name is empty".into()));
        }
        if self.start_message.trim().is_empty() {
            return Err(CampaignError::Invalid("start message is empty".into()));
        }
        // Word-segment selections only (game slug + prompt/scene config).
        // `ruleset`/`calendar_module` carry full ids (`rule.*`/`cal.*`) and
        // are validated against the game pack in the creation pack stage
        // (T9 D2/D3) — grammar alone cannot check pack membership.
        for (field, value) in self.selections.iter() {
            if field == "ruleset" || field == "calendar_module" {
                continue;
            }
            if value.trim().is_empty() || !crate::ids::is_word_segment(value) {
                return Err(CampaignError::Invalid(format!(
                    "selection `{field}` = `{value}` invalid"
                )));
            }
        }
        Ok(())
    }
}

impl Selections {
    /// (manifest key suffix, value) pairs in stable order.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("game", self.game.as_str()),
            ("ruleset", self.ruleset.as_str()),
            ("prompt_config", self.prompt_config.as_str()),
            ("calendar_module", self.calendar_module.as_str()),
            ("scene_tracker", self.scene_tracker.as_str()),
        ]
        .into_iter()
    }
}
