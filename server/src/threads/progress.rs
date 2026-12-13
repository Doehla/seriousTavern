//! Progress clock (D3, §5.2 L856-866): the shared strict increment
//! parser, the append-side gate, and the authoritative derived
//! projection. The clock is DERIVED — `filled` is summed from
//! `thread.progress` chronicle records, never stored (0008-D3: no
//! hidden mutable counter).
//!
//! Both boundaries share ONE strict parser ([`parse_progress_payload`],
//! 0008-D4 fail-loud): the append side refuses malformed records
//! BEFORE they ride the chronicle, and the projection refuses the
//! WHOLE clock view on any malformed payload — never silently
//! under-count.

use crate::chronicle::{self, ChronicleRecord};
use crate::ids::EntityId;
use crate::store::Store;
use doltlite::Value;

use super::dal;
use super::error::ThreadError;
use super::types::{ClockSegment, ClockView, ProgressIncrement};

/// The chronicle rtype that carries thread-progress increments.
const PROGRESS_RTYPE: &str = "thread.progress";

// --- shared strict parser (0008-D4) ----------------------------------------------

/// Parse one `thread.progress` increment payload (§5.2 L858-864):
/// strict JSON `{"thread":"thread.<slug>","segments":<integer>,
/// "evidence":<string>}`. Extra keys are tolerated (T1 INFO-3
/// precedent). Refusals, all named:
///
/// * [`ThreadError::BadProgressPayload`] — not a JSON object, a
///   missing/wrong-typed `segments` (must be an integer) or `evidence`
///   (must be a string), or a ZERO `segments` count (zero explains
///   nothing; negative is a compensating correction — "never rewriting
///   the log", §5.2 L860-862).
/// * [`ThreadError::BadProgressThread`] — `thread` missing, not a
///   string, or not a `thread.*` id.
///
/// Shared by BOTH boundaries (append gate + projection); corrupt
/// payloads never skip silently (0008-D4).
pub(crate) fn parse_progress_payload(
    value: &serde_json::Value,
) -> Result<ProgressIncrement, ThreadError> {
    let obj = value
        .as_object()
        .ok_or_else(|| ThreadError::BadProgressPayload {
            raw: value.to_string(),
        })?;
    let thread_raw = obj.get("thread").and_then(|v| v.as_str()).ok_or_else(|| {
        ThreadError::BadProgressPayload {
            raw: value.to_string(),
        }
    })?;
    let thread = EntityId::parse(thread_raw).map_err(|_| ThreadError::BadProgressThread {
        raw: thread_raw.to_string(),
    })?;
    if thread.domain() != "thread" {
        return Err(ThreadError::BadProgressThread {
            raw: thread_raw.to_string(),
        });
    }
    let segments = obj
        .get("segments")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ThreadError::BadProgressPayload {
            raw: value.to_string(),
        })?;
    if segments == 0 {
        return Err(ThreadError::BadProgressPayload {
            raw: value.to_string(),
        });
    }
    let evidence = obj
        .get("evidence")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ThreadError::BadProgressPayload {
            raw: value.to_string(),
        })?;
    Ok(ProgressIncrement {
        thread,
        segments,
        evidence: evidence.to_string(),
    })
}

// --- append-side gate ----------------------------------------------------------------

/// Append a `thread.progress` increment (§5.2 L858-864): the record
/// MUST carry rtype `thread.progress` ([`ThreadError::BadProgressRtype`])
/// and a payload that parses as an increment for a LIVE thread
/// ([`ThreadError::UnknownThread`]), then delegates to
/// [`chronicle::append`] — the chronicle stays the single log; threads
/// never write chronicle rows themselves.
///
/// Error mapping (D5 pins the variant set — there is no chronicle-
/// shaped variant): store failures pass through as
/// [`ThreadError::Store`]; every other chronicle refusal (duplicate
/// `(pass_id, step_seq)` replay, invalid scope/visibility/provenance,
/// payload serialization) is flattened into
/// [`ThreadError::Store`] with its message verbatim — fail-loud, never
/// silent.
pub fn append_thread_progress(store: &Store, record: &ChronicleRecord) -> Result<(), ThreadError> {
    if record.rtype != PROGRESS_RTYPE {
        return Err(ThreadError::BadProgressRtype {
            raw: record.rtype.clone(),
        });
    }
    let increment = parse_progress_payload(&record.payload)?;
    if !dal::thread_exists(store, &increment.thread)? {
        return Err(ThreadError::UnknownThread {
            id: increment.thread.as_str().to_string(),
        });
    }
    chronicle::append(store, record).map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ThreadError::Store(e),
        other => ThreadError::Store(crate::store::StoreError::Sql(format!(
            "chronicle refused thread-progress append: {other}"
        ))),
    })
}

// --- projection (authoritative, D3) ----------------------------------------------------

/// The derived progress-clock view for `id` (D3): `size` is the
/// authored `clock_size`; `filled` sums the thread's `thread.progress`
/// increments HONESTLY — no clamping at 0 or at `size` (tension T4:
/// clamping would hide compensating corrections); `segments` carries
/// every matching increment's provenance into its chronicle record
/// (§5.2 L865-866) in `(pass_id, step_seq)` PK order (deterministic).
///
/// SQL filters the rtype (`type = 'thread.progress'`); Rust filters
/// the payload thread id. A malformed payload ANYWHERE in the log
/// refuses the WHOLE projection with its named error — never silently
/// under-count (0008-D4); a corrupt row's missing cells refuse as a
/// store-level data bug. Retired threads have no clock view
/// (terminal): an unknown id refuses [`ThreadError::UnknownThread`].
pub fn thread_clock(store: &Store, id: &EntityId) -> Result<ClockView, ThreadError> {
    let thread = dal::fetch_raw(store, id)?.ok_or_else(|| ThreadError::UnknownThread {
        id: id.as_str().to_string(),
    })?;
    let rows = store.query(
        "SELECT pass_id, step_seq, payload FROM chronicle \
         WHERE type = ? ORDER BY pass_id, step_seq",
        &[Value::Text(PROGRESS_RTYPE.to_string())],
    )?;
    let mut filled: i64 = 0;
    let mut segments: Vec<ClockSegment> = Vec::new();
    for row in rows {
        let pass_id = row
            .get(0)
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ThreadError::Store(crate::store::StoreError::Sql(
                    "chronicle row missing `pass_id` cell".to_string(),
                ))
            })?
            .to_string();
        let step_seq = row.get(1).and_then(|v| v.as_i64()).ok_or_else(|| {
            ThreadError::Store(crate::store::StoreError::Sql(
                "chronicle row missing `step_seq` cell".to_string(),
            ))
        })?;
        let payload_raw = row.get(2).and_then(|v| v.as_str()).ok_or_else(|| {
            ThreadError::Store(crate::store::StoreError::Sql(
                "chronicle row missing `payload` cell".to_string(),
            ))
        })?;
        let payload: serde_json::Value =
            serde_json::from_str(payload_raw).map_err(|_| ThreadError::BadProgressPayload {
                raw: payload_raw.to_string(),
            })?;
        let increment = parse_progress_payload(&payload)?;
        if increment.thread != *id {
            continue;
        }
        filled += increment.segments;
        segments.push(ClockSegment {
            pass_id,
            step_seq,
            segments: increment.segments,
            evidence: increment.evidence,
        });
    }
    Ok(ClockView {
        size: thread.clock_size,
        filled,
        segments,
    })
}
