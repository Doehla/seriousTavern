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

use crate::beliefs::BeliefSubject;
use crate::campaign::sha256_hex;
use crate::chronicle::{RecordFilter, query};
use crate::edges::{EdgeFilter, EdgeRecord, list_edges};
use crate::flow::{Effect, FlowError};
use crate::ids::EntityId;
use crate::pipeline::PipelineError;
use crate::store::Store;
use crate::threads::{ClockView, DeadlineStatus, ObjectiveCondition, Thread, ThreadDeadline};
use crate::visibility::Visibility;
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

// --- T7: info propagation + relationship drift (§7.7 passes 3-4) ----------------
//
// Design brief 0010-T7 (§3). SAME purity discipline as the T6 planners
// above: no store access, no wall clock, no `Instant`/`SystemTime` —
// the injected `day_after`/window bounds are the only "now"; every
// input slice is sorted internally by a deterministic key; identical
// input ⇒ byte-identical report (replay exactness). The planners
// RETURN planned writes as DATA (belief / belief_evidence /
// edge_evolution appends + drift proposals); the stage (batch.rs /
// tick.rs — T7b) turns the report into effect-channel inserts. The
// planners never execute writes (A1/A2): `apply_write` is a PLAIN
// INSERT (dup PK = hard error), so every planned append is
// CONVERGENT — already-present rows are skipped (§3.3 replay-
// exactness; skipping is mandatory, not an optimization).

/// §7.7 pass 3 — info propagation (design brief §3.1). STAGE name
/// (the chronicle rtype is the single-dot `sim.bookkeeping_propagation`,
/// §3.5 — T7b's seam concern).
pub const BOOKKEEPING_PROPAGATION_STAGE: &str = "bookkeeping.propagation";

/// §7.7 pass 4 — relationship drift (design brief §3.1). STAGE name
/// (the chronicle rtype is the single-dot `sim.bookkeeping_drift`,
/// §3.5 — T7b's seam concern).
pub const BOOKKEEPING_DRIFT_STAGE: &str = "bookkeeping.drift";

// --- T7 pinned vocabulary + derivation constants (OQ-T7-5/-6) --------------------

/// Pinned stance token for propagated beliefs (A8: hearsay, not
/// confirmed — the closed set is {held, disbelieved, uncertain};
/// `BeliefStance::Uncertain::as_str()`).
const PROPAGATED_STANCE: &str = "uncertain";

/// Pinned provenance token for propagated-evidence appends (A8:
/// `Provenance::Simulated` — the closed set is
/// {observed, simulated, authored}).
const PROPAGATED_EVIDENCE_PROVENANCE: &str = "simulated";

/// The reason pinned on a player-adjacent drift proposal (§3.4 step 2,
/// A6): proposal + approval only — approval machinery is T9's (no
/// `RequestApproval` from T7).
const DRIFT_PROPOSAL_REASON: &str = "player-adjacent: proposal + approval only";

/// The note pinned on a distant-drift evolution append (§3.4 step 4).
const DRIFT_NOTE: &str = "sim drift";

/// NULL-strength default for the drift delta arithmetic (OQ-T7-6 pin:
/// a NULL-strength edge drifts from 0).
const DRIFT_DEFAULT_STRENGTH: i64 = 0;

/// Slug prefix for propagated-belief ids (OQ-T7-5): §1.2 slugs must
/// start `[a-z]` but a bare hex digest may start with a digit — the
/// `p` (propagation) prefix guarantees grammar validity.
const PROPAGATED_ID_PREFIX: &str = "p";

/// Digest hex chars kept in a propagated-belief id (128 bits —
/// collision-resistant at campaign scale; same `(source, hearer)` ⇒
/// same id across runs is the only correctness requirement).
const PROPAGATED_ID_HEX_LEN: usize = 32;

// --- T7 planner inputs (§3.2; driver-preloaded, store-free) ----------------------

