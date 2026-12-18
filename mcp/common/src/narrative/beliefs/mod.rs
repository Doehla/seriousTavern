//! Beliefs DAL surface — READ-ONLY port (0011-T2).
//!
//! The read slice of the server's `beliefs` module: row parsing, the
//! audience-filtered getters/listers, subject/holder queries, and the
//! evidence side-table reads. Write-side surface (create / update /
//! retire / gates / evidence append / dangling report) stays with the
//! harness; this crate only ever reads.

mod dal;
mod error;
mod types;

pub use dal::{
    beliefs_about_subject, beliefs_held_by_holder, evidence_for_belief, get_belief, list_beliefs,
};
pub use error::BeliefError;
pub use types::{Belief, BeliefEvidenceLink, BeliefStance, BeliefSubject};
