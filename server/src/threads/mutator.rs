//! Thread status mutator (T11 §2.1, D1): the minimal validate+apply
//! pair that makes a thread's frozen status (§5.2, 0008-D1) writable —
//! the exact shape of [`crate::arcs::mutator`] (trigger symmetry,
//! brief §4a: all three seam triggers live).
//!
//! Lifecycle (closed set): ONLY Open → Complete | Failed | Abandoned.
//! Nothing leaves a terminal status; every other pair refuses with
//! the named [`ThreadError::IllegalTransition`] (unknown ids refuse
//! with the existing [`ThreadError::UnknownThread`] — named-refusal
//! surface, T10 precedent).
//!
//! Apply shape (T10 open/close precedent, A4-A6): guards first, then
//! ONE transaction — the status column UPDATE (via [`super::dal`]) +
//! ONE `thread.status` chronicle event (Authored, Gm-visible, scope
//! `thread`, caller-provided pass_id/step_seq/day, payload
//! `{thread_id, from, to}`) ⇒ commit; ANY mid-unit failure aborts
//! (the row stays put, no event lands). No wall clock anywhere: day
//! and addressing are always caller-supplied.
//!
//! Scope note (brief §2.1): the §9 request/journal wiring stays OUT
//! — these ship as harness-callable units (T9-apply style), the
//! same class as T9's notify-not-gate deviation.

use crate::chronicle::{self, ChronicleRecord, Provenance};
use crate::ids::EntityId;
use crate::store::{Store, StoreError};
use crate::visibility::Visibility;

use super::dal::{self, get_thread};
use super::error::ThreadError;
use super::types::{Thread, ThreadStatus};

// --- event identity (T10 OPEN_RTYPE style) ---------------------------------------

/// The scope word for thread status events (T10 `chapter` precedent —
/// a §1.2 word segment; passes record.rs `valid_segment`).
const THREAD_SCOPE: &str = "thread";

/// The status-change rtype (T10 `chapter.open`/`chapter.close`
/// precedent — grammar valid per record.rs `valid_rtype`: exactly one
/// dot separating two word segments, the same shape §5.2 registers
/// for `thread.progress`). Kept module-private like T10's; later T11
/// sessions query the literal `"thread.status"`.
const THREAD_STATUS_RTYPE: &str = "thread.status";

// --- validate (pure refusal surface; no writes) -----------------------------------

/// Validate a proposed thread status transition WITHOUT writing: the
/// domain gate + unknown-row refusal first (named errors), then
/// transition legality — ONLY Open → Complete | Failed | Abandoned
/// is legal (brief §2.1, D1: nothing leaves a terminal status).
/// Returns the thread's CURRENT status on success (the apply path
/// needs it for the event's `from` token).
pub fn validate_thread_status(
    store: &Store,
    id: &EntityId,
    to: &ThreadStatus,
) -> Result<ThreadStatus, ThreadError> {
    if id.domain() != "thread" {
        return Err(ThreadError::BadThreadId {
            raw: id.as_str().to_string(),
        });
    }
    let current = get_thread(store, id, None)?.ok_or_else(|| ThreadError::UnknownThread {
        id: id.as_str().to_string(),
    })?;
    let legal = current.status == ThreadStatus::Open
        && matches!(
            to,
            ThreadStatus::Complete | ThreadStatus::Failed | ThreadStatus::Abandoned
        );
    if !legal {
        return Err(ThreadError::IllegalTransition {
            id: id.as_str().to_string(),
            from: current.status.as_str().to_string(),
            to: to.as_str().to_string(),
        });
    }
    Ok(current.status)
}

// --- apply (ONE txn: row UPDATE + ONE event) --------------------------------------

/// Apply a legal thread status transition as ONE unit: validate
/// (guards first, T10 precedent), then ONE transaction — the status
/// column UPDATE + the ONE `thread.status` chronicle event ⇒ commit.
/// ANY mid-unit failure aborts (no partial transition: the row keeps
/// its current status AND no event lands) and returns the named
/// error. `day`/`pass_id`/`step_seq` are caller-supplied (no wall
/// clock). Returns the updated thread (read back after commit).
pub fn apply_thread_status(
    store: &Store,
    id: &EntityId,
    to: &ThreadStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<Thread, ThreadError> {
    let from = validate_thread_status(store, id, to)?;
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
    get_thread(store, id, None)?.ok_or_else(|| ThreadError::UnknownThread {
        id: id.as_str().to_string(),
    })
}

/// The transaction body: the status UPDATE + the ONE chronicle event.
/// Any failure rolls the whole unit back — the atomicity test drives
/// this via the REAL chronicle duplicate-id channel (T10 precedent).
fn run_status_unit(
    store: &Store,
    id: &EntityId,
    from: &ThreadStatus,
    to: &ThreadStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ThreadError> {
    dal::set_status(store, id, to)?;
    append_status_record(store, id, from, to, day, pass_id, step_seq)
}

/// Build + append the ONE status-change chronicle record (T10
/// `append_chapter_record` precedent): rtype `thread.status`,
/// provenance Authored (player/GM narrative act), visibility Gm,
/// scope `thread`, day = the CALLER-SUPPLIED day (no derived boundary
/// here), payload `{thread_id, from, to}` (status tokens verbatim).
/// Chronicle duplicate-id protection rides [`chronicle::append`]'s
/// pre-check (the atomicity test's REAL failure channel); refusals
/// flatten into [`ThreadError::Store`] with the message verbatim
/// (fail-loud, never silent).
fn append_status_record(
    store: &Store,
    id: &EntityId,
    from: &ThreadStatus,
    to: &ThreadStatus,
    day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ThreadError> {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: THREAD_SCOPE.to_string(),
        rtype: THREAD_STATUS_RTYPE.to_string(),
        payload: serde_json::json!({
            "thread_id": id.as_str(),
            "from": from.as_str(),
            "to": to.as_str(),
        }),
        visibility: Visibility::Gm,
        provenance: Provenance::Authored,
    };
    chronicle::append(store, &record).map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ThreadError::Store(e),
        other => ThreadError::Store(StoreError::Sql(format!(
            "chronicle refused thread status append for `{}`: {other}",
            id.as_str()
        ))),
    })
}

/// The commit message: derives from addressing + thread id ALONE —
/// deterministic, no wall clock (T10 `commit_message` precedent).
fn commit_message(id: &EntityId, pass_id: &str, step_seq: usize) -> String {
    format!(
        "{THREAD_STATUS_RTYPE} {} {}#{}",
        id.as_str(),
        pass_id,
        step_seq
    )
}
