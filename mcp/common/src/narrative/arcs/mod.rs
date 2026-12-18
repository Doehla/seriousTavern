//! Arcs DAL surface — READ-ONLY port (0011-T2).
//!
//! The read slice of the server's `arcs` module: row parsing (stakes /
//! participants / linked-events JSON columns) and the audience-filtered
//! getters/listers. Write-side surface (create / update / retire / gates
//! / dangling report) stays with the harness; this crate only ever reads.

mod dal;
mod error;
mod types;

pub use dal::{get_arc, list_arcs};
pub use error::ArcError;
pub use types::{Arc, ArcStatus, LinkedEventRef};
