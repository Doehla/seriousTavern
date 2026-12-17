//! Seam detection (task 0010-T11, brief §2.2, A2): the PURE candidate
//! fns over injected data — no I/O, no SQL, no wall clock (D4: every
//! day is pass-injected). The caller (the later driver session) does
//! the store reads and passes snapshots in; suggestion emission
//! (chronicle row + RequestApproval) is driver work, NOT here.
//!
//! Three triggers (all live since the T11 §2.1 mutators landed):
//!
//! - [`arc_resolution`] — an arc with status Resolved whose
//!   resolution chronicle event (rtype `arc.status`, payload
//!   `to == "resolved"`) falls INSIDE the open chapter's day window.
//! - [`term_end_days`] — term-end festival/hook days inside a window
//!   under an injectable policy (D2: default "last festival of the
//!   calendar year", provisional until §9 pacing).
//! - [`thread_clusters`] — ≥[`THREAD_CLUSTER_MIN`] Complete threads
//!   whose completion chronicle events (rtype `thread.status`, payload
//!   `to == "complete"`) fall inside the window (D3: provisional
//!   until §9 defines pacing).
//!
//! Association is RANGE-BASED ONLY — the separation ruling (T10 §0a):
//! chapters and arcs/threads are disjoint; time windows, never
//! membership. Window boundaries are INCLUSIVE, matching
//! [`super::dal::chapter_range`] semantics exactly.
//!
//! Event shapes consumed are the T11 §2.1 mutator outputs verbatim:
//! `arc.status` payload `{arc_id, from, to}` / `thread.status` payload
//! `{thread_id, from, to}` with status tokens verbatim
//! ([`crate::arcs::ArcStatus::as_str`] / [`crate::threads::ThreadStatus::as_str`]).

use crate::arcs::ArcStatus;
use crate::calendar::{CalendarStructure, Ymd};
use crate::chronicle::ChronicleRecord;
use crate::ids::EntityId;
use crate::threads::ThreadStatus;

// --- event identity (T11 §2.1 mutator constants — the literals the
// mutators write; kept here as detection-side constants) --------------

/// The arc status-change rtype (arcs/mutator.rs `ARC_STATUS_RTYPE`).
const ARC_STATUS_RTYPE: &str = "arc.status";

/// The thread status-change rtype (threads/mutator.rs `THREAD_STATUS_RTYPE`).
const THREAD_STATUS_RTYPE: &str = "thread.status";

/// The `to` token for a resolved arc (status tokens verbatim).
const RESOLVED_TOKEN: &str = "resolved";

/// The `to` token for a completed thread (status tokens verbatim).
const COMPLETE_TOKEN: &str = "complete";

/// The minimum number of in-window thread completions that forms a
/// cluster (D3 ruling). PROVISIONAL until §9 defines pacing — pinned
/// by test so a change is a deliberate, recorded act.
pub const THREAD_CLUSTER_MIN: usize = 2;

// --- window + snapshot input types (plain data; no store) ------------

/// An INCLUSIVE day window `[from, to]` — the chapter day window
/// (open chapter: `[open_day, current_day]`, caller injects the
/// current day because `close_day` is NULL). Boundary semantics match
/// [`super::dal::chapter_range`] exactly: both ends IN (pinned by
/// test). A window with `from > to` is empty — it contains nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DayWindow {
    /// Inclusive window start.
    pub from: i64,
    /// Inclusive window end.
    pub to: i64,
}

impl DayWindow {
    /// True iff `day` falls inside `[from, to]` (INCLUSIVE — the
    /// chapter_range boundary contract). An empty window (from > to)
    /// contains no day.
    pub fn contains(&self, day: i64) -> bool {
        self.from <= day && day <= self.to
    }
}

/// An arc status snapshot: the minimal input [`arc_resolution`] needs
/// (id + current status). The driver maps `Arc` rows onto this.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ArcSnapshot {
    /// The arc id (`arc.*` domain).
    pub arc_id: EntityId,
    /// The arc's CURRENT status (the mutator-written column).
    pub status: ArcStatus,
}

