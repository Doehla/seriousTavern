//! Story branches (§1.7): [`StoryBranch`] and the story-name guard
//! ([`validate_story_name`]).

use crate::store::refs::is_commit_hash_shaped;

use super::errors::StoreError;

// --- stories -------------------------------------------------------------------

/// A story-branch row (task 0003: a story IS a branch; identity = branch
/// name). Story branches are bare native branches — NOT registered in
/// `save_refs` (no registry table; enumeration via `dolt_branches()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoryBranch {
    /// Bare branch name (a §1.2 kebab-case slug).
    pub name: String,
    /// Current head commit hash of the branch (opaque pointer, §4).
    pub commit_hash: String,
}

/// Validate a story-branch name: §1.2 kebab-case slug, not reserved
/// (`main`), not in the `save.` registry-ref namespace, not
/// commit-hash shaped. Named failure (StoreError::BadStoryName).
///
/// Public (0003-T4): the campaign layer's creation-validate stage reuses
/// this as the single source of truth for story-id grammar.
pub fn validate_story_name(name: &str) -> Result<(), StoreError> {
    let ok = crate::ids::is_slug_segment(name)
        && name != "main"
        && !name.starts_with("save.")
        && !is_commit_hash_shaped(name);
    if ok {
        Ok(())
    } else {
        Err(StoreError::BadStoryName {
            raw: name.to_string(),
        })
    }
}