/// One window chronicle record — the rumor source for propagation
/// (§7.7: "window chronicle events (visibility tags, scope anchors)").
/// A store-free projection of the chronicle row carrying the fields the
/// planners read; the driver builds it from the window pre-read (§4.1).
#[derive(Debug, Clone)]
pub struct WindowChronicleRecord {
    /// Chronicle PK pass segment — propagated-belief subject anchor.
    pub pass_id: String,
    /// Chronicle PK step segment — propagated-belief subject anchor.
    pub step_seq: i64,
    /// Calendar day the record landed on (window-bounded driver-side;
    /// the planner does not read it — A10 shape carrier).
    pub day: i64,
    /// Scope anchor — the full scope id string (§1.2 three-segment
    /// grammar; matches [`EdgeRecord::scope_ref`]) — the A4
    /// plausibility key: an edge ties only when its `scope_ref ==
    /// scope`.
    pub scope: String,
    /// Visibility tag INHERITED by propagated beliefs (A9: inherited,
    /// not gating — any window record can propagate).
    pub visibility: Visibility,
    /// Chronicle record type (report context; A10 shape carrier — the
    /// planner does not read it).
    pub rtype: String,
}

/// Existing belief/evidence keys for the converging planner (§3.3
/// replay-exactness): the `(belief_id, evidence seq)` pairs ALREADY
/// present in the store, so a re-run emits NOTHING for them.
#[derive(Debug, Clone)]
pub struct PropagationExisting {
    /// `belief_id` strings already present in `beliefs`.
    pub belief_ids: BTreeSet<String>,
    /// `(belief_id, seq)` pairs already present in `belief_evidence`.
    pub evidence_keys: BTreeSet<(String, i64)>,
}

/// Driver-preloaded inputs for [`plan_propagation`] (§3.2).
#[derive(Debug, Clone)]
pub struct PropagationInput<'a> {
    /// Window chronicle records (rumor sources) — re-sorted by
    /// `(pass_id, step_seq)` + deduped internally (§3.1).
    pub window_records: &'a [WindowChronicleRecord],
    /// `rel.edge.*` rows for the edge-tie + scope-match plausibility
    /// test (A4). Input edge order does NOT affect output: the planner
    /// never sorts this slice — determinism comes from the window
    /// records being sorted + deduped by `(pass_id, step_seq)` and the
    /// hearers being a `BTreeSet` (sorted on read), so the iteration
    /// order of this slice is unobservable.
    pub edges: &'a [EdgeRecord],
    /// Existing belief/evidence keys (the converging skip set).
    pub existing: &'a PropagationExisting,
    /// PC id — NOT read by propagation (drift only); listed for
    /// symmetry with [`DriftInput`] (§3.2).
    pub pc: &'a EntityId,
}

/// Driver-preloaded inputs for [`plan_drift`] (§3.2).
#[derive(Debug, Clone)]
pub struct DriftInput<'a> {
    /// `rel.edge.*` rows — re-sorted by edge id internally.
    pub edges: &'a [EdgeRecord],
    /// Scopes with window activity (the `scope` of each window
    /// chronicle record) — the drift trigger (A5): an edge drifts iff
    /// its `scope_ref` ∈ this set. Edges with no `scope_ref` do not
    /// drift (documented limitation, §6 OQ-T7-2).
    pub window_scopes: &'a BTreeSet<String>,
    /// Existing `(edge_id, seq)` pairs in `edge_evolution` (the
    /// converging skip set).
    pub existing_evolution: &'a BTreeSet<(String, i64)>,
    /// Recorded drift keys (M1 replay-exactness, §3.4 step 4 A11
    /// addendum): the `(edge_id, day)` pairs ALREADY recorded as drift
    /// evolution appends (note `sim drift`, kind NULL) in
    /// `edge_evolution`. A distant-drift edge whose
    /// `(edge_id, day_after)` pair is present is SKIPPED — no second
    /// drift append for the same (edge, day). NOTE the skip key is
    /// `(edge_id, day_after)`, NOT `(edge_id, seq)`: a replayed pass
    /// computes a HIGHER seq (max preloaded + 1) than the recorded row,
    /// so a seq-based skip would never fire. Skip applies to RECORDED
    /// APPENDS only — proposals are re-derived every run (they carry no
    /// stored state).
    pub existing_drift: &'a BTreeSet<(String, i64)>,
    /// PC id — the player-adjacency test (A3): an edge incident to pc
    /// is PROPOSAL-only, never a mutation (A6).
    pub pc: &'a EntityId,
    /// Window end (in-game day) — stamped on evolution entries; the
    /// only "now" (no wall clock).
    pub day_after: i64,
}