/// A thread status snapshot: the minimal input [`thread_clusters`]
/// needs (id + current status). The driver maps `Thread` rows onto
/// this.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ThreadSnapshot {
    /// The thread id (`thread.*` domain).
    pub thread_id: EntityId,
    /// The thread's CURRENT status (the mutator-written column).
    pub status: ThreadStatus,
}
// --- output shape: SeamCandidate (plain data; constructible without a
// store, testable end-to-end) ------------------------------------------

/// Which seam fired (the three T11 triggers, D1/D3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeamTrigger {
    /// An arc resolved inside the window (brief §2.2).
    ArcResolved,
    /// A term-end festival/hook day inside the window (D2 —
    /// provisional policy, injectable).
    TermEnd,
    /// ≥[`THREAD_CLUSTER_MIN`] thread completions inside the window
    /// (D3 — provisional until §9 pacing).
    ThreadCluster,
}

/// One seam candidate: the trigger kind + the evidence that fired it.
/// Plain data — the driver (a later session) turns candidates into
/// close-suggestion chronicle rows + reconcile payloads; detection
/// never touches the store. Evidence ordering is CANONICAL (see
/// [`canonicalize`]): a deterministic function of the input evidence,
/// not of snapshot ordering.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SeamCandidate {
    /// Which seam fired.
    pub trigger: SeamTrigger,
    /// The entity ids involved (the arc id, or the clustered thread
    /// ids); EMPTY for [`SeamTrigger::TermEnd`] (no entity — a day is
    /// the evidence). Sorted ascending (canonical).
    pub entities: Vec<EntityId>,
    /// The chronicle record ids proving the seam, in `{pass_id}#
    /// {step_seq}` form (the OQ-1 derived id scheme;
    /// [`record_id_of`]). Sorted by recall order `(day, pass_id,
    /// step_seq)` (canonical; matches chapter_range recall).
    pub record_ids: Vec<String>,
    /// The absolute day numbers proving the seam: the status-event
    /// days for the trigger kinds above, the term-end festival days
    /// for [`SeamTrigger::TermEnd`]. Sorted ascending, deduped
    /// (canonical).
    pub days: Vec<i64>,
}

// --- pure helpers ------------------------------------------------------

/// The chronicle record id (`{pass_id}#{step_seq}` — the OQ-1 derived
/// id scheme; `chronicle::record::record_id` is module-private, so
/// detection re-derives the same string for evidence).
fn record_id_of(record: &ChronicleRecord) -> String {
    format!("{}#{}", record.pass_id, record.step_seq)
}

/// One payload string field (the mutator payload shapes are flat JSON
/// objects: `{arc_id|thread_id, from, to}`). Absent/malformed fields
/// read as "no match" — detection never panics on odd payloads. The
/// returned borrow ties to `record` (the payload lives in it).
fn payload_str<'a>(record: &'a ChronicleRecord, field: &str) -> Option<&'a str> {
    record.payload.get(field)?.as_str()
}

/// Canonical candidate ordering: candidates sort by their evidence
/// `(first day, entities, record ids)` so output is deterministic
/// regardless of snapshot ordering (determinism pin: same input ⇒
/// same output, run 2x).
fn canonicalize(mut candidates: Vec<SeamCandidate>) -> Vec<SeamCandidate> {
    candidates.sort_by(|a, b| {
        (
            a.days.first().copied().unwrap_or(i64::MAX),
            &a.entities,
            &a.record_ids,
        )
            .cmp(&(
                b.days.first().copied().unwrap_or(i64::MAX),
                &b.entities,
                &b.record_ids,
            ))
    });
    candidates
}

// --- trigger 1: arc resolution (brief §2.2) ----------------------------

