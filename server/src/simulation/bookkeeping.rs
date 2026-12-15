//! Bookkeeping passes (0010-T6): named PURE stages over driver-preloaded
//! plain data — deterministic, store-free, input-order-independent, no
//! wall clock (the lod.rs pattern; §7.7:1714-1720: every pass is a NAMED
//! PURE STAGE with explicit inputs/outputs; outputs are chronicle events
//! or proposals, NEVER silent mutations).
//!
//! # T6 scope (design brief 0010-T6)
//!
//! * [`BOOKKEEPING_DEADLINES_STAGE`] — §7.7 pass 1 (deadlines & clocks):
//!   [`plan_deadlines_clocks`] recomputes the itemized status-change
//!   records for OPEN threads: completion checks (§3.3), overdue flags,
//!   failure proposals (OQ-3: Overdue ∧ `filled == 0`), and the
//!   protected-deadline marker (AC4 hook).
//! * [`BOOKKEEPING_OBLIGATIONS_STAGE`] — §7.7 pass 2 (obligations):
//!   [`plan_obligations`] is a strict subset view over the SAME inputs,
//!   restricted to the obligation kind ([`OBLIGATION_KIND`], §3.4): due
//!   flags, overdue flags, fulfillment proposals, unverifiable-completion
//!   notes, and unmet obligations (§3.6).
//!
//! # Purity rules (§3.1)
//!
//! No store access, no wall clock, no `Instant`/`SystemTime` — the
//! injected `day_after` is the only "now". Every input slice is sorted
//! internally by thread id, so both fns are input-order-independent
//! (reversed input vecs ⇒ identical reports); condition evidence lists
//! keep objective-array (condition-position) order. Reports serialize to
//! stable JSON via serde structs — no maps, deterministic field order.
//! The ONE store-touching exception lives in the clearly separated
//! section at the END of this file (below the purity line):
//! [`bookkeeping_effective_day`], the driver-side deadline-day pre-read
//! hoisted from the tick/batch drivers (0010-T6 review fix 2) — the
//! planners above remain PURE.
//!
//! # Adjudications honored (§6)
//!
//! * OQ-1 completion trigger: EVERY objective condition satisfied ∧ clock
//!   full (`filled >= size`, only when `size > 0`; `clock_size == 0` ⇒
//!   no clock component). `Pred` conditions are UNVERIFIABLE in T6
//!   (grammar-only until T8/T9) — they BLOCK auto-completion with a
//!   named `completion_blocked_unverifiable` note item (conservative: no
//!   silent false completions). An EMPTY objective array is vacuously
//!   satisfied.
//! * OQ-2 status column: EVENT-ONLY — T6 never writes `threads.status`;
//!   these reports ARE the event/proposal records (drivers fold them
//!   into row payloads, §3.5).
//! * OQ-3 failure proposal: Overdue ∧ `filled == 0` ⇒ `failure_proposal`
//!   item — the least-invention deterministic trigger; a proposal is a
//!   record, never an auto-fail (no column change).
//! * OQ-4 obligation kind: ONE kind `obligation` under the existing
//!   `thread` domain (§3.4) — no registry change, no create-path change
//!   (kinds are grammar-only, ids/registry.rs:24-26).
//!
//! # Deviation from the design brief (§3.2 input sketch)
//!
//! [`ThreadState`] carries ONE additive field the brief's sketch lacks:
//! `deadline_effective_day: Option<i64>`. The brief preloads only the
//! 2-value `Option<DeadlineStatus>`, but the obligations stage's `due`
//! flag (§3.6: `day_before < effective_day <= day_after`) needs the
//! effective deadline DAY, not just the status. The driver derives it
//! with the exact `dal::deadline_status` derivation (Scheduled:
//! `window_end` falling back to `day`; Event: the linked event's
//! `scheduled_date`; `None` = no deadline) — the planner stays store-free.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::flow::FlowError;
use crate::ids::EntityId;
use crate::pipeline::PipelineError;
use crate::store::Store;
use crate::threads::{ClockView, DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline};
use doltlite::Value;

// --- stage names (§3.1) -------------------------------------------------------

/// §7.7 pass 1 — deadlines & clocks (design brief §3.1).
pub const BOOKKEEPING_DEADLINES_STAGE: &str = "bookkeeping.deadlines_clocks";

/// §7.7 pass 2 — obligations/promises/favors (design brief §3.1).
pub const BOOKKEEPING_OBLIGATIONS_STAGE: &str = "bookkeeping.obligations";

