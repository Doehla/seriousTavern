//! DoltLite-backed campaign store: versioned state, refs, and the
//! stage-then-commit checkpoint barrier (§1.7, §9.2).
//!
//! # Single-writer contract
//!
//! One [`Store`] per campaign file per process. Enforcement is type-level:
//! [`Store`] owns a `doltlite::Connection`, which is `Send + !Sync` — a store
//! can move between threads but `Arc<Store>` is not `Sync`, so accidental
//! cross-thread sharing is a compile error. Across processes, DoltLite's
//! byte-range file locks plus `busy_timeout` refuse competing writers.
//! Phase 1 is single-process (architecture.md); no runtime locks here.
//!
//! # Stage-then-commit (§9.2)
//!
//! *staged* = SQL transaction ([`Store::begin`]) + row effects
//! ([`Store::apply_write`]); *committed* = [`Store::checkpoint`] at a barrier
//! (`dolt_add('-A')` + `dolt_commit`, which commits the SQL transaction and
//! opens a new one — durable when it returns). A failed pass never reaches a
//! barrier: [`Store::abort`] (ROLLBACK) discards row edits *and* staging
//! (spike-verified), so no rollback surgery is needed.
//!
//! # Identity
//!
//! Replay identity is **content hashes** (`dolt_hashof_table`, history
//! independent), recorded at the barrier against the new commit rev. Commit
//! hashes are opaque pointers for ref bookkeeping only — never identity (§4).

//!
//! Split by concern: format (version guard), errors, stories (branches),
//! writes (row effects + guards), scope (§3.3 hierarchy tables/queries),
//! lore (§3.1 two-tier lore tables/queries + static-immutability guard),
//! event (§3.5/§3.6 event tables/CRUD + dangling report),
//! db (the [`Store`] impl); executor and refs remain public submodules. The
//! public surface is unchanged: everything below is re-exported here exactly
//! as the former flat `store/mod.rs` exposed it.

pub mod executor;
pub mod refs;

mod db;
mod errors;
mod event;
mod format;
mod lore;
mod scope;
mod stories;
mod writes;

pub use db::Store;
pub use errors::StoreError;
pub use event::{
    EventError, EventRecord, EventStatus, ResourceReq, create_event, dangling_report, delete_event,
    get_event, list_events_scheduled_between, update_event,
};
pub use format::{FORMAT_VERSION, FormatInfo, probe_format};
pub use lore::{LoreError, LoreKindDecl, LoreRecord, LoreTier};
// The lore write/query API carries §1.6 visibility tags; re-export the
// shared type so the store surface is self-contained (chronicle precedent).
pub use crate::visibility::Visibility;
pub use scope::{ScopeError, ScopeInstance, ScopeKindDecl};
pub use stories::{StoryBranch, validate_story_name};
pub use writes::{CheckpointInfo, StoreWrite, WriteOp};
