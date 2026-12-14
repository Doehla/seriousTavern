//! Beliefs (§5.3): free-function DAL over the `beliefs` table +
//! insert-only `belief_evidence` side table.
//!
//! A belief is one holder's stance toward ONE anchored subject
//! (`chronicle` PK pair / `edge` / `char` / `org` / `item` / `rep` /
//! `pred`), with an optional scope anchor, a §1.6 visibility tag, and
//! an append-only evidence history (each citation carrying its own
//! provenance). Truth-vs-belief split (§5.3 L908-910): the subject is
//! a REFERENCE — truth lives in the referenced record, belief lives in
//! the holder record — so false belief stays possible.
//!
//! Stance is frozen at creation (0008-D2; the column+enum are the typed
//! seam for future §9 mutators). Retirement is a hard delete plus a
//! tombstone (same pattern as characters/orgs/edges/arcs/threads/items).
//! Believed-by QUERY views resolve over belief RECORDS, never the §4.2
//! `believed_by` JSON pointer (D4/T3-b — no sync mechanism by design).

pub mod dal;
pub mod error;
pub mod types;

pub use dal::{
    append_belief_evidence, beliefs_about_subject, beliefs_held_by_holder, create_belief,
    dangling_report, ensure_tables, evidence_for_belief, get_belief, list_beliefs, retire_belief,
    update_belief,
};
pub use error::BeliefError;
pub use types::{Belief, BeliefEvidenceLink, BeliefStance, BeliefSubject};