// --- obligation kind (§3.4, OQ-4) ----------------------------------------------

/// The obligation commitment kind (§5.2/§7.7: a registered kind under
/// the existing `thread` domain — no new ID domain, no registry change;
/// kinds are grammar-only, registry.rs:24-26).
pub const OBLIGATION_KIND: &str = "obligation";

/// True when `id` is an obligation thread (`thread.obligation.<slug>`)
/// — the obligations stage's subset predicate (§3.6). Generalizing to
/// promise/favor kinds later stays additive (a kind-set predicate).
pub fn is_obligation_thread(id: &EntityId) -> bool {
    id.domain() == "thread" && id.kind() == OBLIGATION_KIND
}

// --- planner inputs (§3.2; driver-preloaded, store-free) ----------------------

/// Driver-preloaded, store-free inputs (one per window; the tick and the
/// batch day-unit build the SAME shape for the same day).
#[derive(Debug, Clone)]
pub struct BookkeepingInput<'a> {
    /// Window lower bound (exclusive — the due-flag window is
    /// `day_before < effective_day <= day_after`, §3.6).
    pub day_before: i64,
    /// The injected "now" — deadline statuses are precomputed against it
    /// driver-side (no wall clock; the only temporal input).
    pub day_after: i64,
    /// Window events (`day_events` preload). Part of the shared §3.2
    /// contract; T6's checks consume the derived full-log projections +
    /// `chronicle_keys`, so this list rides the shape invariant
    /// (tick/batch build identical inputs for identical days) without
    /// T6-stage reads.
    pub event_ids: &'a [EntityId],
    /// One state per OPEN thread (driver-side status filter), ordered by
    /// thread id (defensively re-sorted planner-side, §3.1).
    pub threads: &'a [ThreadState],
    /// `thread.progress` rows within the window, by `(pass_id, step_seq)`.
    /// Part of the shared §3.2 contract; T6 completion/fulfillment checks
    /// read the FULL-LOG derived projection ([`ClockView::filled`] — the
    /// log is authoritative, §5.2:863-866), so T6 stages do not
    /// re-derive from window rows.
    pub window_increments: &'a [WindowIncrement],
    /// EXISTING `(pass_id, step_seq)` keys for every chronicle-type
    /// objective condition referenced by an open thread (liveness source
    /// for the §3.3 completion check).
    pub chronicle_keys: &'a BTreeSet<(String, i64)>,
    /// Protected cat-1 set (player-agreed event ids, protected.rs:123) —
    /// the protected-deadline marker source (§3.3).
    pub player_agreed_events: &'a BTreeSet<EntityId>,
}

/// One open thread's bookkeeping view (§3.2).
///
/// DEVIATION from the brief's §3.2 sketch (additive field, see module
/// docs): `deadline_effective_day` carries the effective deadline DAY the
/// due-flag computation needs beyond the 2-value status.
#[derive(Debug, Clone)]
pub struct ThreadState {
    /// The thread record (id, objective, deadline shape, clock size).
    pub thread: Thread,
    /// Full-log derived clock projection (D3: honest sum, no clamping).
    pub clock: ClockView,
    /// Precomputed deadline status vs `day_after` (`None` = no deadline;
    /// `Overdue` iff strictly past the effective day — dal.rs:776-779).
    pub deadline: Option<DeadlineStatus>,
    /// The effective deadline DAY (dal derivation: Scheduled ⇒
    /// `window_end` falling back to `day`; Event ⇒ the linked event's
    /// `scheduled_date`; `None` = no deadline). Additive field — the
    /// obligations stage's `due` flag needs the day number (§3.6).
    pub deadline_effective_day: Option<i64>,
}

/// Net window activity per thread (`thread.progress` rows within the
/// window; §3.2). Rides the shared input contract (T6 stages read the
/// full-log [`ClockView`] projection instead — the log is authoritative).
#[derive(Debug, Clone)]
pub struct WindowIncrement {
    /// The thread the increments belong to.
    pub thread: EntityId,
    /// Net segments added in the window (nonzero per increment by the
    /// progress contract; the window net may be any integer).
    pub net_segments: i64,
    /// Derived record ids `"{pass_id}#{step_seq}"`, ordered.
    pub record_ids: Vec<String>,
}

// --- report vocabulary (§3.2-§3.3, §3.6) ---------------------------------------

/// Serialized deadline status (wire view of [`DeadlineStatus`] — the
/// threads types carry no serde impl, D2 hand-rolled).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineStatusToken {
    /// Deadline not yet passed (the deadline day itself).
    OnTrack,
    /// Strictly past the effective day (§3.6 L495-497).
    Overdue,
}

