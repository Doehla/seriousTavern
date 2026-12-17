//! §7.2 schedule adjustment flow (0010-T9a core): flag → propose →
//! validate → apply/reject → dispose, over the §3.6 scheduling metadata.
//!
//! Structure (T9a = core only; the seam wiring in tick.rs/batch.rs is
//! T9b):
//!
//! * [`plan_schedule_adjustments`] — PURE detection (R1 window
//!   violation, R2 prerequisite ordering, R3 resource shortfall) over
//!   driver-preloaded inputs: ZERO store access, deterministic (events
//!   sorted by id; ALL outputs sorted; no wall clock/network/RNG).
//! * [`validate_proposal`] — deterministic pre-apply validation with
//!   NAMED refusal reasons ([`ScheduleValidationError`]); re-runnable at
//!   apply time against CURRENT store state.
//! * [`apply_schedule_adjustment`] — the ONE committed unit (A8):
//!   bundle read-modify-write + `event_dispositions` UPSERT + ONE
//!   disposition chronicle row; mid-unit failure ⇒ rollback + named
//!   error.
//! * [`merge_routed_items`] — PURE merge helper folding T8 consistency
//!   flags + T6/T8 unverified items + T7/T8 proposals into the report's
//!   `routed` list (A7; drivers call it identically).
//! * [`schedule_preloads`] — the driver's ONLY store reads for the flow.
//!
//! # Adjudication dispositions (§0b — authoritative)
//!
//! * **A1 (notify, not gate):** protected targets are NOT gated — apply
//!   PROCEEDS without [`Confirmation`]; the confirmation is an OPTIONAL
//!   affordance recorded with the disposition when supplied. The R3
//!   re-check and the protected check inside [`validate_proposal`] are
//!   therefore INFORMATIONAL: R3 raises no proposals (nothing to
//!   re-check) and protected is notify-not-gate (nothing to block) —
//!   both are vacuous by design at validation time (recorded per §8.3).
//! * **A3 (transitive):** dependent sets are the FULL transitive
//!   closure; each node's change is recomputed against its predecessor's
//!   PROPOSED date; a visited-set cycle guard makes traversal total —
//!   cycle ⇒ plan-time flag WITHOUT proposal, validate/apply-time named
//!   [`ScheduleValidationError::DependencyCycle`] refusal (never panic).
//! * **A4 (two-layer):** the chronicle row is append-only HISTORY; the
//!   [`event_dispositions`] table (§8.2 carrier) is the CURRENT source
//!   of truth, UPSERTed per apply/reject (latest wins), scoped to the
//!   proposal TARGET only — dependent members ride the bundle's
//!   chronicle row, not their own records.
//! * **A5:** R3 shortfalls are FLAG-ONLY (GM adjudicates; no
//!   deterministic timeline change in T9 code).
//!
//! # Pinned build-time decisions (implementation-verify record)
//!
//! * Input views bind to the REAL item DAL types ([`OwnedItem`]/
//!   [`CatalogItem`]) per §6(d) ("the brief pins the SHAPE, the
//!   implementer binds names") — the T8 preload precedent
//!   (`BookkeepingT8Preloads`) uses the same types.
//! * `ApplyRequest` carries an explicit `day: i64` (caller-provided
//!   disposition day): both disposition carriers (§8.2 `event_dispositions`
//!   and the chronicle row) require a day, and the caller is the only
//!   source — the §3.6 field list omitted it (recorded deviation).
//! * Transitive recompute formula (member D): `new = max(D.current,
//!   max over D's event.* prereqs P of eff(P)+1)` where
//!   `eff(P) = max(base(P), P.window_end.unwrap_or(base(P)))` and
//!   `base(P)` = the PROPOSED date if P is a bundle member else its
//!   current scheduled date. ALL closure members stay in the dependent
//!   list even when recomputed == current (apply is idempotent per
//!   member). Invalid arithmetic (i64 overflow) ⇒ flag WITHOUT proposal.
//! * `item.catalog.*` resource refs sum owned qty by `catalog_ref ==
//!   req.id`; `item.owned.*` refs use that record's qty directly (0 if
//!   absent). `resclass.*` refs aggregate owned qty of catalog entries
//!   whose derived key (`resclass_ref.kind()` if Some, else `category` —
//!   the `resource_rule()` key derivation) equals `req.id.kind()`.
//! * Multi-rule pin: flags raise per broken (dependent, prereq) pair;
//!   ONE R2 proposal per dependent target computed against the MAX
//!   effective date of all its broken prereqs + 1. R1/R2 proposals are
//!   separate entries sorted by (target, rule token — the first evidence
//!   token's rule prefix).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use doltlite::Value;

use serde::{Deserialize, Serialize};

use crate::calendar::Date;
use crate::characters::get_character;
use crate::chronicle::{
    ChronicleError, ChronicleRecord, Provenance, Visibility, append, provenance_to_text,
};
use crate::edges::get_edge;
use crate::ids::EntityId;
use crate::items::{CatalogItem, ItemError, OwnedItem, list_catalog_items, list_owned_items};
use crate::orgs::get_org;
use crate::simulation::SimulationError;
use crate::simulation::bookkeeping::{
    ConsistencyFlag, ConsistencyKind, DeadlineClockItem, DeadlineClockItemKind, ObligationItem,
    ObligationItemKind, PlannedDriftProposal, PlotAssessmentItem, PlotAssessmentKind,
};
use crate::simulation::protected::protected_event_ids;
use crate::store::{
    EventError, EventRecord, ResourceReq, Store, StoreError, StoreWrite, WriteOp, get_event,
    list_events_scheduled_between, update_event,
};
use crate::threads::get_thread;

// --- error vocabulary ------------------------------------------------------------

/// The preloads error ([`schedule_preloads`]): the ONLY store access the
/// flow's driver side performs. Hand-rolled named enum (EventError
/// `From<StoreError>` precedent) — T9a does NOT pull the flow's
/// PipelineError surface into the library-first schedule module.
#[derive(Debug)]
pub enum SchedulePreloadError {
    /// The owned-items read failed.
    OwnedItems(ItemError),
    /// The catalog read failed.
    Catalog(ItemError),
    /// The scheduled-events read failed.
    Events(EventError),
    /// The protected-event read failed.
    Protected(SimulationError),
}

impl fmt::Display for SchedulePreloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnedItems(e) => write!(f, "schedule preloads: owned items: {e}"),
            Self::Catalog(e) => write!(f, "schedule preloads: catalog: {e}"),
            Self::Events(e) => write!(f, "schedule preloads: events: {e}"),
            Self::Protected(e) => write!(f, "schedule preloads: protected: {e}"),
        }
    }
}

impl std::error::Error for SchedulePreloadError {}

// NOTE: no blanket `From` impls — the owned/catalog item reads share
// `ItemError`, so the variant split happens explicitly at the call site
// in `schedule_preloads` (the error carries the read's identity).

/// The pre-apply validation refusal vocabulary (§3.5 — NAMED reasons;
/// §8.3 removed `ConfirmationRequired`: A1 is notify-not-gate).
///
/// Checks run in pinned order inside [`validate_proposal`]: (1) target +
/// dependent id grammar/existence, (2) date/window arithmetic,
/// (3) dependency-cycle refusal over the bundle set re-derived from
/// CURRENT store state. The R3 re-check and protected check are
/// informational (vacuous by design — see module docs, A1/A5).
#[derive(Debug)]
pub enum ScheduleValidationError {
    /// A target/dependent id failed the §1.2 grammar (`EntityId::parse`).
    BadTargetId { raw: String },
    /// A parsed target/dependent id does not resolve to a live event
    /// (dangling — the proposal is stale).
    UnknownTarget { event_id: String },
    /// A proposed day number is outside the calendar (negative — the
    /// only invalid day number, §3.4).
    InvalidDate { day: i64 },
    /// Window arithmetic broken: both window bounds present (in the
    /// change or in the resulting record) with start > end.
    WindowOrder { start: i64, end: i64 },
    /// The bundle's dependency edges (re-derived from current state)
    /// contain a cycle — the bundle cannot be applied atomically.
    DependencyCycle { ids: Vec<String> },
    /// The underlying store read failed.
    Store(StoreError),
}

impl fmt::Display for ScheduleValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadTargetId { raw } => {
                write!(f, "schedule target id `{raw}` fails the id grammar")
            }
            Self::UnknownTarget { event_id } => {
                write!(
                    f,
                    "schedule target `{event_id}` does not resolve to a live event"
                )
            }
            Self::InvalidDate { day } => {
                write!(f, "schedule date day {day} is before the calendar epoch")
            }
            Self::WindowOrder { start, end } => {
                write!(
                    f,
                    "schedule window order broken: start {start} is after end {end}"
                )
            }
            Self::DependencyCycle { ids } => {
                write!(f, "schedule bundle dependency cycle: {}", ids.join(" -> "))
            }
            Self::Store(e) => write!(f, "schedule store read failed: {e}"),
        }
    }
}

impl std::error::Error for ScheduleValidationError {}

impl From<StoreError> for ScheduleValidationError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// The apply-path error vocabulary (§3.6 — named reasons; mid-unit
/// failure ⇒ rollback + one of these, never a partial write).
#[derive(Debug)]
pub enum ScheduleApplyError {
    /// Re-validation refused the proposal (the named variant passes
    /// through unchanged).
    Validation(ScheduleValidationError),
    /// An event read/write inside the transaction failed.
    Event(EventError),
    /// The transaction itself failed (begin/apply_write/commit/abort).
    Store(StoreError),
    /// The disposition chronicle row failed (invalid record or duplicate
    /// `(pass_id, step_seq)` addressing).
    Chronicle(ChronicleError),
    /// The routed-apply unit refused (0010-T13 P7): re-validation
    /// against CURRENT state (the named validation variant passes
    /// through — a dead routed subject is a stale refusal that rejects
    /// the WHOLE unit; no partial write).
    RoutedApply(ScheduleValidationError),
}

