//! Story creation on the shared store (§1.3–1.4, task 0003).
//!
//! One version-controlled database (`stories.doltlite`) holds the baseline on
//! `main` (bootstrap) and every story as a branch cut from it. Creation is one
//! §9 pass (pack → branch → validate → apply) whose apply step writes per-story
//! manifest rows and seeds the chronicle opening record (`create#0`) on the
//! story branch. Failed passes clean up their branch (story identity = branch;
//! no registry table).
//!
//! Split by concern: errors (+ shared helpers), baseline fixtures, creation
//! input, manifest access, shared bootstrap, story creation flow. The public
//! surface is unchanged: everything below is re-exported here exactly as the
//! former flat `campaign.rs` exposed it.

// `Store` wraps doltlite's single-writer connection (Send, not Sync);
// wrapping it in `Arc` is deliberate so the creation driver can hand the
// store out while keeping ownership — the store is moved, never shared
// across threads.
#![allow(clippy::arc_with_non_send_sync)]

mod baseline;
mod bootstrap;
mod creation;
mod errors;
mod manifest;
mod story;
mod story_materialize;

pub use baseline::{Baseline, BaselineEntity, Opening, Selections};
pub use bootstrap::{
    BootstrapInfo, SharedRoots, bootstrap, ensure_shared_roots, write_content_file,
    write_shared_asset, write_shared_journal,
};
pub use creation::CreationInput;
pub use errors::{CampaignError, sha256_hex};
pub use manifest::{manifest_get, set_manifest};
pub use story::{CREATION_PASS_ID, CreatedStory, create_story};