// --- T7 report vocabulary (§3.3-§3.5; serde structs — no maps, deterministic
// field order, T6 purity rule) ------------------------------------------------------

/// One planned `beliefs` append (§3.3 step 3): a rumor heard by
/// `holder` from a source chronicle record. The stage (T7b)
/// materializes it as `Effect::StoreWrite{table:"beliefs",
/// op:"insert"}` with `subject` = `BeliefSubject::Chronicle{pass_id,
/// step_seq}` serialized per beliefs/types.rs's stored tagged form.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlannedBeliefAppend {
    /// Deterministic `belief.prop.p<digest>` id (OQ-T7-5) — same
    /// `(source, hearer)` ⇒ same id across runs (replay-exactness).
    pub belief_id: String,
    /// Source record's chronicle pass segment (subject anchor).
    pub pass_id: String,
    /// Source record's chronicle step segment (subject anchor).
    pub step_seq: i64,
    /// The hearer (`char.*`/`org.*` edge endpoint) — string form.
    pub holder: String,
    /// Stance token — always `"uncertain"` (A8: hearsay, not
    /// confirmed).
    pub stance: String,
    /// Scope anchor — the source record's scope (A4 scope match).
    pub scope_anchor: String,
    /// Visibility INHERITED from the source record (A9 — inherited,
    /// not gating).
    pub visibility: Visibility,
}

/// One planned `belief_evidence` append (§3.3 step 4): the evidence
/// link citing the source chronicle record for a planned belief.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlannedEvidenceAppend {
    /// The belief this evidence cites (`PlannedBeliefAppend::belief_id`).
    pub belief_id: String,
    /// Append slot: `(max preloaded seq for the belief) + 1`, first
    /// slot 1 (the DAL `COALESCE(MAX(seq), 0)` + 1 convention —
    /// edges `next_seq` / beliefs `next_evidence_seq` precedent).
    pub seq: i64,
    /// Cited chronicle record — pass segment.
    pub pass_id: String,
    /// Cited chronicle record — step segment.
    pub step_seq: i64,
    /// Provenance token — always `"simulated"` (A8).
    pub provenance: String,
}

/// One player-adjacent drift PROPOSAL (§3.4 step 2, A6): recorded in
/// the drift report — NO evolution append, NO strength change, NO
/// `RequestApproval` (the approval machinery that resolves proposals is
/// T9/T13's; it lands as the sweep's LAST effect).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlannedDriftProposal {
    /// The player-adjacent edge this proposal concerns (`rel.edge.*`).
    pub edge_id: String,
    /// Why it is a proposal — always the pinned
    /// `DRIFT_PROPOSAL_REASON` (§3.4 step 2).
    pub reason: String,
}

/// One planned `edge_evolution` append (§3.4 step 4): a DISTANT edge's
/// bounded drift, recorded as an evolution entry (the entry IS the
/// recorded drift; the `edges.strength` column reconciliation is out of
/// T7 scope — OQ-T7-3). The stage (T7b) materializes it as
/// `Effect::StoreWrite{table:"edge_evolution", op:"insert"}`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PlannedEvolutionAppend {
    /// The drifted edge (`rel.edge.*`).
    pub edge_id: String,
    /// Append slot: `(max preloaded seq for the edge) + 1`, first slot
    /// 1 (edges `next_seq` precedent).
    pub seq: i64,
    /// In-game day stamped on the entry — `DriftInput::day_after`
    /// (§3.4: evolution entries carry in-game dates, §4.2).
    pub day: i64,
    /// Kind change — always `None` (drift records strength only,
    /// §3.4 step 4).
    pub kind: Option<String>,
    /// New strength value — always `Some` (old ± the bounded delta,
    /// A7; differs from the old by ≥1 magnitude so the mutation is
    /// detectable).
    pub strength: Option<i64>,
    /// Free-form note — always `Some(DRIFT_NOTE)` (§3.4 step 4).
    pub note: Option<String>,
}