impl fmt::Display for ScheduleApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(e) => write!(f, "schedule apply refused: {e}"),
            Self::Event(e) => write!(f, "schedule apply: event store failed: {e}"),
            Self::Store(e) => write!(f, "schedule apply: store transaction failed: {e}"),
            Self::Chronicle(e) => write!(f, "schedule apply: disposition chronicle failed: {e}"),
            Self::RoutedApply(e) => write!(f, "routed apply refused: {e}"),
        }
    }
}

impl std::error::Error for ScheduleApplyError {}

// --- detection + proposal vocabulary (§3.3/§3.4) -----------------------------------

/// The CLOSED flag kind enum (§3.3; ConsistencyKind precedent — snake_case
/// TEXT tokens, strict serde): R1/R2 yield proposals, R3 is flag-only (A5).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleFlagKind {
    /// R1: `scheduled_date` outside the declared window.
    WindowViolation,
    /// R2: an `event.*` prerequisite is scheduled after its dependent.
    PrereqOrdering,
    /// R3: a `resource_reqs` entry is short (flag-only, A5).
    ResourceShortfall,
}

impl ScheduleFlagKind {
    /// The snake_case TEXT token (matches the serde rename; used for
    /// deterministic sorting and evidence prefixes).
    pub fn token(self) -> &'static str {
        match self {
            Self::WindowViolation => "window_violation",
            Self::PrereqOrdering => "prereq_ordering",
            Self::ResourceShortfall => "resource_shortfall",
        }
    }
}

/// One detected schedule flag (§3.3). `player_facing` marks membership
/// in `protected ∪ pc_attended` (A1: notify set — NOT a gate).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ScheduleFlag {
    /// The detection rule kind.
    pub kind: ScheduleFlagKind,
    /// The flagged event id (string form — reports are wire data).
    pub target: String,
    /// The flag's subjects (string ids — deterministic, sorted at source).
    pub subjects: Vec<String>,
    /// Deterministic evidence tokens (rule id + compared day numbers/qty).
    pub evidence: Vec<String>,
    /// The human-readable flag message (static template per rule).
    pub message: String,
    /// `protected ∋ target ∨ pc_attended ∋ target` (A1 notify marking).
    pub player_facing: bool,
}

/// One proposed scheduling change (§3.4): day numbers only. T9 proposes
/// `scheduled_date` MOVES only — window/prereq/resource SUBSTITUTIONS
/// stay `None` (deterministic code doesn't invent new windows/prereqs;
/// §7.2 lists them as proposal KINDS, this rule set instantiates the
/// date-move kind — the omission is deliberate, recorded). `None` fields
/// leave the stored row unchanged at apply time.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct ScheduleChange {
    /// The proposed new scheduled date (day number).
    pub new_scheduled_date: Option<i64>,
    /// The proposed window start (day number) — T9 leaves `None`.
    pub window_start: Option<i64>,
    /// The proposed window end (day number) — T9 leaves `None`.
    pub window_end: Option<i64>,
}

/// One dependent-bundle member adjustment (§3.4/A3): the target's move
/// recomputed against the PROPOSED dates of bundle members.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DependentAdjustment {
    /// The dependent event id (string form).
    pub target: String,
    /// The recomputed change for this member (absolute day numbers).
    pub change: ScheduleChange,
    /// Deterministic reason template (why this member moves).
    pub reason: String,
}

/// One schedule proposal (§3.4): target + change + the FULL transitive
/// dependent bundle (A3) — one atomic apply unit (A8).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ScheduleProposal {
    /// The target event id (string form).
    pub target: String,
    /// The proposed change (absolute day numbers).
    pub change: ScheduleChange,
    /// Deterministic per-rule reasoning (static template, no clock).
    pub reasoning: String,
    /// Deterministic evidence tokens (first token carries the rule
    /// prefix — proposals sort by (target, rule token)).
    pub evidence: Vec<String>,
    /// The transitive dependent adjustments, sorted by target id.
    /// Members whose recompute equals their current date are KEPT
    /// (no-op members; apply is idempotent per member — pinned).
    pub dependents: Vec<DependentAdjustment>,
    /// `protected ∋ target ∨ pc_attended ∋ target` (A1 notify marking).
    pub player_facing: bool,
}

/// One routed item (A7 passthrough): T8 consistency flags + T6/T8
/// unverified items + T7/T8 proposals ENTER T9's vocabulary as flags
/// with disposition tracking; their APPLY is T13 (never here).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct RoutedItem {
    /// The CLOSED source token: `t8_consistency` | `t6_obligation` |
    /// `t6_pred_blocked` | `t7_drift` | `t8_plot_review`.
    pub source: String,
    /// The source record's reference (flag kind token / thread id /
    /// edge id / subject id — string form).
    pub source_ref: String,
    /// The routed subject (string form).
    pub subject: String,
    /// Player-adjacent marking (T6/T8 derived; T7 drift proposals are
    /// player-adjacent by construction).
    pub player_adjacent: bool,
    /// The deterministic message (source item's own message/evidence).
    pub message: String,
}

/// The §7.2 flow's report (§3.7 — the shared payload shape for the
/// tick reconcile row, the sweep step-8 row, and library callers):
/// sorted outputs, byte-identical replays (T6-T8 discipline).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ScheduleAdjustmentReport {
    /// The inspected window `(start, end)` day numbers (carried for the
    /// seam rows; the planner treats the WHOLE event set as relevant —
    /// the pinned horizon rule, ConsistencyInput precedent).
    pub window: (i64, i64),
    /// The injected "now" day number.
    pub day: i64,
    /// Flags sorted by (kind token, target, subjects, evidence, message).
    pub flags: Vec<ScheduleFlag>,
    /// Proposals sorted by (target, rule token — first evidence prefix).
    pub proposals: Vec<ScheduleProposal>,
    /// Routed passthrough items sorted by (source, source_ref, subject).
    pub routed: Vec<RoutedItem>,
}

/// The driver-preloaded inputs for [`plan_schedule_adjustments`] (§3.2 —
/// the planner is PURE over this struct; the driver does ALL store
/// reads via [`schedule_preloads`]).
#[derive(Debug)]
pub struct ScheduleInspectInput<'a> {
    /// The event set (the SAME preload horizon T8 pins — window +
    /// upcoming; the planner treats ALL events in the set as relevant).
    pub events: &'a [EventRecord],
    /// Owned inventory rows (items DAL — the R3 qty source; §6(d) name
    /// binding).
    pub owned_items: &'a [OwnedItem],
    /// The catalog (the resclass_ref/category aggregation-key source).
    pub catalog: &'a [CatalogItem],
    /// The protected event ids (`protected_event_ids` — A1 notify set).
    pub protected: &'a BTreeSet<EntityId>,
    /// The PC-attended event ids (the driver supplies the source —
    /// T9b binds it; A1: the player-facing set is the UNION).
    pub pc_attended: &'a BTreeSet<EntityId>,
    /// The window bounds `(start, end)` day numbers (carried to the
    /// report).
    pub window: (i64, i64),
    /// The injected "now" day number (no wall clock anywhere).
    pub day: i64,
}

// --- apply vocabulary (§3.6) -------------------------------------------------------

/// The caller's decision on a proposal (§3.6): apply the bundle, or
/// reject it (reject = ONE disposition row + upsert; event rows
/// UNCHANGED — "rejected proposals remain flags with logged
/// disposition").
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyDecision {
    /// Apply the bundle (ONE committed unit, A8).
    Apply,
    /// Reject the proposal with a named reason.
    Reject { reason: String },
}

/// The OPTIONAL confirmation affordance (§3.6/§8.3-A1): NOT a gate —
/// when supplied it is recorded with the disposition; apply proceeds
/// without it even on protected targets (notify, not gate).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Confirmation {
    /// The confirming actor token (caller-defined — "player"/etc.).
    pub by: String,
    /// The day number the confirmation was given.
    pub at_day: i64,
}

/// One apply/reject request (§3.6). `pass_id` + `step_seq` are the
/// CALLER-provided chronicle addressing (A4 — the module validates,
/// never generates); `day` is the caller-provided disposition day
/// (both disposition carriers require it — pinned deviation record).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ApplyRequest {
    /// The accepted bundle (re-validated at apply time against CURRENT
    /// state — a proposal validated at flag time may be stale).
    pub proposal: ScheduleProposal,
    /// The caller's decision.
    pub decision: ApplyDecision,
    /// The OPTIONAL confirmation (recorded with the disposition when
    /// supplied — never required, §8.3-A1).
    pub confirmation: Option<Confirmation>,
    /// The provenance split (A8): Authored = player-confirmed,
    /// Simulated = AI-GM-applied (tests pin BOTH).
    pub provenance: Provenance,
    /// The caller-provided chronicle pass id (addressing).
    pub pass_id: String,
    /// The caller-provided chronicle step index (addressing; the
    /// disposition row id is `{pass_id}#{step_seq}`).
    pub step_seq: usize,
    /// The caller-provided disposition day number (chronicle row +
    /// `event_dispositions.day`).
    pub day: i64,
}

/// The apply/reject outcome (deterministic — no wall clock, no commit
/// hashes; the caller's addressing pins identity).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ApplyOutcome {
    /// The decision recorded (`"applied"` | `"rejected"`).
    pub decision: String,
    /// The disposition chronicle row id (`{pass_id}#{step_seq}`).
    pub disposition_row_id: String,
    /// The event ids whose scheduling rows were rewritten (empty on
    /// reject — event rows UNCHANGED).
    pub updated_events: Vec<String>,
}

// --- internal planning machinery (pure; §3.2) -------------------------------------

/// Events sorted by id (input-order independence — a TOTAL order; ids
/// are unique per input). The planner's canonical iteration order.
fn sorted_events(events: &[EventRecord]) -> Vec<&EventRecord> {
    let mut sorted: Vec<&EventRecord> = events.iter().collect();
    sorted.sort_by(|a, b| a.event_id.as_str().cmp(b.event_id.as_str()));
    sorted
}

