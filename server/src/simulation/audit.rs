//! Audit resolver (0010-T12 S3; spec §7.6:1703-1712, AC7 leg 3): the
//! read-only drill that resolves a simulated delta's chronicle row back
//! to its full provenance chain — the (pass_id, step_seq) origin, the
//! journaled model observation that produced it, and the evidence refs
//! that cite it.
//!
//! # Contract (F6(a): read-only drill, zero schema change)
//!
//! [`resolve_audit`] takes a chronicle row id (the `{pass_id}#{step_seq}`
//! grammar — the record_ref_id mirror, recall/retrieval.rs) and resolves:
//!
//! * legs 0/1 — the row itself, reporting its stored (pass_id, step_seq),
//!   day, rtype, and provenance verbatim (the row IS the delta's
//!   authorization record; the stored cells — never the id string — are
//!   the authority for the origin);
//! * leg 2 — the journaled model observation for that (pass_id, step_seq)
//!   ([`Journal::lookup`]; `None` when the row was not produced by a
//!   journaled model call — e.g. hand-appended or corrective rows);
//! * leg 3 — the `belief_evidence` rows citing that (pass_id, step_seq),
//!   ordered by (belief_id, seq) for determinism (the existing "evidence
//!   ids" shape the propagation pass writes, bookkeeping.rs A8).
//!
//! The drill is mechanical: it resolves ANY row (the trail reports the
//! provenance verbatim; callers audit simulated deltas by convention —
//! the gate, not the drill, owns the simulated-only policy). Library-only
//! (F6(a)/P4: no HTTP/MCP surface — Phase 7), no wall clock (journal
//! timestamps were stamped at append time by the injected clock), no new
//! tables, no writes of any kind.

use doltlite::Value;
use serde::Serialize;

use crate::flow::{Journal, JournalError, JournalRecord};
use crate::store::{Store, StoreError};

// --- trail shape ---------------------------------------------------------------

/// One evidence ref citing a delta row — the `belief_evidence` side
/// table shape (belief_id, seq, provenance): the existing "evidence
/// ids" shape the propagation pass writes (bookkeeping.rs A8).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EvidenceRef {
    /// Belief the evidence supports.
    pub belief_id: String,
    /// Per-belief evidence sequence (insert-only D3 side table).
    pub seq: i64,
    /// Evidence provenance token (closed set: observed/simulated/authored).
    pub provenance: String,
}

/// The full audit trail for one chronicle row: the three acceptance
/// legs in one value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditTrail {
    /// Chronicle row id (`{pass_id}#{step_seq}` grammar) as stored.
    pub row_id: String,
    /// Origin pass id (leg 1) — the row's stored cell, verbatim.
    pub pass_id: String,
    /// Origin step index (leg 1) — the row's stored cell, verbatim.
    pub step_seq: usize,
    /// Simulated day the row belongs to.
    pub day: i64,
    /// Row type (rtype) as stored.
    pub rtype: String,
    /// Row provenance token as stored (observed/simulated/authored).
    pub provenance: String,
    /// Leg 2: the journaled model observation for (pass_id, step_seq),
    /// if the pass journaled one (`None` ⇒ no journaled call produced
    /// the row).
    pub observation: Option<JournalRecord>,
    /// Leg 3: evidence refs citing (pass_id, step_seq), ordered by
    /// (belief_id, seq); empty when nothing cites the row.
    pub evidence: Vec<EvidenceRef>,
}

// --- errors (hand-rolled; named-reason house rule) ------------------------------

/// Why an audit drill was refused (hand-rolled; JournalError/
/// StoreError wrapping per the JournalError precedent, no thiserror).
#[derive(Debug)]
pub enum AuditError {
    /// No chronicle row carries the id.
    NotFound { row_id: String },
    /// Store layer failed (including malformed cells in the resolved
    /// row — store-level data bugs, named and never silent).
    Store(StoreError),
    /// The journal sidecar for the origin pass could not be read.
    Journal(JournalError),
}

impl std::fmt::Display for AuditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { row_id } => {
                write!(f, "no chronicle row with id `{row_id}`")
            }
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Journal(e) => write!(f, "journal error: {e}"),
        }
    }
}

impl std::error::Error for AuditError {}

// --- the drill ------------------------------------------------------------------

/// Resolve one chronicle row's audit trail (the read-only drill;
/// legs 0/1 = the row's stored origin, leg 2 = the journaled
/// observation, leg 3 = the citing evidence refs).
pub fn resolve_audit(
    store: &Store,
    journal: &Journal,
    row_id: &str,
) -> Result<AuditTrail, AuditError> {
    let bad_cell = |col: &str| {
        AuditError::Store(StoreError::Sql(format!(
            "audit drill: row `{row_id}` cell `{col}` is missing or malformed"
        )))
    };

    // Legs 0/1: the row itself → (pass_id, step_seq) origin.
    let rows = store
        .query(
            "SELECT id, pass_id, step_seq, day, type, provenance \
             FROM chronicle WHERE id = ?",
            &[Value::Text(row_id.to_string())],
        )
        .map_err(AuditError::Store)?;
    let row = rows
        .into_iter()
        .next()
        .ok_or_else(|| AuditError::NotFound {
            row_id: row_id.to_string(),
        })?;
    let text = |i: usize, col: &str| -> Result<String, AuditError> {
        row.get(i)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| bad_cell(col))
    };
    let int = |i: usize, col: &str| -> Result<i64, AuditError> {
        row.get(i)
            .and_then(|v| v.as_i64())
            .ok_or_else(|| bad_cell(col))
    };
    let stored_id = text(0, "id")?;
    let pass_id = text(1, "pass_id")?;
    let step_seq = usize::try_from(int(2, "step_seq")?).map_err(|_| {
        AuditError::Store(StoreError::Sql(format!(
            "audit drill: row `{row_id}` step_seq is negative"
        )))
    })?;
    let day = int(3, "day")?;
    let rtype = text(4, "type")?;
    let provenance = text(5, "provenance")?;

    // Leg 2: the journaled observation (None ⇒ no journaled call).
    let observation = journal
        .lookup(&pass_id, step_seq)
        .map_err(AuditError::Journal)?;

    // Leg 3: evidence refs citing the origin (deterministic order).
    let evidence_rows = store
        .query(
            "SELECT belief_id, seq, provenance FROM belief_evidence \
             WHERE pass_id = ? AND step_seq = ? ORDER BY belief_id, seq",
            &[
                Value::Text(pass_id.clone()),
                Value::Integer(step_seq as i64),
            ],
        )
        .map_err(AuditError::Store)?;
    let mut evidence = Vec::new();
    for row in evidence_rows {
        let bad = |col: &str| {
            AuditError::Store(StoreError::Sql(format!(
                "audit drill: evidence row for `{row_id}` has a malformed `{col}` cell"
            )))
        };
        evidence.push(EvidenceRef {
            belief_id: row
                .get(0)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| bad("belief_id"))?,
            seq: row
                .get(1)
                .and_then(|v| v.as_i64())
                .ok_or_else(|| bad("seq"))?,
            provenance: row
                .get(2)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| bad("provenance"))?,
        });
    }

    Ok(AuditTrail {
        row_id: stored_id,
        pass_id,
        step_seq,
        day,
        rtype,
        provenance,
        observation,
        evidence,
    })
}