/// Event kinds emitted by [`BOOKKEEPING_DEADLINES_STAGE`] (§3.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineClockItemKind {
    /// Completion status-change record: every objective condition
    /// satisfied ∧ clock full (§3.3, OQ-1).
    Completion,
    /// Overdue flag (derived status vs `day_after`).
    Overdue,
    /// Failure/abandonment PROPOSAL: Overdue ∧ `filled == 0` (OQ-3) — a
    /// record, never an auto-fail.
    FailureProposal,
    /// Note: a `Pred` objective condition blocks auto-completion in T6
    /// (unverifiable until T8/T9) — no silent false completion (§3.3).
    CompletionBlockedUnverifiable,
}

/// Event kinds emitted by [`BOOKKEEPING_OBLIGATIONS_STAGE`] (§3.6).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObligationItemKind {
    /// The effective deadline day falls WITHIN the window
    /// (`day_before < effective_day <= day_after`).
    Due,
    /// Overdue flag (derived status vs `day_after`).
    Overdue,
    /// Fulfillment PROPOSAL: all objective conditions satisfied ∧ clock
    /// full (the §3.3 check) — cites the satisfied conditions as
    /// evidence (§3.6).
    FulfillmentProposal,
    /// Note: a `Pred` condition blocks auto-completion (§3.3) — surfaced
    /// in the commitment vocabulary too (feeds T8/T9).
    CompletionBlockedUnverifiable,
    /// Overdue AND objective not satisfied — feeds plot-thread review
    /// (T8) + the §7.2 flag flow (T9) as a report item (T6 emits no
    /// approvals — the approval machinery is T9).
    Unmet,
}

/// One itemized deadlines/clocks record (§3.2: the item carries the
/// thread, the derived facts, and the emitted event kind).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DeadlineClockItem {
    /// The thread id (string form — reports are wire data).
    pub thread: String,
    /// The emitted event kind.
    pub kind: DeadlineClockItemKind,
    /// Derived full-log fill sum (D3: honest, never clamped).
    pub filled: i64,
    /// The authored clock size.
    pub size: i64,
    /// The precomputed deadline status (`None` = no deadline).
    pub deadline_status: Option<DeadlineStatusToken>,
    /// The effective deadline day (`None` = no deadline).
    pub deadline_day: Option<i64>,
    /// Protected-deadline marker (§3.3): the thread's
    /// [`ThreadDeadline::Event`] id ∈ `player_agreed_events` — flagged,
    /// never adjusted (adjustment is T9 §7.2 territory).
    pub protected_deadline: bool,
    /// Deterministic evidence tokens (objective-condition Display forms,
    /// in condition-position order): satisfied conditions for
    /// [`DeadlineClockItemKind::Completion`], blocking `Pred` conditions
    /// for [`DeadlineClockItemKind::CompletionBlockedUnverifiable`];
    /// empty for the other kinds.
    pub evidence: Vec<String>,
}

/// One itemized obligations record (§3.2/§3.6 — same derived facts and
/// evidence rules as [`DeadlineClockItem`], obligation-kind vocabulary).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ObligationItem {
    /// The obligation thread id (string form — reports are wire data).
    pub thread: String,
    /// The emitted event kind.
    pub kind: ObligationItemKind,
    /// Derived full-log fill sum (D3: honest, never clamped).
    pub filled: i64,
    /// The authored clock size.
    pub size: i64,
    /// The precomputed deadline status (`None` = no deadline).
    pub deadline_status: Option<DeadlineStatusToken>,
    /// The effective deadline day (`None` = no deadline).
    pub deadline_day: Option<i64>,
    /// Protected-deadline marker (§3.3; flag only, never adjust).
    pub protected_deadline: bool,
    /// Deterministic evidence tokens (objective-condition Display forms,
    /// in condition-position order); empty for [`ObligationItemKind::Due`],
    /// [`ObligationItemKind::Overdue`], and [`ObligationItemKind::Unmet`].
    pub evidence: Vec<String>,
}

/// The itemized output of [`BOOKKEEPING_DEADLINES_STAGE`] (§3.2):
/// ordered by thread id, then event kind (condition evidence lists keep
/// condition-position order). `serde_json::to_value` on this struct is
/// row-payload content (§3.5) — stable field order via structs, no maps.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DeadlineClockReport {
    /// One item per emitted event kind per thread, in the order above.
    pub items: Vec<DeadlineClockItem>,
}