// --- T7 reports (§3.5; serde structs — no maps, deterministic field order) ----------

/// [`plan_propagation`] output: the planned belief/evidence appends
/// plus the pinned counts. Replay-exactness: identical input ⇒
/// byte-identical serialization (deterministic order + pinned tokens).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct PropagationReport {
    /// Planned `beliefs` inserts, in deterministic order: window
    /// records sorted by `(pass_id, step_seq)`, hearers sorted by id.
    pub appends: Vec<PlannedBeliefAppend>,
    /// Planned `belief_evidence` inserts — exactly one per planned
    /// belief, in the same order as `appends`.
    pub evidence: Vec<PlannedEvidenceAppend>,
    /// Pinned count (tentative, §6 OQ-T7-5): the number of planned
    /// belief appends — mirrors `appends.len()`; pinned for the
    /// stage's log line.
    pub hearer_count: usize,
    /// Pinned count: the number of DISTINCT window records considered
    /// (after `(pass_id, step_seq)` dedup), whether or not any edge
    /// tied to them.
    pub source_count: usize,
}

/// [`plan_drift`] output: the player-adjacent proposals, the distant
/// evolution appends, and the pinned counts (mirrors `proposals.len()`
/// / `appends.len()` / the M1 recorded-drift skip count).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DriftReport {
    /// Player-adjacent edges (A6): proposal only — NO mutation, NO
    /// evolution append, NO `RequestApproval` (T9's machinery).
    pub proposals: Vec<PlannedDriftProposal>,
    /// Distant-edge evolution appends, sorted by edge id.
    pub appends: Vec<PlannedEvolutionAppend>,
    /// Pinned count: mirrors `appends.len()`.
    pub drifted: usize,
    /// Pinned count: mirrors `proposals.len()`.
    pub proposed: usize,
    /// M1 replay-exactness count: distant-drift edges whose
    /// `(edge_id, day_after)` drift append is ALREADY recorded in
    /// `existing_drift` (skipped, not re-appended).
    pub skipped: usize,
}

// --- T7 internal machinery (pure; deterministic) -------------------------------------

/// Propagated-belief id derivation (OQ-T7-5 pin): `belief.prop.p` +
/// the first 32 hex chars of `sha256("{pass_id}|{step_seq}|{holder}")`.
/// Same `(source, hearer)` ⇒ same id across runs (the replay-
/// exactness requirement); the `p` (propagation) prefix keeps the slug
/// grammar valid when the raw digest would start with a digit (§1.2:
/// a slug must start `[a-z]`). sha256 — not `std`'s hasher — because
/// only a pinned algorithm is stable across compiler versions.
fn propagated_belief_id(pass_id: &str, step_seq: i64, holder: &str) -> String {
    let digest = sha256_hex(format!("{pass_id}|{step_seq}|{holder}").as_bytes());
    format!(
        "belief.prop.{PROPAGATED_ID_PREFIX}{}",
        &digest[..PROPAGATED_ID_HEX_LEN]
    )
}

/// Bounded drift delta (OQ-T7-6 pin): `+1` when the first hex char of
/// `sha256("{edge_id}|{day}")` is even, `-1` otherwise — magnitude 1
/// (the mutation is always detectable, A7), sign deterministic, no
/// wall-clock or RNG input.
fn drift_delta(edge_id: &str, day: i64) -> i64 {
    let digest = sha256_hex(format!("{edge_id}|{day}").as_bytes());
    let first = u8::from_str_radix(&digest[..1], 16).unwrap_or(0);
    if first.is_multiple_of(2) { 1 } else { -1 }
}

/// Max preloaded seq for one id (0 when none — the DAL
/// `COALESCE(MAX(seq), 0)` convention: the first append slot is 1).
fn max_preloaded_seq(keys: &BTreeSet<(String, i64)>, id: &str) -> i64 {
    keys.iter()
        .filter(|(k, _)| k == id)
        .map(|(_, s)| *s)
        .max()
        .unwrap_or(0)
}

