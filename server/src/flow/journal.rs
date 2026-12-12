//! Journal sidecar — SHAPE only (§9.2 item 3; wiring = Phase 5 stub).

// --- journal sidecar SHAPE only (§9.2 item 3; wiring = Phase 5 stub) ------------

/// Journal record shape (§9.2 item 3): one per model observation,
/// append-only sidecar under the shared content-hash-keyed journal root
/// (§1.3). Phase 5 appends these and re-injects
/// recorded outputs on replay instead of re-invoking models.
#[derive(Debug, Clone, PartialEq)]
pub struct JournalRecord {
    /// Pass id the observation belongs to.
    pub pass_id: String,
    /// 0-based step index of the call.
    pub step_seq: usize,
    /// Profile that served the call.
    pub profile_id: String,
    /// Hash of the call input.
    pub input_hash: String,
    /// Recorded model output.
    pub output: serde_json::Value,
    /// Model identifier.
    pub model: String,
    /// Deterministic timestamp string (Phase 5 supply).
    pub timestamp: String,
}

/// Stub: always None in Phase 1 (no journal I/O); Phase 5 returns recorded
/// outputs for replay re-injection (§9.2 item 3).
pub fn journal_lookup(_pass_id: &str, _step_seq: usize) -> Option<JournalRecord> {
    None
}
