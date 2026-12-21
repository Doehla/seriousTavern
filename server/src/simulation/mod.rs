//! Simulation foundation (0010-T1, spec §7): the day-scoped pass-id
//! scheme, the per-day checkpoint slug wrapper, and the derived
//! protected-list representation.
//!
//! # Scope (T1 = foundation only)
//!
//! This module owns the SEAMS later tickets consume — it deliberately
//! holds no tick driver, bookkeeping stages, adjustment flow, or
//! chapters (0010 task doc T2/T3/T6+ own those):
//!
//! * [`pass_id`] — `sim_tick_d<day>` pass ids (§7.4: one id per
//!   simulated in-game day), pure fns, no clock. T2/T3 issue per-day
//!   ids from the same builder.
//! * [`checkpoint`] — deterministic `save.checkpoint.*` slug per
//!   simulated day over the existing ref API ([`crate::store::refs`]);
//!   `store/` untouched. T10 reuses the wrapper for chapter-close tags.
//! * [`protected`] — the three user-confirmed protected categories
//!   DERIVED from existing columns (no new tables/columns):
//!   player-agreed events, PC-owned state, canon anchors. T9 gates
//!   schedule adjustments through these resolvers.
//! * [`lod`] — the 0010-T5 fidelity-tier planner: PURE tier assignment,
//!   budget accounting, and the itemized simulation manifest over
//!   driver-injected plain data (holds no `Store`; stage purity).
//! * [`bookkeeping`] — the 0010-T6 bookkeeping passes (§7.7 units 1-2):
//!   PURE deadlines/clocks + obligations planners over driver-injected
//!   plain data (stage purity; event-only status changes, OQ-2). T7/T8
//!   append their own named stages to the same module.
//! * [`report`] — the 0010-T13 post-tick awareness digest: PURE
//!   visibility-tagged digest builder + reader-side audience filter
//!   (stage purity: the driver preloads the PC belief set; no store
//!   access inside the tick stages).
//!
//! No new ID domains (§7.8: all reused — `save`, `event`, ...); no
//! wall-clock dependence anywhere (day is pass-injected from the
//! calendar module by the callers).

use std::fmt;

use crate::store::StoreError;

mod anchoring;
mod audit;
mod batch;
mod bookkeeping;
mod checkpoint;
mod lod;
mod pass_id;
mod protected;
mod report;
mod schedule;
mod tick;
mod validation;

pub use anchoring::anchored_entities;
pub use audit::{AuditError, AuditTrail, EvidenceRef, resolve_audit};
pub use schedule::{
    ApplyDecision, ApplyOutcome, ApplyRequest, Confirmation, DependentAdjustment,
    DispositionRecord, ROUTED_APPLY_STEP, RoutedApplyOutcome, RoutedApplyRequest, RoutedItem,
    ScheduleAdjustmentReport, ScheduleApplyError, ScheduleChange, ScheduleFlag, ScheduleFlagKind,
    ScheduleInspectInput, SchedulePreloadError, SchedulePreloads, ScheduleProposal,
    ScheduleValidationError, apply_routed_items, apply_schedule_adjustment,
    ensure_disposition_tables, get_disposition, merge_routed_items, plan_schedule_adjustments,
    schedule_preloads, validate_proposal,
};

