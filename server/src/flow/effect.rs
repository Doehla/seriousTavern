//! Effect values a stage returns (§9.1); payloads stay opaque so T3/T4/T6
//! can evolve their schemas without reworking the runner (§2).

// --- effects (values; §9.1) ---------------------------------------------------

/// Recorded model-call value (§9.1); never executed in Phase 1 — collected
/// into [`Outcome::Success`] and journaled in Phase 5 (§9.2 item 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCallEffect {
    /// Profile that would serve the call.
    pub profile_id: String,
    /// Hash of the call input (replay identity keys on content, §9.2).
    pub input_hash: String,
    /// Model identifier.
    pub model: String,
}

/// One effect value a stage returns (§9.1). The runner routes by variant tag
/// only; payloads stay opaque so T3/T4/T6 can evolve their schemas without
/// reworking the runner (§2).
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Model call: recorded as a value, never executed (Phase 1).
    ModelCall(ModelCallEffect),
    /// Store write: opaque payload; the T3 executor interprets it.
    StoreWrite(serde_json::Value),
    /// Asset emission: opaque payload; the T6 executor interprets it.
    EmitAsset(serde_json::Value),
    /// Pause request: the runner honors it with a Paused outcome (§9.1 —
    /// pause/approval first-class, not special cases). Stages must emit it
    /// as their LAST effect: the runner pauses immediately, so any effects
    /// following it in the same step are dropped.
    RequestApproval {
        /// Why the pass needs approval.
        reason: String,
    },
}
