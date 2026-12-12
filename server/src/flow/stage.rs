//! Stages and passes (§9.1): named steps over a typed pass context.

use super::effect::Effect;
use super::outcome::FlowError;

// --- stages & passes ---------------------------------------------------------

/// Pure stage: context in, (new context, effects out). Err = named failure.
pub type StageFn<C> = fn(&C) -> Result<(C, Vec<Effect>), FlowError>;

/// One named step of a pass (§9.1); `Stage` exists only to name the step.
pub struct Stage<C> {
    /// Stable step name (failure reports name it, §9.1).
    pub name: &'static str,
    /// Pure stage body.
    pub run: StageFn<C>,
}

/// Ordered sequence of named stages over one typed context (§9.1).
pub struct Pass<C> {
    /// Pass name (informational; event ids come from pass_id + step_seq).
    pub name: &'static str,
    /// Stages in execution order; `step_seq` = index in this vector.
    pub stages: Vec<Stage<C>>,
}
