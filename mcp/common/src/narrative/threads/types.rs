//! Thread record types (§5.2, task 0008-T2): the status vocabulary,
//! objective conditions, deadline shape, the record itself, the
//! progress-clock view, and the derived deadline status. Strict JSON +
//! exhaustive matches (0008-D2); hand-rolled — no serde derive on the
//! domain types (the store layer carries TEXT/JSON cells; parsing and
//! validation live in `dal`/`progress`).

use crate::shared::calendar_core::Date;
use crate::shared::ids::EntityId;

// --- status (D2: closed enum, frozen at creation) --------------------------------

/// Status of a narrative thread (§5.2).
///
/// Frozen at creation: `create_thread` takes it as a parameter and
/// `update_thread` never touches the column — status changes are §9
/// chronicle events (0008-D1/D2: no W-tool event path exists yet, so
/// the enum IS the vocabulary and the column+enum are the typed seam
/// for the future §9 mutators).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ThreadStatus {
    Open,
    Complete,
    Failed,
    Abandoned,
}

impl ThreadStatus {
    /// Parse a status token. Closed set — anything else is refused.
    pub fn parse(raw: &str) -> Option<ThreadStatus> {
        match raw {
            "open" => Some(ThreadStatus::Open),
            "complete" => Some(ThreadStatus::Complete),
            "failed" => Some(ThreadStatus::Failed),
            "abandoned" => Some(ThreadStatus::Abandoned),
            _ => None,
        }
    }

    /// The canonical storage token for this status.
    pub fn as_str(&self) -> &'static str {
        match self {
            ThreadStatus::Open => "open",
            ThreadStatus::Complete => "complete",
            ThreadStatus::Failed => "failed",
            ThreadStatus::Abandoned => "abandoned",
        }
    }
}

// --- objective conditions (D1: machine-checkable, never prose alone) ------------

/// One machine-checkable objective condition inside a thread's
/// `objective` array (§5.2). Discriminated by the `kind` tag:
///
/// * `pred` — a state predicate, addressed by its `pred.*` id.
///   GRAMMAR-ONLY: no predicate table exists until T8/T9, so there is
///   no liveness gate (arcs stake `pred.*` skip precedent).
/// * `chronicle` — a chronicle record, addressed by its
///   `(pass_id, step_seq)` PK pair. The derived chronicle row id
///   `{pass_id}#{step_seq}` is not an `EntityId`, so chronicle refs
///   are carried as the pair, liveness-gated against the `chronicle`
///   PK at write time (arcs `LinkedEventRef` precedent).
///
/// JSON shape (strict): `{"kind":"pred","id":"pred.<slug>"}` or
/// `{"kind":"chronicle","pass_id":"<str>","step_seq":<int>}`. Extra
/// keys are tolerated (T1 INFO-3).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ObjectiveCondition {
    Pred(EntityId),
    Chronicle { pass_id: String, step_seq: i64 },
}

impl ObjectiveCondition {
    /// Strict JSON parse. Unknown `kind` tags, missing keys, and
    /// wrong-typed values all refuse — corrupt cells must never
    /// decode silently.
    pub fn from_json(v: &serde_json::Value) -> Result<ObjectiveCondition, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| format!("objective entry is not an object: {v}"))?;
        let kind = obj
            .get("kind")
            .and_then(|k| k.as_str())
            .ok_or_else(|| format!("objective entry lacks a `kind` tag: {v}"))?;
        match kind {
            "chronicle" => {
                let pass_id = obj
                    .get("pass_id")
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| format!("chronicle objective entry lacks `pass_id`: {v}"))?;
                let step_seq = obj
                    .get("step_seq")
                    .and_then(|s| s.as_i64())
                    .ok_or_else(|| {
                        format!("chronicle objective entry lacks integer `step_seq`: {v}")
                    })?;
                Ok(ObjectiveCondition::Chronicle {
                    pass_id: pass_id.to_string(),
                    step_seq,
                })
            }
            "pred" => {
                let raw = obj
                    .get("id")
                    .and_then(|i| i.as_str())
                    .ok_or_else(|| format!("pred objective entry lacks `id`: {v}"))?;
                EntityId::parse(raw)
                    .map(ObjectiveCondition::Pred)
                    .map_err(|e| format!("bad `id` in pred objective entry: {e}"))
            }
            other => Err(format!("unknown objective kind `{other}`")),
        }
    }

    /// Serialize to the strict JSON shape.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            ObjectiveCondition::Chronicle { pass_id, step_seq } => serde_json::json!({
                "kind": "chronicle",
                "pass_id": pass_id,
                "step_seq": step_seq,
            }),
            ObjectiveCondition::Pred(id) => serde_json::json!({
                "kind": "pred",
                "id": id.as_str(),
            }),
        }
    }
}