/// Seam candidates for arcs resolved inside the window: one candidate
/// per arc whose CURRENT status is [`ArcStatus::Resolved`] AND whose
/// resolution chronicle event (rtype `arc.status`, payload
/// `to == "resolved"`, payload `arc_id` matching) falls INSIDE
/// `window` (both boundary days IN — the chapter_range contract).
///
/// Event-based, NOT status-only: a Resolved arc with no resolution
/// event in the window yields nothing (the event is the proof); arcs
/// in any other status never fire (the status is the gate). Both
/// conditions must hold — range-based association only, never
/// membership (the separation ruling). Pure: no store, no I/O.
pub fn arc_resolution(
    arcs: &[ArcSnapshot],
    records: &[ChronicleRecord],
    window: DayWindow,
) -> Vec<SeamCandidate> {
    let mut candidates = Vec::new();
    for arc in arcs {
        if arc.status != ArcStatus::Resolved {
            continue;
        }
        // The arc's resolution events inside the window (payload
        // `arc_id` ties the event to this arc; `to` must be the
        // verbatim resolved token).
        let mut matched: Vec<&ChronicleRecord> = records
            .iter()
            .filter(|record| {
                record.rtype == ARC_STATUS_RTYPE
                    && window.contains(record.day)
                    && payload_str(record, "to") == Some(RESOLVED_TOKEN)
                    && payload_str(record, "arc_id") == Some(arc.arc_id.as_str())
            })
            .collect();
        if matched.is_empty() {
            continue;
        }
        // Recall order (day, pass_id, step_seq) — chapter_range's
        // recall contract, applied to evidence.
        matched.sort_by_key(|record| (record.day, record.pass_id.as_str(), record.step_seq));
        candidates.push(SeamCandidate {
            trigger: SeamTrigger::ArcResolved,
            entities: vec![arc.arc_id.clone()],
            record_ids: matched.iter().map(|r| record_id_of(r)).collect(),
            days: matched.iter().map(|r| r.day).collect(),
        });
    }
    canonicalize(candidates)
}

// --- trigger 3: completed-thread clusters (D3 ruling) -------------------

/// Seam candidates for completed-thread clusters inside the window:
/// ONE candidate fires iff ≥[`THREAD_CLUSTER_MIN`] threads have
/// CURRENT status [`ThreadStatus::Complete`] AND at least one
/// completion chronicle event (rtype `thread.status`, payload
/// `to == "complete"`, payload `thread_id` matching) falls INSIDE
/// `window`. The candidate aggregates the cluster (all member thread
/// ids + their in-window completion event ids/days).
///
/// Boundary rule (D3): completion events OUTSIDE the window never
/// count — a Complete thread whose only completion event is outside
/// is not a cluster member, so ≥2 Complete threads with out-of-window
/// events yield nothing. Threads in any other status never count.
/// [`THREAD_CLUSTER_MIN`] is PROVISIONAL until §9 defines pacing —
/// pinned by test. Pure: no store, no I/O.
pub fn thread_clusters(
    threads: &[ThreadSnapshot],
    records: &[ChronicleRecord],
    window: DayWindow,
) -> Vec<SeamCandidate> {
    // Cluster members: Complete threads with ≥1 in-window completion
    // event. Snapshot order preserved here; canonicalized at the end.
    let mut members: Vec<(&ThreadSnapshot, Vec<&ChronicleRecord>)> = Vec::new();
    for thread in threads {
        if thread.status != ThreadStatus::Complete {
            continue;
        }
        let matched: Vec<&ChronicleRecord> = records
            .iter()
            .filter(|record| {
                record.rtype == THREAD_STATUS_RTYPE
                    && window.contains(record.day)
                    && payload_str(record, "to") == Some(COMPLETE_TOKEN)
                    && payload_str(record, "thread_id") == Some(thread.thread_id.as_str())
            })
            .collect();
        if !matched.is_empty() {
            members.push((thread, matched));
        }
    }
    if members.len() < THREAD_CLUSTER_MIN {
        return Vec::new();
    }
    // Evidence: every member's in-window completion events, in recall
    // order (day, pass_id, step_seq); entities sorted ascending.
    let mut evidence: Vec<(&ChronicleRecord, &EntityId)> = Vec::new();
    for (thread, matched) in &members {
        for record in matched {
            evidence.push((*record, &thread.thread_id));
        }
    }
    evidence.sort_by_key(|(record, _)| (record.day, record.pass_id.as_str(), record.step_seq));
    let mut entities: Vec<EntityId> = members
        .iter()
        .map(|(thread, _)| thread.thread_id.clone())
        .collect();
    entities.sort();
    canonicalize(vec![SeamCandidate {
        trigger: SeamTrigger::ThreadCluster,
        entities,
        record_ids: evidence.iter().map(|(r, _)| record_id_of(r)).collect(),
        days: evidence.iter().map(|(r, _)| r.day).collect(),
    }])
}

