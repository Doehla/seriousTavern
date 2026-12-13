//! Character records (§4.1): the two-layer character model — immutable
//! baseline archetypes vs campaign-created mutable records — over a
//! single `characters` table, plus the two-pass dangling-ID policy
//! (§1.2) applied to character references.
//!
//! # Layout decision (mirrors rules/, 2026-12-12)
//!
//! State access lives IN this module: `characters/` owns ALL character
//! DDL + SQL + ref resolution (its own DAL over [`Store`], tombstone.rs
//! style). The tables live in the same DoltLite store as everything
//! else; the store only knows the module for lifecycle wiring
//! ([`crate::store::db`] calls [`ensure_tables`] on create/open).
//!
//! # Model (§4.1 / task 0007-T2 decision D1)
//!
//! * **One table, two layers** distinguished by the `provenance`
//!   column — the lore static/evolving-tier analogy (§3.1):
//!   * `baseline` rows are packaged character archetypes: immutable,
//!     read-only content materialized into stories at creation (T8).
//!     Not mutable records — content, like baseline rule modules. Every
//!     update path refuses them ([`CharacterError::ImmutableBaseline`]);
//!     [`create_character`] and [`retire_character`] are the only
//!     baseline-row lifecycle ops at this layer.
//!   * `campaign` rows are the single canonical mutable record for that
//!     character in that game ("one record, no dual records" §4.1).
//! * **References, not duplication** (§1.1): a campaign record's
//!   `archetype_ref` names its baseline archetype by stable id. Reads
//!   compose the tiers — immutable field groups from the archetype,
//!   campaign-stored keys override, `secrets` concatenate
//!   archetype-then-campaign (shallow merge at the top-level JSON
//!   key level). No stored second copies anywhere; a dangling ref is a
//!   named error on read.
//! * **Visibility-tagged secrets** (§1.6): every `body.secrets` entry
//!   carries its own `gm`/`player` tag. Reads filter by audience
//!   ([`Visibility::visible_to_audience`]; `None` = GM view, no
//!   filtering). GM-only secrets are present and tagged at rest, never
//!   absent by omission (§1.1).
//! * **Stats interlock with rules** (§4.1): `stats` maps `rule.tracker.*`
//!   ids to numbers (write-time gate: EntityId grammar + domain/kind
//!   check); empty object when no rule module is selected.
//! * **References are gated twice** (§1.2): create-time named refusals
//!   (archetype must resolve to a LIVE baseline row; location must
//!   resolve to a live scope instance) and a load-time
//!   [`dangling_report`] (two-pass: load all → resolve refs → report
//!   unresolved, retired ≠ missing via [`crate::tombstone`]).
//! * **Asset assignments are state** (§4.5–§4.6, task 0007-T6):
//!   avatar/portrait/voice-sample assignments live on the character
//!   record as bare content hashes (64-char lowercase hex sha256)
//!   referencing files at the shared asset root — no second storage
//!   mechanism for pixels/audio, no asset index table (grammar-only
//!   validation; see [`dal`] module docs for the D2 rationale). They
//!   enter NO dangling report: grammar-valid by construction, with no
//!   retirement semantics for assets.

mod dal;
mod error;
mod types;

pub use dal::{
    create_character, dangling_report, ensure_tables, get_character, list_characters,
    retire_character, update_assets, update_body_fields, update_state, update_stats,
};
pub use error::CharacterError;
pub use types::{CharacterRecord, Provenance};