impl std::fmt::Display for ObjectiveCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ObjectiveCondition::Chronicle { pass_id, step_seq } => {
                write!(f, "chronicle:{pass_id}#{step_seq}")
            }
            ObjectiveCondition::Pred(id) => write!(f, "pred:{}", id.as_str()),
        }
    }
}

// --- deadline (D1: §3.6 scheduling shape as data OR event link) ------------------

/// A thread's deadline (§5.2 L868-873): the §3.6 scheduling shape
/// EITHER as data (scheduled day + optional window) OR as a link to a
/// planned `event.*` by stable id — never both, never embedded.
///
/// * [`ThreadDeadline::Scheduled`] — `day` is the deadline; the
///   optional `window_start`/`window_end` bound the acceptable
///   window (both present ⇒ start ≤ end). The window's `window_end`
///   (falling back to `day`) is the latest acceptable date.
/// * [`ThreadDeadline::Event`] — the linked event's `scheduled_date`
///   IS the deadline; the event's own window is NOT consulted
///   (§5.2 L870-872).
///
/// Mutually exclusive by construction: the typed enum makes the
/// both-present conflict unrepresentable at the write boundary; the
/// read side refuses corrupt rows that carry both (`BadDeadlineConflict`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ThreadDeadline {
    Scheduled {
        day: Date,
        window_start: Option<Date>,
        window_end: Option<Date>,
    },
    Event(EntityId),
}

impl std::fmt::Display for ThreadDeadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThreadDeadline::Scheduled { day, .. } => {
                write!(f, "scheduled:day{}", day.day_number())
            }
            ThreadDeadline::Event(id) => write!(f, "event:{}", id.as_str()),
        }
    }
}

// --- record (§5.2) ----------------------------------------------------------------

/// A narrative thread record (§5.2).
///
/// Reference columns (`objective`, `participants`) are ordered JSON
/// arrays — insertion order is the narrative's own ordering. `giver`
/// is a SINGLE char/org ref (tension T3: the spec's plural "ordered
/// reference lists" is served by `participants`). `clock_size` is the
/// authored, FROZEN clock size (0008-D1: W deferred); `filled` is
/// never stored — it is the derived projection (D3).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Thread {
    pub id: EntityId,
    pub status: ThreadStatus,
    pub objective: Vec<ObjectiveCondition>,
    pub giver: EntityId,
    pub participants: Vec<EntityId>,
    pub clock_size: i64,
    pub deadline: Option<ThreadDeadline>,
    pub visibility: crate::shared::visibility::Visibility,
}

// --- progress clock (D3: derived projection, never stored) ------------------------

/// One parsed `thread.progress` increment payload (§5.2 L858-864):
/// `{"thread":"thread.<slug>","segments":<integer>,"evidence":<string>}`.
/// `segments` is nonzero by contract (zero explains nothing; negative
/// = compensating correction/undo — "never rewriting the log"). Extra
/// JSON keys are tolerated.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProgressIncrement {
    pub thread: EntityId,
    pub segments: i64,
    pub evidence: String,
}

/// One filled clock segment: the provenance of a filled unit, traced
/// back to its chronicle record (§5.2 L865-866 — every filled segment
/// carries provenance into a log record).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClockSegment {
    pub pass_id: String,
    pub step_seq: i64,
    pub segments: i64,
    pub evidence: String,
}

/// The derived progress-clock view (D3): `size` is the authored
/// `clock_size`; `filled` sums the thread's `thread.progress`
/// increments HONESTLY — no clamping at 0 or at `size` (tension T4:
/// clamping would hide compensating corrections). `segments` carries
/// every increment's provenance in PK order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClockView {
    pub size: i64,
    pub filled: i64,
    pub segments: Vec<ClockSegment>,
}

// --- deadline status (D4: derived vs INJECTED current day) ------------------------

/// Derived deadline status (§5.2/§3.6): NEVER stored (0008-D3),
/// computed by `dal::deadline_status` against an INJECTED current
/// in-game day (no wall clock — tension T5/AC7). The deadline day
/// itself is OnTrack; Overdue is strictly past the latest acceptable
/// date (§3.6 L495-497).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeadlineStatus {
    OnTrack,
    Overdue,
}