/// The itemized output of [`BOOKKEEPING_OBLIGATIONS_STAGE`] (§3.2/§3.6):
/// same ordering rules as [`DeadlineClockReport`].
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ObligationReport {
    /// One item per emitted event kind per obligation thread.
    pub items: Vec<ObligationItem>,
}

// --- internal planning machinery (pure; §3.1) ----------------------------------

/// Input threads sorted by id (input-order independence, §3.1): a TOTAL
/// order (thread ids are unique per input), never insertion order.
fn sorted_thread_states<'a>(input: &'a BookkeepingInput<'_>) -> Vec<&'a ThreadState> {
    let mut states: Vec<&ThreadState> = input.threads.iter().collect();
    states.sort_by(|a, b| a.thread.id.as_str().cmp(b.thread.id.as_str()));
    states
}

/// §3.3 condition liveness: a `Chronicle` condition is satisfied iff its
/// `(pass_id, step_seq)` key EXISTS in `chronicle_keys` (the log is
/// authoritative, §5.2:863-866); a `Pred` condition is UNVERIFIABLE in
/// T6 (grammar-only until T8/T9) — never satisfied, blocks completion.
fn condition_satisfied(condition: &ObjectiveCondition, keys: &BTreeSet<(String, i64)>) -> bool {
    match condition {
        ObjectiveCondition::Chronicle { pass_id, step_seq } => {
            keys.contains(&(pass_id.clone(), *step_seq))
        }
        ObjectiveCondition::Pred(_) => false,
    }
}

/// §3.3 completion component: EVERY objective condition satisfied (an
/// empty objective array is vacuously satisfied).
fn objectives_satisfied(objective: &[ObjectiveCondition], keys: &BTreeSet<(String, i64)>) -> bool {
    objective.iter().all(|c| condition_satisfied(c, keys))
}

/// The `Pred` conditions of an objective, in condition-position order
/// (§3.3: they block auto-completion in T6).
fn pred_conditions(objective: &[ObjectiveCondition]) -> Vec<ObjectiveCondition> {
    objective
        .iter()
        .filter(|c| matches!(c, ObjectiveCondition::Pred(_)))
        .cloned()
        .collect()
}

/// Evidence tokens for the satisfied conditions, in condition-position
/// order (the completion/fulfillment proposal cites them, §3.6).
fn satisfied_condition_tokens(
    objective: &[ObjectiveCondition],
    keys: &BTreeSet<(String, i64)>,
) -> Vec<String> {
    objective
        .iter()
        .filter(|c| condition_satisfied(c, keys))
        .map(|c| c.to_string())
        .collect()
}

/// §3.3 clock component: `filled >= size`, only when `size > 0`
/// (`clock_size == 0` ⇒ no clock component). The fill sum is honest
/// (never clamped, D3) — overfill counts as full.
fn clock_full(clock: &ClockView) -> bool {
    clock.size == 0 || clock.filled >= clock.size
}

/// §3.3 overdue flag: the precomputed status is [`DeadlineStatus::Overdue`]
/// (strictly past the effective day — the deadline day itself is OnTrack).
fn is_overdue(state: &ThreadState) -> bool {
    state.deadline == Some(DeadlineStatus::Overdue)
}

fn status_token(status: Option<DeadlineStatus>) -> Option<DeadlineStatusToken> {
    match status {
        Some(DeadlineStatus::OnTrack) => Some(DeadlineStatusToken::OnTrack),
        Some(DeadlineStatus::Overdue) => Some(DeadlineStatusToken::Overdue),
        None => None,
    }
}

/// §3.3 protected-deadline marker: the thread's
/// [`ThreadDeadline::Event`] id ∈ the protected cat-1 set. Scheduled
/// deadlines are never protected (no event link; protected.rs:31-33 —
/// threads are otherwise NOT protected). Flag only, never adjust.
fn is_protected_deadline(state: &ThreadState, agreed: &BTreeSet<EntityId>) -> bool {
    match &state.thread.deadline {
        Some(ThreadDeadline::Event(event_id)) => agreed.contains(event_id),
        _ => false,
    }
}

/// §3.6 due flag: the effective deadline day falls WITHIN the window
/// (`day_before < effective_day <= day_after` — the bound day itself is
/// included; the window start is excluded).
fn due_in_window(input: &BookkeepingInput<'_>, state: &ThreadState) -> bool {
    match state.deadline_effective_day {
        Some(day) => input.day_before < day && day <= input.day_after,
        None => false,
    }
}