/// The index: prereq id -> sorted list of dependent event ids (the R2
/// detection + closure traversal source). Built from ALL input events;
/// `pred.*`/`scope.*` prereqs are skipped (A2/OQ-T9-1 — only `event.*`
/// prereqs participate in ordering).
fn prereq_dependent_index(events: &[EventRecord]) -> BTreeMap<String, Vec<String>> {
    let mut index: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for event in sorted_events(events) {
        for prereq in &event.prereqs {
            if prereq.domain() != "event" {
                continue;
            }
            index
                .entry(prereq.as_str().to_string())
                .or_default()
                .push(event.event_id.as_str().to_string());
        }
    }
    // Dedupe + sort each list (a malformed input may repeat a prereq;
    // the index stays a deterministic sorted set).
    for list in index.values_mut() {
        list.sort();
        list.dedup();
    }
    index
}

/// The A1 player-facing marking: membership in `protected ∪
/// pc_attended` (notify set — never a gate).
fn player_facing(
    id: &EntityId,
    protected: &BTreeSet<EntityId>,
    pc_attended: &BTreeSet<EntityId>,
) -> bool {
    protected.contains(id) || pc_attended.contains(id)
}

/// R1 (§3.3): window violation detection. `window_start`/`window_end`
/// present AND `scheduled_date` outside [start, end] (day-number
/// comparison) ⇒ flag + proposal to the NEAREST bound (start if before
/// start, end if after end). No window ⇒ no R1.
fn detect_r1(
    event: &EventRecord,
    protected: &BTreeSet<EntityId>,
    pc_attended: &BTreeSet<EntityId>,
) -> Option<(ScheduleFlag, ScheduleChange, Vec<String>)> {
    let scheduled = event.scheduled_date.day_number();
    // Violation ⇔ scheduled outside [start, end] (day-number
    // comparison). The proposal moves to the NEAREST bound; a malformed
    // window (start > end — impossible for stored records, §3.6) keeps
    // the original start-first precedence.
    let before_start = event
        .window_start
        .is_some_and(|start| scheduled < start.day_number());
    let after_end = event
        .window_end
        .is_some_and(|end| scheduled > end.day_number());
    if !before_start && !after_end {
        return None;
    }
    let (bound, bound_name) = if before_start {
        (
            event.window_start.map_or(scheduled, |d| d.day_number()),
            "window_start",
        )
    } else {
        (
            event.window_end.map_or(scheduled, |d| d.day_number()),
            "window_end",
        )
    };
    let id = event.event_id.as_str().to_string();
    let evidence = vec![format!(
        "r1_window_violation:{id}:scheduled_day={scheduled}:bound={bound_name}:bound_day={bound}"
    )];
    let flag = ScheduleFlag {
        kind: ScheduleFlagKind::WindowViolation,
        target: id.clone(),
        subjects: vec![id.clone()],
        evidence: evidence.clone(),
        message: format!(
            "event {id} is scheduled on day {scheduled}, outside its window ({bound_name} day {bound})"
        ),
        player_facing: player_facing(&event.event_id, protected, pc_attended),
    };
    Some((
        flag,
        ScheduleChange {
            new_scheduled_date: Some(bound),
            ..ScheduleChange::default()
        },
        evidence,
    ))
}

// --- R2 detection + transitive bundle machinery (pure; §3.3/§8.3-A3) --------------

/// The R2 effective-date arithmetic (§3.3): `eff(P) = max(P.scheduled,
/// P.window_end.unwrap_or(P.scheduled))` in day-number space, given the
/// base date (`base(P)` = the PROPOSED date if P is a bundle member,
/// else its current scheduled date).
fn effective_day(base: i64, window_end: Option<Date>) -> i64 {
    match window_end {
        Some(end) => base.max(end.day_number()),
        None => base,
    }
}

/// One broken (dependent, prereq) pair (§3.3): `prereq.scheduled_date >
/// dependent.scheduled_date` ⇒ ordering broken. `pred.*`/`scope.*`
/// prereqs are skipped (A2/OQ-T9-1); a dangling `event.*` prereq raises
/// NO R2 flag (T8 DanglingRef covers it — the division of labour,
/// §5 test 2).
fn detect_r2_pairs<'a>(
    events: &'a [EventRecord],
    by_id: &BTreeMap<String, &'a EventRecord>,
) -> Vec<(String, String, i64, i64)> {
    // (dependent_id, prereq_id, prereq_day, dependent_day) — one entry
    // per broken pair; events iterate in id order, prereqs in stored
    // order (deterministic; the caller sorts the flags anyway).
    let mut pairs = Vec::new();
    for event in sorted_events(events) {
        let dep_day = event.scheduled_date.day_number();
        for prereq in &event.prereqs {
            if prereq.domain() != "event" {
                continue;
            }
            let Some(pr) = by_id.get(prereq.as_str()) else {
                continue; // dangling — T8 DanglingRef covers it
            };
            let prereq_day = pr.scheduled_date.day_number();
            if prereq_day > dep_day {
                pairs.push((
                    event.event_id.as_str().to_string(),
                    prereq.as_str().to_string(),
                    prereq_day,
                    dep_day,
                ));
            }
        }
    }
    pairs
}

// --- R3 detection (flag-only, A5; §3.3) -------------------------------------------

/// The catalog entry's derived aggregation key — the `resource_rule()`
/// key derivation (bookkeeping.rs:1165-1179): `resclass_ref.kind()`
/// when Some, else `category`.
fn catalog_key(entry: &CatalogItem) -> &str {
    match &entry.resclass_ref {
        Some(id) => id.kind(),
        None => entry.category.as_str(),
    }
}

/// The owned-qty total for one resource req (§3.3 R3), per the pinned
/// id-domain rules:
///
/// * `item.catalog.*` refs: sum owned qty by `catalog_ref == req.id`.
/// * `item.owned.*` refs: that record's qty directly (0 when absent).
/// * `resclass.*` refs: aggregate owned qty of catalog entries whose
///   derived key ([`catalog_key`]) equals `req.id.kind()`.
/// * any other domain (unreachable past the §3.6 whitelist): 0.
fn owned_qty_for(req: &ResourceReq, owned_items: &[OwnedItem], catalog: &[CatalogItem]) -> i64 {
    match req.id.domain() {
        "item" => {
            if req.id.kind() == "catalog" {
                owned_items
                    .iter()
                    .filter(|o| o.catalog_ref == req.id)
                    .map(|o| o.qty)
                    .sum()
            } else if req.id.kind() == "owned" {
                owned_items
                    .iter()
                    .find(|o| o.owned_id == req.id)
                    .map_or(0, |o| o.qty)
            } else {
                0
            }
        }
        "resclass" => {
            let want = req.id.kind();
            owned_items
                .iter()
                .filter_map(|o| {
                    catalog
                        .iter()
                        .find(|c| c.catalog_id == o.catalog_ref)
                        .map(|c| (c, o.qty))
                })
                .filter(|(c, _)| catalog_key(c) == want)
                .map(|(_, qty)| qty)
                .sum()
        }
        _ => 0,
    }
}

/// R3 (§3.3/A5): shortfall detection — FLAG ONLY (no proposal; the GM
/// adjudicates substitution). `qty: None` = "some" (satisfied iff owned
/// >= 1); `Some(q)` satisfied iff owned >= q.
fn detect_r3(
    event: &EventRecord,
    owned_items: &[OwnedItem],
    catalog: &[CatalogItem],
    protected: &BTreeSet<EntityId>,
    pc_attended: &BTreeSet<EntityId>,
) -> Vec<ScheduleFlag> {
    let mut flags = Vec::new();
    for req in &event.resource_reqs {
        let owned = owned_qty_for(req, owned_items, catalog);
        let short = match req.qty {
            None => owned < 1,
            Some(q) => owned < i64::from(q),
        };
        if !short {
            continue;
        }
        let id = event.event_id.as_str().to_string();
        let req_str = req.id.as_str().to_string();
        let required = req
            .qty
            .map_or_else(|| "some".to_string(), |q| q.to_string());
        let mut subjects = vec![id.clone(), req_str.clone()];
        subjects.sort();
        subjects.dedup();
        flags.push(ScheduleFlag {
            kind: ScheduleFlagKind::ResourceShortfall,
            target: id.clone(),
            subjects,
            evidence: vec![format!(
                "r3_resource_shortfall:{id}:{req_str}:owned={owned}:required={required}"
            )],
            message: format!(
                "event {id} requires {req_str} (owned {owned}, required {required}) — \
                 shortfall is flag-only (A5); the GM adjudicates substitution"
            ),
            player_facing: player_facing(&event.event_id, protected, pc_attended),
        });
    }
    flags
}

// --- transitive bundle machinery (A3; §8.3) ----------------------------------------

/// Why a bundle could NOT be planned (§3.3 "invalid ⇒ flag without
/// proposal" / §8.3 cycle refusal): named, never a panic.
enum BundleRefusal {
    /// The bundle's induced dependency subgraph has a cycle — the
    /// stalled (uncountable) member ids, sorted.
    Cycle { ids: Vec<String> },
    /// i64 overflow in the day arithmetic — the offending member id.
    Overflow { member: String },
}

/// The transitive dependent closure of `target` (§8.3-A3: FULL closure,
/// not direct refs only): every event reachable from `target` via
/// `event.*` prereq→dependent edges. Visited-set guarded (total — no
/// hang on cyclic data).
fn dependent_closure(target: &str, dep_index: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    let mut members: BTreeSet<String> = BTreeSet::new();
    let mut frontier: Vec<String> = vec![target.to_string()];
    while let Some(id) = frontier.pop() {
        if !members.insert(id.clone()) {
            continue; // visited — total, never hangs
        }
        if let Some(deps) = dep_index.get(&id) {
            frontier.extend(deps.iter().cloned());
        }
    }
    members
}