pub use batch::{BatchContext, BatchReport, run_skip_window};
pub use bookkeeping::{
    BOOKKEEPING_CONSISTENCY_STAGE, BOOKKEEPING_DEADLINES_STAGE, BOOKKEEPING_DRIFT_STAGE,
    BOOKKEEPING_OBLIGATIONS_STAGE, BOOKKEEPING_PLOT_REVIEW_STAGE, BOOKKEEPING_PROPAGATION_STAGE,
    BOOKKEEPING_RESOURCE_DRIFT_STAGE, BookkeepingInput, BookkeepingT8Preloads,
    BookkeepingWindowPreloads, ConsistencyFlag, ConsistencyInput, ConsistencyKind,
    ConsistencyReport, DeadlineClockItem, DeadlineClockItemKind, DeadlineClockReport,
    DeadlineStatusToken, DriftInput, DriftReport, OBLIGATION_KIND, ObligationItem,
    ObligationItemKind, ObligationReport, PlannedBeliefAppend, PlannedDriftProposal,
    PlannedEvidenceAppend, PlannedEvolutionAppend, PlotAssessmentItem, PlotAssessmentKind,
    PlotReviewInput, PlotReviewReport, PlotSubjectKind, PropagationExisting, PropagationInput,
    PropagationReport, ResourceDriftInput, ResourceDriftItem, ResourceDriftOrigin,
    ResourceDriftReport, ResourceRule, RuleClass, T8FoldReports, ThreadState, WindowActivity,
    WindowChronicleRecord, WindowIncrement, bookkeeping_t8_preloads, bookkeeping_window_preloads,
    derive_window_activity, drift_insert_effects, is_obligation_thread, merge_dangling_reports,
    plan_consistency, plan_deadlines_clocks, plan_drift, plan_obligations, plan_plot_review,
    plan_propagation, plan_resource_drift, plan_t8_fold, propagation_insert_effects, resource_rule,
};
pub use checkpoint::{checkpoint_ref_for_pass, day_checkpoint_ref};
pub use lod::{
    ArcSummary, Disposition, LodInputs, LodManifest, LodManifestItem, LodPlan, LodTier,
    ThreadSummary, fidelity_directives, plan_lod,
};
pub use pass_id::{parse_tick_pass_id, tick_pass_id};
pub use protected::{
    CanonAnchors, PcOwnedProtected, ProtectedCategory, protected_canon_anchors,
    protected_event_ids, protected_pc_owned,
};
pub use report::{
    AwarenessDigest, DigestItem, KIND_ANCHORING_CONFLICT, KIND_BELIEF, build_awareness_digest,
    digest_items_for_audience,
};
pub use tick::{T9SeamInputs, T13SeamInputs, TickContext, TickReport, run_day_tick, tick_pass};
pub use validation::{AnchoringFact, Conflict, RowVerdict, ValidationGate, ValidationGateExecutor};

// --- errors (hand-rolled; minimal-deps house rule) ---------------------------

/// Why a simulation operation was refused — named reasons with
/// deterministic Display (store/event.rs error convention). Every
/// variant names the offending raw value verbatim so callers (and
/// tests) never string-match blindly.
#[derive(Debug)]
pub enum SimulationError {
    /// Day below zero — pass ids cannot encode negative days (§3.4 day
    /// numbers never go negative).
    NegativeDay { day: i64 },
    /// Pass id outside the simulation scheme grammar (`sim_tick_d<day>`
    /// with a canonical, unpadded, non-negative day suffix).
    BadPassId { raw: String },
    /// PC id outside the `char`/`org` domains a PC may occupy (the
    /// beliefs holder gate precedent, beliefs/dal.rs).
    BadPcDomain { raw: String },
    /// The calendar is more than one day away from the tick's target day
    /// (T2 day-rollover): a single tick advances exactly one day, so a
    /// gap larger than one (or a backwards target) is a named refusal —
    /// catch-up windows are T3's.
    DayGap { current: i64, target: i64 },
    /// Store layer failed (including corrupt id cells in protected
    /// queries — store-level data bugs, reputation `parse_id_cell`
    /// precedent).
    Store(StoreError),
}

impl fmt::Display for SimulationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegativeDay { day } => write!(f, "simulation day {day} is negative"),
            Self::BadPassId { raw } => {
                write!(f, "pass id `{raw}` outside the simulation scheme grammar")
            }
            Self::BadPcDomain { raw } => {
                write!(f, "pc id `{raw}`: domain must be `char` or `org`")
            }
            Self::DayGap { current, target } => write!(
                f,
                "calendar is at day {current}, tick targets day {target}: gap larger than one day"
            ),
            Self::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for SimulationError {}

/// Wrap a named store-level refusal (the protected.rs convention —
/// every message names the offending raw value verbatim). The ONE
/// definition (0016-T4): the validation gate and the anchoring resolver
/// previously carried byte-identical private copies.
pub(crate) fn named_refusal(message: String) -> SimulationError {
    SimulationError::Store(StoreError::Sql(message))
}