fn deadline_clock_item(
    state: &ThreadState,
    protected: bool,
    kind: DeadlineClockItemKind,
    evidence: Vec<String>,
) -> DeadlineClockItem {
    DeadlineClockItem {
        thread: state.thread.id.as_str().to_string(),
        kind,
        filled: state.clock.filled,
        size: state.clock.size,
        deadline_status: status_token(state.deadline),
        deadline_day: state.deadline_effective_day,
        protected_deadline: protected,
        evidence,
    }
}

fn obligation_item(
    state: &ThreadState,
    protected: bool,
    kind: ObligationItemKind,
    evidence: Vec<String>,
) -> ObligationItem {
    ObligationItem {
        thread: state.thread.id.as_str().to_string(),
        kind,
        filled: state.clock.filled,
        size: state.clock.size,
        deadline_status: status_token(state.deadline),
        deadline_day: state.deadline_effective_day,
        protected_deadline: protected,
        evidence,
    }
}

// --- pass 1: deadlines & clocks (§3.3) -----------------------------------------

/// [`BOOKKEEPING_DEADLINES_STAGE`] — PURE, deterministic (§3.1).
///
/// Emits, per open thread (sorted by id; event kinds in declaration
/// order within a thread): [`DeadlineClockItemKind::Completion`] when
/// every objective condition is satisfied ∧ the clock is full (§3.3);
/// [`DeadlineClockItemKind::Overdue`] when the precomputed status is
/// Overdue; [`DeadlineClockItemKind::FailureProposal`] when Overdue ∧
/// `filled == 0` (OQ-3); [`DeadlineClockItemKind::CompletionBlockedUnverifiable`]
/// when any `Pred` condition blocks auto-completion. Every item carries
/// the derived facts (`filled`, `size`, deadline status/day) and the
/// protected-deadline marker. Event-only (OQ-2): no column is written.
pub fn plan_deadlines_clocks(input: &BookkeepingInput<'_>) -> DeadlineClockReport {
    let mut items = Vec::new();
    for state in sorted_thread_states(input) {
        let protected = is_protected_deadline(state, input.player_agreed_events);
        let preds = pred_conditions(&state.thread.objective);
        let overdue = is_overdue(state);

        // §3.3 completion trigger: every condition satisfied ∧ clock full.
        if objectives_satisfied(&state.thread.objective, input.chronicle_keys)
            && clock_full(&state.clock)
        {
            let evidence =
                satisfied_condition_tokens(&state.thread.objective, input.chronicle_keys);
            items.push(deadline_clock_item(
                state,
                protected,
                DeadlineClockItemKind::Completion,
                evidence,
            ));
        }
        if overdue {
            items.push(deadline_clock_item(
                state,
                protected,
                DeadlineClockItemKind::Overdue,
                Vec::new(),
            ));
        }
        // OQ-3: the minimal named failure trigger (a proposal, never an
        // auto-fail; `filled` is the honest full-log sum).
        if overdue && state.clock.filled == 0 {
            items.push(deadline_clock_item(
                state,
                protected,
                DeadlineClockItemKind::FailureProposal,
                Vec::new(),
            ));
        }
        if !preds.is_empty() {
            let evidence = preds.iter().map(|c| c.to_string()).collect();
            items.push(deadline_clock_item(
                state,
                protected,
                DeadlineClockItemKind::CompletionBlockedUnverifiable,
                evidence,
            ));
        }
    }
    DeadlineClockReport { items }
}

// --- pass 2: obligations (§3.6) -------------------------------------------------