/// Build one bundle (§3.4/A3): `target` keeps its DETECTED date; every
/// other closure member's date is recomputed in topological order as
/// `max(current, max over event.* prereqs P of eff(P)+1)` where
/// `eff(P) = max(base(P), P.window_end.unwrap_or(base(P)))` and
/// `base(P)` = the PROPOSED date if P is a member else its current date.
/// Dangling prereqs contribute nothing (T8 DanglingRef covers them).
/// Cyclic induced subgraph ⇒ [`BundleRefusal::Cycle`]; overflow ⇒
/// [`BundleRefusal::Overflow`]. Returns id → proposed date (ALL members,
/// sorted; no-op members included — pinned).
fn build_bundle(
    target: &str,
    target_date: i64,
    by_id: &BTreeMap<String, &EventRecord>,
    dep_index: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, i64>, BundleRefusal> {
    let members = dependent_closure(target, dep_index);
    // Kahn topological sort over the induced subgraph (edges P→D where
    // P is an event.* prereq of D and both are members).
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in &members {
        in_degree.insert(id.clone(), 0);
    }
    for id in &members {
        let Some(record) = by_id.get(id) else {
            continue;
        };
        for prereq in &record.prereqs {
            if prereq.domain() != "event" {
                continue;
            }
            let p = prereq.as_str();
            if !members.contains(p) {
                continue; // out-of-bundle prereq: current date, no edge
            }
            // Every member has an in_degree entry (seeded above).
            if let Some(deg) = in_degree.get_mut(id) {
                *deg += 1;
            }
            adjacency.entry(p.to_string()).or_default().push(id.clone());
        }
    }
    // Deterministic Kahn: a sorted pending set, always popping the
    // smallest id (input-order independence).
    let mut pending: BTreeSet<String> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut topo: Vec<String> = Vec::new();
    while let Some(id) = pending.iter().next().cloned() {
        pending.remove(&id);
        topo.push(id.clone());
        if let Some(deps) = adjacency.get(&id) {
            for dep in deps {
                if let Some(deg) = in_degree.get_mut(dep) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        pending.insert(dep.clone());
                    }
                }
            }
        }
    }
    if topo.len() != members.len() {
        // Stalled nodes = the cycle participants (sorted, deterministic).
        let ids: Vec<String> = members
            .difference(&topo.iter().cloned().collect::<BTreeSet<_>>())
            .cloned()
            .collect();
        return Err(BundleRefusal::Cycle { ids });
    }
    // Recompute members in topological order (prereqs ready first).
    let mut proposed: BTreeMap<String, i64> = BTreeMap::new();
    proposed.insert(target.to_string(), target_date);
    for id in &topo {
        if id == target {
            continue; // target keeps its detected date
        }
        let record = by_id.get(id).expect("closure members are input events");
        let current = record.scheduled_date.day_number();
        let mut max_new = current;
        for prereq in &record.prereqs {
            if prereq.domain() != "event" {
                continue;
            }
            let Some(pr) = by_id.get(prereq.as_str()) else {
                continue; // dangling — no contribution
            };
            let base = proposed
                .get(prereq.as_str())
                .copied()
                .unwrap_or_else(|| pr.scheduled_date.day_number());
            let eff = effective_day(base, pr.window_end);
            let Some(after) = eff.checked_add(1) else {
                return Err(BundleRefusal::Overflow { member: id.clone() });
            };
            max_new = max_new.max(after);
        }
        proposed.insert(id.clone(), max_new);
    }
    Ok(proposed)
}

// --- proposal construction (pure; §3.4) --------------------------------------------

/// The R2 target-date outcome (§3.3 multi-rule pin): the proposal moves
/// the dependent to `max effective day across ALL its broken prereqs
/// + 1` — ONE proposal per dependent, never per pair.
enum R2Outcome {
    /// The valid proposed day number.
    Valid(i64),
    /// i64 overflow (or, defensively, no broken prereq — unreachable:
    /// callers only ask for dependents WITH broken pairs).
    Overflow,
}

fn r2_target_date(dependent: &EventRecord, by_id: &BTreeMap<String, &EventRecord>) -> R2Outcome {
    let mut max_eff: Option<i64> = None;
    for prereq in &dependent.prereqs {
        if prereq.domain() != "event" {
            continue;
        }
        let Some(pr) = by_id.get(prereq.as_str()) else {
            continue; // dangling — no contribution
        };
        if pr.scheduled_date.day_number() > dependent.scheduled_date.day_number() {
            let eff = effective_day(pr.scheduled_date.day_number(), pr.window_end);
            max_eff = Some(max_eff.map_or(eff, |m| m.max(eff)));
        }
    }
    match max_eff {
        Some(eff) => eff
            .checked_add(1)
            .map_or(R2Outcome::Overflow, R2Outcome::Valid),
        None => R2Outcome::Overflow,
    }
}

/// Assemble one proposal from a computed bundle (sorted by construction:
/// `proposed_dates` is a `BTreeMap`, so `dependents` iterate in target-id
/// order; no-op members are KEPT — pinned, apply idempotent per member).
#[allow(clippy::too_many_arguments)]
fn build_proposal(
    target: &EntityId,
    target_date: i64,
    rule_reasoning: &str,
    evidence: Vec<String>,
    proposed_dates: &BTreeMap<String, i64>,
    by_id: &BTreeMap<String, &EventRecord>,
    player_facing: bool,
) -> ScheduleProposal {
    let mut dependents = Vec::new();
    for (id, date) in proposed_dates {
        if id == target.as_str() {
            continue;
        }
        let current = by_id
            .get(id)
            .map_or(*date, |r| r.scheduled_date.day_number());
        let reason = if *date == current {
            "no-op member: recomputed date equals the current scheduled \
             date (kept — apply is idempotent per member)"
                .to_string()
        } else {
            format!("bundle member: moved from day {current} by transitive recompute (A3)")
        };
        dependents.push(DependentAdjustment {
            target: id.clone(),
            change: ScheduleChange {
                new_scheduled_date: Some(*date),
                ..ScheduleChange::default()
            },
            reason,
        });
    }
    ScheduleProposal {
        target: target.as_str().to_string(),
        change: ScheduleChange {
            new_scheduled_date: Some(target_date),
            ..ScheduleChange::default()
        },
        reasoning: rule_reasoning.to_string(),
        evidence,
        dependents,
        player_facing,
    }
}

/// The plan-time cycle refusal flag (§8.3: flag WITHOUT proposal, kind
/// PrereqOrdering, evidence token `dependency_cycle:<ids>`).
fn cycle_flag(
    event: &EventRecord,
    ids: &[String],
    protected: &BTreeSet<EntityId>,
    pc_attended: &BTreeSet<EntityId>,
) -> ScheduleFlag {
    let id = event.event_id.as_str().to_string();
    let mut subjects = ids.to_vec();
    subjects.sort();
    subjects.dedup();
    ScheduleFlag {
        kind: ScheduleFlagKind::PrereqOrdering,
        target: id.clone(),
        subjects: subjects.clone(),
        evidence: vec![format!("dependency_cycle:{}", ids.join(","))],
        message: format!(
            "event {id} cannot be re-scheduled: dependency cycle among bundle \
             members {} (flagged without proposal)",
            subjects.join(", ")
        ),
        player_facing: player_facing(&event.event_id, protected, pc_attended),
    }
}

/// The plan-time arithmetic-overflow refusal flag (§3.3 "invalid ⇒ flag
/// without proposal, named reason" — named via the evidence token).
fn overflow_flag(
    event: &EventRecord,
    member: &str,
    protected: &BTreeSet<EntityId>,
    pc_attended: &BTreeSet<EntityId>,
) -> ScheduleFlag {
    let id = event.event_id.as_str().to_string();
    ScheduleFlag {
        kind: ScheduleFlagKind::PrereqOrdering,
        target: id.clone(),
        subjects: vec![member.to_string()],
        evidence: vec![format!("arithmetic_overflow:{member}")],
        message: format!(
            "event {id} cannot be re-scheduled: day arithmetic overflows for \
             member {member} (flagged without proposal)"
        ),
        player_facing: player_facing(&event.event_id, protected, pc_attended),
    }
}

// --- the pure planner (§3.2 — ZERO store access) ------------------------------------

/// The proposal sort key: `(target, rule token)` where the rule token is
/// the first evidence token's prefix up to `:` (§3.4 multi-rule pin:
/// R1/R2 proposals for one target are SEPARATE entries).
fn proposal_sort_key(p: &ScheduleProposal) -> (String, String) {
    let rule = p.evidence.first().map_or(String::new(), |token| {
        token.split(':').next().unwrap_or_default().to_string()
    });
    (p.target.clone(), rule)
}

