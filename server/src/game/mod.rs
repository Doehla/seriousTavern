//! Game content packs (task 0006-T8, §3 content source).
//!
//! A game directory is a manifest (`game.json`) plus JSON content files
//! (calendar/lore/rules/events/scope, plus the T7 baseline entity files
//! characters/orgs/items). The loader here is thin and
//! store-free by construction: it parses the directory into typed,
//! validated content ([`GamePack`]) and attaches a content hash and a
//! one-pass dangling-ref report. T9 reads a selected pack once at story
//! creation and materializes it into the story's store.

pub mod errors;
pub mod loader;
pub mod types;

pub use errors::GameError;
pub use loader::{LoadedPack, load_game_pack};
pub use types::{
    CharRec, EntryRec, EventRec, GamePack, InstanceRec, ItemRec, KindRec, LoreRec, ModuleRec,
    OrgRec, ResourceReqRec, StockRec,
};
