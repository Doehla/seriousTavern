//! Reputation DAL surface — READ-ONLY port (0011-T2).
//!
//! The read slice of the server's `reputation` module: row parsing, the
//! audience-filtered getters/listers, and the derived standing projection
//! (chronicle delta sums + per-delta evidence liveness). The tombstone
//! lookup is inlined (the server's `tombstone::get` is a plain query).
//! Write-side surface (create / retire / gates / dangling report) stays
//! with the harness; this crate only ever reads.

mod dal;
mod error;
mod types;

pub use dal::{get_rep, list_by_faction, list_by_holder, standing_of};
pub use error::RepError;
pub use types::{Rep, StandingDelta, StandingSegment, StandingView};