/// The §7.2 detection pass (PURE — the driver preloads ALL store reads
/// via [`schedule_preloads`]): R1 window violations + R2 prerequisite
/// ordering (+ their proposals with FULL transitive dependent bundles,
/// A3) + R3 resource shortfalls (flag-only, A5). Deterministic: events
/// iterate in id order, ALL outputs sorted (§3.7 byte-identical replays).
///
/// `routed` is EMPTY here — A7 passthrough items fold in driver-side via
/// [`merge_routed_items`] (the pure merge helper both seams call).
pub fn plan_schedule_adjustments(input: &ScheduleInspectInput<'_>) -> ScheduleAdjustmentReport {
    let by_id: BTreeMap<String, &EventRecord> = sorted_events(input.events)
        .into_iter()
        .map(|e| (e.event_id.as_str().to_string(), e))
        .collect();
    let dep_index = prereq_dependent_index(input.events);
    let mut flags: Vec<ScheduleFlag> = Vec::new();
    let mut proposals: Vec<ScheduleProposal> = Vec::new();

    // R1 + R3 per event (id order; re-sorted below).
    for event in sorted_events(input.events) {
        let pf = player_facing(&event.event_id, input.protected, input.pc_attended);
        if let Some((flag, change, evidence)) = detect_r1(event, input.protected, input.pc_attended)
        {
            let target_date = change
                .new_scheduled_date
                .unwrap_or_else(|| event.scheduled_date.day_number());
            match build_bundle(event.event_id.as_str(), target_date, &by_id, &dep_index) {
                Ok(dates) => proposals.push(build_proposal(
                    &event.event_id,
                    target_date,
                    "R1 window violation: move to the nearest window bound",
                    evidence,
                    &dates,
                    &by_id,
                    pf,
                )),
                Err(BundleRefusal::Cycle { ids }) => {
                    flags.push(cycle_flag(event, &ids, input.protected, input.pc_attended))
                }
                Err(BundleRefusal::Overflow { member }) => flags.push(overflow_flag(
                    event,
                    &member,
                    input.protected,
                    input.pc_attended,
                )),
            }
            flags.push(flag);
        }
        flags.extend(detect_r3(
            event,
            input.owned_items,
            input.catalog,
            input.protected,
            input.pc_attended,
        ));
    }

    // R2: one flag per broken (dependent, prereq) pair; ONE proposal per
    // dependent target (multi-rule pin), built against the MAX effective
    // date of its broken prereqs + 1.
    let pairs = detect_r2_pairs(input.events, &by_id);
    let mut broken_by_dep: BTreeMap<String, Vec<(String, i64)>> = BTreeMap::new();
    for (dep, prereq, prereq_day, _) in &pairs {
        broken_by_dep
            .entry(dep.clone())
            .or_default()
            .push((prereq.clone(), *prereq_day));
    }
    for (dep_id, broken) in &broken_by_dep {
        let Some(dep_record) = by_id.get(dep_id) else {
            continue; // unreachable: pairs come from the input set
        };
        let pf = player_facing(&dep_record.event_id, input.protected, input.pc_attended);
        let mut sorted_broken = broken.clone();
        sorted_broken.sort(); // (prereq_id, day) — deterministic order
        for (prereq_id, prereq_day) in &sorted_broken {
            let dep_day = dep_record.scheduled_date.day_number();
            let mut subjects = vec![dep_id.clone(), prereq_id.clone()];
            subjects.sort();
            subjects.dedup();
            flags.push(ScheduleFlag {
                kind: ScheduleFlagKind::PrereqOrdering,
                target: dep_id.clone(),
                subjects,
                evidence: vec![format!(
                    "r2_prereq_ordering:{dep_id}:{prereq_id}:prereq_day={prereq_day}:dep_day={dep_day}"
                )],
                message: format!(
                    "prerequisite {prereq_id} (day {prereq_day}) is scheduled \
                     after dependent {dep_id} (day {dep_day})"
                ),
                player_facing: pf,
            });
        }
        match r2_target_date(dep_record, &by_id) {
            R2Outcome::Valid(new_date) => {
                let evidence: Vec<String> = sorted_broken
                    .iter()
                    .map(|(prereq_id, prereq_day)| {
                        format!("r2_prereq_ordering:{dep_id}:{prereq_id}:prereq_day={prereq_day}:proposed_day={new_date}")
                    })
                    .collect();
                match build_bundle(dep_id, new_date, &by_id, &dep_index) {
                    Ok(dates) => proposals.push(build_proposal(
                        &dep_record.event_id,
                        new_date,
                        "R2 prerequisite ordering: move after the latest broken prerequisite",
                        evidence,
                        &dates,
                        &by_id,
                        pf,
                    )),
                    Err(BundleRefusal::Cycle { ids }) => flags.push(cycle_flag(
                        dep_record,
                        &ids,
                        input.protected,
                        input.pc_attended,
                    )),
                    Err(BundleRefusal::Overflow { member }) => flags.push(overflow_flag(
                        dep_record,
                        &member,
                        input.protected,
                        input.pc_attended,
                    )),
                }
            }
            R2Outcome::Overflow => flags.push(overflow_flag(
                dep_record,
                dep_id,
                input.protected,
                input.pc_attended,
            )),
        }
    }

    // Deterministic output ordering (§3.7).
    flags.sort_by(|a, b| {
        (
            a.kind.token(),
            a.target.as_str(),
            &a.subjects,
            &a.evidence,
            a.message.as_str(),
        )
            .cmp(&(
                b.kind.token(),
                b.target.as_str(),
                &b.subjects,
                &b.evidence,
                b.message.as_str(),
            ))
    });
    proposals.sort_by_key(proposal_sort_key);

    ScheduleAdjustmentReport {
        window: input.window,
        day: input.day,
        flags,
        proposals,
        // A7: routed passthrough folds in driver-side via the pure
        // merge helper (both seams call it identically).
        routed: Vec::new(),
    }
}

// --- the pure merge helper (A7 passthrough; §3.7/§4.1) ------------------------------

/// The pinned source tokens (local mirrors of the source enums'
/// snake_case wire tokens — their `token()` methods are private).
fn consistency_token(kind: &ConsistencyKind) -> &'static str {
    match kind {
        ConsistencyKind::DeadNpcAtEvent => "dead_npc_at_event",
        ConsistencyKind::DanglingRef => "dangling_ref",
        ConsistencyKind::DateScopeConflict => "date_scope_conflict",
    }
}

fn plot_token(kind: &PlotAssessmentKind) -> &'static str {
    match kind {
        PlotAssessmentKind::AdvanceProposal => "advance_proposal",
        PlotAssessmentKind::StallFlag => "stall_flag",
        PlotAssessmentKind::WakeProposal => "wake_proposal",
        PlotAssessmentKind::PredBlockedFlag => "pred_blocked_flag",
    }
}

fn obligation_token(kind: ObligationItemKind) -> &'static str {
    match kind {
        ObligationItemKind::Due => "due",
        ObligationItemKind::Overdue => "overdue",
        ObligationItemKind::FulfillmentProposal => "fulfillment_proposal",
        ObligationItemKind::CompletionBlockedUnverifiable => "completion_blocked_unverifiable",
        ObligationItemKind::Unmet => "unmet",
    }
}

/// The PURE merge helper (pinned: §3.2 "PURE merge helper in
/// schedule.rs so the sweep/tick wire it identically"): folds T8
/// consistency flags + T6/T8 unverified items + T7 drift proposals into
/// the report's `routed` list. Routing pins (recorded — closed source
/// tokens, NO double-routing):
///
/// * `t8_consistency` ← every [`ConsistencyFlag`] (source_ref = kind
///   token; subject = the flag's subjects joined; message = its own).
/// * `t6_obligation` ← [`ObligationItem`] of kind Unmet/Overdue (the
///   §7.2 flag-flow feed, T6's own doc comment).
/// * `t6_pred_blocked` ← the `CompletionBlockedUnverifiable` shapes
///   (obligation + deadline-clock items) and
///   [`PlotAssessmentKind::PredBlockedFlag`] items (T6-origin deferrals
///   T8 surfaces).
/// * `t7_drift` ← every [`PlannedDriftProposal`] (player-adjacent by
///   construction — pinned).
/// * `t8_plot_review` ← the REMAINING [`PlotAssessmentItem`] kinds
///   (partition: PredBlockedFlag rides t6_pred_blocked — no item routes
///   twice).
///
/// Output sorted by `(source, source_ref, subject)` (byte-identical
/// replays). Apply is T13's — routed items are disposition-tracked
/// flags only (A7).
#[allow(clippy::too_many_arguments)]
pub fn merge_routed_items(
    consistency_flags: &[ConsistencyFlag],
    obligation_items: &[ObligationItem],
    deadline_items: &[DeadlineClockItem],
    drift_proposals: &[PlannedDriftProposal],
    plot_assessments: &[PlotAssessmentItem],
) -> Vec<RoutedItem> {
    let mut routed: Vec<RoutedItem> = Vec::new();
    for flag in consistency_flags {
        routed.push(RoutedItem {
            source: "t8_consistency".to_string(),
            source_ref: consistency_token(&flag.kind).to_string(),
            subject: flag.subjects.join(","),
            player_adjacent: false, // ConsistencyFlag carries no player marking
            message: flag.message.clone(),
        });
    }
    for item in obligation_items {
        match item.kind {
            ObligationItemKind::Unmet | ObligationItemKind::Overdue => routed.push(RoutedItem {
                source: "t6_obligation".to_string(),
                source_ref: item.thread.clone(),
                subject: item.thread.clone(),
                player_adjacent: false,
                message: format!(
                    "obligation {}: thread {}",
                    obligation_token(item.kind),
                    item.thread
                ),
            }),
            ObligationItemKind::CompletionBlockedUnverifiable => routed.push(RoutedItem {
                source: "t6_pred_blocked".to_string(),
                source_ref: item.thread.clone(),
                subject: item.thread.clone(),
                player_adjacent: false,
                message: format!("pred-blocked obligation: thread {}", item.thread),
            }),
            ObligationItemKind::Due | ObligationItemKind::FulfillmentProposal => {} // informational — not routed
        }
    }
    for item in deadline_items {
        if item.kind == DeadlineClockItemKind::CompletionBlockedUnverifiable {
            routed.push(RoutedItem {
                source: "t6_pred_blocked".to_string(),
                source_ref: item.thread.clone(),
                subject: item.thread.clone(),
                player_adjacent: false,
                message: format!("pred-blocked deadline clock: thread {}", item.thread),
            });
        }
    }
    for proposal in drift_proposals {
        routed.push(RoutedItem {
            source: "t7_drift".to_string(),
            source_ref: proposal.edge_id.clone(),
            subject: proposal.edge_id.clone(),
            player_adjacent: true, // pinned: drift proposals are player-adjacent by construction
            message: proposal.reason.clone(),
        });
    }
    for item in plot_assessments {
        let source = if item.kind == PlotAssessmentKind::PredBlockedFlag {
            "t6_pred_blocked"
        } else {
            "t8_plot_review"
        };
        routed.push(RoutedItem {
            source: source.to_string(),
            source_ref: item.subject_id.clone(),
            subject: item.subject_id.clone(),
            player_adjacent: item.player_adjacent,
            message: format!(
                "plot review {}: subject {}",
                plot_token(&item.kind),
                item.subject_id
            ),
        });
    }
    routed.sort_by(|a, b| {
        (a.source.as_str(), a.source_ref.as_str(), a.subject.as_str()).cmp(&(
            b.source.as_str(),
            b.source_ref.as_str(),
            b.subject.as_str(),
        ))
    });
    routed
}

// --- pre-apply validation (§3.5; NAMED refusal reasons) ------------------------------