/// §7.7 pass 3 — the information-propagation planner (§3.3). PURE:
/// returns planned writes as data (A1); the stage (T7b) commits them
/// through the effect channel (A2). Algorithm (deterministic):
/// 1. window records sorted by `(pass_id, step_seq)`, that key deduped;
/// 2. per record, plausible hearers (A4) = the endpoints of the edges
///    whose `scope_ref == record.scope`, collected into a `BTreeSet`
///    (edges are NOT sorted — the set supplies dedup and the
///    deterministic hearer order; N1 review fix);
/// 3. per `(record, hearer)`: converging skip when the derived belief
///    id is already present (replay-exactness — `apply_write` is a
///    PLAIN INSERT, so emitting a duplicate row is a hard error, not
///    wasted work), else plan one `beliefs` append (stance `uncertain`,
///    A8) + one `belief_evidence` append (provenance `simulated`, A8).
///
/// Visibility is INHERITED from the source record (A9 — not gating).
pub fn plan_propagation(input: &PropagationInput<'_>) -> PropagationReport {
    // Step 1: deterministic record order + dedup by the PK pair.
    let mut records: Vec<WindowChronicleRecord> = input.window_records.to_vec();
    records.sort_by(|a, b| (&a.pass_id, a.step_seq).cmp(&(&b.pass_id, b.step_seq)));
    let mut seen: BTreeSet<(String, i64)> = BTreeSet::new();
    records.retain(|r| seen.insert((r.pass_id.clone(), r.step_seq)));

    let mut appends: Vec<PlannedBeliefAppend> = Vec::new();
    let mut evidence: Vec<PlannedEvidenceAppend> = Vec::new();
    let mut planned: BTreeSet<String> = BTreeSet::new();
    for record in &records {
        // A4 plausibility: hearers = endpoints of scope-matching edges.
        let mut hearers: BTreeSet<String> = BTreeSet::new();
        for edge in input.edges.iter().filter(|e| {
            e.scope_ref
                .as_ref()
                .is_some_and(|s| s.as_str() == record.scope)
        }) {
            hearers.insert(edge.from_id.as_str().to_string());
            hearers.insert(edge.to_id.as_str().to_string());
        }
        for holder in hearers {
            let belief_id = propagated_belief_id(&record.pass_id, record.step_seq, &holder);
            // Converging skip: the belief (or this run's twin) exists.
            if planned.contains(&belief_id) || input.existing.belief_ids.contains(&belief_id) {
                continue;
            }
            planned.insert(belief_id.clone());
            // First free evidence slot (max preloaded + 1 ⇒ never a
            // preloaded key by construction — no defensive re-check
            // needed).
            let seq = max_preloaded_seq(&input.existing.evidence_keys, &belief_id) + 1;
            appends.push(PlannedBeliefAppend {
                belief_id: belief_id.clone(),
                pass_id: record.pass_id.clone(),
                step_seq: record.step_seq,
                holder: holder.clone(),
                stance: PROPAGATED_STANCE.to_string(),
                scope_anchor: record.scope.clone(),
                visibility: record.visibility,
            });
            evidence.push(PlannedEvidenceAppend {
                belief_id,
                seq,
                pass_id: record.pass_id.clone(),
                step_seq: record.step_seq,
                provenance: PROPAGATED_EVIDENCE_PROVENANCE.to_string(),
            });
        }
    }
    let hearer_count = appends.len();
    let source_count = records.len();
    PropagationReport {
        appends,
        evidence,
        hearer_count,
        source_count,
    }
}

