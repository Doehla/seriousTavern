//! Arc status mutator (T11 §2.1, A4/R2): the minimal validate+apply
//! pair that makes an arc's frozen status (§5.1, 0008-D2) writable —
//! "mutations are events" in its smallest form.
//!
//! Lifecycle (closed set): ONLY Proposed/Active → Resolved |
//! Abandoned. Nothing leaves Resolved/Abandoned (no re-resolve);
//! every other pair refuses with the named
//! [`ArcError::IllegalTransition`] (unknown ids refuse with the
//! existing [`ArcError::UnknownArc`] — named-refusal surface, T10
//! precedent).
//!
//! Apply shape (T10 open/close precedent, A4-A6): guards first, then
//! ONE transaction — the status column UPDATE (via [`super::dal`]) +
//! ONE `arc.status` chronicle event (Authored, Gm-visible, scope
//! `arc`, caller-provided pass_id/step_seq/day, payload
//! `{arc_id, from, to}`) ⇒ commit; ANY mid-unit failure aborts (the
//! row stays put, no event lands). No wall clock anywhere: day and
//! addressing are always caller-supplied.
//!
//! Scope note (brief §2.1): the §9 request/journal wiring stays OUT
//! — these ship as harness-callable units (T9-apply style), the
//! same class as T9's notify-not-gate deviation.

use crate::chronicle::{self, ChronicleRecord, Provenance};
use crate::ids::EntityId;
use crate::store::{Store, StoreError};
use crate::visibility::Visibility;

use super::dal::{self, get_arc};
use super::error::ArcError;
use super::types::{Arc, ArcStatus};

// --- event identity (T10 OPEN_RTYPE style) ---------------------------------------

/// The scope word for arc status events (T10 `chapter` precedent —
/// a §1.2 word segment; passes record.rs `valid_segment`).
const ARC_SCOPE: &str = "arc";

/// The status-change rtype (T10 `chapter.open`/`chapter.close`
/// precedent — grammar valid per record.rs `valid_rtype`: exactly one
/// dot separating two word segments). Kept module-private like T10's;
/// later T11 sessions query the literal `"arc.status"`.
const ARC_STATUS_RTYPE: &str = "arc.status";

// --- validate (pure refusal surface; no writes) -----------------------------------

/// Validate a proposed arc status transition WITHOUT writing: the
/// domain gate + unknown-row refusal first (named errors), then
/// transition legality — ONLY Proposed/Active → Resolved | Abandoned
/// is legal (brief §2.1: no re-resolve, nothing leaves a terminal
/// status). Returns the arc's CURRENT status on success (the apply
/// path needs it for the event's `from` token).
pub fn validate_arc_status(
    store: &Store,
    id: &EntityId,
    to: &ArcStatus,
) -> Result<ArcStatus, ArcError> {
    if id.domain() != "arc" {
        return Err(ArcError::BadArcId {
            raw: id.as_str().to_string(),
        });
    }
    let current = get_arc(store, id, None)?.ok_or_else(|| ArcError::UnknownArc {
        id: id.as_str().to_string(),
    })?;
    let legal = matches!(current.status, ArcStatus::Proposed | ArcStatus::Active)
        && matches!(to, ArcStatus::Resolved | ArcStatus::Abandoned);
    if !legal {
        return Err(ArcError::IllegalTransition {
            id: id.as_str().to_string(),
            from: current.status.as_str().to_string(),
            to: to.as_str().to_string(),
        });
    }
    Ok(current.status)
}

// --- apply (ONE txn: row UPDATE + ONE event) --------------------------------------

/// Apply a legal arc status transition as ONE unit: validate (guards
/// first, T10 precedent), then ONE transaction — the status column
/// UPDATE + the ONE `arc.status` chronicle event ⇒ commit. ANY
/// mid-unit failure aborts (no partial transition: the row keeps its
/// current status AND no event lands) and returns the named error.
/// `day`/`pass_id`/`step_seq` are caller-supplied (no wall clock).
/// Returns the updated arc (read back after commit).
pub fn apply_arc_status(
    store: &Store,
    id: &EntityId,
    to: &ArcStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<Arc, ArcError> {
    let from = validate_arc_status(store, id, to)?;
    store.begin()?;
    // Run the unit; ANY failure rolls the whole thing back
    // (best-effort ROLLBACK — the named error is what the caller
    // sees; T10 open/close precedent).
    let result = run_status_unit(store, id, &from, to, day, pass_id, step_seq);
    if result.is_err() {
        let _ = store.abort();
    }
    result?;
    store.commit(&commit_message(id, pass_id, step_seq))?;
    get_arc(store, id, None)?.ok_or_else(|| ArcError::UnknownArc {
        id: id.as_str().to_string(),
    })
}

/// The transaction body: the status UPDATE + the ONE chronicle event.
/// Any failure rolls the whole unit back — the atomicity test drives
/// this via the REAL chronicle duplicate-id channel (T10 precedent).
fn run_status_unit(
    store: &Store,
    id: &EntityId,
    from: &ArcStatus,
    to: &ArcStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ArcError> {
    dal::set_status(store, id, to)?;
    append_status_record(store, id, from, to, day, pass_id, step_seq)
}

/// Build + append the ONE status-change chronicle record (T10
/// `append_chapter_record` precedent): rtype `arc.status`, provenance
/// Authored (player/GM narrative act), visibility Gm, scope `arc`,
/// day = the CALLER-SUPPLIED day (no derived boundary here), payload
/// `{arc_id, from, to}` (status tokens verbatim). Chronicle
/// duplicate-id protection rides [`chronicle::append`]'s pre-check
/// (the atomicity test's REAL failure channel); refusals flatten
/// into [`ArcError::Store`] with the message verbatim (fail-loud,
/// never silent).
fn append_status_record(
    store: &Store,
    id: &EntityId,
    from: &ArcStatus,
    to: &ArcStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ArcError> {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: ARC_SCOPE.to_string(),
        rtype: ARC_STATUS_RTYPE.to_string(),
        payload: serde_json::json!({
            "arc_id": id.as_str(),
            "from": from.as_str(),
            "to": to.as_str(),
        }),
        visibility: Visibility::Gm,
        provenance: Provenance::Authored,
    };
    chronicle::append(store, &record).map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ArcError::Store(e),
        other => ArcError::Store(StoreError::Sql(format!(
            "chronicle refused arc status append for `{}`: {other}",
            id.as_str()
        ))),
    })
}

/// The commit message: derives from addressing + arc id ALONE —
/// deterministic, no wall clock (T10 `commit_message` precedent).
fn commit_message(id: &EntityId, pass_id: &str, step_seq: usize) -> String {
    format!(
        "{ARC_STATUS_RTYPE} {} {}#{}",
        id.as_str(),
        pass_id,
        step_seq
    )
}