/// Read one event, mapping read failures into the pinned validation
/// vocabulary (`StoreError::Events` passthrough — the variant set has a
/// single store channel).
fn read_event(
    store: &Store,
    id: &EntityId,
) -> Result<Option<EventRecord>, ScheduleValidationError> {
    get_event(store, id)
        .map_err(|e| ScheduleValidationError::Store(StoreError::Events(Box::new(e))))
}

/// Cycle detection over an EXPLICIT bundle set (validate/apply time —
/// edges re-derived from CURRENT store state, §8.3): Kahn over the
/// induced subgraph; the stalled (sorted) ids are the cycle
/// participants. `None` = acyclic.
fn bundle_cycle(members: &[EventRecord]) -> Option<Vec<String>> {
    let ids: BTreeSet<String> = members
        .iter()
        .map(|m| m.event_id.as_str().to_string())
        .collect();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut adjacency: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for member in members {
        let id = member.event_id.as_str().to_string();
        in_degree.insert(id.clone(), 0);
        for prereq in &member.prereqs {
            if prereq.domain() != "event" {
                continue;
            }
            if !ids.contains(prereq.as_str()) {
                continue; // out-of-bundle prereq: no edge
            }
            if let Some(deg) = in_degree.get_mut(&id) {
                *deg += 1;
            }
            adjacency
                .entry(prereq.as_str().to_string())
                .or_default()
                .push(id.clone());
        }
    }
    let mut pending: BTreeSet<String> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut processed: BTreeSet<String> = BTreeSet::new();
    while let Some(id) = pending.iter().next().cloned() {
        pending.remove(&id);
        processed.insert(id.clone());
        if let Some(deps) = adjacency.get(&id) {
            for dep in deps {
                if let Some(deg) = in_degree.get_mut(dep) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        pending.insert(dep.clone());
                    }
                }
            }
        }
    }
    if processed.len() == in_degree.len() {
        return None; // acyclic
    }
    // Stalled nodes = cycle participants (BTreeMap iteration = sorted).
    Some(
        in_degree
            .keys()
            .filter(|id| !processed.contains(*id))
            .cloned()
            .collect(),
    )
}

/// The pre-apply validation (§3.5): deterministic, re-runnable at apply
/// time against CURRENT store state (a proposal validated at flag time
/// may be stale). Blocking checks, pinned order:
///
/// 1. target + every dependent id grammar ([`EntityId::parse`]) and
///    existence (`get_event` — dangling ⇒ named refusal);
/// 2. date/window arithmetic: [`Date::try_from_day_number`] on EVERY
///    proposed value (target + dependents); resulting-record window
///    order (change bounds override stored ones) ⇒ start ≤ end;
/// 3. [`ScheduleValidationError::DependencyCycle`] refusal — dependency
///    edges re-derived from CURRENT state over the bundle set
///    (target + dependents); a cycle means the bundle cannot be applied
///    atomically (named, never a panic).
///
/// INFORMATIONAL (vacuous by design — §8.3): the R3 re-check (R3 raises
/// NO proposals, so nothing to re-check; §3.5's "warning channel" never
/// blocks) and the protected check (A1 notify-not-gate —
/// [`Confirmation`] is an optional affordance, never a gate). Neither
/// reads the store; both dispositions are recorded here per §8.3.
pub fn validate_proposal(
    store: &Store,
    proposal: &ScheduleProposal,
) -> Result<(), ScheduleValidationError> {
    // (1) id grammar + existence: target first, then dependents in list
    // order (dependents reuse the same named variants — pinned).
    let mut members: Vec<EventRecord> = Vec::new();
    let mut changes: Vec<ScheduleChange> = Vec::new();
    let target_id =
        EntityId::parse(&proposal.target).map_err(|_| ScheduleValidationError::BadTargetId {
            raw: proposal.target.clone(),
        })?;
    let target_record =
        read_event(store, &target_id)?.ok_or_else(|| ScheduleValidationError::UnknownTarget {
            event_id: proposal.target.clone(),
        })?;
    members.push(target_record);
    changes.push(proposal.change);
    for dep in &proposal.dependents {
        let dep_id =
            EntityId::parse(&dep.target).map_err(|_| ScheduleValidationError::BadTargetId {
                raw: dep.target.clone(),
            })?;
        let dep_record =
            read_event(store, &dep_id)?.ok_or_else(|| ScheduleValidationError::UnknownTarget {
                event_id: dep.target.clone(),
            })?;
        members.push(dep_record);
        changes.push(dep.change);
    }
    // (2) date/window arithmetic on every proposed value + resulting
    // window order per record.
    for (record, change) in members.iter().zip(&changes) {
        for day in [
            change.new_scheduled_date,
            change.window_start,
            change.window_end,
        ]
        .into_iter()
        .flatten()
        {
            Date::try_from_day_number(day)
                .map_err(|_| ScheduleValidationError::InvalidDate { day })?;
        }
        let start = change
            .window_start
            .or_else(|| record.window_start.map(|d| d.day_number()));
        let end = change
            .window_end
            .or_else(|| record.window_end.map(|d| d.day_number()));
        if let Some((s, e)) = start.zip(end).filter(|(s, e)| s > e) {
            return Err(ScheduleValidationError::WindowOrder { start: s, end: e });
        }
    }
    // (3) dependency-cycle refusal over the bundle set (edges from
    // CURRENT state — the records read above).
    if let Some(ids) = bundle_cycle(&members) {
        return Err(ScheduleValidationError::DependencyCycle { ids });
    }
    // (4) INFORMATIONAL, vacuous by design (see doc comment): R3 re-check
    // (no proposals to re-check) + protected check (A1: notify, not gate).
    Ok(())
}

// --- event_dispositions carrier (§8.2-A4; direct-SQL DAL, T7 precedent) ------------

/// One CURRENT disposition row (§8.2): the source of truth for a subject
/// event's latest schedule decision (chronicle rows carry the history —
/// two-layer model A4). `evidence` round-trips the JSON array-of-strings
/// column.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DispositionRecord {
    /// Subject event id (the proposal's TARGET only — bundle members
    /// ride the target's disposition, §8.2).
    pub event_id: String,
    /// `"applied"` | `"rejected"` (latest disposition wins).
    pub decision: String,
    /// `"authored"` | `"simulated"` (A8 split; [`provenance_to_text`]).
    pub provenance: String,
    /// The proposal reasoning (or the rejection reason).
    pub reasoning: Option<String>,
    /// Evidence tokens (JSON array of strings in storage).
    pub evidence: Vec<String>,
    /// Day number of the disposition.
    pub day: i64,
}

/// The carrier DDL (§8.2, pinned): subject-keyed, one current row per
/// subject event, OFF the relationship graph (T13 out of scope).
const DISPOSITION_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS event_dispositions (
        event_id TEXT PRIMARY KEY,
        decision TEXT NOT NULL,
        provenance TEXT NOT NULL,
        reasoning TEXT,
        evidence_json TEXT NOT NULL,
        day INTEGER NOT NULL
    )"];