/// §7.7 pass 4 — the relationship-drift planner (§3.4). PURE, same
/// discipline. Algorithm: edges sorted by id; an edge drifts iff its
/// `scope_ref` ∈ `window_scopes` (A5 trigger; a NULL `scope_ref` never
/// drifts — the documented limitation, §6 OQ-T7-2). Player-adjacent
/// edges (incident to pc, A3) are PROPOSAL-only (A6: no mutation, no
/// evolution append, no `RequestApproval` — the approval machinery is
/// T9's). Distant edges get one bounded evolution append: `strength ± 1`
/// (OQ-T7-6 pin via [`drift_delta`]; A7 magnitude), with the seq
/// continuing from max preloaded + 1 (first slot 1), stamped with
/// `day_after` (the only "now").
///
/// M1 replay-exactness (A11 addendum): a distant edge whose
/// `(edge_id, day_after)` pair is already recorded in
/// `existing_drift` is SKIPPED — the skip key is `(edge_id,
/// day_after)`, NOT `(edge_id, seq)` (a replay computes a higher seq
/// than the recorded row). Skipped edges count in
/// [`DriftReport::skipped`]; proposals are re-derived every run.
pub fn plan_drift(input: &DriftInput<'_>) -> DriftReport {
    let mut edges: Vec<&EdgeRecord> = input.edges.iter().collect();
    edges.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    let mut proposals: Vec<PlannedDriftProposal> = Vec::new();
    let mut appends: Vec<PlannedEvolutionAppend> = Vec::new();
    let mut skipped: usize = 0;
    for edge in edges {
        // A5 trigger: the edge must carry a scope AND it must be a
        // window scope (recent activity in that scope).
        let Some(scope) = edge.scope_ref.as_ref() else {
            continue;
        };
        if !input.window_scopes.contains(scope.as_str()) {
            continue;
        }
        if edge.from_id == *input.pc || edge.to_id == *input.pc {
            // A6: player-adjacent ⇒ proposal only, never a mutation.
            proposals.push(PlannedDriftProposal {
                edge_id: edge.id.as_str().to_string(),
                reason: DRIFT_PROPOSAL_REASON.to_string(),
            });
            continue;
        }
        // M1 replay-exactness (A11 addendum): skip when a drift append
        // for this (edge, day) is ALREADY recorded. The skip key is
        // `(edge_id, day_after)` — NOT `(edge_id, seq)`: a replayed
        // pass computes a higher seq than the recorded row, so a
        // seq-based skip would never fire.
        if input
            .existing_drift
            .contains(&(edge.id.as_str().to_string(), input.day_after))
        {
            skipped += 1;
            continue;
        }
        let seq = max_preloaded_seq(input.existing_evolution, edge.id.as_str()) + 1;
        let base = edge.strength.unwrap_or(DRIFT_DEFAULT_STRENGTH);
        appends.push(PlannedEvolutionAppend {
            edge_id: edge.id.as_str().to_string(),
            seq,
            day: input.day_after,
            kind: None,
            strength: Some(base + drift_delta(edge.id.as_str(), input.day_after)),
            note: Some(DRIFT_NOTE.to_string()),
        });
    }
    let drifted = appends.len();
    let proposed = proposals.len();
    DriftReport {
        proposals,
        appends,
        drifted,
        proposed,
        skipped,
    }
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

// --- T7 seam: shared bookkeeping-window pre-reads (0010-T7 §4.1) ------
//
// Same purity-line rationale as the effective-day helper above: the
// window records, the GM-view edge list, and the convergence skip sets
// are driver-side pre-reads, shared VERBATIM by the tick driver, the
// batch day-unit driver, and the window sweep (a shared helper is
// preferred over duplicated copies — drift between them would break
// the B2 byte-identity of the two folds).

/// Everything the T7 seam stages need for ONE bookkeeping window
/// (§4.1/§4.2): the window's chronicle records (day-inclusive, ALL
/// rtypes), the GM-view edge list (the drift input), and the four
/// convergence skip sets — belief ids + evidence keys (propagation),
/// evolution `(edge_id, seq)` refs (drift seq allocation), and the
/// recorded drift rows (M1: the drift skip key is `(edge_id,
/// day_after)`; the filter mirrors this module's private `DRIFT_NOTE`
/// — `note = 'sim drift' AND kind IS NULL` — as a SQL literal, the
/// PROGRESS_RTYPE mirror precedent in batch.rs).
#[derive(Clone)]
pub struct BookkeepingWindowPreloads {
    pub window_records: Vec<WindowChronicleRecord>,
    pub edges: Vec<EdgeRecord>,
    pub existing: PropagationExisting,
    pub existing_evolution: BTreeSet<(String, i64)>,
    pub existing_drift: BTreeSet<(String, i64)>,
}

/// Pre-read one bookkeeping window `window` (day-inclusive both ends)
/// for the T7 seam stages. `step` names the calling driver stage for
/// the named-failure shape (the drivers' `driver_error` pattern):
/// `day_tick` / `day_unit` / `window_sweep`. `exclude_pass_id` is the
/// calling pass's OWN pass id: its rows are EXCLUDED from the window —
/// a pass's outputs are not its inputs. Without the exclusion a re-run
/// of the same pass id would see the rows its previous run committed
/// (they carry `day` inside the window), drifting the T7 fold away from
/// the first run's — which breaks replay-exactness (the tick's
/// byte-identical row replacement pins it) AND the tick/day-unit B2
/// byte-identity (both drivers share `sim_tick_d<day>`, so both exclude
/// the SAME rows and fold IDENTICALLY). Other passes' rows inside the
/// window (e.g. a sweep seeing tick rows) are legitimate inputs and are
/// KEPT.
pub fn bookkeeping_window_preloads(
    store: &Store,
    step: &'static str,
    window: (i64, i64),
    exclude_pass_id: &str,
) -> Result<BookkeepingWindowPreloads, PipelineError> {
    let fail = |what: &'static str, e: String| {
        PipelineError::StageFailed(FlowError::StageFailed {
            step,
            message: format!("bookkeeping pre-read {what}: {e}"),
        })
    };
    // Window records: day-inclusive, NO rtype filter (§4.2), minus the
    // calling pass's own rows (replay-exactness, see the fn doc).
    let records = query(
        store,
        &RecordFilter {
            day_range: Some(window),
            ..RecordFilter::default()
        },
        None,
    )
    .map_err(|e| fail("window records", e.to_string()))?;
    let window_records = records
        .into_iter()
        .filter(|r| r.pass_id != exclude_pass_id)
        .map(|r| WindowChronicleRecord {
            pass_id: r.pass_id,
            step_seq: r.step_seq as i64,
            day: r.day,
            scope: r.scope,
            visibility: r.visibility,
            rtype: r.rtype,
        })
        .collect();
    // Edges: GM view (audience None = all), default filter.
    let edges = list_edges(store, &EdgeFilter::default(), None)
        .map_err(|e| fail("edge list", e.to_string()))?;
    // Convergence skip sets — full-table reads (§4.1 allows scoping as
    // an optional optimization; full reads are simplest and
    // deterministic).
    let belief_ids: BTreeSet<String> = store
        .query("SELECT belief_id FROM beliefs", &[])
        .map_err(|e| fail("beliefs skip set", e.to_string()))?
        .into_iter()
        .filter_map(|row| row.get(0).and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let evidence_keys: BTreeSet<(String, i64)> = store
        .query("SELECT belief_id, seq FROM belief_evidence", &[])
        .map_err(|e| fail("evidence skip set", e.to_string()))?
        .into_iter()
        .filter_map(|row| {
            let id = row.get(0).and_then(|v| v.as_str()).map(str::to_string)?;
            let seq = row.get(1).and_then(|v| v.as_i64())?;
            Some((id, seq))
        })
        .collect();
    let evolution_keys: BTreeSet<(String, i64)> = store
        .query("SELECT edge_id, seq FROM edge_evolution", &[])
        .map_err(|e| fail("evolution skip set", e.to_string()))?
        .into_iter()
        .filter_map(|row| {
            let edge = row.get(0).and_then(|v| v.as_str()).map(str::to_string)?;
            let seq = row.get(1).and_then(|v| v.as_i64())?;
            Some((edge, seq))
        })
        .collect();
    // M1 recorded-drift rows: `note = 'sim drift' AND kind IS NULL`
    // (DRIFT_NOTE mirrored as a SQL literal — see the struct doc).
    let drift_keys: BTreeSet<(String, i64)> = store
        .query(
            "SELECT edge_id, day FROM edge_evolution \
             WHERE note = 'sim drift' AND kind IS NULL",
            &[],
        )
        .map_err(|e| fail("drift skip set", e.to_string()))?
        .into_iter()
        .filter_map(|row| {
            let edge = row.get(0).and_then(|v| v.as_str()).map(str::to_string)?;
            let day = row.get(1).and_then(|v| v.as_i64())?;
            Some((edge, day))
        })
        .collect();
    Ok(BookkeepingWindowPreloads {
        window_records,
        edges,
        existing: PropagationExisting {
            belief_ids,
            evidence_keys,
        },
        existing_evolution: evolution_keys,
        existing_drift: drift_keys,
    })
}

// --- T7 seam: shared insert materialization (0010-T7 §3.5/§3.6) ----
//
// Planned appends become effect-channel inserts — plain INSERTs (safe:
// the converging planner skips present rows), sorted by target PK so
// the journal/commit order is reproducible. Emitted by the SAME stage
// that plans them (§4.2 tick/day-unit collect fold; §4.3 sweep stages),
// so they stage in the pass txn and commit at the driver's barrier.
// SHARED by both drivers (tick.rs + batch.rs) so the two folds emit
// byte-identical effect streams (B2).

/// Propagation inserts (§3.5): `beliefs` rows sorted by `belief_id`,
/// then `belief_evidence` rows sorted by `(belief_id, seq)`. The
/// `subject` cell is the [`BeliefSubject::Chronicle`] tagged form
/// SERIALIZED AS A JSON STRING (the beliefs DAL stores `subject` as
/// `Value::Text(subject.to_json().to_string())` — and the effect
/// channel's `json_to_value` refuses nested objects), so the cell
/// round-trips through the beliefs reader verbatim.
pub fn propagation_insert_effects(report: &PropagationReport) -> Vec<Effect> {
    let mut appends = report.appends.iter().collect::<Vec<_>>();
    appends.sort_by(|a, b| a.belief_id.cmp(&b.belief_id));
    let mut evidence = report.evidence.iter().collect::<Vec<_>>();
    evidence.sort_by(|a, b| (&a.belief_id, a.seq).cmp(&(&b.belief_id, b.seq)));
    let mut effects = Vec::with_capacity(appends.len() + evidence.len());
    for append in appends {
        effects.push(Effect::StoreWrite(serde_json::json!({
            "table": "beliefs",
            "op": "insert",
            "row": {
                "belief_id": append.belief_id,
                "subject": BeliefSubject::Chronicle {
                    pass_id: append.pass_id.clone(),
                    step_seq: append.step_seq,
                }
                .to_json()
                .to_string(),
                "holder": append.holder,
                "stance": append.stance,
                "scope_anchor": append.scope_anchor,
                "visibility": append.visibility.as_text(),
            },
        })));
    }
    for link in evidence {
        effects.push(Effect::StoreWrite(serde_json::json!({
            "table": "belief_evidence",
            "op": "insert",
            "row": {
                "belief_id": link.belief_id,
                "seq": link.seq,
                "pass_id": link.pass_id,
                "step_seq": link.step_seq,
                "provenance": link.provenance,
            },
        })));
    }
    effects
}

/// Drift inserts (§3.5): `edge_evolution` rows sorted by
/// `(edge_id, seq)` — `kind: null`, the bounded-delta `strength`, and
/// the pinned `note: "sim drift"` (the M1 recorded-drift filter keys
/// on exactly this shape).
pub fn drift_insert_effects(report: &DriftReport) -> Vec<Effect> {
    let mut appends = report.appends.iter().collect::<Vec<_>>();
    appends.sort_by(|a, b| (&a.edge_id, a.seq).cmp(&(&b.edge_id, b.seq)));
    appends
        .into_iter()
        .map(|append| {
            Effect::StoreWrite(serde_json::json!({
                "table": "edge_evolution",
                "op": "insert",
                "row": {
                    "edge_id": append.edge_id,
                    "seq": append.seq,
                    "day": append.day,
                    "kind": append.kind,
                    "strength": append.strength,
                    "note": append.note,
                },
            }))
        })
        .collect()
}