/// [`BOOKKEEPING_OBLIGATIONS_STAGE`] — PURE, deterministic (§3.1).
///
/// A strict subset view over the SAME inputs ([`is_obligation_thread`]):
/// per obligation thread (sorted by id; event kinds in declaration order
/// within a thread) emits [`ObligationItemKind::Due`] when the effective
/// deadline day falls within the window (§3.6),
/// [`ObligationItemKind::Overdue`] when the status is Overdue,
/// [`ObligationItemKind::FulfillmentProposal`] when the §3.3 completion
/// check passes (the proposal cites the satisfied conditions + clock as
/// evidence — deliberately distinct from, not contradictory with, the
/// generic completion record),
/// [`ObligationItemKind::CompletionBlockedUnverifiable`] when `Pred`
/// conditions block auto-completion (feeds T8/T9), and
/// [`ObligationItemKind::Unmet`] when Overdue ∧ objective not satisfied
/// (feeds plot-thread review T8 + the §7.2 flag flow T9). Event-only
/// (OQ-2): no column is written.
pub fn plan_obligations(input: &BookkeepingInput<'_>) -> ObligationReport {
    let mut items = Vec::new();
    for state in sorted_thread_states(input) {
        if !is_obligation_thread(&state.thread.id) {
            continue;
        }
        let protected = is_protected_deadline(state, input.player_agreed_events);
        let preds = pred_conditions(&state.thread.objective);
        let satisfied = objectives_satisfied(&state.thread.objective, input.chronicle_keys);
        let overdue = is_overdue(state);

        if due_in_window(input, state) {
            items.push(obligation_item(
                state,
                protected,
                ObligationItemKind::Due,
                Vec::new(),
            ));
        }
        if overdue {
            items.push(obligation_item(
                state,
                protected,
                ObligationItemKind::Overdue,
                Vec::new(),
            ));
        }
        // §3.3 check, commitment vocabulary: cites the satisfied
        // conditions + clock (filled/size) as evidence (§3.6).
        if satisfied && clock_full(&state.clock) {
            let evidence =
                satisfied_condition_tokens(&state.thread.objective, input.chronicle_keys);
            items.push(obligation_item(
                state,
                protected,
                ObligationItemKind::FulfillmentProposal,
                evidence,
            ));
        }
        if !preds.is_empty() {
            let evidence = preds.iter().map(|c| c.to_string()).collect();
            items.push(obligation_item(
                state,
                protected,
                ObligationItemKind::CompletionBlockedUnverifiable,
                evidence,
            ));
        }
        if overdue && !satisfied {
            items.push(obligation_item(
                state,
                protected,
                ObligationItemKind::Unmet,
                Vec::new(),
            ));
        }
    }
    ObligationReport { items }
}

// --- driver pre-read: the shared effective-deadline-day derivation
// (0010-T6 review fix 2) ---------------------------------------------------------
//
// THE purity line: everything above this banner is PURE (§3.1 — the
// planners, the report vocabulary, the input structs). Below it lives
// this module's ONLY store-touching code: the driver-side pre-read the
// tick and batch drivers share for `ThreadState.deadline_effective_day`
// (hoisted verbatim from their duplicated copies — behavior identical,
// the drivers merely pass their own step name).

/// The effective deadline DAY for one thread (`ThreadState`'s additive
/// field, §3.2): MIRRORS dal.rs:794-813's derivation verbatim (no
/// deadline ⇒ `None`; Scheduled ⇒ `window_end` falling back to `day`;
/// Event ⇒ the linked event's `scheduled_date`). The status comparison
/// (Overdue iff strictly past the day — the deadline day itself is
/// OnTrack) stays in `deadline_status` (threads/dal.rs); the driver
/// needs the DAY because the 2-value status does not carry it (the
/// obligations stage's `due` flag does, §3.6). `step` names the calling
/// driver stage for the named-failure shape (the drivers'
/// `driver_error` pattern): `day_tick` / `day_unit` / `window_sweep`.
pub fn bookkeeping_effective_day(
    store: &Store,
    step: &'static str,
    thread: &Thread,
) -> Result<Option<i64>, PipelineError> {
    match thread.deadline.clone() {
        None => Ok(None),
        Some(ThreadDeadline::Scheduled {
            day, window_end, ..
        }) => Ok(Some(window_end.unwrap_or(day).day_number())),
        Some(ThreadDeadline::Event(event_id)) => {
            let rows = store
                .query(
                    "SELECT scheduled_date FROM events WHERE event_id = ?",
                    &[Value::Text(event_id.as_str().to_string())],
                )
                .map_err(|e| {
                    PipelineError::StageFailed(FlowError::StageFailed {
                        step,
                        message: format!("deadline-event pre-read: {e}"),
                    })
                })?;
            let Some(row) = rows.first() else {
                return Err(PipelineError::StageFailed(FlowError::StageFailed {
                    step,
                    message: format!(
                        "thread {} references unknown deadline event {}",
                        thread.id.as_str(),
                        event_id.as_str()
                    ),
                }));
            };
            row.get(0)
                .and_then(|v| v.as_i64())
                .ok_or_else(|| {
                    PipelineError::StageFailed(FlowError::StageFailed {
                        step,
                        message: format!(
                            "thread {} deadline event {} has a non-integer scheduled_date",
                            thread.id.as_str(),
                            event_id.as_str()
                        ),
                    })
                })
                .map(Some)
        }
    }
}