/// Ensure the disposition carrier exists (idempotent; registered beside
/// the other module ensures in [`crate::store::Store`] create/open).
pub fn ensure_disposition_tables(store: &Store) -> Result<(), StoreError> {
    for statement in DISPOSITION_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

/// UPSERT one disposition row (§8.2: latest wins) — delete-by-key +
/// insert, both inside the caller's open transaction (A8). The delete
/// rides `apply_write`'s column-matching semantics with ONLY the key
/// column provided (a full row object would match on every column).
pub fn upsert_disposition(store: &Store, record: &DispositionRecord) -> Result<(), StoreError> {
    store.apply_write(&StoreWrite {
        table: "event_dispositions".to_string(),
        op: WriteOp::Delete,
        row: serde_json::json!({ "event_id": record.event_id }),
    })?;
    store.apply_write(&StoreWrite {
        table: "event_dispositions".to_string(),
        op: WriteOp::Insert,
        row: serde_json::json!({
            "event_id": record.event_id,
            "decision": record.decision,
            "provenance": record.provenance,
            "reasoning": record.reasoning,
            "evidence_json": serde_json::to_string(&record.evidence)
                .map_err(|e| StoreError::Sql(format!("evidence serialization: {e}")))?,
            "day": record.day,
        }),
    })
}

/// Read one disposition row (the CURRENT truth; `None` = no disposition
/// recorded yet). Strict parse — corrupt cells refuse loudly.
pub fn get_disposition(
    store: &Store,
    event_id: &str,
) -> Result<Option<DispositionRecord>, StoreError> {
    let rows = store.query(
        "SELECT event_id, decision, provenance, reasoning, evidence_json, day \
         FROM event_dispositions WHERE event_id = ?",
        &[Value::Text(event_id.to_string())],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let evidence_json: String = row
        .get(4)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| StoreError::Sql("event_dispositions.evidence_json missing".into()))?;
    let evidence: Vec<String> = serde_json::from_str(&evidence_json)
        .map_err(|e| StoreError::Sql(format!("evidence_json parse: {e}")))?;
    let day = row
        .get(5)
        .and_then(|v| v.as_i64())
        .ok_or_else(|| StoreError::Sql("event_dispositions.day missing".into()))?;
    let cell = |idx: usize| -> Option<String> {
        row.get(idx).and_then(|v| v.as_str()).map(str::to_string)
    };
    Ok(Some(DispositionRecord {
        event_id: cell(0).unwrap_or_default(),
        decision: cell(1).unwrap_or_default(),
        provenance: cell(2).unwrap_or_default(),
        reasoning: cell(3),
        evidence,
        day,
    }))
}

// --- apply (§3.6/A8: ONE transaction per apply unit) ---------------------------------

/// The disposition chronicle rtype (the relaxed rtype grammar admits it:
/// two word segments — 0008-T2-R1).
const DISPOSITION_RTYPE: &str = "sim.schedule_disposition";

/// Build the ONE disposition chronicle record (history — A4): caller
/// addressing, target-scoped (the event id — the §1.5 scope field
/// carries entity ids per 0010-T7-A12), GM-visible, carrying the five
/// pinned fields (decision/reasoning/evidence/provenance + the
/// OPTIONAL confirmation, A1: recorded when supplied, never required).
fn disposition_record(request: &ApplyRequest, decision: &str, reasoning: &str) -> ChronicleRecord {
    let mut payload = serde_json::json!({
        "decision": decision,
        "reasoning": reasoning,
        "evidence": request.proposal.evidence,
        "provenance": provenance_to_text(request.provenance),
    });
    if let Some(conf) = &request.confirmation {
        payload["confirmation"] = serde_json::json!({ "by": conf.by, "at_day": conf.at_day });
    }
    ChronicleRecord {
        pass_id: request.pass_id.clone(),
        step_seq: request.step_seq,
        day: request.day,
        scope: request.proposal.target.clone(),
        rtype: DISPOSITION_RTYPE.to_string(),
        payload,
        visibility: Visibility::Gm,
        provenance: request.provenance,
    }
}

/// The deterministic commit message (§3.7: no wall clock — derived from
/// the caller's addressing alone).
fn commit_message(request: &ApplyRequest) -> String {
    format!(
        "sim.schedule_disposition {}#{} day={}",
        request.pass_id, request.step_seq, request.day
    )
}

/// Read-modify-write ONE bundle member's SCHEDULING fields (§3.6): the
/// record is read from the store and only the change's `Some` fields
/// are overwritten — `None` leaves the row unchanged, and prereqs/
/// resource_reqs/flags (plus every other column) ride byte-identical by
/// construction (the A8 test pins this).
fn rewrite_member(
    store: &Store,
    id: &EntityId,
    change: &ScheduleChange,
) -> Result<(), ScheduleApplyError> {
    let mut record = get_event(store, id)
        .map_err(ScheduleApplyError::Event)?
        .ok_or_else(|| {
            ScheduleApplyError::Event(EventError::UnknownEvent {
                event_id: id.as_str().to_string(),
            })
        })?;
    if let Some(day) = change.new_scheduled_date {
        record.scheduled_date = Date::try_from_day_number(day).map_err(|_| {
            ScheduleApplyError::Event(EventError::BadDate {
                raw: day.to_string(),
            })
        })?;
    }
    if let Some(start) = change.window_start {
        record.window_start = Some(Date::try_from_day_number(start).map_err(|_| {
            ScheduleApplyError::Event(EventError::BadDate {
                raw: start.to_string(),
            })
        })?);
    }
    if let Some(end) = change.window_end {
        record.window_end = Some(Date::try_from_day_number(end).map_err(|_| {
            ScheduleApplyError::Event(EventError::BadDate {
                raw: end.to_string(),
            })
        })?);
    }
    update_event(store, &record).map_err(ScheduleApplyError::Event)
}

/// Apply or reject one proposal (§3.6/A8). ONE transaction per unit:
///
/// * **apply** — re-validate against CURRENT state ⇒ begin ⇒
///   read-modify-write the target + EVERY transitive dependent's
///   scheduling fields ⇒ `event_dispositions` UPSERT (TARGET only —
///   members ride the target's disposition, §8.2) ⇒ ONE disposition
///   chronicle row ⇒ commit. Any mid-unit failure aborts (ROLLBACK —
///   no partial bundle) and returns the named error.
/// * **reject** — begin ⇒ disposition UPSERT (decision `"rejected"`,
///   reasoning = the named reason) ⇒ ONE chronicle row ⇒ commit; event
///   rows UNCHANGED ("rejected proposals remain flags with logged
///   disposition"). No re-validation: nothing is written to events.
///
/// Provenance is an EXPLICIT parameter (A8: Authored = player-confirmed
/// / Simulated = AI-GM-applied; tests pin BOTH). Addressing
/// (`pass_id`/`step_seq`/`day`) is caller-provided; the disposition row
/// id is `{pass_id}#{step_seq}` and the commit message derives from
/// addressing alone — deterministic, no wall clock (§3.7).
pub fn apply_schedule_adjustment(
    store: &Store,
    request: &ApplyRequest,
) -> Result<ApplyOutcome, ScheduleApplyError> {
    // Re-validate against CURRENT state (a proposal validated at flag
    // time may be stale — §3.6). Apply path only.
    if matches!(request.decision, ApplyDecision::Apply) {
        validate_proposal(store, &request.proposal).map_err(ScheduleApplyError::Validation)?;
    }

    let row_id = format!("{}#{}", request.pass_id, request.step_seq);
    store.begin().map_err(ScheduleApplyError::Store)?;

    // Run the unit; ANY failure rolls the whole thing back (best-effort
    // ROLLBACK — the named error is what the caller sees).
    let result = run_apply_unit(store, request);
    if result.is_err() {
        let _ = store.abort();
    }
    result?;

    // Durable commit (dolt_add + dolt_commit; commits the open SQL txn).
    store
        .commit(&commit_message(request))
        .map_err(ScheduleApplyError::Store)?;

    let (decision, updated_events) = match &request.decision {
        ApplyDecision::Apply => {
            // Deterministic: target first, then dependents in list
            // order, sorted (byte-identical outcomes).
            let mut ids: Vec<String> = vec![request.proposal.target.clone()];
            ids.extend(request.proposal.dependents.iter().map(|d| d.target.clone()));
            ids.sort();
            ("applied".to_string(), ids)
        }
        ApplyDecision::Reject { .. } => ("rejected".to_string(), Vec::new()),
    };
    Ok(ApplyOutcome {
        decision,
        disposition_row_id: row_id,
        updated_events,
    })
}

/// The transaction body (both paths): event read-modify-writes (apply
/// only), the target disposition UPSERT, and the ONE chronicle row.
fn run_apply_unit(store: &Store, request: &ApplyRequest) -> Result<(), ScheduleApplyError> {
    let (decision, reasoning) = match &request.decision {
        ApplyDecision::Apply => ("applied", request.proposal.reasoning.clone()),
        ApplyDecision::Reject { reason } => ("rejected", reason.clone()),
    };

    // Apply path: rewrite the bundle's scheduling fields (target +
    // EVERY dependent — A3 full closure; one transaction, A8).
    if matches!(request.decision, ApplyDecision::Apply) {
        let target_id = EntityId::parse(&request.proposal.target).map_err(|_| {
            ScheduleApplyError::Validation(ScheduleValidationError::BadTargetId {
                raw: request.proposal.target.clone(),
            })
        })?;
        rewrite_member(store, &target_id, &request.proposal.change)?;
        for dep in &request.proposal.dependents {
            let dep_id = EntityId::parse(&dep.target).map_err(|_| {
                ScheduleApplyError::Validation(ScheduleValidationError::BadTargetId {
                    raw: dep.target.clone(),
                })
            })?;
            rewrite_member(store, &dep_id, &dep.change)?;
        }
    }

    // Disposition carrier UPSERT — TARGET only (§8.2: members ride the
    // target's disposition; latest wins).
    upsert_disposition(
        store,
        &DispositionRecord {
            event_id: request.proposal.target.clone(),
            decision: decision.to_string(),
            provenance: provenance_to_text(request.provenance).to_string(),
            reasoning: Some(reasoning.clone()),
            evidence: request.proposal.evidence.clone(),
            day: request.day,
        },
    )
    .map_err(ScheduleApplyError::Store)?;

    // ONE chronicle row (history — A4: carrier is truth, chronicle is
    // history; caller addressing pins identity).
    append(store, &disposition_record(request, decision, &reasoning))
        .map_err(ScheduleApplyError::Chronicle)?;
    Ok(())
}

// --- routed apply (0010-T13 F2: the database commit of routed material) --------------

/// The routed-apply chronicle rtype (the relaxed rtype grammar admits
/// it: two word segments — the `DISPOSITION_RTYPE` precedent, 0008-T2-R1).
const ROUTED_APPLY_RTYPE: &str = "sim.routed_apply";

/// The routed-apply chronicle step index (0010-T13 P7): step 7 — never
/// collides with the tick's stage steps 0-6 (detect/pause/collect/
/// simulate/reconcile/summarize/emit), so the apply row's id
/// `{pass_id}#7` never collides with a stage row.
pub const ROUTED_APPLY_STEP: usize = 7;

/// The routed-apply chronicle scope (the tick's `TICK_SCOPE` — private
/// in tick.rs; the value is pinned here with a cross-reference, the
/// `SCHEDULE_EVENT_HORIZON_DAYS` precedent).
const ROUTED_APPLY_SCOPE: &str = "simulation";

/// The routed-apply request (0010-T13 F2/P7 — the ONE committed unit):
/// owned inputs (the driver hands over the pass's merged routed items +
/// the protected id set; the unit splits, revalidates, and commits).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RoutedApplyRequest {
    /// The caller-provided chronicle pass id (addressing).
    pub pass_id: String,
    /// The caller-provided chronicle step index (addressing; the apply
    /// row id is `{pass_id}#{step_seq}` — the tick driver passes
    /// [`ROUTED_APPLY_STEP`], which never collides with a stage step).
    pub step_seq: usize,
    /// The caller-provided day number (the apply row's day).
    pub day: i64,
    /// The EXPLICIT provenance split (the [`ApplyRequest`] precedent:
    /// Authored = player-confirmed, Simulated = AI-GM-applied).
    pub provenance: Provenance,
    /// The pass's merged routed items ([`merge_routed_items`] output —
    /// A7 passthrough material; T13 owns their apply).
    pub items: Vec<RoutedItem>,
    /// The protected id set (`protected_event_ids`): an item whose
    /// subject (comma-separated segments) touches a protected id
    /// DEFERS to the approval surface — never a silent write (P7).
    pub protected: BTreeSet<EntityId>,
}

/// The routed-apply outcome (deterministic — sorted lists, no wall
/// clock, no commit hashes; the caller's addressing pins identity):
/// `row_id` is the committed apply row's id (`None` when nothing was
/// committable — the unit skips the txn entirely, no row), `applied`/
/// `deferred` are the sorted, deduplicated subject strings.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RoutedApplyOutcome {
    /// The committed apply row's id `{pass_id}#{step_seq}`, or `None`
    /// when no item was committable (no row, no txn).
    pub row_id: Option<String>,
    /// The applied subjects (sorted — byte-identical outcomes).
    pub applied: Vec<String>,
    /// The deferred subjects (protected-target hits — the approval
    /// surface; sorted).
    pub deferred: Vec<String>,
}

