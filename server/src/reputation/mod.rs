//! Reputation (§5.4): free-function DAL over the `rep` table — one
//! holder's standing toward a viewing faction, with a §1.6 visibility
//! tag. Standing is DERIVED, never stored (0008-D3): delta history
//! rides the EXISTING `chronicle` append path as `rep.standing`
//! events (§5.4 L948-952 "no hidden counter the log cannot explain"),
//! and [`standing_of`] projects the honest unclamped sum at the
//! read boundary (fail-loud on corrupt payloads — 0008-D4; threads
//! progress precedent). NO rep_delta table.
//!
//! One LIVE record per (holder, faction) pair, write-time enforced
//! (D1); retired-pair re-record takes a fresh slug (§1.2: retired
//! ids never reused). Retirement is a hard delete plus a tombstone
//! (beliefs precedent — history survives in the chronicle). Holder
//! (`char.*`/`org.*`) and faction (`org.*`) are liveness-gated at
//! write, with unknown vs retired named distinctly.

pub mod dal;
pub mod error;
pub mod types;

pub use dal::{
    create_rep, dangling_report, ensure_tables, get_rep, list_by_faction, list_by_holder,
    retire_rep, standing_of,
};
pub use error::RepError;
pub use types::{Rep, StandingDelta, StandingSegment, StandingView};
