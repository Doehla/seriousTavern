//! The effect executor seam: one trait, real executors plug in later.

use super::effect::Effect;
use super::outcome::FlowError;

// --- executor seam -------------------------------------------------------------

/// Effect executor seam (T3/T6 plug in real executors; same trait, new impl).
/// One method in Phase 1 — T3 adds a restore hook when the store exists (OQ-3).
pub trait EffectExecutor {
    /// Perform one effect. Err ⇒ the pass fails at this step.
    fn execute(&mut self, pass_id: &str, step_seq: usize, effect: &Effect)
    -> Result<(), FlowError>;

    /// Restore hook (T3, OQ-2/OQ-3 ruling): [`crate::flow::recover`] calls
    /// this before replaying a failed pass — truncate divergent state so
    /// replay starts from the pass's checkpoint (§9.2). Default no-op keeps
    /// runners and test executors unchanged; `DoltStoreExecutor` overrides
    /// (abort stale txn + rewind to the checkpoint ref).
    fn restore(&mut self, _pass_id: &str) -> Result<(), FlowError> {
        Ok(())
    }
}