/// Apply the pass's routed items (0010-T13 F2 user ruling: "the apply
/// should be the database committing"). ONE transaction per unit (the
/// [`apply_schedule_adjustment`] precedent):
///
/// 1. **split** — an item whose subject (comma-separated segments)
///    touches a PROTECTED id is DEFERRED (the approval surface —
///    never a silent write, P7); the rest are committable.
/// 2. **revalidate** — every parseable committable subject in a
///    mutable domain (thread/edge/character/org — the routed
///    material's live-record domains) must resolve to a live record;
///    a dead subject is a named stale refusal that REFUSES THE WHOLE
///    unit (no partial write). `t8_consistency` items skip the
///    liveness check (recorded disposition — see
///    [`revalidate_routed_item`]).
/// 3. **commit** — begin ⇒ ONE `sim.routed_apply` chronicle row
///    (`{pass_id}#{step_seq}`, GM, explicit provenance, carrying the
///    applied/deferred subject sets) ⇒ commit. Any mid-unit failure
///    aborts (ROLLBACK). An empty committable set SKIPS the txn
///    entirely (no row).
pub fn apply_routed_items(
    store: &Store,
    request: &RoutedApplyRequest,
) -> Result<RoutedApplyOutcome, ScheduleApplyError> {
    // 1. split + 2. revalidate (a flag-time subject may be stale —
    //    the `apply_schedule_adjustment` re-validate-first precedent).
    let mut applied: Vec<String> = Vec::new();
    let mut deferred: Vec<String> = Vec::new();
    for item in &request.items {
        let protected_hit = item.subject.split(',').any(|segment| {
            EntityId::parse(segment.trim())
                .ok()
                .is_some_and(|id| request.protected.contains(&id))
        });
        if protected_hit {
            deferred.push(item.subject.clone());
            continue;
        }
        revalidate_routed_item(store, item)?;
        applied.push(item.subject.clone());
    }
    // Deterministic outcomes: sorted, deduplicated (two routed items
    // may share a subject — the row records DISTINCT subjects).
    applied.sort();
    applied.dedup();
    deferred.sort();
    deferred.dedup();

    // Nothing committable ⇒ skip the txn entirely (no row).
    if applied.is_empty() {
        return Ok(RoutedApplyOutcome {
            row_id: None,
            applied,
            deferred,
        });
    }

    // 3. ONE transaction: the apply row + the durable commit.
    let row_id = format!("{}#{}", request.pass_id, request.step_seq);
    // Replay guard (0010-T13): the tick path re-runs a COMMITTED pass
    // (replay without rewind — the bookkeeping "rows replace byte-identically"
    // determinism contract). If the disposition row is already present, the
    // pass was already applied: succeed WITHOUT re-opening the txn — no
    // `DuplicateId` refusal (which [`append`] raises on the derived id) and
    // no empty dolt commit. The routed material is deterministic, so the
    // existing row IS the would-be row (byte-identical). This is the
    // routed-apply twin of the pipeline executor's chronicle upsert for the
    // stage rows (wiring.rs `INSERT OR REPLACE`).
    let present = store
        .query(
            "SELECT id FROM chronicle WHERE id = ?",
            &[Value::Text(row_id.clone())],
        )
        .map_err(ScheduleApplyError::Store)?;
    if !present.is_empty() {
        return Ok(RoutedApplyOutcome {
            row_id: Some(row_id),
            applied,
            deferred,
        });
    }
    store.begin().map_err(ScheduleApplyError::Store)?;
    let result = append(store, &routed_apply_record(request, &applied, &deferred))
        .map_err(ScheduleApplyError::Chronicle);
    if result.is_err() {
        let _ = store.abort();
    }
    result?;
    store
        .commit(&routed_commit_message(request))
        .map_err(ScheduleApplyError::Store)?;

    Ok(RoutedApplyOutcome {
        row_id: Some(row_id),
        applied,
        deferred,
    })
}

/// Revalidate ONE committable routed item against CURRENT state (P7:
/// revalidate before apply). Parseable subjects in a MUTABLE domain
/// (thread/edge/character/org) must resolve to a live record; a dead
/// subject is a named stale refusal
/// ([`ScheduleValidationError::UnknownTarget`] — the pinned
/// "dangling ⇒ stale" vocabulary; the subject id rides the field) that
/// REFUSES THE WHOLE unit. Non-mutable domains and unparseable segments
/// pass (the unit revalidates only what it can check).
///
/// `t8_consistency` items SKIP the liveness check entirely (recorded
/// disposition): their subjects ride T8's flag-time validation, and
/// the DanglingRef gate is dead by construction on the tick path
/// (`simulate_stage` emits zero chronicle rows — the gate fires only on
/// simulated chronicle INSERTs carrying `asserted_facts`).
fn revalidate_routed_item(store: &Store, item: &RoutedItem) -> Result<(), ScheduleApplyError> {
    if item.source == "t8_consistency" {
        return Ok(());
    }
    for segment in item.subject.split(',') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let Ok(id) = EntityId::parse(segment) else {
            continue; // not a mutable-domain entity ref
        };
        let live = match (id.domain(), id.kind()) {
            ("thread", _) => get_thread(store, &id, None).map_err(read_error)?.is_some(),
            ("rel", "edge") => get_edge(store, &id, None).map_err(read_error)?.is_some(),
            ("char", _) => get_character(store, &id, None)
                .map_err(read_error)?
                .is_some(),
            ("org", _) => get_org(store, &id, None).map_err(read_error)?.is_some(),
            _ => true, // non-mutable domain — nothing to revalidate
        };
        if !live {
            return Err(ScheduleApplyError::RoutedApply(
                ScheduleValidationError::UnknownTarget {
                    event_id: segment.to_string(),
                },
            ));
        }
    }
    Ok(())
}

/// Map a liveness read failure onto the routed-apply error surface
/// (the four domain errors all convert into [`StoreError`]).
fn read_error(e: impl Into<StoreError>) -> ScheduleApplyError {
    ScheduleApplyError::RoutedApply(ScheduleValidationError::Store(e.into()))
}

/// Build the ONE routed-apply chronicle record (history — the
/// [`disposition_record`] precedent): caller addressing, tick scope,
/// GM-visible, carrying the explicit provenance + the applied/deferred
/// subject sets (the disposition of the routed material).
fn routed_apply_record(
    request: &RoutedApplyRequest,
    applied: &[String],
    deferred: &[String],
) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: request.pass_id.clone(),
        step_seq: request.step_seq,
        day: request.day,
        scope: ROUTED_APPLY_SCOPE.to_string(),
        rtype: ROUTED_APPLY_RTYPE.to_string(),
        payload: serde_json::json!({
            "applied": applied,
            "deferred": deferred,
            "provenance": provenance_to_text(request.provenance),
        }),
        visibility: Visibility::Gm,
        provenance: request.provenance,
    }
}

/// The deterministic commit message (the [`commit_message`] precedent:
/// derived from the caller's addressing alone — no wall clock).
fn routed_commit_message(request: &RoutedApplyRequest) -> String {
    format!(
        "{} {}#{} day={}",
        ROUTED_APPLY_RTYPE, request.pass_id, request.step_seq, request.day
    )
}

// --- preloads (§3.2: the driver does ALL store reads; planners stay pure) -----------

/// The pinned relevance horizon: window + upcoming days — the SAME
/// horizon T8 pins (`T8_EVENT_HORIZON_DAYS` is private in
/// bookkeeping.rs; the value is pinned here with a cross-reference,
/// §3.2 "the SAME preload horizon T8 pins").
const SCHEDULE_EVENT_HORIZON_DAYS: i64 = 7;

/// The pre-read schedule-inspection inputs (§3.2 — the ONLY store
/// access for planning; [`plan_schedule_adjustments`] stays pure over
/// the result). Deterministic: every list rides its DAL's `ORDER BY id`
/// (byte-identical replays, §3.7).
pub struct SchedulePreloads {
    /// `item_owned` rows (DAL order — the R3 source).
    pub owned_items: Vec<OwnedItem>,
    /// `item_catalog` rows (the resclass aggregation key source).
    pub catalog: Vec<CatalogItem>,
    /// Events scheduled in `[window.0, window.1 + horizon]` (the T8
    /// pinned relevance horizon).
    pub events: Vec<EventRecord>,
    /// The protected event ids (A1: the notify-not-gate input).
    pub protected: BTreeSet<EntityId>,
}

/// Pre-read one schedule window's inputs (§3.2). The window bounds are
/// day numbers; the horizon extension is pure day arithmetic (the T8
/// `date_of` named-failure precedent — a bad bound is a named read
/// failure, never a panic).
pub fn schedule_preloads(
    store: &Store,
    window: (i64, i64),
) -> Result<SchedulePreloads, SchedulePreloadError> {
    let owned_items = list_owned_items(store).map_err(SchedulePreloadError::OwnedItems)?;
    let catalog = list_catalog_items(store).map_err(SchedulePreloadError::Catalog)?;
    let start = Date::try_from_day_number(window.0).map_err(|_| {
        SchedulePreloadError::Events(EventError::BadDate {
            raw: window.0.to_string(),
        })
    })?;
    let horizon = window
        .1
        .checked_add(SCHEDULE_EVENT_HORIZON_DAYS)
        .ok_or_else(|| {
            SchedulePreloadError::Events(EventError::BadDate {
                raw: window.1.to_string(),
            })
        })?;
    let end = Date::try_from_day_number(horizon).map_err(|_| {
        SchedulePreloadError::Events(EventError::BadDate {
            raw: horizon.to_string(),
        })
    })?;
    let events =
        list_events_scheduled_between(store, start, end).map_err(SchedulePreloadError::Events)?;
    let protected = protected_event_ids(store).map_err(SchedulePreloadError::Protected)?;
    Ok(SchedulePreloads {
        owned_items,
        catalog,
        events,
        protected,
    })
}
