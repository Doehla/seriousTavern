//! Minimal §9 flow runner (docs/game_system.md §9.1–9.3): named stages over
//! a typed pass context, one shared executed path for run/resume/recover,
//! deterministic `(pass_id, step_seq)` event ids. No plugin registries, no
//! dynamic dispatch, no hidden scheduling (§9.3).
//!
//! Split along §9 concerns: stages & passes, effect values, the executor
//! seam, outcomes/lifecycle/errors, the runner, and the journal sidecar.
//! The public surface is unchanged: everything below is re-exported here
//! exactly as the former flat `flow.rs` exposed it.

mod effect;
mod executor;
mod journal;
mod outcome;
mod runner;
mod stage;

#[cfg(test)]
mod tests;

pub use effect::{Effect, ModelCallEffect};
pub use executor::EffectExecutor;
pub use journal::{
    BadReason, DiscardedObservation, GmDisposition, Journal, JournalError, JournalRecord,
    ReplayDecision, gm_disposition, journal_lookup, load_bearing, replay_decision,
};
pub use outcome::{Checkpoint, Failure, FlowError, Lifecycle, Outcome};
pub use runner::{recover, recover_journal, resume, resume_journal, run, run_journal};
pub use stage::{Pass, Stage, StageFn};