// --- trigger 2: term-end (D2 ruling — policy fn, provisional) ----------

/// Term-end day(s) inside `window` under the injected policy: the
/// policy is applied, its days are filtered to the window (INCLUSIVE),
/// then sorted + deduped (canonical, deterministic). The policy
/// contract: given the injected structure + window, return candidate
/// term-end day numbers — out-of-window days the policy returns are
/// dropped here (the window filter is the seam fn's guarantee).
///
/// D2 (provisional until §9 pacing): pass [`default_term_end_days`]
/// for the documented default convention, or any closure/fn for a
/// campaign override — NO schema change (FestivalDecl carries no role
/// field; the convention lives here, injectable). Pure: no store, no
/// I/O.
pub fn term_end_days<F>(structure: &CalendarStructure, window: DayWindow, policy: F) -> Vec<i64>
where
    F: Fn(&CalendarStructure, DayWindow) -> Vec<i64>,
{
    let mut days = policy(structure, window);
    days.retain(|day| window.contains(*day));
    days.sort_unstable();
    days.dedup();
    days
}

/// The default term-end convention (D2 — PROVISIONAL until §9 defines
/// pacing; documented per the ruling): "the last festival of the
/// calendar year" — for each declared year overlapping `window`, the
/// festival falling latest in the year (greatest `(month, day)`
/// position; ties keep the first DECLARED — deterministic) marks
/// term-end. Its absolute day number (year 1 offset + whole years —
/// [`Ymd`] structure-driven arithmetic, the OQ-5 conversion surface)
/// is returned iff it falls inside `window` (both boundary days IN).
///
/// Degenerate input yields empty, never panic: no festivals, no
/// months (year length 0), a festival position outside the declared
/// months, or an all-negative window (no [`crate::calendar::Date`]
/// exists before day 0). Pure: no store, no I/O, no wall clock.
pub fn default_term_end_days(structure: &CalendarStructure, window: DayWindow) -> Vec<i64> {
    let year_length = structure.year_length();
    if year_length == 0 || structure.festivals.is_empty() {
        return Vec::new();
    }
    // The year's last festival: greatest (month, day); strict
    // comparison keeps the FIRST declared on ties (deterministic).
    let mut last: Option<&crate::calendar::FestivalDecl> = None;
    for festival in &structure.festivals {
        let better = match last {
            None => true,
            Some(previous) => (festival.month, festival.day) > (previous.month, previous.day),
        };
        if better {
            last = Some(festival);
        }
    }
    let Some(last) = last else {
        return Vec::new();
    };
    // Year 1 offset of the term-end position (structure-driven; the
    // OQ-5 day↔Date conversion — validated against the declaration,
    // so an out-of-range festival position yields empty, not panic).
    let Ok(offset_date) = Ymd {
        year: 1,
        month: last.month,
        day: last.day,
    }
    .to_date(structure) else {
        return Vec::new();
    };
    let offset = offset_date.day_number();
    let year = i64::from(year_length);
    // Term-end days are `offset + k * year_length` for k ≥ 0; find the
    // k range hitting `[from, to]` (clamped to day 0 — pre-epoch days
    // are not Dates). ceil for the lower bound, floor for the upper —
    // both via `div_euclid`, which IS floor division for a positive
    // divisor (`year` ≥ 1 here; total for negatives, no panic).
    let from = window.from.max(0);
    let to = window.to;
    let ceil_num = (from - offset).checked_add(year - 1);
    let Some(ceil_num) = ceil_num else {
        return Vec::new(); // window start beyond any representable day
    };
    let k_min = ceil_num.div_euclid(year).max(0);
    let k_max = (to - offset).div_euclid(year);
    let mut days = Vec::new();
    let mut k = k_min;
    while k <= k_max {
        // Checked arithmetic keeps this total; on overflow the day is
        // beyond i64 — stop (later k only grow larger).
        let Some(day) = offset.checked_add(k.checked_mul(year).unwrap_or(i64::MAX)) else {
            break;
        };
        if window.contains(day) {
            days.push(day);
        }
        k += 1;
    }
    days.sort_unstable();
    days.dedup();
    days
}
